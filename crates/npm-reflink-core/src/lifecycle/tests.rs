use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs, io,
    os::unix::{
        ffi::{OsStrExt as _, OsStringExt as _},
        fs::PermissionsExt as _,
    },
    path::Path,
    sync::Mutex,
};

use npm_reflink_testing::TempDir;
use serde_json::{Value, json};

use super::{environment::BaseEnvironment, package::ScriptPackage, *};
use crate::lockfile::LockfilePackage;

#[derive(Default)]
struct RecordingHost {
    notices: Mutex<Vec<LifecycleNotice>>,
    gone_after: Option<usize>,
}

impl RecordingHost {
    fn notices(&self) -> Vec<LifecycleNotice> {
        self.notices.lock().unwrap().clone()
    }
}

impl LifecycleHost for RecordingHost {
    fn tell(&self, notice: &LifecycleNotice) -> io::Result<()> {
        let mut notices = self.notices.lock().unwrap();
        if self.gone_after == Some(notices.len()) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        notices.push(notice.clone());
        Ok(())
    }

    fn ask(&self, notice: &LifecycleNotice) -> io::Result<()> {
        self.tell(notice)
    }
}

struct Project {
    dir: TempDir,
    scripts: Vec<Value>,
}

impl Project {
    fn new() -> Self {
        Self {
            dir: TempDir::new().unwrap(),
            scripts: Vec::new(),
        }
    }

    fn package(&self, location: &str, manifest: Value) {
        let dir = self.dir.path().join(location);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
    }

    fn script(&mut self, location: &str, event: &str, command: &str, planned: Value) {
        let dir = self.dir.path().join(location);
        let mut manifest: Value = fs::read_to_string(dir.join("package.json"))
            .map(|text| serde_json::from_str(&text).unwrap())
            .unwrap_or(json!({ "name": location, "version": "1.0.0", "scripts": {} }));
        manifest["scripts"][event] = json!(command);
        self.package(location, manifest);
        let mut script = json!({ "location": location, "cwdRel": location, "event": event });
        for (field, value) in planned.as_object().unwrap() {
            script[field] = value.clone();
        }
        self.scripts.push(script);
    }

    fn job(&self, changes: Value) -> LifecycleJob {
        let mut job = json!({
            "project": self.dir.path(),
            "concurrency": 4,
            "npmMajor": 11,
            "nodeGyp": "/npm/node-gyp.js",
            "nodeGypBin": "/npm/node-gyp-bin",
            "scripts": self.scripts,
            "binPhases": [],
        });
        for (field, value) in changes.as_object().unwrap() {
            job[field] = value.clone();
        }
        serde_json::from_value(job).unwrap()
    }

