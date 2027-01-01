mod deprecated_settings;
mod failures;
mod signals;
mod terminate;

use std::os::unix::{fs::PermissionsExt as _, process::ExitStatusExt as _};

use serde_json::{Value, json};

use self::terminate::{SignalGoesTo, terminate_once};
use super::*;

const SEE_JS: &str = r#"const fs = require('node:fs');
const kind = (fd) => {
  const stat = fs.fstatSync(fd);
  return ['isSocket', 'isFIFO', 'isFile', 'isCharacterDevice'].find((is) => stat[is]());
};
const input = kind(0) === 'isSocket' ? fs.readFileSync(0, 'utf8') : null;
fs.appendFileSync(process.env.SEEN, JSON.stringify({
  event: process.env.npm_lifecycle_event,
  env: Object.entries(process.env),
  cwd: process.cwd(),
  stdio: [0, 1, 2].map(kind),
  input,
}) + '\n');
console.log(`out ${process.env.npm_lifecycle_event}`);
console.error(`err ${process.env.npm_lifecycle_event}`);
"#;

struct Lab {
    scratch: TempDir,
    cache: TempDir,
    store: TempDir,
    project: TempDir,
    hook: std::path::PathBuf,
    _registry: LocalTarballRegistry,
}

struct Ended {
    code: Option<i32>,
    signal: Option<i32>,
    stdout: String,
    stderr: String,
    debug: String,
    seen: BTreeMap<String, Value>,
    installed: Option<BTreeMap<String, TreeEntry>>,
}

