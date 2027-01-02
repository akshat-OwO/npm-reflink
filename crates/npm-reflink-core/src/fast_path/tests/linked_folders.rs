use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::{PermissionsExt as _, symlink},
    path::Path,
    time::Instant,
};

use npm_reflink_testing::TempDir;
use serde_json::json;

use crate::{
    eligibility::{Eligibility, NpmConfig, NpmRuntime, Platform, evaluate_dir},
    fast_path::{
        linked_folders::LinkedFolders,
        materialize::collect_top_nm_roots,
        noop::build_noop_or_fallback,
        options::{FastPathOptions, PhaseTimings},
        prefetch_session::can_stage_early,
        result::FastPathStatus,
        run::foreseen_scripts::a_new_tree_runs_scripts,
        scripts::{LifecycleEvent, ScriptPlanOutcome, plan::resolve_plan_scripts},
    },
    lockfile::ProjectManifests,
    policy::ScriptPolicy,
    store::Store,
    umask::Umask,
};

const UMASK: Umask = Umask::new(0o022);

fn write_project(dir: &Path) {
    let root = json!({
        "name": "app", "version": "1.0.0",
        "dependencies": { "forms": "file:forms", "ms": "2.1.3" },
    });
    let forms = json!({
        "name": "forms", "version": "1.0.0",
        "dependencies": { "ms": "2.0.0", "outer": "1.0.0" },
    });
    let package = |name: &str, version: &str| {
        json!({
            "version": version,
            "resolved": format!("https://registry.npmjs.org/{name}/-/{name}-{version}.tgz"),
            "integrity": format!("sha512-{}==", "A".repeat(86)),
        })
    };
    let mut ms = package("ms", "2.0.0");
    ms["bin"] = json!({ "ms": "cli.js" });
    let lockfile = json!({
        "name": "app", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
        "packages": {
            "": root,
            "forms": { "version": "1.0.0", "dependencies": forms["dependencies"] },
            "forms/node_modules/ms": ms,
            "forms/node_modules/outer": {
                "version": "1.0.0",
                "resolved": "https://registry.npmjs.org/outer/-/outer-1.0.0.tgz",
                "integrity": format!("sha512-{}==", "A".repeat(86)),
                "dependencies": { "ms": "2.0.1" },
            },
            "forms/node_modules/outer/node_modules/ms": package("ms", "2.0.1"),
            "node_modules/forms": { "resolved": "forms", "link": true },
            "node_modules/ms": package("ms", "2.1.3"),
        },
    });
    let npm = json!({ "name": "npm", "version": "11.21.3" });
    for folder in ["forms", "npm"] {
        fs::create_dir_all(dir.join(folder)).unwrap();
    }
    for (file, contents) in [
        ("package.json", &root),
        ("forms/package.json", &forms),
        ("package-lock.json", &lockfile),
        ("npm/package.json", &npm),
    ] {
        fs::write(dir.join(file), contents.to_string()).unwrap();
    }
}

fn install_folder_tree(dir: &Path) {
    for path in [
        "node_modules/ms",
        "node_modules/.bin",
        "node_modules/outer/node_modules/ms",
    ] {
        fs::create_dir_all(dir.join("forms").join(path)).unwrap();
    }
    let tree = dir.join("forms/node_modules");
    symlink("../ms/cli.js", tree.join(".bin/ms")).unwrap();
    for path in [
        "",
        "ms",
        ".bin",
        "outer",
        "outer/node_modules",
        "outer/node_modules/ms",
    ] {
        set_mode(&tree.join(path), 0o755);
    }
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

type Edit = fn(&Path);

type QueuedScripts = &'static [(&'static str, LifecycleEvent)];
type QueuedLinkScripts = &'static [(&'static str, LifecycleEvent, bool)];
type OmittedLinkCase = (
    &'static str,
    &'static str,
    u32,
    bool,
    &'static [&'static str],
    bool,
    QueuedScripts,
);
type SelfDependentCase = (
    &'static str,
    bool,
    bool,
    bool,
    &'static [&'static str],
    QueuedLinkScripts,
);

