use std::os::unix::fs::PermissionsExt as _;

use super::*;

const FOLDER: &str = "packages/ws";
const EVENTS: &str = "events.log";
const FAIL: &str = "fail";
const AFTER_RESOLVE: &str = "post-resolve fast-path: status=done";
const RECORD: &str = "\
const fs = require('fs');
const path = require('path');
const root = path.join(__dirname, '../..');
const event = process.env.npm_lifecycle_event;
const seen = fs.existsSync(path.join(__dirname, 'node_modules/shared/package.json'));
const where = path.relative(root, process.cwd());
const name = process.env.npm_package_name;
fs.appendFileSync(path.join(root, 'events.log'), `${event} ${where} ${name} ${seen}\\n`);
if (event === 'postinstall' && fs.existsSync(path.join(root, 'fail'))) process.exit(3);
";

const RECORDING_SHELL: &str = "\
#!/bin/sh
echo \"$npm_lifecycle_event $npm_package_name $2\" >> \"$INIT_CWD/events.log\"
";

struct Step {
    label: &'static str,
    before: fn(&Path),
    command: &'static [&'static str],
    path: &'static str,
}

fn project(h: &Harness, name: &str, scripts: &Value) -> Files {
    let manifest = json!({
        "name": "in-place",
        "version": "1.0.0",
        "dependencies": { "keep": "^1.0.0", "shared": "^2.0.0", "ws-link": format!("file:{FOLDER}") },
    });
    let folder = json!({
        "name": "@demo/tool",
        "version": "1.2.3",
        "scripts": scripts,
        "bin": { "ws-tool": "record.js" },
        "dependencies": { "shared": "^1.0.0" },
    });
    let files: Files = vec![
        ("package.json".to_owned(), manifest.to_string()),
        (format!("{FOLDER}/package.json"), folder.to_string()),
        (format!("{FOLDER}/record.js"), RECORD.to_owned()),
    ];
    with_lockfile(h, name, files)
}

fn events_by_package(log: &Path) -> Vec<String> {
    let log = fs::read_to_string(log).unwrap_or_default();
    let mut events: Vec<String> = log.lines().map(str::to_owned).collect();
    events.sort_by_key(|line| line.split(' ').nth(1).map(str::to_owned));
    events
}

fn edit_json(dir: &Path, file: &str, field: &str, value: Value) {
    let path = dir.join(file);
    let mut json: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    json[field] = value;
    fs::write(path, json.to_string()).unwrap();
}

fn run_as_npm_does(h: &Harness, name: &str, files: &Files, steps: &[Step]) -> String {
    let sides = [("vanilla", false), ("hooked", true)].map(|(side, hook)| {
        let dir = h.dir(&format!("{name}-{side}"));
        write_project(&dir, files);
        (dir, hook)
    });
    for step in steps {
        let label = format!("{name}, {}", step.label);
        let [plain, fast] = sides.each_ref().map(|(dir, hook)| {
            (step.before)(dir);
            h.npm_cmd(dir, *hook).args(step.command).output().unwrap()
        });
        let stderr = stderr_str(&fast);
        let taken = match step.path {
            AFTER_RESOLVE => AFTER_RESOLVE.to_owned(),
            path => format!("fast-path status={path}"),
        };
        assert!(stderr.contains(&taken), "{label}: {stderr}");
        assert_eq!(fast.status.code(), plain.status.code(), "{label}: {stderr}");
        let [npm, ours] = sides
            .each_ref()
            .map(|(dir, _)| events_by_package(&dir.join(EVENTS)));
        assert_eq!(ours, npm, "{label}: {stderr}");
        let [npm, ours] = sides
            .each_ref()
            .map(|(dir, _)| snapshot_tree(&dir.join(FOLDER)));
        assert_trees_match_npm(&npm, &ours);
        if plain.status.success() {
            assert_eq!(npm_summary(&fast), npm_summary(&plain), "{label}: {stderr}");
            assert_projects_match(&sides[0].0, &sides[1].0);
        }
    }
    fs::read_to_string(sides[0].0.join(EVENTS)).unwrap_or_default()
}

