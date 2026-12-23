use super::{format::Decoded, *};

fn sample() -> EntryRecord {
    let path = |path: &str, node| RecordedPath {
        path: PathBuf::from(path),
        node,
    };
    EntryRecord {
        integrity: Integrity::from_sha512_bytes([7; SHA512_DIGEST_LEN]),
        provenance: Provenance::Adopted,
        paths: vec![
            path("lib", RecordedNode::Dir { mode: 0o555 }),
            path(
                "lib/new\nline.js",
                RecordedNode::File {
                    mode: 0o444,
                    size: u64::MAX,
                    mtime: Mtime {
                        secs: -1,
                        nanos: 999_999_999,
                    },
                    hash: Some([9; CONTENT_HASH_LEN]),
                },
            ),
            path(
                "lib/unhashed.js",
                RecordedNode::File {
                    mode: 0o444,
                    size: 1,
                    mtime: Mtime { secs: 1, nanos: 0 },
                    hash: None,
                },
            ),
            path(
                "link",
                RecordedNode::Symlink {
                    target: PathBuf::from("lib/new\nline.js"),
                },
            ),
        ],
    }
}

fn decoded(bytes: &[u8]) -> Option<EntryRecord> {
    match format::decode(bytes) {
        Decoded::Record(record) => Some(record),
        Decoded::NewerFormat | Decoded::Torn => None,
    }
}

#[test]
fn a_record_survives_a_round_trip_and_any_damage_to_it_shows() {
    let record = sample();
    let bytes = format::encode(&record).unwrap();
    assert_eq!(decoded(&bytes), Some(record));

    for len in 0..bytes.len() {
        assert!(
            matches!(format::decode(&bytes[..len]), Decoded::Torn),
            "cut to {len} bytes"
        );
    }
    for at in 0..bytes.len() {
        let mut flipped = bytes.clone();
        flipped[at] ^= 0x20;
        assert_eq!(decoded(&flipped), None, "bit flipped in byte {at}");
    }
    assert!(matches!(
        format::decode(&vec![0; bytes.len()]),
        Decoded::Torn
    ));
}

#[test]
fn a_record_from_a_newer_format_is_not_mistaken_for_damage() {
    let mut bytes = format::encode(&sample()).unwrap();
    bytes[8] += 1;
    assert!(matches!(format::decode(&bytes), Decoded::NewerFormat));
}

#[cfg(unix)]
#[test]
fn a_record_keeps_file_names_that_are_not_unicode() {
    use std::os::unix::ffi::OsStrExt as _;

    let mut record = sample();
    record.paths[1].path = PathBuf::from(OsStr::from_bytes(b"lib/\xff.js"));
    let bytes = format::encode(&record).unwrap();
    assert_eq!(decoded(&bytes), Some(record));
}

#[test]
fn a_record_cut_off_anywhere_in_the_log_hides_only_itself() {
    let mut other = sample();
    other.integrity = Integrity::from_sha512_bytes([8; SHA512_DIGEST_LEN]);
    let torn = log::frame(&sample(), EntryKind::ReadOnly).unwrap();
    let whole = log::frame(&other, EntryKind::Writable).unwrap();
    for len in 0..torn.len() {
        let log = [&whole[..], &torn[..len], &whole].concat();
        let read: Vec<_> = log::Frames { rest: &log }.collect();
        let expected = (EntryKind::Writable, other.clone());
        assert_eq!(read, [expected.clone(), expected], "cut to {len} bytes");
    }
}

#[test]
fn records_that_many_installs_log_while_a_check_files_them_all_arrive() {
    const INSTALLS: u8 = 8;
    const ENTRIES: u8 = 60;
    let dir = npm_reflink_testing::TempDir::new().unwrap();
    let integrity = |install: u8, entry: u8| {
        let mut digest = [install; SHA512_DIGEST_LEN];
        digest[0] = entry;
        Integrity::from_sha512_bytes(digest)
    };
    let record = |install: u8, entry: u8| {
        let mut record = sample();
        record.integrity = integrity(install, entry);
        for copy in 0..u32::from(entry) {
            record.paths.push(RecordedPath {
                path: PathBuf::from(format!("{install}/{entry}/{copy}")),
                node: RecordedNode::Dir { mode: copy },
            });
        }
        record
    };
    let kind = EntryKind::ReadOnly;
    let store = Store::new(dir.path());
    for install in 0..INSTALLS {
        for entry in 0..ENTRIES {
            fs::create_dir_all(store.entry_path(&integrity(install, entry))).unwrap();
        }
    }

    let installing = std::sync::atomic::AtomicUsize::new(usize::from(INSTALLS));
    std::thread::scope(|scope| {
        for install in 0..INSTALLS {
            let (installing, record, root) = (&installing, &record, dir.path());
            scope.spawn(move || {
                let store = Store::new(root);
                for entry in 0..ENTRIES {
                    store.log_new_record(&record(install, entry), kind).unwrap();
                }
                installing.fetch_sub(1, Ordering::Release);
            });
        }
        while installing.load(Ordering::Acquire) > 0 {
            store.file_new_records().unwrap();
        }
    });
    store.file_new_records().unwrap();

    for install in 0..INSTALLS {
        for entry in 0..ENTRIES {
            assert_eq!(
                store.entry_record(&integrity(install, entry), kind),
                RecordState::Valid(record(install, entry)),
                "install {install}, entry {entry}"
            );
        }
    }
}
