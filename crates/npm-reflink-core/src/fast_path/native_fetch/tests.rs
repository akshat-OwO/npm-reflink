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
    answers::{Failure, OriginSlots, redirect_target, request_tarball},
    pool::{DiskWork, Job},
    tarball::{Downloaded, download, store_small},
};
use crate::{
    cacache::{CacacheBridge, read_request_cache_entries, read_verified_content},
    registry_client::{RegistryClient, RegistryError, RegistryRequest, RegistryResponse},
    store::{Integrity, Store},
};

pub(super) type Reply = (u16, Vec<(&'static str, String)>, Vec<u8>);

pub(super) struct FakeRegistry {
    pub(super) replies: BTreeMap<String, Reply>,
    pub(super) asked: Mutex<Vec<RegistryRequest>>,
}

impl RegistryClient for FakeRegistry {
    fn get(&self, request: &RegistryRequest) -> Result<RegistryResponse, RegistryError> {
        self.asked.lock().unwrap().push(request.clone());
        let (status, headers, body) = self
            .replies
            .get(&request.url)
            .ok_or_else(|| RegistryError::Failed("connection refused".to_owned()))?;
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

pub(super) const URL: &str = "https://registry.test/a/-/a-1.0.0.tgz";

pub(super) fn tarball(filler: usize) -> (Vec<u8>, Integrity) {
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

pub(super) fn files_under(dir: &Path) -> usize {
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
            "encoded",
            Some((200, header("content-encoding", "gzip"), small.clone())),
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
fn no_store_answers_fill_the_store_and_leave_npms_cache_alone() {
    for filler in [10, 1_500_000] {
        for (cache_control, kept) in [
            ("no-store", false),
            ("private, no-store, max-age=0", false),
            ("private, max-age=60", true),
            ("No-Store", true),
            ("no-store, pre-check=0, post-check=0", true),
        ] {
            let (bytes, integrity) = tarball(filler);
            let headers = vec![("Cache-Control", cache_control.to_owned())];
            let fetched = fetch(vec![(URL, (200, headers, bytes))], integrity, false);
            assert_eq!(fetched.result, Ok(()), "{cache_control}");
            assert!(fetched.bridge.store().lookup(&integrity).is_some());
            let cacache = fetched.bridge.cacache_dir();
            let files = if kept { 2 } else { 0 };
            assert_eq!(files_under(cacache), files, "{cache_control} {filler}");
        }
    }
}

#[test]
fn answers_that_vary_by_credentials_are_kept_with_them() {
    let (bytes, integrity) = tarball(10);
    let headers = vec![("Vary", "Authorization".to_owned())];
    let fetched = fetch(vec![(URL, (200, headers, bytes))], integrity, false);
    assert_eq!(fetched.result, Ok(()));
    let entries = read_request_cache_entries(fetched.bridge.cacache_dir(), URL).unwrap();
    assert_eq!(
        entries[0].metadata["reqHeaders"],
        serde_json::json!({ "authorization": "Bearer tok" })
    );
}

#[test]
fn an_untrusted_server_is_named_with_its_certificates() {
    struct Untrusted;

    impl RegistryClient for Untrusted {
        fn get(&self, _request: &RegistryRequest) -> Result<RegistryResponse, RegistryError> {
            Err(RegistryError::UntrustedCertificate {
                reason: "unknown issuer".to_owned(),
                presented: vec![b"leaf".to_vec(), b"issuer".to_vec()],
            })
        }
    }

    let dir = TempDir::new().unwrap();
    let bridge = CacacheBridge::new(
        Store::new(dir.path().join("store")),
        dir.path().join("_cacache"),
    );
    let failure = download(
        &Untrusted,
        &bridge,
        &OriginSlots::new(1),
        &DiskWork::new(),
        Job {
            integrity: tarball(10).1,
            request: RegistryRequest {
                url: URL.to_owned(),
                headers: Vec::new(),
                stays_on_host: false,
            },
        },
    )
    .err()
    .unwrap();
    let Failure::Untrusted {
        server,
        asked_origin,
        reason,
    } = failure
    else {
        panic!("{failure}");
    };
    assert_eq!(reason, "unknown issuer");
    assert_eq!(server.origin, "https://registry.test:443");
    assert_eq!(asked_origin, server.origin);
    assert_eq!(server.certificates, ["bGVhZg==", "aXNzdWVy"]);
}

#[test]
fn an_untrusted_redirect_target_counts_for_the_server_asked_first() {
    struct Redirecting;

    impl RegistryClient for Redirecting {
        fn get(&self, request: &RegistryRequest) -> Result<RegistryResponse, RegistryError> {
            if request.url == URL {
                return Ok(RegistryResponse {
                    status: 302,
                    headers: vec![("location".to_owned(), "https://cdn.test/b.tgz".to_owned())],
                    body: Box::new(std::io::empty()),
                });
            }
            Err(RegistryError::UntrustedCertificate {
                reason: "unknown issuer".to_owned(),
                presented: Vec::new(),
            })
        }
    }

    let dir = TempDir::new().unwrap();
    let request = RegistryRequest {
        url: URL.to_owned(),
        headers: Vec::new(),
        stays_on_host: false,
    };
    let failure = request_tarball(&Redirecting, dir.path(), &OriginSlots::new(1), request)
        .err()
        .unwrap();
    let Failure::Untrusted {
        server,
        asked_origin,
        ..
    } = failure
    else {
        panic!("{failure}");
    };
    assert_eq!(server.origin, "https://cdn.test:443");
    assert_eq!(asked_origin, "https://registry.test:443");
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
