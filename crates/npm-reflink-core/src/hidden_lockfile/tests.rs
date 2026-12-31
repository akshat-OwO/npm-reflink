#[cfg(unix)]
use std::path::PathBuf;
use std::{cmp::Ordering, collections::BTreeMap, fs, time::SystemTime};

#[cfg(unix)]
use serde_json::json;

use super::{rewrite::REPLACE_TMP_SEQ, *};
#[cfg(unix)]
use crate::{
    eligibility::{
        Eligibility, IntegrityDirs, NpmConfig, NpmRuntime, Platform,
        evaluate_dir_with_integrity_dirs,
    },
    store::{Integrity, Store},
};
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
    fs::write(&hidden_path, &hidden).unwrap();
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

    let entries = || {
        noop_tree_state(tmp.path(), &plan, &manifests)
            .unwrap()
            .entries
    };
    assert_eq!(entries(), HiddenEntries::Current);
    let mut stale: serde_json::Value = serde_json::from_str(&hidden).unwrap();
    stale["packages"]["node_modules/a/node_modules/b"]["dev"] = json!(true);
    fs::write(&hidden_path, stale.to_string()).unwrap();
    assert_eq!(entries(), HiddenEntries::Stale);
    fs::write(&hidden_path, hidden).unwrap();
    set_mtime(&hidden_path, lock_mtime);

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
    assert!(!is_tree_up_to_date(tmp.path(), &plan, &manifests));
    std::os::unix::fs::symlink("../ms/cli.js", nm.join(".bin/ms")).unwrap();
    settle();
    assert!(!is_tree_up_to_date(tmp.path(), &plan, &manifests));
    fs::write(nm.join("ms/cli.js"), "").unwrap();
    settle();
    assert!(is_tree_up_to_date(tmp.path(), &plan, &manifests));
}

#[cfg(unix)]
#[test]
fn noop_check_reads_the_flags_of_a_link_from_its_target() {
    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let dir = tmp.path();
    let nm = dir.join("node_modules");
    fs::create_dir_all(&nm).unwrap();
    fs::create_dir(dir.join("local")).unwrap();
    std::os::unix::fs::symlink("../local", nm.join("local")).unwrap();
    let root = json!({
        "name": "project", "version": "1.0.0", "devDependencies": {"local": "file:./local"},
    });
    let target = json!({"name": "local", "version": "1.0.0"});
    let lock_raw = json!({
        "name": "project", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
        "packages": {
            "": root,
            "local": {"version": "1.0.0", "dev": true},
            "node_modules/local": {"resolved": "local", "link": true},
        },
    })
    .to_string();
    fs::write(dir.join("package.json"), root.to_string()).unwrap();
    fs::write(dir.join("local/package.json"), target.to_string()).unwrap();
    fs::write(dir.join("package-lock.json"), &lock_raw).unwrap();
    fs::create_dir(dir.join("npm")).unwrap();
    let npm = json!({"name": "npm", "version": "11.21.3"});
    fs::write(dir.join("npm/package.json"), npm.to_string()).unwrap();
    let plan_with = |argv: &[&str]| {
        let evaluated = evaluate_dir_with_integrity_dirs(
            dir,
            None,
            &argv.iter().map(|&arg| arg.to_owned()).collect::<Vec<_>>(),
            Platform::new("linux", "x64", None::<String>),
            &BTreeMap::new(),
            None,
            Some(&NpmRuntime {
                node_exec_path: dir.join("node"),
                npm_dir: dir.join("npm"),
                node_version: Some("v22.0.0".to_owned()),
            }),
            &IntegrityDirs::default(),
        );
        let Eligibility::Eligible(plan) = evaluated.decision else {
            panic!("expected eligible: {:?}", evaluated.decision);
        };
        plan
    };
    let plan = plan_with(&["install"]);
    let manifests = ProjectManifests::load_from_dir(dir).unwrap();
    let hidden = format_hidden_lockfile(&lock_raw, &plan, &manifests).unwrap();
    let entries_with = |hidden: &str| {
        fs::write(nm.join(HIDDEN_LOCKFILE_NAME), hidden).unwrap();
        noop_tree_state(dir, &plan, &manifests).unwrap().entries
    };

    assert_eq!(entries_with(&hidden), HiddenEntries::Current);
    let mut stale: serde_json::Value = serde_json::from_str(&hidden).unwrap();
    stale["packages"]["local"] = json!({"version": "1.0.0"});
    assert_eq!(entries_with(&stale.to_string()), HiddenEntries::Stale);
    for (field, old) in [("name", json!("old")), ("version", json!("0.9.0"))] {
        for old in [old, json!(null)] {
            let mut stale: serde_json::Value = serde_json::from_str(&hidden).unwrap();
            stale[field] = old;
            assert_eq!(entries_with(&stale.to_string()), HiddenEntries::Stale);
        }
    }
    for disagreeing in [json!("0.9.0"), json!(""), json!(null)] {
        let mut lock: serde_json::Value = serde_json::from_str(&lock_raw).unwrap();
        lock["version"] = disagreeing.clone();
        let lock = serde_json::to_string_pretty(&lock).unwrap() + "\n";
        fs::write(dir.join("package-lock.json"), &lock).unwrap();
        for argv in [&["install"][..], &["install", "--no-save"]] {
            let plan = plan_with(argv);
            for kept in [&json!("1.0.0"), &disagreeing] {
                let mut old: serde_json::Value = serde_json::from_str(&hidden).unwrap();
                old["version"] = kept.clone();
                fs::write(nm.join(HIDDEN_LOCKFILE_NAME), old.to_string()).unwrap();
                let entries = noop_tree_state(dir, &plan, &manifests).unwrap().entries;
                assert_eq!(entries, HiddenEntries::Current, "{argv:?} {lock} {old}");
            }
        }
    }
}