#[test]
fn a_linked_folders_install_scripts_run_as_with_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let record = "node record.js";
    let every = json!({
        "preinstall": record, "install": record, "postinstall": record, "prepare": record,
        "prepublish": record, "postprepare": record,
    });
    let without_tree: fn(&Path) = |dir| fs::remove_dir_all(dir.join("node_modules")).unwrap();
    let keep: fn(&Path) = |_| {};
    let steps = [
        Step {
            label: "fresh",
            before: keep,
            command: &["ci"],
            path: "done",
        },
        Step {
            label: "unchanged",
            before: keep,
            command: &["install"],
            path: "noop",
        },
        Step {
            label: "without a tree",
            before: without_tree,
            command: &["install"],
            path: "done",
        },
        Step {
            label: "ignored",
            before: keep,
            command: &["ci", "--ignore-scripts"],
            path: "done",
        },
        Step {
            label: "all allowed",
            before: keep,
            command: &["ci", "--dangerously-allow-all-scripts"],
            path: "done",
        },
        Step {
            label: "in the foreground",
            before: keep,
            command: &["ci", "--foreground-scripts"],
            path: "done",
        },
    ];
    let files = project(&h, "every", &every);
    let events = run_as_npm_does(&h, "every", &files, &steps);
    let runs = |event: &str| {
        let line = format!("{event} {FOLDER} @demo/tool true");
        events.lines().filter(|ran| *ran == line).count()
    };
    let by_default = if npm_major_version().is_some_and(|major| major < 12) {
        5
    } else {
        1
    };
    for event in ["preinstall", "install", "postinstall"] {
        assert_eq!(runs(event), by_default, "{event}: {events}");
    }
    assert!(runs("prepare") >= by_default, "{events}");
    assert_eq!(runs("prepublish") + runs("postprepare"), 0, "{events}");
    let files = project(&h, "prepare", &json!({ "prepare": record }));
    run_as_npm_does(&h, "prepare", &files, &steps[..3]);
}

#[test]
fn a_linked_folders_failing_script_ends_as_with_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let files = project(&h, "failing", &json!({ "postinstall": "node record.js" }));
    let fail: fn(&Path) = |dir| fs::write(dir.join(FAIL), "").unwrap();
    let succeed: fn(&Path) = |dir| fs::remove_file(dir.join(FAIL)).unwrap();
    let steps = [
        Step {
            label: "no tree yet",
            before: fail,
            command: &["ci"],
            path: "done",
        },
        Step {
            label: "nothing fails",
            before: succeed,
            command: &["ci"],
            path: "done",
        },
        Step {
            label: "over a tree",
            before: fail,
            command: &["ci"],
            path: "done",
        },
    ];
    run_as_npm_does(&h, "failing", &files, &steps);
}

#[test]
fn a_prepare_script_finds_the_commands_of_the_last_install() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let manifest = json!({
        "name": "in-place",
        "version": "1.0.0",
        "workspaces": ["packages/*"],
        "dependencies": { "shared": "^2.0.0" },
    });
    let ws = json!({ "name": "ws", "version": "1.0.0" });
    let tool = json!({ "name": "tool", "version": "1.0.0", "bin": { "ws-tool": "tool.js" } });
    let log = "require('fs').appendFileSync(`${__dirname}/../../events.log`, 'tool ran\\n');\n";
    let mut files: Files = vec![
        ("package.json".to_owned(), manifest.to_string()),
        (format!("{FOLDER}/package.json"), ws.to_string()),
        ("packages/tool/package.json".to_owned(), tool.to_string()),
        (
            "packages/tool/tool.js".to_owned(),
            format!("#!/usr/bin/env node\n{log}"),
        ),
    ];
    let dir = h.dir("found");
    write_project(&dir, &files);
    h.npm(&dir, false, &["install", "--package-lock-only"]);
    let lockfile = fs::read_to_string(dir.join("package-lock.json")).unwrap();
    files.push(("package-lock.json".to_owned(), lockfile));
    let steps = [
        Step {
            label: "no scripts yet",
            before: |_| {},
            command: &["ci"],
            path: "done",
        },
        Step {
            label: "unchanged packages",
            before: |dir| {
                let scripts = json!({ "prepare": "ws-tool" });
                edit_json(dir, "packages/ws/package.json", "scripts", scripts);
            },
            command: &["install"],
            path: "noop",
        },
        Step {
            label: "an added package",
            before: |dir| {
                let dependencies = json!({ "keep": "^1.0.0", "shared": "^2.0.0" });
                edit_json(dir, "package.json", "dependencies", dependencies);
            },
            command: &["install"],
            path: "fallback",
        },
    ];
    let events = run_as_npm_does(&h, "found", &files, &steps);
    assert_eq!(events, "tool ran\ntool ran\n");
}

