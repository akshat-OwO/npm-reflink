use std::{ffi::OsString, fs, io, path::Path, sync::Mutex};

use npm_reflink_testing::TempDir;
use serde_json::{Value, json};

use super::{environment::BaseEnvironment, package::ScriptPackage, *};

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
    run_lifecycle_scripts(job, Umask::new(0o022), host)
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
        gone_after: Some(1),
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
    let (dir, package) = manifest(json!({}));
    assert_eq!(package.command("install", dir.path()), None);
}

#[test]
fn project_manifests_are_normalized_as_npm_does() {
    let dir = TempDir::new().unwrap();
    let text = "\u{feff}{\"name\":\"@s/p\",\"version\":\"1.0.0\",\"_id\":\"kept?\",\
                \"bin\":\"./cli.js\",\"scripts\":{\"install\":\"x\",\"prepare\":1}}";
    fs::write(dir.path().join("package.json"), text).unwrap();
    let package = ScriptPackage::of_project(dir.path()).unwrap();
    assert_eq!(package.id(), Some("@s/p@1.0.0"));
    assert!(package.declares("install") && !package.declares("prepare"));
    let bin = ("npm_package_bin_p".to_owned(), "cli.js".to_owned());
    assert_eq!(package.variables().last(), Some(&bin));
    fs::write(dir.path().join("package.json"), "{").unwrap();
    assert!(ScriptPackage::of_project(dir.path()).is_err());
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
            ("npm_package_dev", Some("1".to_owned())),
        ],
        stdio: ScriptStdio::Piped,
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
