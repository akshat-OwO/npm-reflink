use std::{cmp::Ordering, collections::BTreeMap, fs, time::SystemTime};

use super::{rewrite::REPLACE_TMP_SEQ, *};
#[cfg(unix)]
use crate::eligibility::{Eligibility, NpmConfig, Platform};
use crate::{
    json_format::JsonFormat,
    lockfile::{Lockfile, ProjectManifests},
};

#[cfg(unix)]
#[test]
fn noop_check_sees_newer_nested_packages_and_missing_bin_links() {
    let lock_raw = r#"{
  "name": "nested-demo",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {
    "": {
      "name": "nested-demo",
      "version": "1.0.0",
      "dependencies": { "a": "1.0.0", "b": "1.0.0", "ms": "2.1.3" }
    },
    "node_modules/a": {
      "version": "1.0.0",
      "resolved": "https://registry.npmjs.org/a/-/a-1.0.0.tgz",
      "integrity": "sha512-AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQ==",
      "dependencies": { "b": "2.0.0" }
    },
    "node_modules/a/node_modules/b": {
      "version": "2.0.0",
      "resolved": "https://registry.npmjs.org/b/-/b-2.0.0.tgz",
      "integrity": "sha512-AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAg=="
    },
    "node_modules/b": {
      "version": "1.0.0",
      "resolved": "https://registry.npmjs.org/b/-/b-1.0.0.tgz",
      "integrity": "sha512-AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAw=="
    },
    "node_modules/ms": {
      "version": "2.1.3",
      "resolved": "https://registry.npmjs.org/ms/-/ms-2.1.3.tgz",
      "integrity": "sha512-BAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBA==",
      "bin": { "ms": "cli.js" }
    }
  }
}"#;
    let lock = Lockfile::parse(lock_raw).unwrap();
    let manifests = ProjectManifests {
            raw_text: BTreeMap::new(),
            root_format: Default::default(),
            root: crate::lockfile::Manifest::parse(
                r#"{"name":"nested-demo","version":"1.0.0","dependencies":{"a":"1.0.0","b":"1.0.0","ms":"2.1.3"}}"#,
            )
            .unwrap()
            .into_owned(),
            workspaces: BTreeMap::new(),
        };
    let cfg = NpmConfig::new(Platform::new("linux", "x64", None::<String>));
    let Eligibility::Eligible(plan) =
        Eligibility::evaluate("install", &[], &cfg, &lock, &manifests)
    else {
        panic!("expected eligible");
    };

    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let nm = tmp.path().join("node_modules");
    for dir in ["a/node_modules/b", "b", "ms", ".bin"] {
        fs::create_dir_all(nm.join(dir)).unwrap();
    }
    fs::write(nm.join("ms/cli.js"), "").unwrap();
    std::os::unix::fs::symlink("../ms/cli.js", nm.join(".bin/ms")).unwrap();
    let hidden = format_hidden_lockfile(lock_raw, &plan, &manifests).unwrap();
    let hidden_path = nm.join(HIDDEN_LOCKFILE_NAME);
    fs::write(&hidden_path, hidden).unwrap();
    let lock_mtime = fs::metadata(&hidden_path).unwrap().modified().unwrap();
    let set_mtime = |path: &Path, time: SystemTime| {
        fs::File::open(path).unwrap().set_modified(time).unwrap();
    };
    let older = lock_mtime - std::time::Duration::from_secs(60);
    for dir in [
        "",
        "a",
        "a/node_modules",
        "a/node_modules/b",
        "b",
        "ms",
        ".bin",
    ] {
        set_mtime(&nm.join(dir), older);
    }
    assert!(is_tree_up_to_date(tmp.path(), &plan, &manifests));

    let nested = nm.join("a/node_modules/b");
    set_mtime(&nested, lock_mtime + std::time::Duration::from_secs(60));
    assert!(!is_tree_up_to_date(tmp.path(), &plan, &manifests));
    set_mtime(&nested, older);
    assert!(is_tree_up_to_date(tmp.path(), &plan, &manifests));

    let settle = || {
        for dir in ["ms", ".bin"] {
            set_mtime(&nm.join(dir), older);
        }
    };

    fs::remove_file(nm.join(".bin/ms")).unwrap();
    settle();
    assert!(!is_tree_up_to_date(tmp.path(), &plan, &manifests));
    fs::remove_file(nm.join("ms/cli.js")).unwrap();
    settle();
    assert!(is_tree_up_to_date(tmp.path(), &plan, &manifests));
    std::os::unix::fs::symlink("../ms/cli.js", nm.join(".bin/ms")).unwrap();
    settle();
    assert!(is_tree_up_to_date(tmp.path(), &plan, &manifests));
}

