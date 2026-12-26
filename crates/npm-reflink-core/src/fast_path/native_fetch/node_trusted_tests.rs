use std::{
    fs,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use npm_reflink_testing::TempDir;

use super::node_trusted::NodeTrustedRecords;

const ROOTS: [u8; 32] = [1; 32];
const ORIGIN: &str = "https://registry.test:443";
const NOW: u64 = 2_000_000_000;

fn recorded(contents: &str, roots: [u8; 32], origin: &str) -> bool {
    let dir = TempDir::new().unwrap();
    let records = NodeTrustedRecords::in_store(dir.path());
    let record = records.record_of(&ROOTS, ORIGIN);
    fs::create_dir_all(record.parent().unwrap()).unwrap();
    fs::write(&record, contents).unwrap();
    let now = UNIX_EPOCH + Duration::from_secs(NOW);
    records
        .first_recorded(|| roots, [origin].into_iter(), now)
        .is_some()
}

#[test]
fn a_record_counts_for_its_origin_and_roots_until_it_expires() {
    let day = 24 * 60 * 60;
    for (contents, expected) in [
        (format!("{NOW}\n"), true),
        (format!("{}", NOW - 30 * day + 1), true),
        (format!("{}", NOW - 30 * day), false),
        (format!("{}", NOW + 1), false),
        (u64::MAX.to_string(), false),
        (String::new(), false),
        ("damaged".to_owned(), false),
    ] {
        assert_eq!(recorded(&contents, ROOTS, ORIGIN), expected, "{contents}");
    }
    let fresh = NOW.to_string();
    assert!(!recorded(&fresh, [2; 32], ORIGIN));
    assert!(!recorded(&fresh, ROOTS, "https://registry.test:8443"));
    assert!(!recorded(&fresh, ROOTS, "http://registry.test:443"));
}

#[test]
fn without_records_the_roots_are_not_even_hashed() {
    let dir = TempDir::new().unwrap();
    let records = NodeTrustedRecords::in_store(dir.path());
    let found = records.first_recorded(
        || panic!("hashed the roots"),
        [ORIGIN].into_iter(),
        SystemTime::now(),
    );
    assert_eq!(found, None);
}