pub(super) fn npmrc_with_recording_shell(h: &Harness) -> String {
    let shell = h.tmp.path().join("recording-shell");
    fs::write(&shell, RECORDING_SHELL).unwrap();
    fs::set_permissions(&shell, fs::Permissions::from_mode(0o755)).unwrap();
    format!(
        "registry={}/\nscript-shell={}\n",
        h.registry.url(""),
        shell.display()
    )
}

fn project_with_gyp_folders(h: &Harness) -> Files {
    let npmrc = npmrc_with_recording_shell(h);
    let manifest = json!({
        "name": "in-place",
        "version": "1.0.0",
        "workspaces": ["packages/*"],
        "dependencies": { "keep": "^1.0.0", "tested": "file:tools/tested", "bare": "file:tools/bare", "off": "file:tools/off" },
    });
    let scripts = json!({ "test": "node test.js" });
    let folders = [
        (FOLDER, json!({ "name": "ws", "scripts": scripts })),
        (
            "tools/tested",
            json!({ "name": "tested", "scripts": scripts }),
        ),
        ("tools/bare", json!({ "name": "bare" })),
        (
            "tools/off",
            json!({ "name": "off", "scripts": scripts, "gypfile": false }),
        ),
    ];
    let mut files: Files = vec![
        (".npmrc".to_owned(), npmrc),
        ("package.json".to_owned(), manifest.to_string()),
    ];
    add_gyp_folders(&mut files, folders);
    with_lockfile(h, "gyp", files)
}

fn add_gyp_folders<F: Into<String>>(
    files: &mut Files,
    folders: impl IntoIterator<Item = (F, Value)>,
) {
    for (folder, mut manifest) in folders {
        let folder = folder.into();
        manifest["version"] = json!("1.0.0");
        files.push((format!("{folder}/package.json"), manifest.to_string()));
        files.push((format!("{folder}/binding.gyp"), "{}\n".to_owned()));
    }
}

fn with_lockfile(h: &Harness, name: &str, mut files: Files) -> Files {
    let dir = h.dir(name);
    write_project(&dir, &files);
    h.npm(&dir, false, &["install", "--package-lock-only"]);
    let lockfile = fs::read_to_string(dir.join("package-lock.json")).unwrap();
    files.push(("package-lock.json".to_owned(), lockfile));
    files
}

fn lockfile_of(dir: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(dir.join("package-lock.json")).unwrap()).unwrap()
}

fn is_marked(lockfile: &Value, folder: &str) -> bool {
    lockfile["packages"][folder]["hasInstallScript"] == json!(true)
}