#[test]
fn a_folder_tree_is_replaced_only_when_npm_would_keep_nothing_of_it() {
    let cases: [(&str, Edit, bool, bool); 14] = [
        ("as installed", |_| {}, false, false),
        (
            "file in a package",
            |tree| fs::write(tree.join("ms/mine.js"), "").unwrap(),
            false,
            false,
        ),
        (
            "package missing",
            |tree| fs::remove_dir(tree.join("ms")).unwrap(),
            false,
            true,
        ),
        (
            "command missing",
            |tree| fs::remove_file(tree.join(".bin/ms")).unwrap(),
            false,
            true,
        ),
        (
            "other package",
            |tree| fs::create_dir(tree.join("stray")).unwrap(),
            true,
            false,
        ),
        (
            "other file",
            |tree| fs::write(tree.join("notes.txt"), "").unwrap(),
            true,
            false,
        ),
        (
            "empty scope",
            |tree| fs::create_dir(tree.join("@empty")).unwrap(),
            true,
            false,
        ),
        (
            "other command",
            |tree| symlink("../ms/cli.js", tree.join(".bin/mine")).unwrap(),
            true,
            false,
        ),
        (
            "command of something else",
            |tree| {
                fs::remove_file(tree.join(".bin/ms")).unwrap();
                symlink("../outer/cli.js", tree.join(".bin/ms")).unwrap();
            },
            true,
            false,
        ),
        (
            "package that is a link",
            |tree| {
                fs::remove_dir(tree.join("ms")).unwrap();
                symlink("outer", tree.join("ms")).unwrap();
            },
            true,
            false,
        ),
        ("private tree", |tree| set_mode(tree, 0o700), true, false),
        (
            "private package",
            |tree| set_mode(&tree.join("ms"), 0o700),
            true,
            false,
        ),
        (
            "private nested tree",
            |tree| set_mode(&tree.join("outer/node_modules"), 0o700),
            true,
            false,
        ),
        (
            "packages nobody planned",
            |tree| fs::create_dir_all(tree.join("ms/node_modules/stray")).unwrap(),
            true,
            false,
        ),
    ];
    for (case, edit, keeps, lacks) in cases {
        let tmp = TempDir::new().unwrap();
        write_project(tmp.path());
        let decision = evaluate_dir(
            tmp.path(),
            &["ci".to_owned()],
            Platform::new("linux", "x64", Some("glibc")),
            &BTreeMap::new(),
            None,
            Some(&NpmRuntime {
                node_exec_path: tmp.path().join("node"),
                npm_dir: tmp.path().join("npm"),
                node_version: Some("v22.0.0".to_owned()),
            }),
        );
        let Eligibility::Eligible(plan) = decision else {
            panic!("{case}: {decision:?}")
        };
        let manifests = ProjectManifests::load_from_dir(tmp.path()).unwrap();
        let roots: BTreeSet<String> = collect_top_nm_roots(&plan);
        let folders = || LinkedFolders::with_trees(tmp.path(), &plan, &manifests, &roots);
        assert!(!folders().hold_what_npm_keeps(UMASK), "{case}: no tree yet");
        assert!(!folders().lack_planned_entries(), "{case}: no tree yet");

        install_folder_tree(tmp.path());
        edit(&tmp.path().join("forms/node_modules"));
        assert_eq!(folders().hold_what_npm_keeps(UMASK), keeps, "{case}");
        assert_eq!(folders().lack_planned_entries(), lacks, "{case}");
    }
}

fn write_fake_npm(
    dir: &Path,
    version: &str,
    diff_has_omit: bool,
    modern_linked: bool,
) -> NpmRuntime {
    let npm_dir = dir.join("npm");
    let arborist = npm_dir.join("node_modules/@npmcli/arborist/lib");
    fs::create_dir_all(arborist.join("arborist")).unwrap();
    fs::write(
        npm_dir.join("package.json"),
        json!({ "name": "npm", "version": version }).to_string(),
    )
    .unwrap();
    fs::write(
        arborist.join("diff.js"),
        if diff_has_omit {
            "if (ideal?.shouldOmit?.(omit)) ideal.inert = true;\n"
        } else {
            "module.exports = class Diff {};\n"
        },
    )
    .unwrap();
    if modern_linked {
        fs::write(
            arborist.join("arborist/reify.js"),
            "class R { #saveLinkedHiddenLockfile() {} }\n",
        )
        .unwrap();
        fs::write(
            arborist.join("arborist/isolated-reifier.js"),
            "const a = 'isUndeclaredWorkspaceLink'; const b = 'peerDependenciesMeta';\n",
        )
        .unwrap();
        fs::write(
            arborist.join("arborist/rebuild.js"),
            "env.NODE_PATH = storeNodeModules;\n",
        )
        .unwrap();
    }
    NpmRuntime {
        node_exec_path: dir.join("node"),
        npm_dir,
        node_version: Some("v22.0.0".to_owned()),
    }
}

