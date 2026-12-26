use std::{
    collections::BTreeMap,
    fs,
    io::{Cursor, Write as _},
    path::Path,
    sync::Mutex,
};

use flate2::{Compression, write::GzEncoder};
use npm_reflink_testing::TempDir;
use sha2::{Digest as _, Sha512};

use super::{
    Round,
    answers::{Failure, OriginSlots, redirect_target},
    needed_fetchers,
    pool::{DiskWork, Finished, Job, MOST_FETCHERS, Pool, UnpackQueue},
    tarball::{Downloaded, download, store_small},
};
use crate::{
    cacache::{CacacheBridge, read_request_cache_entries, read_verified_content},
    registry_client::{
        ClientSettings, RegistryClient, RegistryError, RegistryRequest, RegistryResponse,
    },
    store::{Integrity, Store},
};

type Reply = (u16, Vec<(&'static str, String)>, Vec<u8>);

struct FakeRegistry {
    replies: BTreeMap<String, Reply>,
    asked: Mutex<Vec<RegistryRequest>>,
}

impl RegistryClient for FakeRegistry {
    fn get(&self, request: &RegistryRequest) -> Result<RegistryResponse, RegistryError> {
        self.asked.lock().unwrap().push(request.clone());
        let (status, headers, body) = self
            .replies
            .get(&request.url)
            .ok_or_else(|| RegistryError("connection refused".to_owned()))?;
        Ok(RegistryResponse {
            status: *status,
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), value.clone()))
                .collect(),
            body: Box::new(Cursor::new(body.clone())),
        })
    }
}

const URL: &str = "https://registry.test/a/-/a-1.0.0.tgz";

fn tarball(filler: usize) -> (Vec<u8>, Integrity) {
    let mut noise = vec![0u8; filler];
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    for byte in &mut noise {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        *byte = state as u8;
    }
    let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (name, content) in [
        (
            "package/package.json",
            br#"{"name":"a","version":"1.0.0"}"#.as_slice(),
        ),
        ("package/noise.bin", &noise),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, content).unwrap();
    }
    let mut gz = tar.into_inner().unwrap();
    gz.flush().unwrap();
    let bytes = gz.finish().unwrap();
    let digest: [u8; 64] = Sha512::digest(&bytes).into();
    (bytes, Integrity::from_sha512_bytes(digest))
}

struct Fetched {
    result: Result<(), Failure>,
    asked: Vec<RegistryRequest>,
    bridge: CacacheBridge,
    _dir: TempDir,
}

fn fetch(replies: Vec<(&str, Reply)>, integrity: Integrity, stays_on_host: bool) -> Fetched {
    let dir = TempDir::new().unwrap();
    let store = Store::new(dir.path().join("store"));
    let bridge = CacacheBridge::new(store, dir.path().join("_cacache"));
    let registry = FakeRegistry {
        replies: replies
            .into_iter()
            .map(|(url, reply)| (url.to_owned(), reply))
            .collect(),
        asked: Mutex::new(Vec::new()),
    };
    let request = RegistryRequest {
        url: URL.to_owned(),
        headers: vec![
            ("npm-command", "ci".to_owned()),
            ("authorization", "Bearer tok".to_owned()),
        ],
        stays_on_host,
    };
    let slots = OriginSlots::new(4);
    let disk = DiskWork::new();
    let result = download(
        &registry,
        &bridge,
        &slots,
        &disk,
        Job { integrity, request },
    )
    .and_then(|got| match got {
        Downloaded::Small(small) => store_small(&bridge, &disk, *small, || Ok(())),
        Downloaded::Stored => Ok(()),
    });
    Fetched {
        result,
        asked: registry.asked.into_inner().unwrap(),
        bridge,
        _dir: dir,
    }
}

fn files_under(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .map(|entry| entry.unwrap().path())
        .map(|path| if path.is_dir() { files_under(&path) } else { 1 })
        .sum()
}

#[test]
fn small_and_large_tarballs_reach_the_store_and_npms_cache() {
    for filler in [10, 1_500_000] {
        let (bytes, integrity) = tarball(filler);
        let headers = vec![
            ("Vary", "Accept-Encoding, npm-command".to_owned()),
            ("ETag", "\"e\"".to_owned()),
            ("X-Other", "dropped".to_owned()),
        ];
        let fetched = fetch(vec![(URL, (200, headers, bytes.clone()))], integrity, false);
        assert_eq!(fetched.result, Ok(()), "{filler}");
        let cacache = fetched.bridge.cacache_dir();
        assert_eq!(
            read_verified_content(cacache, &integrity).unwrap(),
            Some(bytes),
            "{filler}"
        );
        assert!(fetched.bridge.store().lookup(&integrity).is_some());
        assert_eq!(files_under(&cacache.join("tmp")), 0, "{filler}");
        let entries = read_request_cache_entries(cacache, URL).unwrap();
        assert_eq!(entries.len(), 1, "{filler}");
        assert_eq!(entries[0].integrity, Some(integrity.to_sri()));
        assert_eq!(entries[0].metadata["url"], URL);
        assert_eq!(
            entries[0].metadata["reqHeaders"],
            serde_json::json!({ "npm-command": "ci" })
        );
        assert_eq!(
            entries[0].metadata["resHeaders"],
            serde_json::json!({ "etag": "\"e\"", "vary": "Accept-Encoding, npm-command" })
        );
    }
}

