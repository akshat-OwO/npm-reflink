use super::*;

const FUNDED: &str = r#""funding": { "url": "https://example.com/fund" }"#;

struct Case {
    label: &'static str,
    root: &'static str,
    workspaces: &'static [(&'static str, &'static str)],
    packages: String,
    absent: &'static [&'static str],
    legacy_peer_deps: bool,
    expected: usize,
}

impl Default for Case {
    fn default() -> Self {
        Self {
            label: "",
            root: "{}",
            workspaces: &[],
            packages: String::new(),
            absent: &[],
            legacy_peer_deps: false,
            expected: 0,
        }
    }
}

fn count(case: &Case) -> FundingCount {
    let lock = format!(
        r#"{{ "lockfileVersion": 3, "packages": {{ "": {}, {} }} }}"#,
        case.root, case.packages
    );
    let lock = Lockfile::parse(&lock).unwrap_or_else(|err| panic!("{}: {err}", case.label));
    let packages = lock.packages.as_ref().unwrap();
    let manifests = ProjectManifests {
        root: Manifest::parse(case.root).unwrap(),
        workspaces: case
            .workspaces
            .iter()
            .map(|(location, text)| ((*location).to_owned(), Manifest::parse(text).unwrap()))
            .collect(),
        ..ProjectManifests::default()
    };
    let workspace_paths = manifests.workspaces.keys().cloned().collect();
    let graph = build_lockfile_graph(packages, &workspace_paths, case.legacy_peer_deps);
    FundingTree {
        packages,
        workspace_paths: &workspace_paths,
        manifests: &manifests,
        raw_edges: &graph.raw_edges,
        legacy_peer_deps: case.legacy_peer_deps,
    }
    .count(|location| case.absent.contains(&location))
}

fn two_copies_of_shared(first: &str, second: &str) -> String {
    format!(
        r#""node_modules/leaf": {{ "version": "2.0.0" }},
        "{first}/node_modules/shared": {{ "version": "1.0.0", "dependencies": {{ "leaf": "*" }} }},
        "{first}/node_modules/leaf": {{ "version": "1.0.0", {FUNDED} }},
        "{second}/node_modules/shared": {{ "version": "1.0.0", "dependencies": {{ "leaf": "*" }} }}"#
    )
}

#[test]
fn funding_count_follows_libnpmfund() {
    let hoisted_copies = || {
        format!(
            r#""node_modules/x": {{ "version": "1.0.0", "dependencies": {{ "shared": "*" }} }},
            "node_modules/y": {{ "version": "1.0.0", "dependencies": {{ "shared": "*" }} }},
            {}"#,
            two_copies_of_shared("node_modules/x", "node_modules/y")
        )
    };
    let workspace_copies = || {
        format!(
            r#""node_modules/x": {{ "link": true, "resolved": "libs/x" }},
            "node_modules/y": {{ "link": true, "resolved": "apps/y" }},
            "libs/x": {{ "version": "1.0.0", "dependencies": {{ "shared": "*" }} }},
            "apps/y": {{ "version": "1.0.0", "dependencies": {{ "shared": "*" }} }},
            {}"#,
            two_copies_of_shared("libs/x", "apps/y")
        )
    };
    let chain = || {
        format!(
            r#""node_modules/a": {{ "version": "1.0.0", {FUNDED}, "dependencies": {{ "b": "*" }} }},
            "node_modules/b": {{ "version": "1.0.0", {FUNDED} }},
            "node_modules/dev": {{ "version": "1.0.0", "dev": true, {FUNDED} }},
            "node_modules/peer": {{ "version": "1.0.0", "peer": true, {FUNDED} }},
            "node_modules/unreached": {{ "version": "1.0.0", {FUNDED} }}"#
        )
    };
    let chain_root = r#"{ "dependencies": { "a": "*" }, "devDependencies": { "dev": "*" }, "peerDependencies": { "peer": "*" } }"#;
    const WORKSPACES: &[(&str, &str)] = &[
        (
            "apps/y",
            r#"{ "name": "y", "version": "1.0.0", "dependencies": { "shared": "*" } }"#,
        ),
        (
            "libs/x",
            r#"{ "name": "x", "version": "1.0.0", "funding": "https://example.com", "dependencies": { "shared": "*" } }"#,
        ),
    ];

    let cases = [
        Case {
            label: "every package reached from the root counts",
            root: chain_root,
            packages: chain(),
            expected: 4,
            ..Case::default()
        },
        Case {
            label: "omitted packages don't count",
            root: chain_root,
            packages: chain(),
            absent: &["node_modules/dev"],
            expected: 3,
            ..Case::default()
        },
        Case {
            label: "legacy-peer-deps ignores peer dependencies",
            root: chain_root,
            packages: chain(),
            legacy_peer_deps: true,
            expected: 3,
            ..Case::default()
        },
        Case {
            label: "only the first copy of a version is followed, x first",
            root: r#"{ "dependencies": { "x": "*", "y": "*", "leaf": "*" } }"#,
            packages: hoisted_copies(),
            expected: 1,
            ..Case::default()
        },
        Case {
            label: "only the first copy of a version is followed, y first",
            root: r#"{ "dependencies": { "y": "*", "x": "*", "leaf": "*" } }"#,
            packages: hoisted_copies(),
            expected: 0,
            ..Case::default()
        },
        Case {
            label: "workspaces are followed in the order of their patterns",
            root: r#"{ "workspaces": ["libs/*", "apps/*"] }"#,
            workspaces: WORKSPACES,
            packages: workspace_copies(),
            expected: 2,
            ..Case::default()
        },
        Case {
            label: "the other pattern order follows the other copy",
            root: r#"{ "workspaces": ["apps/*", "libs/*"] }"#,
            workspaces: WORKSPACES,
            packages: workspace_copies(),
            expected: 1,
            ..Case::default()
        },
        Case {
            label: "names and versions that join to the same text are one package",
            root: r#"{ "dependencies": { "foo1": "*", "foo": "*" } }"#,
            packages: format!(
                r#""node_modules/foo": {{ "version": "12.0.0", {FUNDED} }},
                "node_modules/foo1": {{ "version": "2.0.0", {FUNDED} }}"#
            ),
            expected: 1,
            ..Case::default()
        },
    ];
    for case in &cases {
        assert_eq!(count(case).count, case.expected, "{}", case.label);
    }
}

