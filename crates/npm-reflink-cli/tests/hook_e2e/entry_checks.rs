use std::{
    os::unix::{fs::PermissionsExt as _, process::CommandExt as _},
    path::PathBuf,
    process::Stdio,
    sync::mpsc,
    time::Duration,
};

use super::*;

struct Setup {
    scratch: TempDir,
    store: TempDir,
    cache: TempDir,
    project: TempDir,
    hook: PathBuf,
    _registry: LocalTarballRegistry,
}

impl Setup {
    fn new() -> Self {
        let scratch = TempDir::new().unwrap();
        let cache = TempDir::new().unwrap();
        let project = TempDir::new().unwrap();
        let hook = write_isolated_hook(scratch.path());
        let registry = create_warm_fixture(project.path(), cache.path(), serde_json::Value::Null);
        Self {
            scratch,
            store: TempDir::new().unwrap(),
            cache,
            project,
            hook,
            _registry: registry,
        }
    }

    fn downloading(postinstall: &str) -> Self {
        let warmed = TempDir::new().unwrap();
        let setup = Self::new();
        let registry = create_warm_fixture(
            setup.project.path(),
            warmed.path(),
            serde_json::json!({ "postinstall": postinstall }),
        );
        Self {
            cache: TempDir::new().unwrap(),
            _registry: registry,
            ..setup
        }
    }

    fn ci(&self, args: &[&str]) -> Command {
        let mut cmd = hooked_npm_cmd(
            self.project.path(),
            self.scratch.path(),
            self.cache.path(),
            self.store.path(),
            &self.hook,
            false,
        );
        cmd.args(["ci", "--no-audit", "--no-fund"]).args(args);
        cmd
    }
}

fn holding_a_file_open(cmd: &Command, file: &Path) -> Command {
    let mut holding = Command::new("bash");
    holding
        .args(["-c", "file=$1; shift; exec \"$@\" 99<\"$file\"", "bash"])
        .arg(file)
        .arg(cmd.get_program())
        .args(cmd.get_args())
        .current_dir(cmd.get_current_dir().unwrap());
    for (name, value) in cmd.get_envs() {
        match value {
            Some(value) => holding.env(name, value),
            None => holding.env_remove(name),
        };
    }
    holding
}

#[cfg(target_os = "linux")]
fn files_held_outside(store: &Path, pid: &str) -> Vec<PathBuf> {
    let store = store.canonicalize().unwrap();
    let process = Path::new("/proc").join(pid);
    let open = fs::read_dir(process.join("fd"))
        .unwrap()
        .map(|fd| fd.unwrap().path());
    std::iter::once(process.join("cwd"))
        .chain(open)
        .filter_map(|link| fs::read_link(link).ok())
        .filter(|held| held != Path::new("/dev/null") && !held.starts_with(&store))
        .collect()
}

#[test]
fn one_check_waits_after_many_installs_and_holds_nothing_of_npms() {
    if !assert_npm_available() {
        return;
    }
    for fast_path in ["1", "0"] {
        let setup = Setup::new();
        let store = setup.store.path().to_path_buf();
        assert_ok(&setup.ci(&[]).output().unwrap(), "first npm ci");
        for _ in 0..3 {
            let child = holding_a_file_open(&setup.ci(&[]), &setup.hook)
                .env_remove(WAIT_FOR_ENTRY_CHECK_ENV)
                .env(ENTRY_CHECK_IDLE_ENV, "600000")
                .env("NPM_REFLINK_FAST_PATH", fast_path)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .process_group(0)
                .spawn()
                .unwrap();
            let group = format!("-{}", child.id());
            let (send, output) = mpsc::channel();
            std::thread::spawn(move || send.send(child.wait_with_output()));
            let out = output
                .recv_timeout(Duration::from_secs(60))
                .unwrap_or_else(|_| {
                    panic!("fast_path={fast_path}: the check holds npm's output open")
                });
            assert_ok(&out.unwrap(), "npm ci while a check waits");
            wait_until("npm's process group to end", || {
                !Command::new("kill")
                    .args(["-0", "--", &group])
                    .stderr(Stdio::null())
                    .status()
                    .unwrap()
                    .success()
            });
        }
        wait_until("one check to be left waiting", || {
            running("check-entries", &store).len() == 1
        });
        #[cfg(target_os = "linux")]
        wait_until("the check to let go of what npm had open", || {
            running("check-entries", &store)
                .iter()
                .all(|pid| files_held_outside(&store, pid).is_empty())
        });
        npm_reflink_testing::remove_tree(&store).unwrap();
        fs::create_dir(&store).unwrap();
        wait_until("the check to end with its store", || {
            running("check-entries", &store).is_empty()
        });
        assert_eq!(fs::read_dir(&store).unwrap().count(), 0, "store made again");
    }
}