#[test]
fn redirects_are_cached_and_keep_credentials_on_their_host() {
    let (bytes, integrity) = tarball(10);
    for (target, keeps_credentials) in [
        ("https://registry.test/real.tgz?sig=1", true),
        ("https://cdn.test/real.tgz?sig=1", false),
    ] {
        let moved = (301, vec![("location", target.to_owned())], Vec::new());
        let replies = vec![(URL, moved), (target, (200, Vec::new(), bytes.clone()))];
        let fetched = fetch(replies.clone(), integrity, false);
        assert_eq!(fetched.result, Ok(()), "{target}");
        assert_eq!(fetched.asked.len(), 2, "{target}");
        let sent = |request: &RegistryRequest| {
            request
                .headers
                .iter()
                .any(|(name, _)| *name == "authorization")
        };
        assert!(sent(&fetched.asked[0]));
        assert_eq!(sent(&fetched.asked[1]), keeps_credentials, "{target}");
        let cacache = fetched.bridge.cacache_dir();
        let redirect = read_request_cache_entries(cacache, URL).unwrap();
        assert_eq!(redirect[0].integrity, None);
        assert_eq!(redirect[0].metadata["status"], 301);
        assert_eq!(redirect[0].metadata["resHeaders"]["location"], target);
        let last = read_request_cache_entries(cacache, target).unwrap();
        assert_eq!(last[0].integrity, Some(integrity.to_sri()));

        let behind_proxy = fetch(replies, integrity, true);
        assert_eq!(behind_proxy.result.is_ok(), keeps_credentials, "{target}");
    }
}

#[test]
fn answers_npm_would_not_keep_leave_no_trace() {
    let (small, integrity) = tarball(10);
    let (large, _) = tarball(1_500_000);
    let refused = |code: &str| Failure::Refused {
        code: code.to_owned(),
    };
    let header = |name: &'static str, value: &str| vec![(name, value.to_owned())];
    for (case, reply, expected) in [
        ("404", Some((404, vec![], vec![])), Some(refused("E404"))),
        ("401", Some((401, vec![], vec![])), Some(refused("E401"))),
        ("429", Some((429, vec![], vec![])), None),
        ("503", Some((503, vec![], vec![])), None),
        ("no connection", None, None),
        (
            "another small tarball",
            Some((200, vec![], tarball(11).0)),
            Some(refused("EINTEGRITY")),
        ),
        (
            "another large tarball",
            Some((200, vec![], large)),
            Some(refused("EINTEGRITY")),
        ),
        (
            "no-store",
            Some((
                200,
                header("cache-control", "private, no-store"),
                small.clone(),
            )),
            None,
        ),
        (
            "encoded",
            Some((200, header("content-encoding", "gzip"), small.clone())),
            None,
        ),
        (
            "varies by credentials",
            Some((200, header("vary", "Authorization"), small.clone())),
            None,
        ),
        (
            "redirect to a file",
            Some((302, header("location", "file:///etc/passwd"), vec![])),
            None,
        ),
        (
            "https to http downgrade with credentials",
            Some((
                302,
                header("location", "http://registry.test/a/-/a-1.0.0.tgz"),
                vec![],
            )),
            None,
        ),
        (
            "port change with credentials",
            Some((
                302,
                header("location", "https://registry.test:8443/a/-/a-1.0.0.tgz"),
                vec![],
            )),
            None,
        ),
        (
            "redirect loop",
            Some((302, header("location", URL), vec![])),
            None,
        ),
    ] {
        let replies = reply.map(|reply| (URL, reply)).into_iter().collect();
        let fetched = fetch(replies, integrity, false);
        let failure = fetched.result.expect_err(case);
        match expected {
            Some(expected) => assert_eq!(failure, expected, "{case}"),
            None => assert!(
                matches!(failure, Failure::Unsupported(_)),
                "{case}: {failure}"
            ),
        }
        assert_eq!(files_under(fetched.bridge.cacache_dir()), 0, "{case}");
        assert!(
            fetched.bridge.store().lookup(&integrity).is_none(),
            "{case}"
        );
    }
}