#[test]
fn funding_needs_a_web_url() {
    let unchecked = |urls: &[&str]| FundingCount {
        count: 0,
        unchecked: vec![urls.iter().map(|url| (*url).to_owned()).collect()],
    };
    let valid = || FundingCount {
        count: 1,
        unchecked: Vec::new(),
    };
    let invalid = FundingCount::default;
    for (funding, expected) in [
        (r#""https://example.com/fund""#, valid()),
        (
            r#"{ "type": "patreon", "url": "HTTP://Example.com?a b" }"#,
            valid(),
        ),
        (
            r#"["https://a.example", { "url": "https://b.example" }]"#,
            valid(),
        ),
        ("[]", valid()),
        (
            r#""https://999.999.999.999""#,
            unchecked(&["https://999.999.999.999"]),
        ),
        (
            r#"{ "url": "https://%65xample.com" }"#,
            unchecked(&["https://%65xample.com"]),
        ),
        (
            r#"["https://[::1]", "https://a.example", "https://b.example:99999"]"#,
            unchecked(&["https://[::1]", "https://b.example:99999"]),
        ),
        (
            r#"" https://example.com""#,
            unchecked(&[" https://example.com"]),
        ),
        (r#""https://""#, unchecked(&["https://"])),
        (
            r#""https://xn--a.example""#,
            unchecked(&["https://xn--a.example"]),
        ),
        (r#"{ "url": ["https://a.example"] }"#, valid()),
        (r#"{ "url": [["https://a.example"]] }"#, valid()),
        (
            r#"["https://a.example", { "url": ["https://b.example"] }]"#,
            valid(),
        ),
        (
            r#"{ "url": ["https://a.example/", null, true, false, [0.000001, []], {}] }"#,
            valid(),
        ),
        (
            r#"{ "url": ["https://a.example", null] }"#,
            unchecked(&["https://a.example,"]),
        ),
        (
            r#"{ "url": ["https://a.example", 1.5, "b"] }"#,
            unchecked(&["https://a.example,1.5,b"]),
        ),
        (r#"["https://[::1]", "b"]"#, invalid()),
        (r#"{ "url": [] }"#, invalid()),
        (r#"{ "url": [null, "https://a.example"] }"#, invalid()),
        (
            r#"{ "url": ["https://a.example/", { "toString": 1 }] }"#,
            invalid(),
        ),
        (r#"{ "url": { "url": "https://a.example" } }"#, invalid()),
        (r#"{ "url": 1 }"#, invalid()),
        (r#"["https://a.example", null]"#, invalid()),
        (r#"[["https://a.example"]]"#, invalid()),
        (r#"{ "type": "patreon" }"#, invalid()),
        (r#""ftp://example.com""#, invalid()),
        (r#""example.com/fund""#, invalid()),
        (r#""""#, invalid()),
        ("null", invalid()),
        ("true", invalid()),
        ("1", invalid()),
    ] {
        let case = Case {
            label: funding,
            root: r#"{ "dependencies": { "a": "*" } }"#,
            packages: format!(
                r#""node_modules/a": {{ "version": "1.0.0", "funding": {funding} }}"#
            ),
            ..Case::default()
        };
        assert_eq!(count(&case), expected, "{funding}");
    }
}