#[cfg(unix)]
#[derive(PartialEq)]
enum OtherBundler {
    NeededBySkipped,
    NeededByInstalled,
}

#[cfg(unix)]
struct ListedSkip {
    label: &'static str,
    npm: &'static str,
    args: &'static [&'static str],
    os: &'static str,
    tool_installed: bool,
    listed: serde_json::Value,
    saved: Option<serde_json::Value>,
    folder: Option<&'static str>,
    other_bundler: Option<OtherBundler>,
    up_to_date: bool,
}

#[cfg(unix)]
fn plan_with_stored_bundle(dir: &Path, case: &ListedSkip, bundled: [&str; 2]) -> Box<Plan> {
    let store = Store::new(dir.join("store"));
    let integrity = Integrity::parse(&format!("sha512-{}==", "A".repeat(86))).unwrap();
    let write_manifest = |folder: PathBuf, name: &str, version: &str| {
        fs::create_dir_all(&folder).unwrap();
        let manifest = json!({"name": name, "version": version}).to_string();
        fs::write(folder.join("package.json"), manifest).unwrap();
    };
    for loc in bundled {
        let (_, name) = split_nm_dir_and_entry(loc).unwrap();
        let folder = store.entry_path(&integrity).join("node_modules").join(name);
        write_manifest(folder, name, "1.0.0");
    }
    let npm_dir = dir.join("npm");
    write_manifest(npm_dir.clone(), "npm", case.npm);
    let mut argv = vec!["install".to_owned()];
    argv.extend(case.args.iter().map(|arg| (*arg).to_owned()));
    let evaluated = evaluate_dir_with_integrity_dirs(
        dir,
        None,
        &argv,
        Platform::new(case.os, "x64", None::<String>),
        &BTreeMap::new(),
        None,
        Some(&NpmRuntime {
            node_exec_path: dir.join("node"),
            npm_dir,
            node_version: Some("v22.0.0".to_owned()),
        }),
        &IntegrityDirs {
            store_dir: Some(store.root().to_owned()),
            ..IntegrityDirs::default()
        },
    );
    match evaluated.decision {
        Eligibility::Eligible(plan) => plan,
        other => panic!("npm {}: {}: {other:?}", case.npm, case.label),
    }
}