const WAITING_SCRIPT: &str = "node -e \"const fs = require('node:fs'); fs.writeFileSync('ready', ''); \
    setTimeout(() => process.exit(3), 60000); setInterval(() => { \
    if (!fs.existsSync('package.json')) process.exit(3); \
    if (fs.existsSync('release')) process.exit(+fs.readFileSync('release')); }, 20)\"";

struct RunningGroup {
    leader: Option<u32>,
}

impl RunningGroup {
    fn of(leader: &std::process::Child) -> Self {
        Self {
            leader: Some(leader.id()),
        }
    }

    fn has_ended(mut self) {
        self.leader = None;
    }
}

impl Drop for RunningGroup {
    fn drop(&mut self) {
        if let Some(leader) = self.leader {
            let _ = Command::new("kill")
                .args(["-KILL", "--", &format!("-{leader}")])
                .status();
        }
    }
}

#[test]
fn a_downloading_install_is_checked_once_npm_ends_or_by_the_next_install() {
    const UNDER_TEST: &str =
        "a_downloading_install_is_checked_once_npm_ends_or_by_the_next_install";
    if !assert_npm_available() || skip_without_npm_lifecycle_api(UNDER_TEST) {
        return;
    }
    let signal = |signal: &str, pid: &str| {
        let sent = Command::new("kill")
            .args([signal, "--", pid])
            .status()
            .unwrap();
        assert!(sent.success(), "kill {signal} {pid}");
    };
    for end in ["success", "failing script", "signal to npm alone", "Ctrl-C"] {
        let setup = Setup::downloading(WAITING_SCRIPT);
        let store = setup.store.path();
        let install = |boot: &str| {
            let mut cmd = setup.ci(&[]);
            cmd.env_remove("NPM_REFLINK_PREFETCH")
                .env_remove(WAIT_FOR_ENTRY_CHECK_ENV)
                .env(ENTRY_CHECK_IDLE_ENV, "600000")
                .env("NPM_REFLINK_TEST_BOOT_ID", boot)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .process_group(0);
            cmd
        };
        let npm = install("first").spawn().unwrap();
        let group = RunningGroup::of(&npm);
        let project = setup.project.path();
        wait_until("npm to run the script", || project.join("ready").exists());
        let lists = || {
            fs::read_dir(store.join("v2/pending-checks"))
                .unwrap()
                .count()
        };
        assert_eq!(
            lists(),
            1,
            "{end}: the run lists what it used before npm goes on"
        );
        assert_eq!(
            running("check-entries", store),
            [""; 0],
            "{end}: before npm ends"
        );

        let release = |status: &str| {
            fs::write(project.join("release.part"), status).unwrap();
            fs::rename(project.join("release.part"), project.join("release")).unwrap();
        };
        match end {
            "success" => release("0"),
            "failing script" => release("1"),
            "signal to npm alone" => signal("-INT", &npm.id().to_string()),
            _ => signal("-INT", &format!("-{}", npm.id())),
        }
        let out = npm.wait_with_output().unwrap();
        group.has_ended();
        assert_eq!(
            out.status.success(),
            end == "success",
            "{end}: {}",
            stderr_str(&out)
        );
        if end != "Ctrl-C" {
            wait_until("the worker to start the check", || {
                running("check-entries", store).len() == 1
            });
            continue;
        }

        wait_until("Ctrl-C to end the worker", || {
            running("worker", setup.cache.path()).is_empty()
        });
        assert_eq!(running("check-entries", store), [""; 0], "Ctrl-C");
        assert_eq!(lists(), 1);
        let installed = project.join("node_modules/alpha-pkg/index.js");
        let pristine = fs::read(&installed).unwrap();
        for entry in store_entry_dirs(store) {
            let index = entry.join("index.js");
            if index.exists() {
                fs::set_permissions(&entry, fs::Permissions::from_mode(0o755)).unwrap();
                fs::remove_file(&index).unwrap();
                fs::write(&index, "").unwrap();
            }
        }
        release("0");
        let out = install("second").output().unwrap();
        assert_ok(&out, "npm ci after a reboot");
        assert_eq!(fs::read(&installed).unwrap(), pristine);
        wait_until("the next install to start the check", || {
            running("check-entries", store).len() == 1
        });
    }
}

