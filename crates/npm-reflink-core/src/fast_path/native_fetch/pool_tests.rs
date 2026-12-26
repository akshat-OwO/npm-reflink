use std::{
    collections::BTreeMap,
    io::{self, Cursor, Read},
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use npm_reflink_testing::TempDir;

use super::{
    Round,
    answers::OriginSlots,
    needed_fetchers,
    pool::{DiskWork, Finished, Job, MOST_FETCHERS, Pool, UnpackQueue},
    tarball::{Downloaded, download},
    tests::{FakeRegistry, URL, files_under, tarball},
};
use crate::{
    cacache::CacacheBridge,
    registry_client::{
        ClientSettings, RegistryClient, RegistryError, RegistryRequest, RegistryResponse,
    },
    store::Store,
};

#[test]
fn cancel_during_connect_returns_without_waiting() {
    struct BlockingConnect {
        started: Arc<(Mutex<bool>, Condvar)>,
        release: Arc<(Mutex<bool>, Condvar)>,
        bytes: Vec<u8>,
    }

    impl RegistryClient for BlockingConnect {
        fn get(&self, _request: &RegistryRequest) -> Result<RegistryResponse, RegistryError> {
            {
                let mut started = self.started.0.lock().unwrap();
                *started = true;
                self.started.1.notify_all();
            }
            let mut release = self.release.0.lock().unwrap();
            while !*release {
                release = self.release.1.wait(release).unwrap();
            }
            Ok(RegistryResponse {
                status: 200,
                headers: Vec::new(),
                body: Box::new(Cursor::new(self.bytes.clone())),
            })
        }
    }

    let dir = TempDir::new().unwrap();
    let bridge = CacacheBridge::new(
        Store::new(dir.path().join("store")),
        dir.path().join("_cacache"),
    );
    let (bytes, integrity) = tarball(10);
    let started = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let client = Arc::new(BlockingConnect {
        started: Arc::clone(&started),
        release: Arc::clone(&release),
        bytes,
    });
    let pool = Pool::start(
        Round {
            client,
            settings: ClientSettings {
                max_sockets: 2,
                timeout: Duration::from_secs(30),
            },
            jobs: vec![Job {
                integrity,
                request: RegistryRequest {
                    url: URL.to_owned(),
                    headers: Vec::new(),
                    stays_on_host: false,
                },
            }],
        },
        &bridge,
        Instant::now() + Duration::from_secs(30),
    );
    {
        let mut flag = started.0.lock().unwrap();
        while !*flag {
            flag = started.1.wait(flag).unwrap();
        }
    }
    let before = Instant::now();
    pool.finish(true);
    assert!(
        before.elapsed() < Duration::from_millis(500),
        "finish(true) waited {:?}",
        before.elapsed()
    );
    assert_eq!(files_under(bridge.cacache_dir()), 0);

    {
        let mut flag = release.0.lock().unwrap();
        *flag = true;
        release.1.notify_all();
    }
    thread::sleep(Duration::from_millis(50));
    assert_eq!(files_under(bridge.cacache_dir()), 0);
    assert!(bridge.store().lookup(&integrity).is_none());
}

#[test]
fn cancel_during_large_store_waits_for_temp_file_cleanup() {
    struct BlockingLargeBody {
        prefix: Cursor<Vec<u8>>,
        entered_tail: Arc<(Mutex<bool>, Condvar)>,
        cancelled: Arc<(Mutex<bool>, Condvar)>,
    }

    impl Read for BlockingLargeBody {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.prefix.read(buf)?;
            if n > 0 {
                return Ok(n);
            }
            {
                let mut entered = self.entered_tail.0.lock().unwrap();
                *entered = true;
                self.entered_tail.1.notify_all();
            }
            let mut cancelled = self.cancelled.0.lock().unwrap();
            while !*cancelled {
                cancelled = self.cancelled.1.wait(cancelled).unwrap();
            }
            Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "download cancelled",
            ))
        }
    }

    struct LargeClient {
        prefix: Vec<u8>,
        entered_tail: Arc<(Mutex<bool>, Condvar)>,
        cancelled: Arc<(Mutex<bool>, Condvar)>,
    }

    impl RegistryClient for LargeClient {
        fn get(&self, _request: &RegistryRequest) -> Result<RegistryResponse, RegistryError> {
            Ok(RegistryResponse {
                status: 200,
                headers: Vec::new(),
                body: Box::new(BlockingLargeBody {
                    prefix: Cursor::new(self.prefix.clone()),
                    entered_tail: Arc::clone(&self.entered_tail),
                    cancelled: Arc::clone(&self.cancelled),
                }),
            })
        }

        fn cancel(&self) {
            let mut cancelled = self.cancelled.0.lock().unwrap();
            *cancelled = true;
            self.cancelled.1.notify_all();
        }
    }

    let dir = TempDir::new().unwrap();
    let bridge = CacacheBridge::new(
        Store::new(dir.path().join("store")),
        dir.path().join("_cacache"),
    );
    let (bytes, integrity) = tarball(1_500_000);
    let prefix = bytes[..(1024 * 1024 + 64)].to_vec();
    let entered_tail = Arc::new((Mutex::new(false), Condvar::new()));
    let cancelled = Arc::new((Mutex::new(false), Condvar::new()));
    let client = Arc::new(LargeClient {
        prefix,
        entered_tail: Arc::clone(&entered_tail),
        cancelled: Arc::clone(&cancelled),
    });
    let pool = Pool::start(
        Round {
            client,
            settings: ClientSettings {
                max_sockets: 1,
                timeout: Duration::from_secs(30),
            },
            jobs: vec![Job {
                integrity,
                request: RegistryRequest {
                    url: URL.to_owned(),
                    headers: Vec::new(),
                    stays_on_host: false,
                },
            }],
        },
        &bridge,
        Instant::now() + Duration::from_secs(30),
    );
    {
        let mut flag = entered_tail.0.lock().unwrap();
        while !*flag {
            flag = entered_tail.1.wait(flag).unwrap();
        }
    }
    pool.finish(true);
    assert_eq!(files_under(&bridge.cacache_dir().join("tmp")), 0);
    assert!(bridge.store().lookup(&integrity).is_none());
}

