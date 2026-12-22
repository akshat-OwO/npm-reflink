use super::*;

fn satisfies(version: &str, range: &str) -> bool {
    let v = Version::parse(version).unwrap();
    Range::parse(range).unwrap().test(&v)
}

fn intersects(a: &str, b: &str) -> bool {
    Range::parse(a)
        .unwrap()
        .intersects(&Range::parse(b).unwrap())
}

#[test]
fn satisfies_matches_node_semver() {
    let cases: &[(&str, &str, bool)] = &[
        ("1.2.3", "^1.2.3", true),
        ("2.0.0", "^1.2.3", false),
        ("0.2.5", "^0.2.3", true),
        ("0.3.0", "^0.2.3", false),
        ("0.0.4", "^0.0.3", false),
        ("1.9.9", "^1.x", true),
        ("0.9.0", "^0.x", true),
        ("1.2.9", "~1.2.3", true),
        ("1.3.0", "~1.2.3", false),
        ("1.9.0", "~1", true),
        ("1.2.5", "~>1.2", true),
        ("1.2.3", "1.2.3", true),
        ("1.2.3", "=1.2.3", true),
        ("1.2.3", "v1.2.3", true),
        ("1.2.4", "1.2.3", false),
        ("1.5.0", "1.x", true),
        ("2.0.0", "1", false),
        ("1.2.0", "1.2", true),
        ("5.0.4", ">=4.8.4 <6.0.0", true),
        ("6.0.0", ">=4.8.4 <6.0.0", false),
        ("5.0.4", ">= 4.8.4 < 6", true),
        ("2.0.0", ">1", true),
        ("1.9.9", ">1", false),
        ("1.3.0", ">1.2", true),
        ("1.2.9", "<=1.2", true),
        ("1.3.0", "<=1.2", false),
        ("0.9.0", "<1", true),
        ("1.0.0", "<1", false),
        ("2.3.4", "1.2.3 - 2.3.4", true),
        ("2.3.5", "1.2.3 - 2.3.4", false),
        ("2.9.0", "1.2 - 2", true),
        ("3.0.0", "1.2 - 2", false),
        ("1.0.0", "1 || 2", true),
        ("3.0.0", "1 || 2", false),
        ("3.0.0", "1||2||3", true),
        ("9.9.9", "*", true),
        ("9.9.9", "", true),
        ("9.9.9", "x", true),
        ("9.9.9", ">=0.0.0", true),
        ("1.0.0-beta", "*", false),
        ("1.0.0-beta", "", false),
        ("1.0.0-beta", ">=0.0.0", false),
        ("1.0.0-beta.2", "^1.0.0-beta.1", true),
        ("1.0.1-beta.2", "^1.0.0-beta.1", false),
        ("1.0.0", "^1.0.0-beta.1", true),
        ("1.0.0-beta.10", ">1.0.0-beta.9", true),
        ("1.0.0-alpha", ">1.0.0-beta", false),
        ("1.0.0-1", "1.0.0-alpha - 1.0.0", false),
        ("1.0.0-alpha.1", "1.0.0-alpha - 1.0.0", true),
        ("1.2.3", "1.2.3+build", true),
        ("1.2.3+build.5", "1.2.3", true),
        ("0.0.1", "^0.0.0", false),
        ("0.0.0", "^0.0.0", true),
        ("1.0.0", "<x", false),
        ("1.0.0", ">*", false),
        ("1.0.0", "<0.0.0-0 || 1", true),
    ];
    for &(version, range, expected) in cases {
        assert_eq!(
            satisfies(version, range),
            expected,
            "satisfies({version:?}, {range:?})"
        );
    }
}