#[test]
fn a_repair_warning_follows_npms_loglevel_and_never_reaches_stdout() {
    if !assert_npm_available() {
        return;
    }
    let setup = Setup::new();
    assert_ok(&setup.ci(&[]).output().unwrap(), "first npm ci");
    let cases: [(&[&str], &str, bool); 5] = [
        (&[], "1", true),
        (&["--loglevel=error"], "1", false),
        (&["--silent"], "0", false),
        (&["--loglevel=error"], "0", false),
        (&["--json"], "1", true),
    ];
    for (args, fast_path, warns) in cases {
        let case = format!("{args:?}, fast path {fast_path}");
        fs::write(
            setup.store.path().join("v2/repair-notices"),
            "{\"package\":\"alpha-pkg@1.0.0\",\"integrity\":\"sha512-x\",\
             \"damage\":\"`index.js` is missing\",\"project\":\"/app\"}\n",
        )
        .unwrap();
        let out = setup
            .ci(args)
            .env("NPM_REFLINK_FAST_PATH", fast_path)
            .output()
            .unwrap();
        assert_ok(&out, &case);
        let stderr = stderr_str(&out);
        let warnings = stderr
            .matches(
                "npm warn npm-reflink discarded a damaged Package Store copy of alpha-pkg@1.0.0",
            )
            .count();
        assert_eq!(warnings, usize::from(warns), "{case}: {stderr}");
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(!stdout.contains("damaged"), "{case}: {stdout}");
        if args.contains(&"--json") {
            serde_json::from_str::<serde_json::Value>(&stdout)
                .unwrap_or_else(|err| panic!("{case}: {err}: {stdout}"));
        }
        assert!(
            !setup.store.path().join("v2/repair-notices").exists(),
            "{case}: the notice was taken"
        );
    }
}

#[test]
fn many_repairs_make_one_warning_that_names_every_project() {
    if !assert_npm_available() {
        return;
    }
    let setup = Setup::new();
    let version_dir = setup.store.path().join("v2");
    fs::create_dir(&version_dir).unwrap();
    let one_by_one = "";
    let cases: [(usize, &str, &[&str], &str); 4] = [
        (3, "1", &["/app"], one_by_one),
        (
            4,
            "0",
            &["/app"],
            "p0@1.0.0, p1@1.0.0, p2@1.0.0 and 1 more. The last install in /app used them, \
             so run `npm ci` there. ",
        ),
        (
            2,
            "1",
            &["/app", "/other"],
            "p0@1.0.0, p1@1.0.0. Installs in /app, /other used them, so run `npm ci` in each. ",
        ),
        (
            167,
            "1",
            &["/app", "/other"],
            "p0@1.0.0, p1@1.0.0, p2@1.0.0 and 164 more. Installs in /app, /other used them, \
             so run `npm ci` in each. ",
        ),
    ];
    for (repairs, fast_path, projects, summary) in cases {
        let notices: String = projects
            .iter()
            .flat_map(|project| (0..repairs).map(move |at| (at, project)))
            .map(|(at, project)| {
                let notice = serde_json::json!({
                    "package": format!("p{at}@1.0.0"),
                    "integrity": format!("sha512-{at}"),
                    "damage": "`index.js` changed contents",
                    "project": project,
                });
                format!("{notice}\n")
            })
            .collect();
        fs::write(version_dir.join("repair-notices"), notices).unwrap();
        let out = setup
            .ci(&[])
            .env("NPM_REFLINK_FAST_PATH", fast_path)
            .output()
            .unwrap();
        assert_ok(&out, &format!("{repairs} repairs"));
        let stderr = stderr_str(&out);
        let warnings: Vec<&str> = stderr
            .lines()
            .filter_map(|line| line.strip_prefix("npm warn npm-reflink discarded "))
            .collect();
        let expected: Vec<String> = if summary.is_empty() {
            (0..repairs)
                .map(|at| {
                    format!(
                        "a damaged Package Store copy of p{at}@1.0.0: `index.js` changed \
                         contents. The last install in /app used it, so run `npm ci` there"
                    )
                })
                .collect()
        } else {
            vec![format!(
                "damaged Package Store copies of {summary}{} lists them all",
                version_dir.join("repairs").display()
            )]
        };
        assert_eq!(warnings, expected, "{repairs} repairs: {stderr}");
    }
}

