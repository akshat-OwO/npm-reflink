use std::{
    collections::BTreeMap,
    io::{BufRead as _, BufReader, Read as _},
    os::unix::process::ExitStatusExt as _,
    sync::mpsc,
};

use super::{
    common::{
        LocalTarballRegistry, TreeEntry, active_npm_has_lifecycle_api, assert_npm_available,
        build_tgz, detect_active_npm_runtime, isolated_npm_cmd, snapshot_tree, write_json_file,
    },
    *,
};

const FAKE_NPM: &str = r#"#!/bin/sh
case "$1" in
  --version) echo "${FAKE_VERSION:-11.0.0}"; exit ;;
  prefix) echo "${FAKE_PREFIX:-$PWD}"; exit ;;
esac
echo run >> "$FAKE_STATE/runs"
mkdir -p node_modules/pkg
echo data > node_modules/pkg/index.js
cp package-lock.json node_modules/.package-lock.json
hooked=
[ "$NPM_REFLINK" = 0 ] || hooked=yes
answer() { [ -z "$hooked" ] || echo "[npm-reflink] $1" >&2; }
eval "$FAKE_CASE"
"#;

const DONE: &str = "answer 'fast-path status=done total=1ms'; ";

const FAIL_HOOKED: &str = "[ -z \"$hooked\" ] || exit 7; ";

struct Fake {
    sandbox: Sandbox,
    project: PathBuf,
    state: PathBuf,
    before: BTreeMap<String, TreeEntry>,
}

impl Fake {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt as _;

        let sandbox = Sandbox::new();
        sandbox.ok(&["hook", "path"], &[]);
        let (project, state) = (sandbox.home.join("project"), sandbox.home.join("state"));
        for dir in [&project.join("node_modules/mine"), &state] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(project.join("node_modules/mine/index.js"), "mine").unwrap();
        fs::write(project.join("package.json"), "{}").unwrap();
        fs::write(
            project.join("package-lock.json"),
            r#"{"lockfileVersion":3,"packages":{"":{},"node_modules/pkg":{}}}"#,
        )
        .unwrap();
        let npm = sandbox.home.join("bin/npm");
        fs::create_dir_all(npm.parent().unwrap()).unwrap();
        fs::write(&npm, FAKE_NPM).unwrap();
        fs::set_permissions(&npm, fs::Permissions::from_mode(0o755)).unwrap();
        let before = snapshot_tree(&project);
        Self {
            sandbox,
            project,
            state,
            before,
        }
    }

    fn command(&self, case: &str) -> Command {
        let mut cmd = sandboxed(&self.sandbox.home, &["doctor", "--parity", "--json"], false);
        cmd.current_dir(&self.project)
            .env(
                "PATH",
                format!("{}/bin:/usr/bin:/bin", self.sandbox.home.display()),
            )
            .env("FAKE_STATE", &self.state)
            .env("FAKE_CASE", case);
        cmd
    }

    fn assert_project_untouched(&self, case: &str) {
        assert_eq!(snapshot_tree(&self.project), self.before, "{case}");
    }
}

fn parity_of(out: &Output) -> serde_json::Value {
    let report: serde_json::Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|err| panic!("{err}: {}", String::from_utf8_lossy(&out.stderr)));
    report["parity"].clone()
}