#[test]
fn folders_npm_builds_with_node_gyp_end_as_with_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let files = project_with_gyp_folders(&h);
    let keep: fn(&Path) = |_| {};
    let steps = [
        Step {
            label: "fresh",
            before: keep,
            command: &["ci"],
            path: "done",
        },
        Step {
            label: "saved by an install",
            before: keep,
            command: &["install"],
            path: "noop",
        },
        Step {
            label: "without a lockfile, no-save, ignored",
            before: |dir| {
                fs::remove_dir_all(dir.join("node_modules")).unwrap();
                fs::remove_file(dir.join("package-lock.json")).unwrap();
            },
            command: &["install", "--no-save", "--ignore-scripts"],
            path: AFTER_RESOLVE,
        },
        Step {
            label: "without a lockfile, ignored",
            before: |dir| {
                fs::remove_dir_all(dir.join("node_modules")).unwrap();
                let _ = fs::remove_file(dir.join("package-lock.json"));
            },
            command: &["install", "--ignore-scripts"],
            path: AFTER_RESOLVE,
        },
        Step {
            label: "with a mark npm drops",
            before: |dir| {
                let lockfile = lockfile_of(dir);
                assert!(is_marked(&lockfile, "tools/tested") && is_marked(&lockfile, "tools/bare"));
                assert!(is_marked(&lockfile, FOLDER) && !is_marked(&lockfile, "tools/off"));
            },
            command: &["install"],
            path: "noop",
        },
    ];
    let events = run_as_npm_does(&h, "gyp", &files, &steps);
    if npm_major_version().is_some_and(|major| major < 12) {
        assert!(
            events.contains("install tested node-gyp rebuild"),
            "{events}"
        );
    }
    let lockfile = lockfile_of(&h.tmp.path().join("gyp-hooked"));
    assert!(is_marked(&lockfile, "tools/tested") && !is_marked(&lockfile, "tools/bare"));
}

fn project_with_gyp_workspaces(h: &Harness) -> Files {
    let manifest = json!({
        "name": "in-place",
        "version": "1.0.0",
        "workspaces": ["packages/*"],
        "dependencies": { "keep": "^1.0.0", "prod": "1.0.0", "other": "file:packages/aliased" },
        "devDependencies": { "dev": "1.0.0" },
        "optionalDependencies": { "optional": "1.0.0" },
        "peerDependencies": { "peer": "1.0.0" },
    });
    let user = json!({
        "name": "user",
        "version": "1.0.0",
        "dependencies": { "ws": "1.0.0" },
        "devDependencies": { "ws-dev": "1.0.0" },
        "optionalDependencies": { "ws-optional": "1.0.0" },
    });
    let mut files: Files = vec![
        (
            ".npmrc".to_owned(),
            npmrc_with_recording_shell(h) + "install-strategy=linked\n",
        ),
        ("package.json".to_owned(), manifest.to_string()),
        ("packages/user/package.json".to_owned(), user.to_string()),
    ];
    let names = [
        "alone",
        "constructor",
        "prod",
        "dev",
        "optional",
        "peer",
        "aliased",
        "ws",
        "ws-dev",
        "ws-optional",
    ];
    let folders = names.map(|name| {
        let manifest = json!({ "name": name, "scripts": { "test": "node test.js" } });
        (format!("packages/{name}"), manifest)
    });
    add_gyp_folders(&mut files, folders);
    with_lockfile(h, "gyp-workspaces", files)
}

fn marked_workspaces(dir: &Path) -> Vec<String> {
    let lockfile = lockfile_of(dir);
    let folders = lockfile["packages"].as_object().unwrap().keys();
    folders
        .filter(|folder| is_marked(&lockfile, folder))
        .filter_map(|folder| folder.strip_prefix("packages/"))
        .map(str::to_owned)
        .collect()
}

fn remove_trees_and_lockfile(dir: &Path) {
    let packages = fs::read_dir(dir.join("packages")).unwrap();
    for folder in packages
        .map(|entry| entry.unwrap().path())
        .chain([dir.to_owned()])
    {
        let tree = folder.join("node_modules");
        if tree.exists() {
            fs::remove_dir_all(tree).unwrap();
        }
    }
    fs::remove_file(dir.join("package-lock.json")).unwrap();
}