#[cfg(unix)]
#[test]
fn a_script_that_changes_modes_of_a_dependencys_files_damages_nothing() {
    use std::os::unix::fs::MetadataExt as _;

    const POSTINSTALL: &str = r"const fs = require('node:fs');
const path = require('node:path');
const engine = path.dirname(require.resolve('engine/package.json'));
fs.rmSync('tool.exe', { force: true });
fs.linkSync(path.join(engine, 'engine'), 'tool.exe');
fs.chmodSync('tool.exe', 0o755);
fs.chmodSync(path.join(engine, 'helper'), 0o755);
";
    if !assert_npm_available()
        || skip_without_npm_lifecycle_api(
            "a_script_that_changes_modes_of_a_dependencys_files_damages_nothing",
        )
    {
        return;
    }
    let [scratch, cache, store] = [(); 3].map(|()| TempDir::new().unwrap());
    let hook = write_isolated_hook(scratch.path());
    let program = b"#!/bin/sh\nexit 0\n";
    let packages = [
        (
            "engine",
            build_tgz(&[
                (
                    "package.json",
                    br#"{"name":"engine","version":"1.0.0","bin":"helper"}"#,
                    0o644,
                ),
                ("engine", program, 0o755),
                ("helper", program, 0o644),
            ]),
        ),
        (
            "tool",
            build_tgz(&[
                (
                    "package.json",
                    br#"{"name":"tool","version":"1.0.0","dependencies":{"engine":"1.0.0"},"scripts":{"postinstall":"node postinstall.js"}}"#,
                    0o644,
                ),
                ("postinstall.js", POSTINSTALL.as_bytes(), 0o644),
            ]),
        ),
    ];
    for (_, (tarball, integrity)) in &packages {
        write_cacache_blob(cache.path(), integrity, tarball);
    }
    let [engine, tool] = packages.each_ref().map(|(name, (_, integrity))| {
        serde_json::json!({
            "version": "1.0.0",
            "resolved": format!("https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz"),
            "integrity": integrity.to_sri()
        })
    });
    let mut tool = tool;
    tool["dependencies"] = serde_json::json!({ "engine": "1.0.0" });
    tool["hasInstallScript"] = serde_json::json!(true);
    let root = serde_json::json!({
        "name": "app",
        "version": "1.0.0",
        "dependencies": { "tool": "1.0.0" }
    });
    let mut manifest = root.clone();
    manifest["allowScripts"] = serde_json::json!({ "tool": true });
    let lockfile = serde_json::json!({
        "name": "app",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": { "": root, "node_modules/engine": engine, "node_modules/tool": tool }
    });

    let projects = [(); 3].map(|()| TempDir::new().unwrap());
    for project in &projects {
        write_json_file(&project.path().join("package.json"), &manifest);
        write_json_file(&project.path().join("package-lock.json"), &lockfile);
        let out = hooked_npm_cmd(
            project.path(),
            scratch.path(),
            cache.path(),
            store.path(),
            &hook,
            true,
        )
        .args(["ci", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
        assert_ok(&out, "npm ci");
        let stderr = stderr_str(&out);
        assert!(stderr.contains("fast-path status=done"), "{stderr}");
        assert!(!stderr.contains("discarded"), "{stderr}");
        assert!(!store.path().join("v2/repairs").exists());
    }
    let manifest_of_engine = projects[0].path().join("node_modules/engine/package.json");
    let projects_share_files = fs::metadata(manifest_of_engine).unwrap().nlink() > 1;
    for (at, project) in projects.iter().enumerate() {
        for program in ["tool/tool.exe", "engine/engine", "engine/helper"] {
            let path = project.path().join("node_modules").join(program);
            let status = Command::new(&path).status();
            assert!(
                status.as_ref().is_ok_and(std::process::ExitStatus::success),
                "{program} in project {at}: {status:?}"
            );
        }
    }
    let helper_mode = if projects_share_files { 0o555 } else { 0o444 };
    for entry in store_entry_dirs(store.path()) {
        let mode_of = |name: &str| {
            fs::metadata(entry.join(name)).map(|meta| meta.permissions().mode() & 0o555)
        };
        if let (Ok(engine), Ok(helper)) = (mode_of("engine"), mode_of("helper")) {
            assert_eq!((engine, helper), (0o555, helper_mode));
        }
    }
}