fn noop_opts(cwd: &Path, npm_major: u32, argv: &[&str]) -> FastPathOptions {
    FastPathOptions {
        cwd: cwd.to_path_buf(),
        npm_major: Some(npm_major),
        command: Some("install".to_owned()),
        npm_argv: argv.iter().map(|a| (*a).to_owned()).collect(),
        platform: Platform::new("linux", "x64", Some("glibc")),
        env: BTreeMap::new(),
        home: None,
        runtime: None,
        store_dir: None,
        cacache_dir: None,
        fallback_on_root_scripts: false,
        debug: false,
        git: None,
        defer_delete: false,
        prefetch: false,
        resolved_lockfile: None,
        confirmed_by_npm: false,
    }
}

#[test]
fn omitted_linked_folders_plan_scripts_only_before_diff_omits() {
    let all_events = [
        LifecycleEvent::Preinstall,
        LifecycleEvent::Prepare,
        LifecycleEvent::Install,
        LifecycleEvent::Postinstall,
    ];
    let cases: &[OmittedLinkCase] = &[
        (
            "npm10-dev-ci",
            "10.9.11",
            10,
            false,
            &["--omit=dev"],
            false,
            &[
                ("node_modules/a", LifecycleEvent::Preinstall),
                ("node_modules/b", LifecycleEvent::Preinstall),
                ("node_modules/a", LifecycleEvent::Prepare),
                ("node_modules/b", LifecycleEvent::Prepare),
                ("node_modules/a", LifecycleEvent::Install),
                ("node_modules/b", LifecycleEvent::Install),
                ("node_modules/a", LifecycleEvent::Postinstall),
                ("node_modules/b", LifecycleEvent::Postinstall),
            ],
        ),
        (
            "npm10-dev-ignore-scripts",
            "10.9.11",
            10,
            false,
            &["--omit=dev", "--ignore-scripts"],
            false,
            &[
                ("node_modules/a", LifecycleEvent::Prepare),
                ("node_modules/b", LifecycleEvent::Prepare),
            ],
        ),
        (
            "npm10-optional",
            "10.9.11",
            10,
            false,
            &["--omit=optional"],
            true,
            &[
                ("node_modules/a", LifecycleEvent::Preinstall),
                ("node_modules/a", LifecycleEvent::Prepare),
                ("node_modules/a", LifecycleEvent::Install),
                ("node_modules/a", LifecycleEvent::Postinstall),
            ],
        ),
        (
            "npm11-early-dev",
            "11.0.0",
            11,
            false,
            &["--omit=dev"],
            false,
            &[
                ("node_modules/a", LifecycleEvent::Preinstall),
                ("node_modules/b", LifecycleEvent::Preinstall),
                ("node_modules/a", LifecycleEvent::Prepare),
                ("node_modules/b", LifecycleEvent::Prepare),
                ("node_modules/a", LifecycleEvent::Install),
                ("node_modules/b", LifecycleEvent::Install),
                ("node_modules/a", LifecycleEvent::Postinstall),
                ("node_modules/b", LifecycleEvent::Postinstall),
            ],
        ),
        (
            "npm11-early-ignore-scripts",
            "11.0.0",
            11,
            false,
            &["--omit=dev", "--ignore-scripts"],
            false,
            &[],
        ),
        (
            "npm11-modern-dev",
            "11.21.3",
            11,
            true,
            &["--omit=dev"],
            false,
            &[],
        ),
        (
            "npm12-modern-dev",
            "12.2.3",
            12,
            true,
            &["--omit=dev"],
            false,
            &[],
        ),
    ];
    for &(case, version, major, diff_has_omit, flags, is_opt, expected) in cases {
        let tmp = TempDir::new().unwrap();
        let cwd = tmp.path();
        let runtime = write_fake_npm(cwd, version, diff_has_omit, false);
        fs::create_dir_all(cwd.join("lib")).unwrap();
        let lib = json!({
            "name": "lib",
            "version": "1.0.0",
            "scripts": {
                "preinstall": "echo pre",
                "prepare": "echo prep",
                "install": "echo inst",
                "postinstall": "echo post",
            }
        });
        let (root, lockfile) = if is_opt {
            let root = json!({
                "name": "demo",
                "version": "1.0.0",
                "optionalDependencies": { "a": "file:lib" },
            });
            let lock = json!({
                "name": "demo", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
                "packages": {
                    "": root,
                    "lib": { "version": "1.0.0", "optional": true, "hasInstallScript": true },
                    "node_modules/a": { "resolved": "lib", "link": true, "optional": true },
                }
            });
            (root, lock)
        } else {
            let root = json!({
                "name": "demo",
                "version": "1.0.0",
                "devDependencies": { "a": "file:lib", "b": "file:lib" },
            });
            let lock = json!({
                "name": "demo", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
                "packages": {
                    "": root,
                    "lib": { "version": "1.0.0", "dev": true, "hasInstallScript": true },
                    "node_modules/a": { "resolved": "lib", "link": true, "dev": true },
                    "node_modules/b": { "resolved": "lib", "link": true, "dev": true },
                }
            });
            (root, lock)
        };
        let lock_raw = lockfile.to_string();
        fs::write(cwd.join("package.json"), root.to_string()).unwrap();
        fs::write(cwd.join("lib/package.json"), lib.to_string()).unwrap();
        fs::write(cwd.join("package-lock.json"), &lock_raw).unwrap();

        let mut argv: Vec<String> = vec!["ci".to_owned()];
        argv.extend(flags.iter().map(|f| (*f).to_owned()));
        let Eligibility::Eligible(plan) = evaluate_dir(
            cwd,
            &argv,
            Platform::new("linux", "x64", Some("glibc")),
            &BTreeMap::new(),
            None,
            Some(&runtime),
        ) else {
            panic!("{case}: expected eligible plan");
        };
        let manifests = ProjectManifests::load_from_dir(cwd).unwrap();
        let config = NpmConfig::new(Platform::new("linux", "x64", Some("glibc")));
        let policy = ScriptPolicy::resolve(major, &manifests.root, &config, flags);
        let store = Store::new(cwd.join("store"));
        let ScriptPlanOutcome::Ready(done) = resolve_plan_scripts(
            cwd,
            &plan,
            &lock_raw,
            &BTreeSet::new(),
            &manifests,
            &BTreeMap::new(),
            &store,
            &policy,
            major,
            &config,
            false,
        )
        .unwrap() else {
            panic!("{case}: expected Ready script plan");
        };
        let noop = build_noop_or_fallback(
            &noop_opts(cwd, major, flags),
            &plan,
            "",
            &manifests,
            &policy,
            major,
            &PhaseTimings::default(),
            Instant::now(),
            None,
        )
        .unwrap();
        assert_eq!(noop.status, FastPathStatus::Noop, "{case}");
        for (phase, scripts) in [("done", &done.script_plan), ("noop", &noop.script_plan)] {
            let actual: Vec<(&str, LifecycleEvent)> = scripts
                .iter()
                .map(|s| (s.location.as_str(), s.event))
                .collect();
            assert_eq!(actual, expected, "{case} ({phase})");
            for script in scripts {
                assert!(script.omitted_link, "{case} ({phase})");
                assert!(script.optional_remove_paths.is_empty(), "{case} ({phase})");
                assert_eq!(script.optional, is_opt, "{case} ({phase})");
                assert_eq!(script.dev, !is_opt, "{case} ({phase})");
                assert!(all_events.contains(&script.event), "{case} ({phase})");
            }
        }
        assert_eq!(
            a_new_tree_runs_scripts(cwd, &plan, &manifests, &policy, major),
            !expected.is_empty(),
            "{case}: foreseen_scripts"
        );
        assert_eq!(
            can_stage_early(cwd, &plan, &manifests, major),
            expected.is_empty(),
            "{case}: can_stage_early"
        );
    }
}