#[cfg(unix)]
#[test]
fn hoisted_hidden_lockfile_uses_the_root_package_json_format() {
    let lock_raw = r#"{
  "name": "format-demo",
  "version": "1.0.0",
  "lockfileVersion": 3,
  "requires": true,
  "packages": {
    "": { "name": "format-demo", "version": "1.0.0", "dependencies": { "ms": "2.1.3" } },
    "node_modules/ms": {
      "version": "2.1.3",
      "resolved": "https://registry.npmjs.org/ms/-/ms-2.1.3.tgz",
      "integrity": "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==",
      "license": "MIT",
      "bin": { "ms": "cli.js" },
      "engines": { "node": ">=8" }
    }
  }
}"#;
    let package_json = "{\r\n\t\"name\": \"format-demo\",\r\n\t\"version\": \"1.0.0\",\r\n\t\"dependencies\": {\r\n\t\t\"ms\": \"2.1.3\"\r\n\t}\r\n}\r\n";
    let lock = Lockfile::parse(lock_raw).unwrap();
    let mut manifests = ProjectManifests {
        raw_text: BTreeMap::new(),
        root_format: Default::default(),
        root: crate::lockfile::Manifest::parse(package_json)
            .unwrap()
            .into_owned(),
        workspaces: BTreeMap::new(),
    };
    let cfg = NpmConfig::new(Platform::new("linux", "x64", None::<String>));
    let Eligibility::Eligible(plan) =
        Eligibility::evaluate("install", &[], &cfg, &lock, &manifests)
    else {
        panic!("expected eligible");
    };

    let default = format_hidden_lockfile(lock_raw, &plan, &manifests).unwrap();
    assert!(default.starts_with("{\n  \"name\": \"format-demo\",\n"));
    assert!(!default.contains('\t') && !default.contains('\r'));

    manifests.root_format = JsonFormat::detect(package_json);
    let rendered = format_hidden_lockfile(lock_raw, &plan, &manifests).unwrap();
    assert_eq!(
        rendered,
        default.replace("  ", "\t").replace('\n', "\r\n"),
        "same JSON, with tabs and CRLF"
    );

    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let nm = tmp.path().join("node_modules");
    fs::create_dir_all(nm.join("ms")).unwrap();
    fs::write(
        nm.join("ms/package.json"),
        r#"{"name":"ms","version":"2.1.3","bin":{"ms":"cli.js"}}"#,
    )
    .unwrap();
    fs::create_dir_all(nm.join(".bin")).unwrap();
    std::os::unix::fs::symlink("../ms/cli.js", nm.join(".bin/ms")).unwrap();
    let hidden = nm.join(HIDDEN_LOCKFILE_NAME);
    let needs = |m: &ProjectManifests<'_>| hidden_lockfile_needs_format(tmp.path(), &plan, m);
    let rewrite =
        |m: &ProjectManifests<'_>| rewrite_hidden_lockfile_format(tmp.path(), &plan, m).unwrap();
    use HiddenLockfileRewrite::{AlreadyCurrent, Rewritten, TreeChanged};
    assert!(
        !needs(&manifests).unwrap(),
        "no Hidden Lockfile: nothing to rewrite"
    );
    fs::write(&hidden, &default).unwrap();
    assert!(is_tree_up_to_date(tmp.path(), &plan, &manifests));
    assert!(needs(&manifests).unwrap());
    assert_eq!(rewrite(&manifests), Rewritten);
    assert_eq!(fs::read_to_string(&hidden).unwrap(), rendered);
    assert!(!needs(&manifests).unwrap());
    assert_eq!(rewrite(&manifests), AlreadyCurrent);
    assert!(is_tree_up_to_date(tmp.path(), &plan, &manifests));
    assert!(
        fs::read_dir(&nm).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")),
        "no temporary file left behind"
    );

    manifests.root_format = JsonFormat::default();
    assert_eq!(rewrite(&manifests), Rewritten);
    assert_eq!(fs::read_to_string(&hidden).unwrap(), default);
    let mut odd_manifests = manifests.clone();
    odd_manifests.root_format =
        JsonFormat::detect(&package_json.replacen("{\r\n", "{\r\n \r\n", 1));
    assert_eq!(rewrite(&odd_manifests), Rewritten);
    let odd = fs::read_to_string(&hidden).unwrap();
    assert!(odd.starts_with("{\r\n \r\r\n\t\"name\""), "{odd:?}");
    assert!(!needs(&odd_manifests).unwrap());

    fs::write(&hidden, &default).unwrap();
    let mut tab_manifests = manifests.clone();
    tab_manifests.root_format = JsonFormat::detect(package_json);
    assert!(needs(&tab_manifests).unwrap());
    let newer = rendered.replace("\"MIT\"", "\"ISC\"");
    fs::write(&hidden, &newer).unwrap();
    assert_eq!(rewrite(&tab_manifests), AlreadyCurrent);
    assert_eq!(fs::read_to_string(&hidden).unwrap(), newer);

    fs::rename(nm.join("ms"), tmp.path().join("ms-moved")).unwrap();
    assert_eq!(rewrite(&tab_manifests), TreeChanged, "current format");
    assert_eq!(fs::read_to_string(&hidden).unwrap(), newer);
    fs::write(&hidden, &default).unwrap();
    assert!(needs(&tab_manifests).unwrap());
    assert_eq!(rewrite(&tab_manifests), TreeChanged, "stale format");
    assert_eq!(fs::read_to_string(&hidden).unwrap(), default);

    fs::rename(tmp.path().join("ms-moved"), nm.join("ms")).unwrap();
    let foreign = nm.join(format!(
        ".npm-reflink-hidden-lockfile-{}-{}.tmp",
        std::process::id(),
        REPLACE_TMP_SEQ.load(std::sync::atomic::Ordering::Relaxed)
    ));
    fs::write(&foreign, "foreign").unwrap();
    fs::File::options()
        .write(true)
        .open(&hidden)
        .unwrap()
        .set_modified(SystemTime::now())
        .unwrap();
    assert!(rewrite_hidden_lockfile_format(tmp.path(), &plan, &tab_manifests).is_err());
    assert_eq!(fs::read_to_string(&foreign).unwrap(), "foreign");
    assert_eq!(fs::read_to_string(&hidden).unwrap(), default);
}