#[test]
fn satisfies_include_prerelease_matches_node_semver() {
    let cases: &[(&str, &str, bool)] = &[
        ("1.0.0-beta.1", "*", true),
        ("1.0.0-beta.1", "", true),
        ("1.0.0-beta.1", "x", true),
        ("1.0.0-beta.1", ">=0.0.0", true),
        ("0.0.0-alpha.1", ">=0.0.0", false),
        ("0.0.0-alpha.1", ">=0.0.0-0", true),
        ("0.0.0-alpha.1", "*", true),
        ("1.0.0-alpha.1", "^1", true),
        ("1.0.0-alpha.1", "^1.0", true),
        ("1.0.0-alpha.1", "^1.0.0", false),
        ("1.0.1-alpha.1", "^1.0.0", true),
        ("2.0.0-alpha.1", "^1.0.0", false),
        ("1.2.0-alpha.1", "~1.2", true),
        ("1.2.0-alpha.1", "~1.2.0", false),
        ("1.2.1-alpha.1", "~1.2.0", true),
        ("1.3.0-alpha.1", "~1.2.0", false),
        ("2.0.0-alpha.1", ">1", true),
        ("1.9.9-alpha.1", ">1", false),
        ("1.0.0-alpha.1", ">=1", true),
        ("1.0.0-alpha.1", ">=1.0.0", false),
        ("1.0.0-alpha.1", "1.x", true),
        ("2.0.0-alpha.1", "1.x", false),
        ("1.2.0-alpha.1", "1.2.x", true),
        ("1.3.0-alpha.1", "1.2.x", false),
        ("1.2.3-alpha.1", "1.2.3 - 2.3.4", true),
        ("2.3.4-alpha.1", "1.2.3 - 2.3.4", true),
        ("2.3.5-alpha.1", "1.2.3 - 2.3.4", false),
        ("2.3.4", "1.2.3 - 2.3.4", true),
        ("2.3.5", "1.2.3 - 2.3.4", false),
        ("1.2.3-alpha.1", "1.2.3-beta - 2.3.4", false),
        ("1.2.3-rc.1", "1.2.3-beta - 2.3.4", true),
        ("24.18.0-nightly20260101", ">=24.18.0", false),
        ("24.18.1-nightly20260101", ">=24.18.0", true),
        ("26.14.0-rc.1", ">=24.18.0", true),
        ("12.0.0-alpha.0", ">=11.18.0", true),
        ("12.0.0-alpha.0", ">=12.0.0", false),
        ("12.0.0-alpha.0", ">=12", true),
        ("22.0.0", ">=v12.22.7", true),
        ("12.22.6", ">=v12.22.7", false),
        ("1.2.8000", "1.2.8000 || >= 1.4.16", true),
    ];
    for &(version, range, expected) in cases {
        let v = Version::parse(version).unwrap();
        let actual = Range::parse_include_prerelease(range).unwrap().test(&v);
        assert_eq!(
            actual, expected,
            "satisfies({version:?}, {range:?}, includePrerelease=true)"
        );
    }

    assert_eq!(
        Range::satisfies_include_prerelease_portable(
            &Version::parse("11.0.0-pre.0").unwrap(),
            "~11.0",
        ),
        None
    );
    assert_eq!(
        Range::satisfies_include_prerelease_portable(
            &Version::parse("11.0.0-pre.0").unwrap(),
            "~11",
        ),
        None
    );
    assert_eq!(
        Range::satisfies_include_prerelease_portable(&Version::parse("11.0.0").unwrap(), "~11.0",),
        Some(true)
    );
    assert_eq!(
        Range::satisfies_include_prerelease_portable(
            &Version::parse("11.0.1-pre.0").unwrap(),
            "~11.0",
        ),
        Some(true)
    );
    assert_eq!(
        Range::satisfies_include_prerelease_portable(
            &Version::parse("10.9.9-pre.0").unwrap(),
            "~11.0",
        ),
        Some(false)
    );
}