#[test]
fn npm_11_6_1_rebuilds_an_omitted_link_unless_it_removes_it() {
    let tmp = TempDir::new().unwrap();
    let cwd = tmp.path();
    let runtime = write_fake_npm(cwd, "11.6.1", true, false);
    let diff = cwd.join("npm/node_modules/@npmcli/arborist/lib/diff.js");
    assert!(diff.is_file());
    fs::write(diff, "if (ideal.shouldOmit?.(omit)) { omitted.add(ideal) }").unwrap();
    fs::create_dir_all(cwd.join("lib")).unwrap();
    fs::create_dir_all(cwd.join("node_modules")).unwrap();
    let root = json!({
        "name": "demo", "version": "1.0.0", "devDependencies": { "a": "file:lib" },
    });
    let lock = json!({
        "name": "demo", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
        "packages": {
            "": root,
            "lib": { "version": "1.0.0", "dev": true },
            "node_modules/a": { "resolved": "lib", "link": true, "dev": true },
        }
    });
    fs::write(cwd.join("package.json"), root.to_string()).unwrap();
    fs::write(cwd.join("package-lock.json"), lock.to_string()).unwrap();
    fs::write(
        cwd.join("lib/package.json"),
        r#"{"name":"lib","version":"1.0.0"}"#,
    )
    .unwrap();

    for (installed, command, rebuilt) in [
        (false, "ci", 1),
        (false, "install", 1),
        (true, "ci", 1),
        (true, "install", 0),
    ] {
        if installed {
            let _ = symlink("../lib", cwd.join("node_modules/a"));
        }
        let Eligibility::Eligible(plan) = evaluate_dir(
            cwd,
            &[command.to_owned(), "--omit=dev".to_owned()],
            Platform::new("linux", "x64", Some("glibc")),
            &BTreeMap::new(),
            None,
            Some(&runtime),
        ) else {
            panic!("expected eligible plan");
        };
        assert_eq!(
            plan.omitted_links_to_rebuild(cwd).count(),
            rebuilt,
            "{command}, installed: {installed}"
        );
    }
}

