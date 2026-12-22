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
                    hash: [9; CONTENT_HASH_LEN],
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