#[test]
fn redirect_targets_are_the_urls_npm_would_key() {
    for (location, expected) in [
        ("/b.tgz", Some("https://registry.test/b.tgz")),
        ("https://cdn.test:443/b.tgz", Some("https://cdn.test/b.tgz")),
        ("http://cdn.test:8080", Some("http://cdn.test:8080/")),
        (
            "https://cdn.test/b.tgz?X-Sig=a%2Fb",
            Some("https://cdn.test/b.tgz?X-Sig=a%2Fb"),
        ),
        ("b.tgz", None),
        ("//cdn.test/b.tgz", None),
        ("https://me:pw@cdn.test/b.tgz", None),
        ("https://CDN.test/b.tgz", None),
        ("https://cdn.test/a/../b.tgz", None),
        ("https://cdn.test/a/%2E%2e/b.tgz", None),
        ("https://cdn.test/b.tgz#frag", None),
        ("ftp://cdn.test/b.tgz", None),
    ] {
        assert_eq!(
            redirect_target(URL, location).as_deref(),
            expected,
            "{location}"
        );
    }
}

#[test]
fn cross_origin_redirects_respect_destination_max_sockets() {
    use std::{
        io::{self, Read},
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        thread,
        time::Duration,
    };

    struct SlowBody {
        inner: Cursor<Vec<u8>>,
        active: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
        recorded: bool,
    }

    impl Read for SlowBody {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if !self.recorded {
                self.recorded = true;
                let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
                self.peak.fetch_max(now, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(60));
            }
            self.inner.read(buf)
        }
    }

    impl Drop for SlowBody {
        fn drop(&mut self) {
            if self.recorded {
                self.active.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    struct RedirectingCdn {
        bytes: Vec<u8>,
        active: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
    }

    impl RegistryClient for RedirectingCdn {
        fn get(&self, request: &RegistryRequest) -> Result<RegistryResponse, RegistryError> {
            if request.url.starts_with("https://cdn.test/") {
                return Ok(RegistryResponse {
                    status: 200,
                    headers: Vec::new(),
                    body: Box::new(SlowBody {
                        inner: Cursor::new(self.bytes.clone()),
                        active: Arc::clone(&self.active),
                        peak: Arc::clone(&self.peak),
                        recorded: false,
                    }),
                });
            }
            Ok(RegistryResponse {
                status: 302,
                headers: vec![("location".to_owned(), "https://cdn.test/pkg.tgz".to_owned())],
                body: Box::new(Cursor::new(Vec::new())),
            })
        }
    }

    let dir = TempDir::new().unwrap();
    let bridge = CacacheBridge::new(
        Store::new(dir.path().join("store")),
        dir.path().join("_cacache"),
    );
    let (bytes, integrity) = tarball(10);
    let peak = Arc::new(AtomicUsize::new(0));
    let client = Arc::new(RedirectingCdn {
        bytes,
        active: Arc::new(AtomicUsize::new(0)),
        peak: Arc::clone(&peak),
    });
    let slots = OriginSlots::new(1);
    let disk = Arc::new(DiskWork::new());
    let handles: Vec<_> = ["https://reg-a.test/p.tgz", "https://reg-b.test/p.tgz"]
        .into_iter()
        .map(|url| {
            let client = Arc::clone(&client);
            let bridge = bridge.clone();
            let slots = slots.clone();
            let disk = Arc::clone(&disk);
            thread::spawn(move || {
                download(
                    &*client,
                    &bridge,
                    &slots,
                    &disk,
                    Job {
                        integrity,
                        request: RegistryRequest {
                            url: url.to_owned(),
                            headers: Vec::new(),
                            stays_on_host: false,
                        },
                    },
                )
            })
        })
        .collect();
    for handle in handles {
        assert!(handle.join().unwrap().is_ok());
    }
    assert_eq!(peak.load(Ordering::SeqCst), 1);
}

#[test]
fn cancel_during_connect_returns_without_waiting() {
    use std::{
        sync::{Arc, Condvar, Mutex},
        time::{Duration, Instant},
    };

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
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(files_under(bridge.cacache_dir()), 0);
    assert!(bridge.store().lookup(&integrity).is_none());
}

#[test]
fn cancel_during_large_store_waits_for_temp_file_cleanup() {
    use std::{
        io::{self, Read},
        sync::{Arc, Condvar, Mutex},
        time::{Duration, Instant},
    };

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
    use std::{
        io,
        sync::Arc,
        thread,
        time::{Duration, Instant},
    };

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
fn closing_full_unpack_queue_wakes_blocked_producer() {
    use std::{
        sync::Arc,
        thread,
        time::{Duration, Instant},
    };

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