#[test]
fn parity_reports_what_differs_and_what_it_could_not_compare() {
    let edit = "[ -z \"$hooked\" ] || echo edited > node_modules/pkg/index.js";
    for (case, script, code, status, expected, runs) in [
        ("identical", DONE.to_owned(), 0, "identical", "fast-path", 2),
        (
            "contents",
            format!("{DONE}{edit}"),
            1,
            "different",
            "node_modules/pkg/index.js",
            3,
        ),
        (
            "exit code",
            format!("{DONE}[ -z \"$hooked\" ] || exit 7"),
            1,
            "different",
            "npm: exit code 0, npm-reflink: exit code 7",
            3,
        ),
        (
            "npm differs from itself",
            format!("{DONE}wc -l < \"$FAKE_STATE/runs\" > node_modules/pkg/count"),
            0,
            "identical",
            "\"notReproducedByNpm\":1",
            3,
        ),
        (
            "npm's contents vary, and npm-reflink lacks the file",
            format!(
                "{DONE}wc -l < \"$FAKE_STATE/runs\" > node_modules/pkg/count; \
                 [ -z \"$hooked\" ] || rm node_modules/pkg/count"
            ),
            1,
            "different",
            "only npm has it",
            3,
        ),
        (
            "npm is killed on the retry",
            format!(
                "{DONE}{FAIL_HOOKED}[ \"$(wc -l < \"$FAKE_STATE/runs\")\" -lt 3 ] || kill -TERM $$"
            ),
            1,
            "not-compared",
            "it ended with exit code 0, then with signal 15",
            3,
        ),
        (
            "npm fails on the retry",
            format!("{DONE}{FAIL_HOOKED}[ \"$(wc -l < \"$FAKE_STATE/runs\")\" -lt 3 ] || exit 1"),
            1,
            "not-compared",
            "it ended with exit code 0, then with exit code 1",
            3,
        ),
        (
            "same failure",
            format!("{DONE}echo 'npm error code EUSAGE' >&2; exit 1"),
            0,
            "identical",
            "\"npmExitCode\":1",
            2,
        ),
        (
            "fallback",
            "answer 'fast-path status=fallback reason=\"cache-miss\" total=1ms'".to_owned(),
            0,
            "identical",
            "\"fallbackReason\":\"cache-miss\"",
            2,
        ),
        (
            "registry failure",
            "echo 'npm error code ECONNRESET' >&2; exit 1".to_owned(),
            1,
            "not-compared",
            "ECONNRESET",
            1,
        ),
        (
            "hook leaves npm unchanged",
            "answer 'hook skip: npm 99.0.0 is untested'".to_owned(),
            1,
            "not-compared",
            "compare npm with itself: npm 99.0.0 is untested",
            2,
        ),
        (
            "hook does not load",
            String::new(),
            1,
            "not-compared",
            "the hook did not load",
            2,
        ),
    ] {
        let fake = Fake::new();
        let out = fake.command(&script).output().unwrap();
        let parity = parity_of(&out);
        assert_eq!(parity["status"], status, "{case}: {parity}");
        assert_eq!(out.status.code(), Some(code), "{case}: {parity}");
        assert!(parity.to_string().contains(expected), "{case}: {parity}");
        let ran = fs::read_to_string(fake.state.join("runs")).unwrap();
        assert_eq!(ran.lines().count(), runs, "{case}: {parity}");
        fake.assert_project_untouched(case);
    }
}

#[test]
fn parity_refuses_before_it_installs() {
    for (variable, value, expected) in [
        ("FAKE_PREFIX", None, "npm would install into"),
        (
            "FAKE_VERSION",
            Some("99.0.0"),
            "npm 99.0.0 is untested, so npm-reflink leaves it unchanged",
        ),
        (
            "FAKE_VERSION",
            Some("10.7.0"),
            "npm 10.7.0 is too old, so npm-reflink leaves it unchanged",
        ),
    ] {
        let fake = Fake::new();
        let value = value.map_or(fake.project.as_path(), Path::new);
        let out = fake.command(DONE).env(variable, value).output().unwrap();
        let parity = parity_of(&out);
        assert_eq!(parity["status"], "not-compared", "{parity}");
        let reason = parity["reason"].as_str().unwrap();
        assert!(reason.contains(expected), "{reason}");
        assert!(parity["help"].is_string(), "{parity}");
        assert_eq!(out.status.code(), Some(1), "{parity}");
        assert!(!fake.state.join("runs").exists(), "{parity}");
        fake.assert_project_untouched(expected);
    }
}