#[test]
fn intersects_matches_node_semver() {
    let cases: &[(&str, &str, bool)] = &[
        ("*", "^1.0.0", true),
        ("^1.0.0", "*", true),
        ("^1.0.0", "^2.0.0", false),
        ("^1.0.0", ">=1.5.0", true),
        ("1.2.3", "^1.0.0", true),
        ("^1.0.0", "1.2.3", true),
        ("1.2.3", "^2.0.0", false),
        ("<2", ">=2", false),
        ("<=2.0.0", ">=2.0.0", true),
        ("<2.0.0", "<1.0.0", true),
        (">1.0.0", ">3.0.0", true),
        ("1.x", "1.5 - 2", true),
        ("^8.0.0", "8.23.0", true),
        ("^8.0.0", "9.0.0", false),
        ("1.0.0-beta", "*", false),
        ("*", "1.0.0-beta", true),
        ("1.0.0-beta", "^1.0.0-alpha", false),
        ("1.0.0-beta", ">=1.0.0-alpha", true),
        (">=1 <2", ">=3 || >=1.5 <1.6", true),
        (">=1 <2", ">=3 || 0.x", false),
        (">2 <1", "*", false),
        ("<0.0.0-0", "*", true),
        ("<0.0.0-0", "1.0.0", false),
        ("<0.0.0-0 || 1", "1.0.0", true),
    ];
    for &(a, b, expected) in cases {
        assert_eq!(intersects(a, b), expected, "intersects({a:?}, {b:?})");
    }
}

#[test]
fn rejects_syntax_outside_the_supported_subset() {
    for range in [
        "latest",
        "01.2.3",
        "1.2.3beta",
        "1.x.3",
        "x.1",
        "1.2.x-beta",
        "1.2+build",
        "vv1",
        "=v=1",
        "~ >1",
        "> =1",
        "1 - 2 - 3",
        "1 -",
        ">=1 - 2",
        "1 | 2",
        "^1.2.3\u{a0}",
        "file:../foo",
        "npm:foo@1",
        "1.2.3-01",
        "9007199254740992",
    ] {
        assert_eq!(Range::parse(range), None, "{range:?}");
    }
    for version in ["1.2", "01.2.3", "1.2.3-", "1.x.3", "latest", "1.2.3-01"] {
        assert_eq!(Version::parse(version), None, "{version:?}");
    }
    assert_eq!(
        Version::parse(" v1.2.3+b ").map(|v| v.format()),
        Some("1.2.3".into())
    );
}

#[test]
fn plain_specs_are_satisfied_only_when_the_full_range_is() {
    let versions = [
        "0.0.0",
        "0.0.3",
        "0.0.4",
        "0.2.3",
        "0.2.4",
        "0.3.0",
        "1.0.0",
        "1.2.2",
        "1.2.3",
        "1.2.10",
        "1.3.0",
        "2.0.0",
        "1.2.3-0",
        "1.2.3+b",
        "01.2.3",
        "1.2",
        "1.2.3.4",
        "",
        "v1.2.3",
        "4294967296.0.0",
        "123456789.0.0",
    ];
    for spec_version in versions {
        for operator in ["", "^", "~", "=", ">=", "^^", "^ "] {
            let spec = format!("{operator}{spec_version}");
            for version in versions {
                let full = Range::parse(&spec)
                    .zip(Version::parse(version))
                    .is_some_and(|(range, version)| range.test(&version));
                let is_plain = |text: &str| {
                    text.split('.').count() == 3
                        && text.split('.').all(|part| {
                            (1..10).contains(&part.len())
                                && part.bytes().all(|b| b.is_ascii_digit())
                                && (part == "0" || !part.starts_with('0'))
                        })
                };
                let plain = matches!(operator, "" | "^" | "~")
                    && is_plain(spec_version)
                    && is_plain(version);
                let satisfied = plainly_satisfies(version, &spec);
                if plain {
                    assert_eq!(satisfied, full, "{version} for `{spec}`");
                } else if spec_version != "01.2.3" && version != "01.2.3" {
                    assert!(!satisfied, "{version} for `{spec}`");
                }
            }
        }
    }
}