#[test]
fn workspaces_npm_builds_with_node_gyp_are_those_it_links() {
    if !assert_npm_available() || !active_npm_supports_modern_linked_layout() {
        return;
    }
    let h = Harness::new();
    let files = project_with_gyp_workspaces(&h);
    let keep: fn(&Path) = |_| {};
    let steps = [
        Step {
            label: "fresh",
            before: keep,
            command: &["ci"],
            path: "done",
        },
        Step {
            label: "without a lockfile",
            before: remove_trees_and_lockfile,
            command: &["install", "--ignore-scripts"],
            path: AFTER_RESOLVE,
        },
        Step {
            label: "omitting",
            before: |dir| {
                let marked = ["dev", "optional", "peer", "prod", "ws", "ws-dev"];
                assert_eq!(marked_workspaces(dir), marked);
            },
            command: &["ci", "--omit=dev", "--omit=optional", "--omit=peer"],
            path: "done",
        },
        Step {
            label: "omitting without a lockfile",
            before: remove_trees_and_lockfile,
            command: &[
                "install",
                "--ignore-scripts",
                "--omit=dev",
                "--omit=optional",
                "--omit=peer",
            ],
            path: AFTER_RESOLVE,
        },
    ];
    run_as_npm_does(&h, "gyp-workspaces", &files, &steps);
    let marked = marked_workspaces(&h.tmp.path().join("gyp-workspaces-hooked"));
    assert_eq!(marked, ["prod", "ws"]);
}

fn plain_step(label: &'static str, command: &'static [&'static str], path: &'static str) -> Step {
    Step {
        label,
        before: |_| {},
        command,
        path,
    }
}

#[test]
fn omitted_linked_folders_run_scripts_as_with_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let only_omitted = with_lockfile(
        &h,
        "omitted-empty",
        vec![
            (".npmrc".to_owned(), npmrc_with_recording_shell(&h)),
            (
                "package.json".to_owned(),
                json!({
                    "name": "omitted-empty", "version": "1.0.0",
                    "devDependencies": { "lib": "file:lib" },
                })
                .to_string(),
            ),
            (
                "lib/package.json".to_owned(),
                json!({
                    "name": "lib", "version": "1.0.0",
                    "scripts": { "prepare": "echo prep", "postinstall": "echo post" },
                })
                .to_string(),
            ),
        ],
    );
    let empty_steps = [
        plain_step(
            "empty ci",
            &["ci", "--omit=dev", "--foreground-scripts"],
            "done",
        ),
        plain_step(
            "empty install",
            &["install", "--omit=dev", "--foreground-scripts"],
            "noop",
        ),
        plain_step(
            "empty ci ignored",
            &["ci", "--omit=dev", "--ignore-scripts"],
            "done",
        ),
        plain_step(
            "empty install ignored",
            &["install", "--omit=dev", "--ignore-scripts"],
            "noop",
        ),
    ];
    let empty_events = run_as_npm_does(&h, "omitted-empty", &only_omitted, &empty_steps);
    let rebuilds_omitted = active_npm_rebuilds_omitted_links();
    for prefix in ["prepare lib ", "postinstall lib "] {
        assert_eq!(
            empty_events.lines().any(|l| l.starts_with(prefix)),
            rebuilds_omitted,
            "{prefix}: {empty_events}"
        );
    }

    let installed_first = [
        plain_step(
            "link installed",
            &["install", "--foreground-scripts"],
            "done",
        ),
        plain_step(
            "installed link left out",
            &["install", "--omit=dev", "--foreground-scripts"],
            "",
        ),
    ];
    run_as_npm_does(&h, "omitted-later", &only_omitted, &installed_first);

    let log = |code: &str| {
        format!(
            "node -e \"require('fs').appendFileSync(process.env.INIT_CWD + '/events.log', process.env.npm_lifecycle_event + ' ' + process.env.npm_package_name + '\\n');{code}\""
        )
    };
    let counts_failed_optional = !npm_is_before([11, 3, 0]) && npm_is_before([11, 6, 1]);
    let rich = with_lockfile(
        &h,
        "omitted-rich",
        vec![
            (
                "package.json".to_owned(),
                json!({
                    "name": "omitted-rich", "version": "1.0.0", "workspaces": ["packages/*"],
                    "dependencies": { "keep": "^1.0.0" },
                    "devDependencies": { "a": "file:tools/dev", "b": "file:tools/dev" },
                    "optionalDependencies": { "opt": "file:tools/opt" },
                })
                .to_string(),
            ),
            (
                "packages/ws/package.json".to_owned(),
                json!({
                    "name": "ws", "version": "1.0.0",
                    "devDependencies": { "ws-lib": "file:../../tools/ws-lib" },
                    "scripts": { "prepare": log(""), "postinstall": log("") },
                })
                .to_string(),
            ),
            (
                "tools/dev/package.json".to_owned(),
                json!({
                    "name": "dev-lib", "version": "1.0.0",
                    "scripts": {
                        "preinstall": log(""), "prepare": log(""),
                        "install": log(""), "postinstall": log(""),
                    },
                })
                .to_string(),
            ),
            (
                "tools/opt/package.json".to_owned(),
                json!({
                    "name": "opt-lib", "version": "1.0.0",
                    "scripts": {
                        "preinstall": log(""),
                        "install": log(if counts_failed_optional { "" } else { "process.exit(1)" }),
                        "postinstall": log(""),
                    },
                })
                .to_string(),
            ),
            (
                "tools/ws-lib/package.json".to_owned(),
                json!({
                    "name": "ws-lib", "version": "1.0.0",
                    "scripts": { "postinstall": log("") },
                })
                .to_string(),
            ),
        ],
    );
    let rich_steps = [
        plain_step(
            "rich ci",
            &[
                "ci",
                "--omit=dev",
                "--omit=optional",
                "--foreground-scripts",
            ],
            "done",
        ),
        plain_step(
            "rich install",
            &[
                "install",
                "--omit=dev",
                "--omit=optional",
                "--foreground-scripts",
            ],
            "noop",
        ),
    ];
    let rich_events = run_as_npm_does(&h, "omitted-rich", &rich, &rich_steps);
    for line in [
        "postinstall dev-lib",
        "install opt-lib",
        "postinstall opt-lib",
        "postinstall ws-lib",
    ] {
        assert_eq!(
            rich_events.lines().any(|l| l == line),
            rebuilds_omitted,
            "{line}: {rich_events}"
        );
    }
}