fn signal(name: &str, pid: &str) -> bool {
    Command::new("kill")
        .args([name, pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

const NPM_THAT_IGNORES_SIGNALS: &str = r#"
trap '' INT TERM
exec 3> "$FAKE_STATE/alive"
sleep 300 &
wait
"#;

fn watch_lifetime(fifo: PathBuf) -> mpsc::Receiver<&'static str> {
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let (sender, events) = mpsc::channel();
    std::thread::spawn(move || {
        let mut alive = fs::File::open(fifo).unwrap();
        let _ = sender.send("started");
        alive.read_to_end(&mut Vec::new()).unwrap();
        let _ = sender.send("ended");
    });
    events
}

#[test]
fn interrupted_twice_parity_still_stops_npm_and_removes_its_scratch_folder() {
    let limit = Duration::from_secs(60);
    for (name, number) in [("-INT", 2), ("-TERM", 15)] {
        let fake = Fake::new();
        let npm = watch_lifetime(fake.state.join("alive"));
        let mut child = fake
            .command(NPM_THAT_IGNORES_SIGNALS)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id().to_string();
        assert_eq!(npm.recv_timeout(limit), Ok("started"), "{name}");
        assert_ne!(snapshot_tree(&fake.project), fake.before, "{name}");
        assert!(signal(name, &pid), "{name}");
        let said = BufReader::new(child.stderr.take().unwrap())
            .lines()
            .map(Result::unwrap)
            .any(|line| line.contains("interrupted; stopping npm"));
        assert!(said, "{name}");
        assert!(signal(name, &pid), "{name}");

        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.signal(), Some(number), "{name}: {out:?}");
        assert!(out.stdout.is_empty(), "{name}: {out:?}");
        fake.assert_project_untouched(name);
        assert_eq!(npm.recv_timeout(limit), Ok("ended"), "{name}");
    }
}

struct DeletableStore(PathBuf);

impl Drop for DeletableStore {
    fn drop(&mut self) {
        let _ = Command::new("chmod")
            .args(["-R", "u+w"])
            .arg(&self.0)
            .status();
    }
}

fn path_without_shims(bin: &Path) -> Option<std::ffi::OsString> {
    let (node, npm_dir) = detect_active_npm_runtime()?;
    fs::create_dir_all(bin).unwrap();
    std::os::unix::fs::symlink(node, bin.join("node")).unwrap();
    std::os::unix::fs::symlink(npm_dir.join("bin/npm-cli.js"), bin.join("npm")).unwrap();
    let inherited = std::env::var_os("PATH")?;
    let dirs = std::iter::once(bin.to_path_buf()).chain(std::env::split_paths(&inherited));
    std::env::join_paths(dirs).ok()
}

#[test]
fn parity_of_a_workspace_with_real_npm_is_identical() {
    if !assert_npm_available() {
        return;
    }
    let sandbox = Sandbox::new();
    let home = &sandbox.home;
    let store = DeletableStore(home.join("store"));
    let path_var = path_without_shims(&home.join("bin")).unwrap();
    sandbox.ok(&["hook", "path"], &[]);
    let (tgz, integrity) = build_tgz(&[
        (
            "package.json",
            br#"{"name":"alpha-pkg","version":"1.0.0","bin":{"alpha":"cli.js"}}"#,
            0o644,
        ),
        ("cli.js", b"#!/usr/bin/env node\n", 0o644),
    ]);
    let path = "/alpha-pkg/-/alpha-pkg-1.0.0.tgz";
    let registry = LocalTarballRegistry::start(BTreeMap::from([(path.to_owned(), tgz)]));

    let project = home.join("project");
    let app = serde_json::json!({
        "name": "app",
        "version": "1.0.0",
        "bin": { "app": "cli.js" },
        "dependencies": { "alpha-pkg": "^1.0.0" }
    });
    write_json_file(
        &project.join("package.json"),
        &serde_json::json!({ "name": "root", "version": "1.0.0", "workspaces": ["packages/*"] }),
    );
    write_json_file(&project.join("packages/app/package.json"), &app);
    fs::write(project.join("packages/app/cli.js"), "#!/usr/bin/env node\n").unwrap();
    fs::write(
        project.join(".npmrc"),
        format!("registry={}/\ncache=.npm-cache\n", registry.url("")),
    )
    .unwrap();
    write_json_file(
        &project.join("package-lock.json"),
        &serde_json::json!({
            "name": "root",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": {
                "": { "name": "root", "version": "1.0.0", "workspaces": ["packages/*"] },
                "node_modules/alpha-pkg": {
                    "version": "1.0.0",
                    "resolved": registry.url(path),
                    "integrity": integrity.to_sri(),
                    "bin": { "alpha": "cli.js" }
                },
                "node_modules/app": { "resolved": "packages/app", "link": true },
                "packages/app": {
                    "version": "1.0.0",
                    "dependencies": { "alpha-pkg": "^1.0.0" },
                    "bin": { "app": "cli.js" }
                }
            }
        }),
    );
    fs::create_dir_all(project.join("node_modules/mine")).unwrap();
    let before = snapshot_tree(&project);

    let npm = isolated_npm_cmd(&project, home, &home.join("unused"));
    let mut cmd = Command::new(bin_path());
    cmd.args(["doctor", "--parity", "--json"])
        .current_dir(&project);
    for (key, value) in npm.get_envs() {
        match value {
            Some(value) => cmd.env(key, value),
            None => cmd.env_remove(key),
        };
    }
    let out = cmd
        .env_remove("npm_config_cache")
        .env("HOME", home)
        .env("PATH", path_var)
        .env("NPM_REFLINK_DIR", &store.0)
        .output()
        .unwrap();
    let parity = parity_of(&out);
    assert_eq!(parity["status"], "identical", "{parity}");
    assert_eq!(parity["npmExitCode"], 0, "{parity}");
    if active_npm_has_lifecycle_api() {
        assert_eq!(parity["hookPath"], "fast-path", "{parity}");
    }
    assert!(out.status.success(), "{out:?}");

    let mut after = snapshot_tree(&project);
    assert!(after.contains_key(".npm-cache/_cacache"), "{parity}");
    after.retain(|path, _| !path.starts_with(".npm-cache"));
    assert_eq!(after, before);
}