#[test]
fn en_locale_cmp_matches_intl_collator_en_for_package_names() {
    assert_eq!(en_locale_cmp("foo_bar", "foo-bar"), Ordering::Less);
    assert_eq!(en_locale_cmp("foo-bar", "foo_bar"), Ordering::Greater);
    assert_eq!(
        en_locale_cmp("node_modules/foo_bar", "node_modules/foo-bar"),
        Ordering::Less
    );

    let expected_order = [
        "_", "-", ",", ";", "!", ".", "'", "(", ")", "@", "*", "/", "&", "+", "=", "~", "$", "0",
        "9", "a", "A", "b", "B", "z", "Z",
    ];
    for pair in expected_order.windows(2) {
        assert_eq!(
            en_locale_cmp(pair[0], pair[1]),
            Ordering::Less,
            "expected {:?} < {:?} in en collation",
            pair[0],
            pair[1]
        );
    }

    assert_eq!(en_locale_cmp("aA", "Aa"), Ordering::Less);
    assert_eq!(en_locale_cmp("aB", "Ab"), Ordering::Less);
    assert_eq!(en_locale_cmp("A_b", "a-b"), Ordering::Less);
    assert_eq!(
        en_locale_cmp("node_modules/@a/foo", "node_modules/a"),
        Ordering::Less
    );
}