#[test]
fn multi_origin_connection_budget_counts_per_origin_fetchers() {
    let (_, integrity) = tarball(10);
    let make = |origins: usize, per_origin: usize| -> Vec<Job> {
        (0..origins)
            .flat_map(|o| {
                (0..per_origin).map(move |i| Job {
                    integrity,
                    request: RegistryRequest {
                        url: format!("https://reg-{o}.test/p-{i}.tgz"),
                        headers: Vec::new(),
                        stays_on_host: false,
                    },
                })
            })
            .collect()
    };
    assert_eq!(needed_fetchers(&make(1, 200), 15).unwrap(), 15);
    assert_eq!(needed_fetchers(&make(5, 5), 15).unwrap(), 25);
    assert!(needed_fetchers(&make(5, 15), 15).unwrap() > MOST_FETCHERS);
}

#[test]
fn no_unpacker_threads_fails_promptly_instead_of_stalling() {
    let dir = TempDir::new().unwrap();
    let bridge = CacacheBridge::new(
        Store::new(dir.path().join("store")),
        dir.path().join("_cacache"),
    );
    let (bytes, integrity) = tarball(10);
    let replies = (0..16)
        .map(|i| {
            (
                format!("https://registry.test/p-{i}.tgz"),
                (200, Vec::new(), bytes.clone()),
            )
        })
        .collect();
    let client = Arc::new(FakeRegistry {
        replies,
        asked: Mutex::new(Vec::new()),
    });
    let jobs = (0..16)
        .map(|i| Job {
            integrity,
            request: RegistryRequest {
                url: format!("https://registry.test/p-{i}.tgz"),
                headers: Vec::new(),
                stays_on_host: false,
            },
        })
        .collect();
    let pool = Pool::start_with(
        Round {
            client: Arc::clone(&client) as Arc<dyn RegistryClient>,
            settings: ClientSettings {
                max_sockets: 4,
                timeout: Duration::from_secs(30),
            },
            jobs,
        },
        &bridge,
        Instant::now() + Duration::from_secs(30),
        |name, work| {
            if name == "native-unpack" {
                Err(io::Error::from(io::ErrorKind::WouldBlock))
            } else {
                thread::Builder::new().name(name.to_owned()).spawn(work)
            }
        },
    );
    let started = Instant::now();
    let event = pool.wait(Duration::from_secs(2));
    assert!(matches!(event, Some(Finished::Ended)));
    assert!(started.elapsed() < Duration::from_millis(500));
    pool.finish(true);
    assert!(client.asked.lock().unwrap().is_empty());
}