#[test]
fn self_dependent_linked_workspace_runs_scripts_and_gyp_once() {
    if !assert_npm_available() || !active_npm_supports_modern_linked_layout() {
        return;
    }
    let h = Harness::new();
    let mut files: Files = vec![
        (
            ".npmrc".to_owned(),
            npmrc_with_recording_shell(&h) + "install-strategy=linked\n",
        ),
        (
            "package.json".to_owned(),
            json!({
                "name": "self-linked", "version": "1.0.0", "workspaces": ["packages/*"],
                "dependencies": { "keep": "^1.0.0" },
            })
            .to_string(),
        ),
        (
            "packages/self-script/package.json".to_owned(),
            json!({
                "name": "self-script", "version": "1.0.0",
                "dependencies": { "self-script": "1.0.0" },
                "scripts": { "prepare": "echo prep", "install": "echo inst" },
            })
            .to_string(),
        ),
    ];
    add_gyp_folders(
        &mut files,
        [(
            "packages/self-gyp",
            json!({
                "name": "self-gyp", "dependencies": { "self-gyp": "1.0.0" },
                "scripts": { "test": "echo test" },
            }),
        )],
    );
    let files = with_lockfile(&h, "self-linked", files);
    let steps = [
        plain_step("ci", &["ci", "--foreground-scripts"], "done"),
        plain_step("install", &["install", "--foreground-scripts"], "noop"),
        plain_step(
            "ci allow-all",
            &[
                "ci",
                "--dangerously-allow-all-scripts",
                "--foreground-scripts",
            ],
            "done",
        ),
    ];
    let events = run_as_npm_does(&h, "self-linked", &files, &steps);
    let expected = if npm_major_version() == Some(11) {
        3
    } else {
        1
    };
    for line in [
        "install self-script echo inst",
        "install self-gyp node-gyp rebuild",
    ] {
        assert_eq!(
            events.lines().filter(|l| *l == line).count(),
            expected,
            "{line}: {events}"
        );
    }
    assert!(!events.contains("prepare self-script"), "{events}");
}