impl Lab {
    fn new(packages: &[(Value, bool)], root: Value) -> Self {
        let cache = TempDir::new().unwrap();
        let project = TempDir::new().unwrap();
        let scratch = TempDir::new().unwrap();
        let mut routes = BTreeMap::new();
        let mut locked = Vec::new();
        for (manifest, optional) in packages {
            let name = manifest["name"].as_str().unwrap();
            let text = if *optional {
                format!("\u{feff}{manifest}")
            } else {
                manifest.to_string()
            };
            let (tgz, integrity) = build_tgz(&[
                ("package.json", text.as_bytes(), 0o644),
                ("see.js", SEE_JS.as_bytes(), 0o644),
            ]);
            write_cacache_blob(cache.path(), &integrity, &tgz);
            let route = format!("/{name}/-/{name}-1.0.0.tgz");
            routes.insert(route.clone(), tgz);
            locked.push((manifest, route, integrity.to_sri(), *optional));
        }
        let registry = LocalTarballRegistry::start(routes);
        let of_kind = |wanted: bool| -> Value {
            let named = locked.iter().filter(|(.., optional)| *optional == wanted);
            named
                .map(|(manifest, ..)| (name_of(manifest), json!("1.0.0")))
                .collect::<serde_json::Map<_, _>>()
                .into()
        };
        let dependencies = json!({
            "dependencies": of_kind(false),
            "optionalDependencies": of_kind(true),
        });
        let allowed = locked
            .iter()
            .map(|(manifest, ..)| (name_of(manifest), json!(true)))
            .collect::<serde_json::Map<_, _>>();
        let mut manifest = json!({ "name": "lab", "version": "1.0.0", "allowScripts": allowed });
        let mut root_entry = json!({ "name": "lab", "version": "1.0.0" });
        for (field, value) in dependencies.as_object().unwrap() {
            manifest[field] = value.clone();
            root_entry[field] = value.clone();
        }
        for (field, value) in root.as_object().unwrap() {
            manifest[field] = value.clone();
        }
        let mut entries = json!({ "": root_entry });
        for (manifest, route, integrity, optional) in &locked {
            let mut entry = json!({
                "version": "1.0.0",
                "resolved": registry.url(route),
                "integrity": integrity,
                "hasInstallScript": true,
            });
            if *optional {
                entry["optional"] = json!(true);
            }
            for field in ["bin", "engines"] {
                if let Some(value) = manifest.get(field) {
                    entry[field] = value.clone();
                }
            }
            entries[format!("node_modules/{}", name_of(manifest))] = entry;
        }
        let dir = project.path();
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n", registry.url("")),
        )
        .unwrap();
        fs::write(dir.join("see.js"), SEE_JS).unwrap();
        write_json_file(&dir.join("package.json"), &manifest);
        write_json_file(
            &dir.join("package-lock.json"),
            &json!({
                "name": "lab",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": entries,
            }),
        );
        let hook = write_isolated_hook(scratch.path());
        Self {
            store: TempDir::new().unwrap(),
            scratch,
            cache,
            project,
            hook,
            _registry: registry,
        }
    }

    fn vanilla(&self) -> Command {
        isolated_npm_cmd(self.project.path(), self.scratch.path(), self.cache.path())
    }

    fn hooked(&self) -> Command {
        let mut npm = hooked_npm_cmd(
            self.project.path(),
            self.scratch.path(),
            self.cache.path(),
            self.store.path(),
            &self.hook,
            true,
        );
        npm.env("NPM_REFLINK_BUILD_CACHE", "0");
        npm
    }

    fn install(&self, mut npm: Command, args: &[&str], env: &[(&str, &str)]) -> Ended {
        let seen = self.scratch.path().join("seen.jsonl");
        let modules = self.project.path().join("node_modules");
        for leftover in [&modules, &seen] {
            if leftover.is_dir() {
                fs::remove_dir_all(leftover).unwrap();
            } else if leftover.exists() {
                fs::remove_file(leftover).unwrap();
            }
        }
        let out = npm
            .arg("ci")
            .args(["--no-audit", "--no-fund"])
            .args(args)
            .env("SEEN", &seen)
            .envs(env.iter().copied())
            .output()
            .unwrap();
        let shown = |bytes: &[u8]| {
            String::from_utf8_lossy(bytes)
                .lines()
                .filter(|line| {
                    !line.contains("[npm-reflink]")
                        && !line.starts_with("npm-reflink: copy-on-write fallback")
                        && !line.contains("_logs")
                })
                .map(|line| match line.split_once(" in ") {
                    Some((added, _)) if added.starts_with("added ") => added.to_owned(),
                    _ => line.to_owned(),
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        Ended {
            code: out.status.code(),
            signal: out.status.signal(),
            stdout: shown(&out.stdout),
            stderr: shown(&out.stderr),
            debug: stderr_str(&out),
            seen: fs::read_to_string(&seen)
                .unwrap_or_default()
                .lines()
                .map(|line| by_script(serde_json::from_str(line).unwrap()))
                .collect(),
            installed: modules.exists().then(|| snapshot_tree(&modules)),
        }
    }

    fn assert_native_parity(&self, args: &[&str], env: &[(&str, &str)]) -> Ended {
        let vanilla = self.install(self.vanilla(), args, env);
        let hooked = self.install(self.hooked(), args, env);
        let debug = &hooked.debug;
        assert!(debug.contains("scripts run natively"), "{debug}");
        assert!(!debug.contains("npm load:"), "{debug}");
        assert!(!debug.contains("scripts: npm runs them"), "{debug}");
        assert_same_scripts(&hooked.seen, &vanilla.seen);
        assert_eq!(hooked.stdout, vanilla.stdout, "{args:?}: {debug}");
        assert_eq!(hooked.stderr, vanilla.stderr, "{args:?}: {debug}");
        assert_eq!(
            (hooked.code, hooked.signal),
            (vanilla.code, vanilla.signal),
            "{args:?}: {debug}"
        );
        match (&hooked.installed, &vanilla.installed) {
            (Some(hooked), Some(vanilla)) => assert_trees_match_npm(vanilla, hooked),
            (hooked, vanilla) => assert_eq!(hooked.is_some(), vanilla.is_some(), "{debug}"),
        }
        hooked
    }
}

fn name_of(manifest: &Value) -> String {
    manifest["name"].as_str().unwrap().to_owned()
}

fn by_script(mut seen: Value) -> (String, Value) {
    let entries: Vec<(String, Value)> = seen["env"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| (entry[0].as_str().unwrap().to_owned(), entry[1].clone()))
        .filter(|(name, _)| name != "NODE_OPTIONS" && !name.starts_with("NPM_REFLINK"))
        .collect();
    let order: Vec<Value> = entries.iter().map(|(k, _)| json!(k)).collect();
    let env: serde_json::Map<String, Value> = entries.into_iter().collect();
    seen["envOrder"] = Value::Array(order);
    seen["env"] = env.into();
    let script = format!("{} {}", seen["cwd"], seen["event"]);
    (script, seen)
}

fn assert_same_scripts(hooked: &BTreeMap<String, Value>, vanilla: &BTreeMap<String, Value>) {
    let scripts = |seen: &BTreeMap<String, Value>| seen.keys().cloned().collect::<Vec<_>>();
    assert_eq!(scripts(hooked), scripts(vanilla));
    for (script, vanilla) in vanilla {
        let hooked = &hooked[script];
        let names = |seen: &Value| {
            let env = seen["env"].as_object().unwrap();
            env.keys()
                .cloned()
                .collect::<std::collections::BTreeSet<_>>()
        };
        for name in names(hooked).union(&names(vanilla)) {
            assert_eq!(
                hooked["env"].get(name),
                vanilla["env"].get(name),
                "{name} in {script}"
            );
        }
        assert_eq!(hooked, vanilla, "{script}");
    }
}

fn package(name: &str, scripts: Value) -> Value {
    json!({ "name": name, "version": "1.0.0", "license": "MIT", "scripts": scripts })
}

fn skip(test: &str) -> bool {
    !assert_npm_available() || skip_without_npm_lifecycle_api(test)
}

#[test]
fn native_scripts_see_what_npm_gives_them() {
    if skip("native_scripts_see_what_npm_gives_them") {
        return;
    }
    let check_fd3 = "( : <&3 ) 2>/dev/null && { echo fd3-leaked >&2; exit 9; }; node see.js";
    let mut rich = package(
        "rich",
        json!({ "preinstall": check_fd3, "install": "node see.js", "postinstall": "node see.js" }),
    );
    rich["engines"] = json!({ "node": ">=1", "npm": "*" });
    rich["bin"] = json!({ "zeta": "see.js", "alpha": "see.js" });
    let lab = Lab::new(
        &[
            (rich, false),
            (package("maybe", json!({ "install": "node see.js" })), true),
        ],
        json!({
                "config": {
            "port": 8080, "ratio": 1e21, "on": true, "off": false, "none": null, "text": "a b\nc",
            "list": ["x", { "y": 1 }], "nested": { "deep": { "er": "z" } }
        },
                "bin": "./see.js",
                "_private": "dropped",
                "scripts": {
                    "predependencies": "node see.js",
                    "dependencies": "node see.js",
                    "install": "node see.js",
                    "postinstall": "node see.js",
                    "prepare": "node see.js\n",
                },
            }),
    );
    let quiet: [(&str, &str); 1] = [("npm_config_loglevel", "silent")];
    let paths: [(&str, &str); 2] = [("Path", "/opt/other:/usr/bin"), ("NODE_PATH", "/opt/lib")];
    let ended = lab.assert_native_parity(&[], &[("NPM_REFLINK_COUNTERS", "1")]);
    assert_eq!(ended.seen.len(), 9, "{}", ended.debug);
    assert!(
        ended.debug.contains("\"spawn_run_scripts\":1"),
        "{}",
        ended.debug
    );
    assert!(
        ended.debug.contains("\"lifecycle_scripts_ran\":9"),
        "{}",
        ended.debug
    );
    lab.assert_native_parity(&["--foreground-scripts"], &[]);
    lab.assert_native_parity(&["--foreground-scripts"], &quiet);
    lab.assert_native_parity(&["--foreground-scripts", "--loglevel=warn"], &paths);
    lab.assert_native_parity(&[], &[("npm_config_script_shell", "/bin/bash")]);
    let mut gyp = vec![("npm_config_node_gyp", "/custom/node-gyp.js")];
    if npm_is_before([11, 2, 0]) {
        gyp.push(("npm_config_nodedir", "/opt/node"));
    }
    lab.assert_native_parity(&["--omit=dev"], &gyp);
}

#[test]
fn scripts_see_the_package_npm_normalized_before_the_first_script() {
    if skip("scripts_see_the_package_npm_normalized_before_the_first_script") {
        return;
    }
    let changes_dep_and_text = json!({
        "install": "node see.js && cp ../../changed/package.json . \
                    && cp ../../changed/package.json ../../packages/text",
        "postinstall": "node see.js",
    });
    let mut dep = package("dep", changes_dep_and_text);
    dep["bin"] = json!("./see.js");
    dep["config"] = json!({ "port": "1" });
    let restore = "rm packages/folder/tools/late && cp -r original/. packages";
    let root = json!({ "workspaces": ["packages/*"], "scripts": { "postinstall": restore } });
    let lab = Lab::new(&[(dep, false)], root);
    let dir = lab.project.path();
    let mut changed = package("changed", json!({ "postinstall": "exit 1" }));
    changed["version"] = json!("2.0.0");
    changed["bin"] = json!("./late");
    fs::create_dir(dir.join("changed")).unwrap();
    write_json_file(&dir.join("changed/package.json"), &changed);
    let lockfile = dir.join("package-lock.json");
    let mut lock: Value = serde_json::from_slice(&fs::read(&lockfile).unwrap()).unwrap();
    lock["packages"][""]["workspaces"] = json!(["packages/*"]);
    lock["packages"]["node_modules/dep"]["bin"] = json!({ "dep": "see.js" });
    let see = "node ../../see.js";
    let changes_itself =
        format!("{see} && touch tools/late && cp ../../changed/package.json package.json");
    for (name, commands, scripts) in [
        (
            "text",
            json!({ "bin": "./see.js" }),
            json!({ "postinstall": see }),
        ),
        (
            "folder",
            json!({ "directories": { "bin": "./tools" } }),
            json!({ "prepare": changes_itself, "postinstall": see }),
        ),
    ] {
        let mut manifest = package(&format!("@lab/{name}"), scripts);
        for (field, value) in commands.as_object().unwrap() {
            manifest[field] = value.clone();
        }
        let workspace = dir.join("packages").join(name);
        fs::create_dir_all(workspace.join("tools")).unwrap();
        fs::write(workspace.join("see.js"), "").unwrap();
        fs::write(workspace.join("tools/run"), "").unwrap();
        write_json_file(&workspace.join("package.json"), &manifest);
        let original = dir.join("original").join(name);
        fs::create_dir_all(&original).unwrap();
        write_json_file(&original.join("package.json"), &manifest);
        let mut entry = json!({
            "name": format!("@lab/{name}"),
            "version": "1.0.0",
            "hasInstallScript": true,
            "license": "MIT",
        });
        if name == "text" {
            entry["bin"] = json!({ "text": "see.js" });
        }
        lock["packages"][format!("packages/{name}")] = entry;
        lock["packages"][format!("node_modules/@lab/{name}")] =
            json!({ "resolved": format!("packages/{name}"), "link": true });
    }
    write_json_file(&lockfile, &lock);
    let ended = lab.assert_native_parity(&[], &[]);
    let variables = |ended: &Ended| -> Vec<(String, Vec<(String, Value)>)> {
        let scripts = ended.seen.iter().map(|(script, seen)| {
            let env = seen["env"].as_object().unwrap().iter();
            let of_package = env.filter(|(name, _)| name.starts_with("npm_package_"));
            let of_package = of_package.map(|(name, value)| (name.clone(), value.clone()));
            (script.clone(), of_package.collect())
        });
        scripts.collect()
    };
    let native = variables(&ended);
    let shown = format!("{native:?}");
    assert_eq!(native.len(), 5, "{shown}");
    for (name, scripts) in [("dep", 2), ("text", 1), ("run", 2), ("late", 0)] {
        let variable = format!("npm_package_bin_{name}\"");
        assert_eq!(shown.matches(&variable).count(), scripts, "{name}: {shown}");
    }
    let in_npm = lab.install(lab.hooked(), &[], &[("NPM_REFLINK_NATIVE_SCRIPTS", "0")]);
    let debug = &in_npm.debug;
    assert!(debug.contains("fast-path status=done"), "{debug}");
    assert!(debug.contains("scripts: npm runs them"), "{debug}");
    assert_eq!(variables(&in_npm), native);
}

#[test]
fn native_script_failures_end_the_install_as_npm_does() {
    if skip("native_script_failures_end_the_install_as_npm_does") {
        return;
    }
    let fails = "echo to-out; echo to-err >&2; exit 7";
    let killed = "echo before; kill -TERM $$";
    let after = json!({ "postinstall": "node see.js" });
    for script in [fails, killed] {
        let lab = Lab::new(
            &[(package("broken", json!({ "install": script })), false)],
            json!({ "scripts": after }),
        );
        let ended = lab.assert_native_parity(&[], &[]);
        assert_ne!(ended.code, Some(0));
        assert!(ended.seen.is_empty());
        lab.assert_native_parity(&["--foreground-scripts"], &[]);

        let lab = Lab::new(
            &[
                (package("broken", json!({ "install": script })), true),
                (
                    package("fine", json!({ "postinstall": "node see.js" })),
                    false,
                ),
            ],
            json!({ "scripts": after }),
        );
        let ended = lab.assert_native_parity(&[], &[]);
        assert_eq!((ended.code, ended.seen.len()), (Some(0), 2));

        let lab = Lab::new(
            &[(
                package("fine", json!({ "postinstall": "node see.js" })),
                false,
            )],
            json!({ "scripts": { "install": script, "postinstall": "node see.js" } }),
        );
        assert_eq!(lab.assert_native_parity(&[], &[]).seen.len(), 1);
    }
    let lab = Lab::new(
        &[(
            package("fine", json!({ "postinstall": "node see.js" })),
            false,
        )],
        json!({}),
    );
    let no_exec = lab.scratch.path().join("no-exec-shell");
    fs::write(&no_exec, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&no_exec, fs::Permissions::from_mode(0o644)).unwrap();
    let no_exec_str = no_exec.to_str().unwrap();
    for shell in ["no-such-shell", "./no-such-shell"] {
        let ended = lab.assert_native_parity(&[], &[("npm_config_script_shell", shell)]);
        assert_ne!(ended.code, Some(0));
    }
    let vanilla = lab.install(
        lab.vanilla(),
        &[],
        &[("npm_config_script_shell", no_exec_str)],
    );
    let hooked = lab.install(
        lab.hooked(),
        &[],
        &[("npm_config_script_shell", no_exec_str)],
    );
    assert!(
        hooked.debug.contains("scripts run natively"),
        "{}",
        hooked.debug
    );
    assert!(!hooked.debug.contains("npm load:"), "{}", hooked.debug);
    assert_eq!((hooked.code, hooked.signal), (vanilla.code, vanilla.signal));
    let drop_stack = |text: &str| {
        text.lines()
            .filter(|line| !line.starts_with("npm error     at "))
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(drop_stack(&hooked.stderr), drop_stack(&vanilla.stderr));
}

#[test]
fn a_root_script_that_breaks_package_json_fails_as_under_npm() {
    if skip("a_root_script_that_breaks_package_json_fails_as_under_npm") {
        return;
    }
    let lab = Lab::new(
        &[(
            package("fine", json!({ "postinstall": "node see.js" })),
            false,
        )],
        json!({ "scripts": { "install": "node see.js", "postinstall": "cp package.json ../kept" } }),
    );
    let manifest = lab.project.path().join("package.json");
    let whole = fs::read_to_string(&manifest).unwrap();
    let broken = whole.replace("cp package.json ../kept", "echo { > package.json");
    fs::write(&manifest, &broken).unwrap();
    let vanilla = lab.install(lab.vanilla(), &[], &[]);
    fs::write(&manifest, &broken).unwrap();
    let hooked = lab.install(lab.hooked(), &[], &[]);
    assert!(
        hooked.debug.contains("scripts run natively"),
        "{}",
        hooked.debug
    );
    assert_eq!(hooked.stderr, vanilla.stderr);
    assert_eq!(hooked.code, vanilla.code);
    assert_ne!(hooked.code, Some(0));
}

type FallbackCase<'a> = (&'a [&'a str], &'a [(&'a str, &'a str)], &'a str);

#[test]
fn npm_runs_the_scripts_when_the_native_runner_does_not_cover_the_install() {
    let test = "npm_runs_the_scripts_when_the_native_runner_does_not_cover_the_install";
    if skip(test) {
        return;
    }
    let lab = Lab::new(
        &[
            (
                package("fine", json!({ "postinstall": "node see.js" })),
                false,
            ),
            (package("bom", json!({ "install": "node see.js" })), true),
        ],
        json!({ "scripts": { "postinstall": "node see.js" } }),
    );
    let mut cases: Vec<FallbackCase> = vec![
        (&["--timing"], &[], "timing"),
        (&["--loglevel=verbose"], &[], "loglevel verbose"),
        (&["--loglevel=info"], &[], "loglevel info"),
        (
            &[],
            &[("NPM_REFLINK_NATIVE_SCRIPTS", "0")],
            "NPM_REFLINK_NATIVE_SCRIPTS=0",
        ),
    ];
    if !npm_is_before([11, 2, 0]) {
        cases.push((
            &[],
            &[("npm_config_nodedir", "/opt/node")],
            "config warnings",
        ));
    }
    for (args, env, reason) in cases {
        let ended = lab.install(lab.hooked(), args, env);
        let debug = &ended.debug;
        assert_eq!(ended.code, Some(0), "{debug}");
        assert!(
            debug.contains(&format!("scripts: npm runs them ({reason})")),
            "{debug}"
        );
        assert!(!debug.contains("natively"), "{debug}");
        assert_eq!(ended.seen.len(), 3, "{debug}");
    }
}

#[test]
fn native_scripts_share_the_terminal_with_npm() {
    if skip("native_scripts_share_the_terminal_with_npm") {
        return;
    }
    let look = "node -e \"console.log('tty', [0, 1, 2].map((fd) => require('node:tty').isatty(fd)).join())\"";
    let lab = Lab::new(
        &[(package("fine", json!({ "postinstall": look })), false)],
        json!({ "scripts": { "postinstall": look } }),
    );
    let shown = |mut npm: Command| {
        npm.args([
            "ci",
            "--no-audit",
            "--no-fund",
            "--foreground-scripts",
            "--no-progress",
        ])
        .env("TERM", "xterm-256color");
        let out = run_in_pty(&npm)?;
        assert!(out.status.success(), "{}", stderr_str(&out));
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let kept = text.lines().filter(|line| {
            let own = [
                "[npm-reflink]",
                "npm-reflink:",
                " packages in ",
                " package in ",
            ];
            !own.iter().any(|own| line.contains(own)) && !line.trim().is_empty()
        });
        Some((kept.map(str::to_owned).collect::<Vec<_>>(), text))
    };
    let Some((vanilla, _)) = shown(lab.vanilla()) else {
        return;
    };
    let (hooked, text) = shown(lab.hooked()).unwrap();
    assert!(text.contains("scripts run natively"), "{text}");
    let banners = |lines: &[String]| -> Vec<String> {
        let kept = lines.iter().filter(|line| {
            line.contains("postinstall") || line.contains("tty ") || line.contains("run")
        });
        kept.cloned().collect()
    };
    assert_eq!(banners(&hooked), banners(&vanilla), "{text}");
    let seen = vanilla
        .iter()
        .filter(|line| line.contains("tty true,true,true"));
    assert_eq!(seen.count(), 2, "{vanilla:?}");
}

fn wait_for(path: &Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !path.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "no {}",
            path.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn a_signal_to_npm_alone_reaches_the_root_script_it_waits_for() {
    if skip("a_signal_to_npm_alone_reaches_the_root_script_it_waits_for") {
        return;
    }
    let waits = "trap 'echo caught >> log; exit 0' TERM; touch started; \
                 while :; do sleep 0.05; done";
    let lab = Lab::new(
        &[(package("fine", json!({ "postinstall": "true" })), false)],
        json!({ "scripts": { "install": waits, "postinstall": "echo next >> log" } }),
    );
    let dir = lab.project.path();
    let run = |mut npm: Command| {
        let (out, _scripts) = terminate_once(
            &dir.join("started"),
            npm.args(["ci", "--no-audit", "--no-fund"]),
            SignalGoesTo::ForegroundScript,
        );
        let log = fs::read_to_string(dir.join("log")).unwrap();
        fs::remove_file(dir.join("started")).unwrap();
        fs::remove_file(dir.join("log")).unwrap();
        (out.status, log, stderr_str(&out))
    };
    let (vanilla, vanilla_log, _) = run(lab.vanilla());
    let (hooked, hooked_log, debug) = run(lab.hooked());
    assert!(debug.contains("scripts run natively"), "{debug}");
    assert_eq!((hooked, hooked_log), (vanilla, vanilla_log), "{debug}");
}

#[test]
fn no_script_starts_after_a_signal_ended_npm() {
    if skip("no_script_starts_after_a_signal_ended_npm") {
        return;
    }
    let waits = "touch \"$GATE/started\"; while [ ! -e \"$GATE/release\" ]; do sleep 0.05; done; \
                 touch \"$GATE/ended\"";
    let scripts = json!({ "install": waits, "postinstall": "touch \"$GATE/late\"" });
    let lab = Lab::new(&[(package("slow", scripts), false)], json!({}));
    let gate = TempDir::new().unwrap();
    let mut npm = lab.hooked();
    npm.args(["ci", "--no-audit", "--no-fund"])
        .env("GATE", gate.path());
    let (out, _scripts) = terminate_once(&gate.path().join("started"), &mut npm, SignalGoesTo::Npm);
    let debug = stderr_str(&out);
    assert_eq!(out.status.signal(), Some(15), "{debug}");
    assert!(debug.contains("scripts run natively"), "{debug}");
    assert!(
        !lab.project.path().join("node_modules/slow").exists(),
        "{debug}"
    );
    fs::write(gate.path().join("release"), "").unwrap();
    wait_for(&gate.path().join("ended"));
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(!gate.path().join("late").exists(), "{debug}");
}