#[test]
fn unpackers_stay_alive_until_fetchers_start() {
    let dir = TempDir::new().unwrap();
    let bridge = CacacheBridge::new(
        Store::new(dir.path().join("store")),
        dir.path().join("_cacache"),
    );
    let mut replies = BTreeMap::new();
    let mut jobs = Vec::new();
    for i in 0..8 {
        let (bytes, integrity) = tarball(10 + i);
        let url = format!("https://registry.test/p-{i}.tgz");
        replies.insert(url.clone(), (200, Vec::new(), bytes));
        jobs.push(Job {
            integrity,
            request: RegistryRequest {
                url,
                headers: Vec::new(),
                stays_on_host: false,
            },
        });
    }
    let client = Arc::new(FakeRegistry {
        replies,
        asked: Mutex::new(Vec::new()),
    });
    let (started, starts) = mpsc::channel();
    let (exited, exits) = mpsc::channel();
    let mut unpackers = 0;
    let mut fetchers = 0;
    let pool = Pool::start_with(
        Round {
            client: Arc::clone(&client) as Arc<dyn RegistryClient>,
            settings: ClientSettings {
                max_sockets: 2,
                timeout: Duration::from_secs(30),
            },
            jobs,
        },
        &bridge,
        Instant::now() + Duration::from_secs(30),
        |name, work| {
            let thread = thread::Builder::new().name(name.to_owned());
            if name == "native-unpack" {
                unpackers += 1;
                let (started, exited) = (started.clone(), exited.clone());
                return thread.spawn(move || {
                    started.send(()).unwrap();
                    work();
                    let _ = exited.send(());
                });
            }
            if fetchers == 0 {
                for _ in 0..unpackers {
                    starts.recv().unwrap();
                }
                assert!(
                    exits.recv_timeout(Duration::from_millis(200)).is_err(),
                    "an unpacker left before the first fetcher started"
                );
            }
            fetchers += 1;
            thread.spawn(work)
        },
    );

    let mut cached = 0;
    while cached < 8 {
        match pool.wait(Duration::from_secs(5)) {
            Some(Finished::Cached(_)) => cached += 1,
            Some(Finished::Stored(_)) => {}
            other => panic!("unexpected pool event: {:?}", other.is_some()),
        }
    }
    pool.finish(false);
    assert_eq!(exits.try_iter().count(), unpackers);
}

#[test]
fn closing_full_unpack_queue_wakes_blocked_producer() {
    let (bytes, integrity) = tarball(10);
    let dir = TempDir::new().unwrap();
    let bridge = CacacheBridge::new(
        Store::new(dir.path().join("store")),
        dir.path().join("_cacache"),
    );
    let registry = FakeRegistry {
        replies: BTreeMap::from([(URL.to_owned(), (200, Vec::new(), bytes))]),
        asked: Mutex::new(Vec::new()),
    };
    let make_small = || {
        let slots = OriginSlots::new(1);
        let disk = DiskWork::new();
        match download(
            &registry,
            &bridge,
            &slots,
            &disk,
            Job {
                integrity,
                request: RegistryRequest {
                    url: URL.to_owned(),
                    headers: Vec::new(),
                    stays_on_host: false,
                },
            },
        )
        .unwrap()
        {
            Downloaded::Small(small) => *small,
            Downloaded::Stored => unreachable!(),
        }
    };
    let queue = Arc::new(UnpackQueue::new(1));
    assert!(queue.push(make_small()));
    let blocked = Arc::clone(&queue);
    let second = make_small();
    let producer = thread::spawn(move || blocked.push(second));
    thread::sleep(Duration::from_millis(30));
    let started = Instant::now();
    queue.close();
    assert!(!producer.join().unwrap());
    assert!(started.elapsed() < Duration::from_millis(500));
}
