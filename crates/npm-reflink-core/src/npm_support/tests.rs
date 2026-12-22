use std::{fs, path::Path};

use super::{UnsupportedNpm, list_supported_npm};

#[test]
fn user_docs_name_the_supported_npm_versions() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for (file, claim) in [
        (
            "docs/platforms.md",
            format!("| npm | {}.", list_supported_npm("and")),
        ),
        (
            "README.md",
            format!("with npm {}.", list_supported_npm("or")),
        ),
    ] {
        let text = fs::read_to_string(repo.join(file)).unwrap();
        assert!(text.contains(&claim), "{file} does not say `{claim}`");
    }
}

#[test]
fn npm_is_supported_from_the_minimum_version_through_the_tested_majors() {
    let too_old = |version: &str| {
        Some(UnsupportedNpm::TooOld {
            version: version.to_owned(),
        })
    };
    let untested = |major| Some(UnsupportedNpm::UntestedMajor { major });
    for (version, expected) in [
        ("9.9.4", too_old("9.9.4")),
        ("10.0.0-pre.0", too_old("10.0.0-pre.0")),
        ("10.7.0", too_old("10.7.0")),
        ("10.8.0", None),
        ("10.10.0", None),
        ("11.0.0-pre.0", None),
        ("11.0.0", None),
        ("12.99.0", None),
        ("13.0.0-pre.1", untested(13)),
        ("not a version", None),
    ] {
        assert_eq!(UnsupportedNpm::of_version(version), expected, "{version}");
    }
    for (major, expected) in [
        (9, too_old("9")),
        (10, None),
        (12, None),
        (13, untested(13)),
    ] {
        assert_eq!(UnsupportedNpm::of_major(major), expected, "npm {major}");
    }
}
