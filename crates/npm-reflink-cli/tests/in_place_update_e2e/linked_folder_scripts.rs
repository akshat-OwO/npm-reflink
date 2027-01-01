use super::*;

const FOLDER: &str = "packages/ws";
const EVENTS: &str = "events.log";
const FAIL: &str = "fail";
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
    let mut files: Files = vec![
        ("package.json".to_owned(), manifest.to_string()),
        (format!("{FOLDER}/package.json"), folder.to_string()),
        (format!("{FOLDER}/record.js"), RECORD.to_owned()),
    ];
    let dir = h.dir(name);
    write_project(&dir, &files);
    h.npm(&dir, false, &["install", "--package-lock-only"]);
    let lockfile = fs::read_to_string(dir.join("package-lock.json")).unwrap();
    files.push(("package-lock.json".to_owned(), lockfile));
    files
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
        let taken = format!("fast-path status={}", step.path);
        assert!(stderr.contains(&taken), "{label}: {stderr}");
        assert_eq!(fast.status.code(), plain.status.code(), "{label}: {stderr}");
        let [npm, ours] = sides
            .each_ref()
            .map(|(dir, _)| fs::read_to_string(dir.join(EVENTS)).unwrap_or_default());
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