    fn log(&self) -> Vec<String> {
        fs::read_to_string(self.dir.path().join("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

fn run(job: &LifecycleJob, host: &RecordingHost) -> Result<(), LifecycleError> {
    run_lifecycle_scripts(job, Umask::new(0o022), host).map_err(|failed| failed.error)
}

fn log(text: &str) -> String {
    format!("echo {text} >> \"$(dirname \"$PWD\")/log\"")
}

fn manifest(value: Value) -> (TempDir, ScriptPackage) {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("package.json"), value.to_string()).unwrap();
    let package = ScriptPackage::installed(dir.path());
    (dir, package)
}

fn pairs(entries: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    let owned = entries
        .iter()
        .map(|(name, value)| (name.into(), value.into()));
    owned.collect()
}

#[test]
fn an_event_ends_before_the_next_one_starts() {
    let mut project = Project::new();
    for name in ["a", "b", "c"] {
        project.script(
            name,
            "install",
            &format!("sleep 0.1; {}", log("install")),
            json!({}),
        );
    }
    project.script("a", "postinstall", &log("postinstall"), json!({}));
    let host = RecordingHost::default();
    run(&project.job(json!({})), &host).unwrap();
    assert_eq!(
        project.log(),
        ["install", "install", "install", "postinstall"]
    );
    assert_eq!(
        host.notices().last(),
        Some(&LifecycleNotice::PlanFinished { ran: 4 })
    );
}

#[test]
fn a_required_failure_waits_for_running_scripts_and_starts_no_more() {
    let mut project = Project::new();
    project.script("a", "install", "echo out; echo err >&2; exit 3", json!({}));
    project.script(
        "b",
        "install",
        &format!("sleep 0.3; {}", log("b")),
        json!({}),
    );
    project.script("c", "install", &log("c"), json!({}));
    project.script("a", "postinstall", &log("late"), json!({}));
    let host = RecordingHost::default();
    let failed = run(&project.job(json!({ "concurrency": 2 })), &host).unwrap_err();
    let LifecycleError::Script(failure) = failed else {
        panic!("{failed}");
    };
    assert_eq!((failure.code, failure.signal), (Some(3), None));
    assert_eq!(failure.stdout.as_deref(), Some("out\n"));
    assert_eq!(failure.stderr.as_deref(), Some("err\n"));
    assert_eq!(failure.package_id.as_deref(), Some("a@1.0.0"));
    assert_eq!(project.log(), ["b"]);
    let notices = host.notices();
    let failing = notices
        .iter()
        .position(|notice| *notice == LifecycleNotice::Failing);
    let last = LifecycleNotice::Finished { script: 1 };
    let ended = notices.iter().position(|notice| *notice == last);
    assert!(failing.is_some() && failing < ended, "{notices:?}");
}

#[test]
fn every_required_failure_is_kept_in_plan_order() {
    let mut project = Project::new();
    let ends_after = |other: &str, code: u32| {
        format!("while [ ! -e ../{other}-ended ]; do sleep 0.02; done; sleep 0.2; exit {code}")
    };
    project.script("a", "install", "touch ../a-ended; exit 3", json!({}));
    project.script("b", "install", &ends_after("c", 4), json!({}));
    let last = format!("trap 'touch ../c-ended' EXIT; {}", ends_after("a", 5));
    project.script("c", "install", &last, json!({}));
    project.script("d", "install", "exit 6", json!({ "optional": true }));
    project.script("e", "install", "true", json!({}));
    let job = project.job(json!({ "concurrency": 5 }));
    let host = RecordingHost::default();
    let failed = run_lifecycle_scripts(&job, Umask::new(0o022), &host).unwrap_err();
    let LifecycleError::Script(first) = &failed.error else {
        panic!("{failed}");
    };
    assert_eq!(first.code, Some(3));
    let others = failed.also_failed.iter();
    let others: Vec<_> = others
        .map(|failure| (failure.package_id.as_deref(), failure.code))
        .collect();
    assert_eq!(
        others,
        [(Some("b@1.0.0"), Some(4)), (Some("c@1.0.0"), Some(5))]
    );
    let mut started = Vec::new();
    let mut ended = BTreeMap::new();
    for run in failed.log {
        match run {
            LoggedRun::Started { script, .. } => started.push(script),
            LoggedRun::Ended { script, code, .. } => {
                ended.insert(script, code);
            }
        }
    }
    assert_eq!(started, [0, 1, 2, 3, 4]);
    let codes: Vec<_> = ended.into_values().map(Option::unwrap).collect();
    assert_eq!(codes, [3, 4, 5, 6, 0]);
}

#[test]
fn an_optional_failure_skips_the_later_scripts_of_what_it_removes() {
    let mut project = Project::new();
    let removes = json!({ "optional": true, "optionalRemovePaths": ["a", "b"] });
    project.script("a", "install", "exit 1", removes);
    project.script("a", "postinstall", &log("a"), json!({ "optional": true }));
    project.script("b", "postinstall", &log("b"), json!({ "optional": true }));
    project.script("c", "postinstall", &log("c"), json!({}));
    let host = RecordingHost::default();
    run(&project.job(json!({})), &host).unwrap();
    assert_eq!(project.log(), ["c"]);
    let notices = host.notices();
    assert!(notices.contains(&LifecycleNotice::Skipped { script: 1 }));
    assert!(notices.contains(&LifecycleNotice::Skipped { script: 2 }));
    assert_eq!(
        notices.last(),
        Some(&LifecycleNotice::PlanFinished { ran: 2 })
    );
}

#[test]
fn builds_are_saved_once_before_the_first_workspace_script() {
    let mut project = Project::new();
    project.script("a", "install", "true", json!({}));
    project.script("built", "install", &log("built"), json!({}));
    project.script("w", "postinstall", "true", json!({ "isWorkspace": true }));
    project.script("late", "postinstall", "true", json!({ "linksPass": true }));
    project.script("w", "prepare", "true", json!({ "isWorkspace": true }));
    let host = RecordingHost::default();
    let job = project.job(json!({ "savesBuilds": true, "built": ["built"] }));
    run(&job, &host).unwrap();
    let steps: Vec<_> = host
        .notices()
        .into_iter()
        .filter(|notice| !matches!(notice, LifecycleNotice::Finished { .. }))
        .collect();
    let started = |script: usize, package: &str| LifecycleNotice::Started {
        script,
        package: Some(package.to_owned()),
    };
    assert_eq!(
        steps,
        [
            LifecycleNotice::Ready,
            started(0, "a"),
            LifecycleNotice::SaveBuilds {
                skip: BTreeSet::from(["late".to_owned()])
            },
            started(2, "w"),
            started(3, "late"),
            started(4, "w"),
            LifecycleNotice::PlanFinished { ran: 4 },
        ]
    );
    assert!(project.log().is_empty());
}

#[test]
fn no_script_starts_once_npm_is_gone() {
    let mut project = Project::new();
    project.script("a", "install", &log("a"), json!({}));
    project.script("b", "postinstall", &log("b"), json!({}));
    let host = RecordingHost {
        gone_after: Some(2),
        ..RecordingHost::default()
    };
    let lost = run(&project.job(json!({})), &host).unwrap_err();
    assert!(matches!(lost, LifecycleError::HostGone(_)), "{lost}");
    assert_eq!(project.log(), ["a"]);
}

#[test]
fn package_variables_follow_the_manifest() {
    let (_dir, package) = manifest(json!({
        "name": "rich", "version": "1.2.3",
        "config": { "n": 1.50, "big": 1e21, "yes": true, "no": false, "nil": null,
            "list": ["x", ["y"], { "k": "z" }], "empty": {} },
        "engines": { "node": ">=1" },
        "description": "not passed on",
    }));
    let variables: BTreeSet<String> = package
        .variables()
        .into_iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    let expected = [
        "name=rich",
        "version=1.2.3",
        "config_n=1.5",
        "config_big=1e+21",
        "config_yes=true",
        "config_no=",
        "config_nil=",
        "config_list_0=x",
        "config_list_1_0=y",
        "config_list_2_k=z",
        "engines_node=>=1",
    ];
    assert_eq!(
        variables,
        expected
            .iter()
            .map(|variable| format!("npm_package_{variable}"))
            .collect()
    );
}

#[test]
fn the_last_of_two_fields_with_one_variable_name_wins() {
    let dir = TempDir::new().unwrap();
    for (text, winner) in [
        (r#"{"config":{"a_b":"flat","a":{"b":"nested"}}}"#, "nested"),
        (r#"{"config":{"a":{"b":"nested"},"a_b":"flat"}}"#, "flat"),
        (
            r#"{"config":{"x":1,"0":{"y":"first"},"0_y":"last"}}"#,
            "last",
        ),
    ] {
        fs::write(dir.path().join("package.json"), text).unwrap();
        let variables = ScriptPackage::installed(dir.path()).variables();
        assert_eq!(variables.last().unwrap().1, winner, "{text}");
    }
}

#[test]
fn a_package_with_binding_gyp_rebuilds_unless_it_says_otherwise() {
    let command = |fields: Value| {
        let (dir, package) = manifest(fields);
        fs::write(dir.path().join("binding.gyp"), "{}").unwrap();
        package.command("install", dir.path())
    };
    assert_eq!(command(json!({})).as_deref(), Some("node-gyp rebuild"));
    assert_eq!(
        command(json!({ "scripts": { "install": "" } })).as_deref(),
        Some("node-gyp rebuild")
    );
    assert_eq!(command(json!({ "scripts": { "preinstall": "x" } })), None);
    assert_eq!(command(json!({ "gypfile": false })), None);
    let (dir, package) = manifest(json!({ "gypfile": false }));
    fs::write(dir.path().join("binding.gyp"), "{}").unwrap();
    let locked = ScriptManifest::default();
    assert_eq!(
        package
            .clone()
            .with_manifest(&locked)
            .command("install", dir.path())
            .as_deref(),
        Some("node-gyp rebuild")
    );
    let unlocked = ScriptManifest::default().with_gypfile_false(true);
    assert_eq!(
        package
            .with_manifest(&unlocked)
            .command("install", dir.path()),
        None
    );
    let (dir, package) = manifest(json!({}));
    assert_eq!(package.command("install", dir.path()), None);
}

#[test]
fn project_manifests_are_normalized_as_npm_does() {
    let dir = TempDir::new().unwrap();
    let text = "\u{feff}{\"name\":\"@s/p\",\"version\":\"1.0.0\",\"_id\":\"kept?\",\
                \"bin\":\"./cli.js\",\"scripts\":{\"install\":\"x\",\"prepare\":1}}";
    fs::write(dir.path().join("package.json"), text).unwrap();
    let package = ScriptPackage::of_project(dir.path(), None).unwrap();
    assert_eq!(package.id(), Some("@s/p@1.0.0"));
    assert!(package.declares("install") && !package.declares("prepare"));
    let bin = ("npm_package_bin_p".to_owned(), "cli.js".to_owned());
    assert_eq!(package.variables().last(), Some(&bin));
    fs::write(dir.path().join("package.json"), "{").unwrap();
    assert!(ScriptPackage::of_project(dir.path(), None).is_err());
}

#[test]
fn scripts_see_the_fields_npm_normalized() {
    let mut project = Project::new();
    let log = project.dir.path().join("log");
    let command = format!(
        "echo \"[$npm_package_bin][$npm_package_bin_p][$npm_package_config_a]\" >> '{}'",
        log.display()
    );
    let on_disk = json!({
        "name": "@s/p", "version": "1.0.0", "bin": "./cli.js", "config": {"a": "disk"},
        "scripts": {"install": command},
    });
    let entry = |extra: Value| {
        let mut entry = json!({"version": "1.0.0", "bin": {"p": "cli.js"}});
        for (field, value) in extra.as_object().unwrap() {
            entry[field] = value.clone();
        }
        let text = entry.to_string();
        let entry: LockfilePackage<'_> = serde_json::from_str(&text).unwrap();
        ScriptManifest::of_entry("@s/p", &entry, || true)
    };
    let of_packument = entry(json!({})).with_config(Some(&json!({"a": "packument"})));
    for (location, manifest, expected) in [
        ("node_modules/@s/p", Some(entry(json!({}))), "[][cli.js][]"),
        (
            "node_modules/@s/q",
            Some(entry(json!({"bin": "./cli.js"}))),
            "[][cli.js][]",
        ),
        (
            "node_modules/@s/r",
            Some(of_packument),
            "[][cli.js][packument]",
        ),
        ("packages/p", None, "[][cli.js][disk]"),
    ] {
        project.scripts.clear();
        project.package(location, on_disk.clone());
        project.scripts.push(json!({
            "location": location, "cwdRel": location, "event": "install", "manifest": manifest,
        }));
        let job = project.job(json!({"npmVersion": "11.21.3"}));
        run(&job, &RecordingHost::default()).unwrap();
        assert_eq!(project.log().last().unwrap(), expected, "{location}");
    }
}

#[test]
fn a_folder_of_commands_is_expanded_as_each_npm_does() {
    let dir = TempDir::new().unwrap();
    fs::create_dir(dir.path().join("tools")).unwrap();
    fs::write(dir.path().join("tools/run.js"), "").unwrap();
    let bins = |manifest: Value, step: Option<BinDirStep>| {
        fs::write(dir.path().join("package.json"), manifest.to_string()).unwrap();
        let package = ScriptPackage::of_project(dir.path(), step).unwrap();
        let mut variables = package.variables();
        variables.retain(|(name, _)| name.starts_with("npm_package_bin"));
        variables
    };
    let folder = || json!({"name": "p", "directories": {"bin": "./tools"}});
    let found = [(
        "npm_package_bin_run.js".to_owned(),
        "tools/run.js".to_owned(),
    )];
    assert_eq!(bins(folder(), Some(BinDirStep::Walk)), found);
    assert_eq!(bins(folder(), Some(BinDirStep::Glob)), found);
    assert_eq!(bins(folder(), None), []);
}

#[test]
fn a_link_to_the_project_runs_its_scripts_with_the_normalized_manifest() {
    let mut project = Project::new();
    let command = "echo $npm_package_bin_p >> log";
    let manifest = json!({
        "name": "@s/p", "version": "1.0.0", "bin": "./cli.js", "scripts": { "install": command },
    });
    project.package("", manifest);
    let script = json!({ "location": "node_modules/@s/p", "cwdRel": "", "event": "install" });
    project.scripts.push(script);
    run(&project.job(json!({})), &RecordingHost::default()).unwrap();
    assert_eq!(project.log(), ["cli.js"]);
}

#[test]
fn a_link_to_the_project_runs_the_scripts_from_before_the_first_one_changed_them() {
    let mut project = Project::new();
    let changed = json!({ "name": "p", "scripts": { "install": "echo changed >> log" } });
    project.package("changed", changed);
    let manifest = json!({ "name": "p", "scripts": {
        "prepare": "cp changed/package.json package.json", "install": "echo original >> log",
    }});
    project.package("", manifest);
    for event in ["prepare", "install"] {
        let script = json!({ "location": "node_modules/p", "cwdRel": "", "event": event });
        project.scripts.push(script);
    }
    let job = project.job(json!({ "rootEvents": ["install"] }));
    run(&job, &RecordingHost::default()).unwrap();
    assert_eq!(project.log(), ["original", "changed"]);
}

#[test]
fn every_script_gets_the_package_from_before_the_first_script() {
    let mut project = Project::new();
    let seen = "echo $npm_package_version $npm_package_bin_early $npm_package_bin_late >> ../log";
    let changes = "cp ../changed/package.json . && cp ../changed/package.json ../other \
                   && touch tools/late";
    let changed = json!({
        "name": "changed", "version": "2.0.0", "directories": { "bin": "tools" },
        "scripts": { "postinstall": "echo changed >> ../log" },
    });
    project.package("changed", changed);
    for name in ["own", "other"] {
        let manifest = json!({
            "name": name, "version": "1.0.0", "directories": { "bin": "tools" }, "scripts": {},
        });
        project.package(name, manifest);
        let tools = project.dir.path().join(name).join("tools");
        fs::create_dir(&tools).unwrap();
        fs::write(tools.join("early"), "").unwrap();
    }
    let workspace = json!({ "isWorkspace": true });
    let installed = json!({ "manifest": { "name": "dep", "version": "1.0.0" } });
    project.script("own", "prepare", changes, workspace.clone());
    for name in ["own", "other"] {
        project.script(name, "postinstall", seen, workspace.clone());
    }
    project.script(
        "dep",
        "prepare",
        "cp ../changed/package.json .",
        installed.clone(),
    );
    project.script("dep", "postinstall", seen, installed);
    project
        .scripts
        .sort_by_key(|script| script["event"] != "prepare");
    let job = project.job(json!({ "concurrency": 1 }));
    run(&job, &RecordingHost::default()).unwrap();
    assert_eq!(
        project.log(),
        ["1.0.0 tools/early", "1.0.0 tools/early", "1.0.0"]
    );
}

#[test]
fn the_search_path_starts_at_the_package_and_keeps_every_spelling() {
    let base = BaseEnvironment::from_variables(pairs(&[
        ("Path", "/one:/two:/one"),
        ("KEEP", "1"),
        ("PATH", "/two:/three"),
        ("npm_package_resolved", "from an outer npm"),
    ]));
    let project = Project::new();
    let job = project.job(json!({}));
    let (_dir, package) = manifest(json!({ "name": "p" }));
    let run = ScriptRun {
        package: &package,
        dir: Path::new("/w/node_modules/p"),
        event: "install",
        marks: vec![
            ("npm_package_resolved", None),
            ("npm_package_dev", Some(OsString::from("1"))),
        ],
        stdio: ScriptStdio::Piped,
        capture_output: true,
    };
    let path = "/w/node_modules/p/node_modules/.bin:/w/node_modules/node_modules/.bin:\
                /w/node_modules/.bin:/node_modules/.bin:/npm/node-gyp-bin:/one:/two:/one:/three";
    assert_eq!(
        base.for_script(&job, &run, "make"),
        pairs(&[
            ("Path", path),
            ("KEEP", "1"),
            ("PATH", path),
            ("npm_package_dev", "1"),
            ("npm_package_name", "p"),
            ("npm_package_json", "/w/node_modules/p/package.json"),
            ("npm_lifecycle_event", "install"),
            ("npm_lifecycle_script", "make"),
            ("npm_config_node_gyp", "/npm/node-gyp.js"),
        ])
    );
}

#[test]
fn non_utf8_empty_and_large_environments_reach_the_script() {
    let raw_val = OsString::from_vec(vec![b'x', 0xff, b'y']);
    let raw_path = OsString::from_vec(b"/opt/dir\xff:/bin:/usr/bin".to_vec());
    let raw_node_path = OsString::from_vec(b"/lib/\xfe".to_vec());
    let mut vars = vec![
        (OsString::from("RAW_VAR"), raw_val.clone()),
        (OsString::from("EMPTY_VAR"), OsString::new()),
        (OsString::from("Path"), raw_path.clone()),
        (OsString::from("PATH"), OsString::from("/bin:/usr/bin")),
        (OsString::from("NODE_PATH"), raw_node_path),
    ];
    for i in 0..500 {
        vars.push((
            OsString::from(format!("BULK_{i:03}")),
            OsString::from("v".repeat(120)),
        ));
    }
    let base = BaseEnvironment::from_variables(vars);
    let project = Project::new();
    let job = project.job(json!({}));
    let (_dir, package) = manifest(json!({ "name": "envpkg" }));
    let planned: PlannedScript = serde_json::from_value(json!({
        "location": "node_modules/envpkg",
        "cwdRel": "node_modules/envpkg",
        "event": "install",
        "nodePath": "node_modules",
    }))
    .unwrap();
    let run = ScriptRun {
        package: &package,
        dir: Path::new("/w/node_modules/envpkg"),
        event: "install",
        marks: base.dependency_marks(&planned, Path::new("/w")),
        stdio: ScriptStdio::Piped,
        capture_output: true,
    };
    let built = base.for_script(&job, &run, "true");
    let find = |name: &str| {
        built
            .iter()
            .find_map(|(k, v)| (k == name).then_some(v.as_bytes()))
            .unwrap()
    };
    assert_eq!(find("RAW_VAR"), raw_val.as_bytes());
    assert_eq!(find("EMPTY_VAR"), b"");
    assert!(find("PATH").windows(9).any(|w| w == b"/opt/dir\xff"));
    assert_eq!(find("PATH"), find("Path"));
    assert_eq!(find("NODE_PATH"), b"/w/node_modules:/lib/\xfe");
    assert_eq!(find("BULK_499").len(), 120);
}

#[test]
fn manifests_handle_boms_invalid_utf8_and_array_index_keys() {
    let dir = TempDir::new().unwrap();
    let mut dep = b"\xef\xbb\xbf{\"name\":\"bom\xff\",\"version\":\"1.0.0\",\"config\":{\"10\":\"ten\",\"2\":\"two\",\"a\":\"alpha\",\"2\":\"two2\"},\"scripts\":{\"install\":\"true\"}}".to_vec();
    fs::write(dir.path().join("package.json"), &dep).unwrap();
    let installed = ScriptPackage::installed(dir.path());
    assert_eq!(installed.name().as_deref(), Some("bom\u{fffd}"));
    assert_eq!(
        installed.command("install", dir.path()).as_deref(),
        Some("true")
    );
    let config_keys: Vec<_> = installed
        .variables()
        .into_iter()
        .filter(|(k, _)| k.starts_with("npm_package_config_"))
        .collect();
    assert_eq!(
        config_keys,
        vec![
            ("npm_package_config_2".to_owned(), "two2".to_owned()),
            ("npm_package_config_10".to_owned(), "ten".to_owned()),
            ("npm_package_config_a".to_owned(), "alpha".to_owned()),
        ]
    );
    dep.clear();
    let root = b"\xef\xbb\xbf{\"name\":\"r\",\"version\":\"1.0.0\",\"bin\":{\"a\":\"./a.js\",\"./0\":\"./z.js\"}}";
    fs::write(dir.path().join("package.json"), root).unwrap();
    let proj = ScriptPackage::of_project(dir.path(), None).unwrap();
    let bins: Vec<_> = proj
        .variables()
        .into_iter()
        .filter(|(k, _)| k.starts_with("npm_package_bin_"))
        .collect();
    assert_eq!(
        bins,
        vec![
            ("npm_package_bin_0".to_owned(), "z.js".to_owned()),
            ("npm_package_bin_a".to_owned(), "a.js".to_owned()),
        ]
    );
}

#[test]
fn piped_output_handles_large_partial_invalid_utf8_and_optional_drain() {
    let mut project = Project::new();
    let loud = "node -e \"const s = 'x'.repeat(65536); for (let i = 0; i < 32; i++) process.stdout.write(s);\"";
    project.script("loud-ok", "install", loud, json!({}));
    project.script(
        "loud-opt-fail",
        "install",
        &format!("{loud}; exit 2"),
        json!({ "optional": true }),
    );
    let host = RecordingHost::default();
    run(&project.job(json!({})), &host).unwrap();
    assert!(host.notices().iter().any(|n| matches!(
        n,
        LifecycleNotice::OptionalFailed { script: 1, message } if message == "command failed"
    )));

    let mut project = Project::new();
    project.script(
        "partial",
        "install",
        "node -e \"process.stdout.write(Buffer.from([0x61, 0xff, 0x62])); process.stderr.write(Buffer.from([0x63, 0xfe])); process.exit(5);\"",
        json!({}),
    );
    let host = RecordingHost::default();
    let Err(LifecycleError::Script(failure)) = run(&project.job(json!({})), &host) else {
        panic!("expected script failure");
    };
    assert_eq!(failure.code, Some(5));
    assert_eq!(failure.stdout.as_deref(), Some("a\u{fffd}b"));
    assert_eq!(failure.stderr.as_deref(), Some("c\u{fffd}"));
}

#[test]
fn a_background_child_holding_stdout_open_finishes_before_the_script_ends() {
    let mut project = Project::new();
    project.script(
        "bg",
        "install",
        "(sleep 0.15; printf 'bg') & printf 'fg'; exit 4",
        json!({}),
    );
    let host = RecordingHost::default();
    let Err(LifecycleError::Script(failure)) = run(&project.job(json!({})), &host) else {
        panic!("expected script failure");
    };
    assert_eq!(failure.code, Some(4));
    let out = failure.stdout.as_deref().unwrap_or("");
    assert!(out.contains("fg") && out.contains("bg"), "{out:?}");
}

#[test]
fn spawn_errors_distinguish_missing_and_non_executable_shells() {
    let mut project = Project::new();
    project.script("a", "install", "true", json!({}));
    let no_exec = project.dir.path().join("a/not-exec");
    fs::write(&no_exec, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&no_exec, fs::Permissions::from_mode(0o644)).unwrap();
    let subdir = project.dir.path().join("a/dir-shell");
    fs::create_dir(&subdir).unwrap();
    for (shell, expected) in [
        ("no-such-shell-npm-reflink", libc::ENOENT),
        ("./no-such-shell", libc::ENOENT),
        ("./not-exec", libc::EACCES),
        ("./dir-shell", libc::EACCES),
    ] {
        let host = RecordingHost::default();
        let Err(LifecycleError::Script(failure)) =
            run(&project.job(json!({ "scriptShell": shell })), &host)
        else {
            panic!("{shell}: expected spawn failure");
        };
        assert_eq!(failure.spawn_errno, Some(expected), "{shell}");
    }
}

#[test]
fn failing_optional_omitted_link_keeps_running_later_events() {
    let mut project = Project::new();
    let log = project.dir.path().join("events.log");
    let record = |tag: &str, exit: &str| {
        format!(
            "printf '{tag}\\n' >> '{}'{}",
            log.display(),
            if exit.is_empty() {
                String::new()
            } else {
                format!("; exit {exit}")
            }
        )
    };
    project.script(
        "opt-link",
        "install",
        &record("install", "1"),
        json!({ "optional": true, "omittedLink": true, "isWorkspace": true, "linksPass": true }),
    );
    project.script(
        "opt-link",
        "postinstall",
        &record("postinstall", ""),
        json!({ "optional": true, "omittedLink": true, "isWorkspace": true, "linksPass": true }),
    );
    let host = RecordingHost::default();
    run(&project.job(json!({})), &host).unwrap();
    assert!(
        !host
            .notices()
            .iter()
            .any(|n| matches!(n, LifecycleNotice::OptionalFailed { .. })),
        "omitted optional link failure must not emit OptionalFailed"
    );
    assert_eq!(fs::read_to_string(&log).unwrap(), "install\npostinstall\n");
}