#[cfg(unix)]
#[test]
fn noop_check_accepts_the_skipped_packages_npm_lists() {
    const BUNDLED: &str = "node_modules/holder/node_modules/inner";
    const EXTRA: &str = "node_modules/holder/node_modules/extra";
    const SPARE: &str = "node_modules/tool-win32/node_modules/spare";
    const OTHER: &str = "node_modules/other";
    const OTHER_PART: &str = "node_modules/other/node_modules/part";
    const INSTALLED: [&str; 3] = ["node_modules/tool", OTHER, OTHER_PART];
    let entry = |name: &str, fields: serde_json::Value| {
        let mut entry = json!({
            "version": "1.0.0",
            "resolved": format!("https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz"),
            "integrity": format!("sha512-{}==", "A".repeat(86)),
        });
        let fields = fields.as_object().unwrap().clone();
        entry.as_object_mut().unwrap().extend(fields);
        entry
    };
    let tool = entry(
        "tool",
        json!({"optionalDependencies": {"tool-win32": "1.0.0", "tool-aix": "1.0.0"}}),
    );
    let skipped = json!({
        "node_modules/tool-aix": entry(
            "tool-aix",
            json!({"optional": true, "os": ["aix"], "bin": {"tool-aix": "tool"}}),
        ),
        "node_modules/tool-win32": entry(
            "tool-win32",
            json!({
                "optional": true,
                "os": ["win32"],
                "bin": {"tool-win32": "tool.exe"},
                "dependencies": {"holder": "1.0.0"},
                "optionalDependencies": {"spare": "1.0.0"},
                "bundleDependencies": ["spare"],
            }),
        ),
        "node_modules/holder": entry(
            "holder",
            json!({
                "optional": true,
                "dependencies": {"inner": "1.0.0"},
                "optionalDependencies": {"extra": "1.0.0"},
                "bundleDependencies": ["extra", "inner"],
            }),
        ),
        (BUNDLED): json!({"version": "1.0.0", "inBundle": true, "optional": true}),
        (EXTRA): json!({"version": "1.0.0", "inBundle": true, "optional": true}),
        (SPARE): json!({"version": "1.0.0", "inBundle": true, "optional": true}),
    });
    let mut inert = skipped.clone();
    for entry in inert.as_object_mut().unwrap().values_mut() {
        entry["ideallyInert"] = json!(true);
    }
    let mut one_older = inert.clone();
    one_older["node_modules/tool-aix"]["version"] = json!("0.9.0");

    let unmarked = |loc: &str| {
        let mut listed = inert.clone();
        listed[loc] = skipped[loc].clone();
        listed
    };
    let unlisted = |loc: &str| {
        let mut listed = inert.clone();
        listed.as_object_mut().unwrap().remove(loc);
        listed
    };

    let listed = |label, npm, up_to_date| ListedSkip {
        label,
        npm,
        args: &[],
        os: "linux",
        tool_installed: true,
        listed: inert.clone(),
        saved: None,
        folder: None,
        other_bundler: None,
        up_to_date,
    };
    for case in [
        listed("npm keeps the entries", "11.3.0", true),
        listed("npm keeps the entries", "11.6.1", true),
        listed("npm drops the entries", "11.2.0", false),
        listed("npm drops the entries", "11.6.2", false),
        ListedSkip {
            tool_installed: false,
            ..listed("nothing is installed", "11.6.1", true)
        },
        ListedSkip {
            listed: json!({}),
            ..listed("npm-reflink made the tree and lists none", "11.6.0", true)
        },
        ListedSkip {
            listed: json!({}),
            ..listed("npm-reflink made the tree and lists none", "11.6.1", true)
        },
        ListedSkip {
            listed: unmarked(SPARE),
            ..listed("npm never marks this entry", "11.6.0", true)
        },
        ListedSkip {
            listed: unmarked(SPARE),
            ..listed("npm never marks this entry", "11.6.1", true)
        },
        ListedSkip {
            listed: unlisted(EXTRA),
            ..listed("npm marks this entry at times", "11.6.0", false)
        },
        ListedSkip {
            listed: unmarked(EXTRA),
            ..listed("npm marks this entry at times", "11.6.0", false)
        },
        ListedSkip {
            listed: unmarked(BUNDLED),
            saved: Some(unlisted(BUNDLED)),
            ..listed("npm drops an unmarked bundled entry", "11.6.0", true)
        },
        ListedSkip {
            listed: unmarked(BUNDLED),
            ..listed("npm marks or drops a bundled entry", "11.6.1", false)
        },
        ListedSkip {
            listed: unlisted(BUNDLED),
            saved: Some(unmarked(BUNDLED)),
            ..listed("npm adds a missing bundled entry", "11.6.0", true)
        },
        ListedSkip {
            listed: unlisted(BUNDLED),
            saved: Some(unmarked(BUNDLED)),
            ..listed("npm adds a missing bundled entry", "11.6.1", true)
        },
        ListedSkip {
            listed: unmarked("node_modules/tool-aix"),
            ..listed("npm rereads the tree", "11.6.1", false)
        },
        ListedSkip {
            listed: unlisted(SPARE),
            saved: Some(unmarked(SPARE)),
            ..listed("npm adds a missing optional entry", "11.6.1", true)
        },
        ListedSkip {
            listed: unlisted("node_modules/tool-aix"),
            ..listed("npm adds an entry", "11.6.1", false)
        },
        ListedSkip {
            listed: one_older,
            ..listed("another version is locked", "11.6.1", false)
        },
        ListedSkip {
            folder: Some("tool-aix"),
            ..listed("one is on disk", "11.6.1", false)
        },
        ListedSkip {
            args: &["--omit=optional"],
            ..listed("npm omits them now", "11.6.1", false)
        },
        ListedSkip {
            other_bundler: Some(OtherBundler::NeededBySkipped),
            ..listed("only a skipped package needs a bundler", "11.6.1", true)
        },
        ListedSkip {
            listed: unmarked(SPARE),
            other_bundler: Some(OtherBundler::NeededBySkipped),
            ..listed("npm forgets what needs the bundle", "11.6.1", false)
        },
        ListedSkip {
            listed: unmarked(SPARE),
            other_bundler: Some(OtherBundler::NeededByInstalled),
            ..listed("an installed package needs the bundler", "11.6.1", true)
        },
        ListedSkip {
            os: "win32",
            ..listed("one fits this machine", "11.6.1", false)
        },
    ] {
        let label = format!("npm {}: {}", case.npm, case.label);
        let mut packages = skipped.clone();
        let mut tool = tool.clone();
        if let Some(needed) = &case.other_bundler {
            packages[OTHER] = entry(
                "other",
                json!({
                    "optional": true,
                    "dependencies": {"part": "1.0.0"},
                    "bundleDependencies": ["part"],
                }),
            );
            packages[OTHER_PART] = skipped[SPARE].clone();
            packages["node_modules/tool-win32"]["optionalDependencies"]["other"] = json!("1.0.0");
            if *needed == OtherBundler::NeededByInstalled {
                tool["optionalDependencies"]["other"] = json!("1.0.0");
            }
        }
        let root = if case.tool_installed {
            packages["node_modules/tool"] = tool.clone();
            json!({"name": "demo", "version": "1.0.0", "dependencies": {"tool": "1.0.0"}})
        } else {
            let optional = &tool["optionalDependencies"];
            json!({"name": "demo", "version": "1.0.0", "optionalDependencies": optional})
        };
        packages[""] = root.clone();
        let mut lockfile = json!({
            "name": "demo",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": packages,
        });
        let lock_raw = lockfile.to_string();
        let root_raw = root.to_string();
        let manifests = ProjectManifests {
            raw_text: BTreeMap::new(),
            root_format: Default::default(),
            root: crate::lockfile::Manifest::parse(&root_raw)
                .unwrap()
                .into_owned(),
            workspaces: BTreeMap::new(),
        };

        let tmp = npm_reflink_testing::TempDir::new().unwrap();
        let nm = tmp.path().join("node_modules");
        fs::create_dir_all(nm.join(".bin")).unwrap();
        for command in ["tool-aix", "tool-win32"] {
            fs::write(nm.join(".bin").join(command), "").unwrap();
        }
        for folder in case
            .folder
            .into_iter()
            .chain(case.tool_installed.then_some("tool"))
        {
            fs::create_dir(nm.join(folder)).unwrap();
        }
        if case.other_bundler.is_some() {
            for (loc, name) in [(OTHER_PART, "part"), (OTHER, "other")] {
                let folder = tmp.path().join(loc);
                fs::create_dir_all(&folder).unwrap();
                let manifest = json!({"name": name, "version": "1.0.0"}).to_string();
                fs::write(folder.join("package.json"), manifest).unwrap();
            }
        }
        if case.tool_installed {
            let manifest = json!({"name": "tool", "version": "1.0.0"}).to_string();
            fs::write(nm.join("tool/package.json"), manifest).unwrap();
        }
        fs::write(tmp.path().join("package-lock.json"), &lock_raw).unwrap();
        fs::write(tmp.path().join("package.json"), &root_raw).unwrap();
        let plan = plan_with_stored_bundle(tmp.path(), &case, [BUNDLED, EXTRA]);
        let hidden = lockfile["packages"].as_object_mut().unwrap();
        hidden.retain(|loc, _| INSTALLED.contains(&loc.as_str()));
        hidden.extend(case.listed.as_object().unwrap().clone());
        let hidden_path = nm.join(HIDDEN_LOCKFILE_NAME);
        fs::write(&hidden_path, lockfile.to_string()).unwrap();
        assert_eq!(
            is_tree_up_to_date(tmp.path(), &plan, &manifests),
            case.up_to_date,
            "{label}"
        );
        if case.up_to_date {
            let tree = noop_tree_state(tmp.path(), &plan, &manifests).unwrap();
            let rereads = case.listed.get(SPARE) == Some(&skipped[SPARE])
                || case.listed.get(BUNDLED) == Some(&skipped[BUNDLED]);
            let counted = (tree.counted_as_added, tree.counted_as_changed);
            assert_eq!(counted, (if rereads { 3 } else { 0 }, 0), "{label}");
            let formatted = format_hidden_lockfile(&lock_raw, &plan, &manifests).unwrap();
            let current = lockfile.to_string();
            let save = (current.as_str(), lock_raw.as_str());
            let kept = keep_listed_skips(formatted, save, tree.skip_entries, &plan, &manifests);
            let kept: serde_json::Value = serde_json::from_str(&kept.unwrap()).unwrap();
            let mut expected = lockfile["packages"].clone();
            if let Some(saved) = &case.saved {
                let expected = expected.as_object_mut().unwrap();
                expected.retain(|loc, _| INSTALLED.contains(&loc.as_str()));
                expected.extend(saved.as_object().unwrap().clone());
            }
            assert_eq!(kept["packages"], expected, "{label}");
            let without_command = |command: &str| {
                fs::remove_file(nm.join(".bin").join(command)).unwrap();
                fs::write(&hidden_path, lockfile.to_string()).unwrap();
                noop_tree_state(tmp.path(), &plan, &manifests)
            };
            let changed = without_command("tool-aix")
                .map(|tree| (tree.counted_as_changed, Vec::from_iter(tree.bin_dirs)));
            let changes_nothing = rereads || case.listed == json!({});
            let expected = if changes_nothing {
                (0, vec![])
            } else {
                (1, vec!["node_modules/.bin".to_owned()])
            };
            assert_eq!(
                changed,
                Some(expected),
                "{label}, but tool-aix has no command"
            );
            assert_eq!(
                without_command("tool-win32").is_some(),
                changes_nothing,
                "{label}, but the bundler has no command, so npm changes its bundle"
            );
        }
    }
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
    fs::write(nm.join("ms/cli.js"), "").unwrap();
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

#[test]
fn nested_raw_value_token_in_lockfile_returns_parse_error() {
    let mut nested = "1".to_owned();
    for _ in 0..400 {
        let text = format!("{}{nested}{}", "[".repeat(120), "]".repeat(120))
            .replace('\\', "\\u005c")
            .replace('"', "\\u0022");
        nested = format!(r#"{{"$serde_json::private::RawValue":"{text}"}}"#);
    }
    let lock_raw = format!(
        r#"{{"name":"crafted-demo","version":"1.0.0","lockfileVersion":3,"requires":true,"packages":{{"":{{"name":"crafted-demo","version":"1.0.0","dependencies":{{"pkg":"1.0.0"}}}},"node_modules/pkg":{{"version":"1.0.0","resolved":"https://registry.npmjs.org/pkg/-/pkg-1.0.0.tgz","integrity":"sha512-AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQ==","funding":{nested}}}}}}}"#
    );
    let lock = Lockfile::parse(&lock_raw).unwrap();
    let manifests = ProjectManifests {
        raw_text: BTreeMap::new(),
        root_format: JsonFormat::default(),
        root: crate::lockfile::Manifest::parse(
            r#"{"name":"crafted-demo","version":"1.0.0","dependencies":{"pkg":"1.0.0"}}"#,
        )
        .unwrap()
        .into_owned(),
        workspaces: BTreeMap::new(),
    };
    let cfg = crate::eligibility::NpmConfig::new(crate::eligibility::Platform::new(
        "linux",
        "x64",
        None::<String>,
    ));
    let crate::eligibility::Eligibility::Eligible(plan) =
        crate::eligibility::Eligibility::evaluate("ci", &[], &cfg, &lock, &manifests)
    else {
        panic!("expected eligible");
    };

    let err = format_hidden_lockfile(&lock_raw, &plan, &manifests).unwrap_err();
    assert!(
        matches!(err, HiddenLockfileError::ParseSource { .. }),
        "expected ParseSource error, got {err:?}"
    );
}