#[test]
fn linked_self_dependent_workspace_queues_scripts_and_gyp_once() {
    let cases: &[SelfDependentCase] = &[
        (
            "undeclared-self-scripts",
            false,
            false,
            false,
            &[],
            &[(
                "packages/ws/node_modules/ws",
                LifecycleEvent::Install,
                false,
            )],
        ),
        (
            "undeclared-self-gyp",
            false,
            false,
            true,
            &[],
            &[(
                "packages/ws/node_modules/ws",
                LifecycleEvent::Install,
                false,
            )],
        ),
        (
            "declared-at-root-self-scripts",
            true,
            false,
            false,
            &[],
            &[
                ("node_modules/ws", LifecycleEvent::Install, false),
                (
                    "packages/ws/node_modules/ws",
                    LifecycleEvent::Install,
                    false,
                ),
            ],
        ),
        (
            "other-ws-depends-on-undeclared",
            false,
            true,
            false,
            &[],
            &[
                (
                    "packages/ws2/node_modules/ws",
                    LifecycleEvent::Install,
                    false,
                ),
                ("packages/ws/node_modules/ws", LifecycleEvent::Prepare, true),
                ("packages/ws/node_modules/ws", LifecycleEvent::Install, true),
            ],
        ),
        (
            "omitted-dev-self-dep",
            false,
            false,
            false,
            &["--omit=dev"],
            &[
                ("packages/ws/node_modules/ws", LifecycleEvent::Prepare, true),
                ("packages/ws/node_modules/ws", LifecycleEvent::Install, true),
            ],
        ),
    ];
    for &(case, declared_at_root, other_ws, use_gyp, flags, expected) in cases {
        let tmp = TempDir::new().unwrap();
        let cwd = tmp.path();
        let runtime = write_fake_npm(cwd, "11.21.3", true, true);
        fs::create_dir_all(cwd.join("packages/ws")).unwrap();
        let mut root = json!({
            "name": "root",
            "version": "1.0.0",
            "workspaces": ["packages/*"],
        });
        if declared_at_root {
            root["dependencies"] = json!({ "ws": "1.0.0" });
        }
        let mut ws_pkg = json!({ "name": "ws", "version": "1.0.0" });
        if !other_ws {
            let section = if flags.contains(&"--omit=dev") {
                "devDependencies"
            } else {
                "dependencies"
            };
            ws_pkg[section] = json!({ "ws": "1.0.0" });
        }
        if use_gyp {
            ws_pkg["scripts"] = json!({});
            fs::write(cwd.join("packages/ws/binding.gyp"), "{}\n").unwrap();
        } else {
            ws_pkg["scripts"] = json!({ "prepare": "echo prep", "install": "echo inst" });
        }
        let mut packages = serde_json::Map::new();
        packages.insert(String::new(), root.clone());
        let mut ws_lock = json!({ "version": "1.0.0" });
        if let Some(deps) = ws_pkg.get("dependencies") {
            ws_lock["dependencies"] = deps.clone();
        }
        if let Some(deps) = ws_pkg.get("devDependencies") {
            ws_lock["devDependencies"] = deps.clone();
        }
        if !use_gyp {
            ws_lock["hasInstallScript"] = json!(true);
        }
        packages.insert("packages/ws".to_owned(), ws_lock);
        packages.insert(
            "node_modules/ws".to_owned(),
            json!({ "resolved": "packages/ws", "link": true }),
        );
        if other_ws {
            fs::create_dir_all(cwd.join("packages/ws2")).unwrap();
            let ws2_pkg = json!({
                "name": "ws2",
                "version": "1.0.0",
                "dependencies": { "ws": "1.0.0" },
            });
            fs::write(cwd.join("packages/ws2/package.json"), ws2_pkg.to_string()).unwrap();
            packages.insert(
                "packages/ws2".to_owned(),
                json!({ "version": "1.0.0", "dependencies": { "ws": "1.0.0" } }),
            );
            packages.insert(
                "node_modules/ws2".to_owned(),
                json!({ "resolved": "packages/ws2", "link": true }),
            );
        }
        let lockfile = json!({
            "name": "root",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": packages,
        });
        let lock_raw = lockfile.to_string();
        fs::write(cwd.join(".npmrc"), "install-strategy=linked\n").unwrap();
        fs::write(cwd.join("package.json"), root.to_string()).unwrap();
        fs::write(cwd.join("packages/ws/package.json"), ws_pkg.to_string()).unwrap();
        fs::write(cwd.join("package-lock.json"), &lock_raw).unwrap();

        let mut argv: Vec<String> = vec!["ci".to_owned()];
        argv.extend(flags.iter().map(|f| (*f).to_owned()));
        let Eligibility::Eligible(plan) = evaluate_dir(
            cwd,
            &argv,
            Platform::new("linux", "x64", Some("glibc")),
            &BTreeMap::new(),
            None,
            Some(&runtime),
        ) else {
            panic!("{case}: expected eligible linked plan");
        };
        let manifests = ProjectManifests::load_from_dir(cwd).unwrap();
        let config = NpmConfig::new(Platform::new("linux", "x64", Some("glibc")));
        let policy = ScriptPolicy::resolve(11, &manifests.root, &config, flags);
        let store = Store::new(cwd.join("store"));
        let ScriptPlanOutcome::Ready(done) = resolve_plan_scripts(
            cwd,
            &plan,
            &lock_raw,
            &BTreeSet::new(),
            &manifests,
            &BTreeMap::new(),
            &store,
            &policy,
            11,
            &config,
            false,
        )
        .unwrap() else {
            panic!("{case}: expected Ready script plan");
        };
        let noop = build_noop_or_fallback(
            &noop_opts(cwd, 11, flags),
            &plan,
            "",
            &manifests,
            &policy,
            11,
            &PhaseTimings::default(),
            Instant::now(),
            None,
        )
        .unwrap();
        assert_eq!(noop.status, FastPathStatus::Noop, "{case}");
        for (phase, scripts) in [("done", &done.script_plan), ("noop", &noop.script_plan)] {
            let actual: Vec<(&str, LifecycleEvent, bool)> = scripts
                .iter()
                .map(|s| (s.location.as_str(), s.event, s.links_pass))
                .collect();
            assert_eq!(actual, expected, "{case} ({phase})");
        }
    }
}
