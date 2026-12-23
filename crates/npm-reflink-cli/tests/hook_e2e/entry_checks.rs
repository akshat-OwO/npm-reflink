use std::{
    os::unix::process::CommandExt as _,
    path::PathBuf,
    process::Stdio,
    sync::mpsc,
    time::{Duration, Instant},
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

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn waiting_checks(store: &Path) -> Vec<String> {
    let out = Command::new("ps")
        .args(["-axww", "-o", "pid=,command="])
        .output()
        .unwrap();
    let store = store.canonicalize().unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.contains(" check-entries "))
        .filter(|line| line.contains(store.to_str().unwrap()))
        .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
        .collect()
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
            waiting_checks(&store).len() == 1
        });
        #[cfg(target_os = "linux")]
        wait_until("the check to let go of what npm had open", || {
            waiting_checks(&store)
                .iter()
                .all(|pid| files_held_outside(&store, pid).is_empty())
        });
        npm_reflink_testing::remove_tree(&store).unwrap();
        fs::create_dir(&store).unwrap();
        wait_until("the check to end with its store", || {
            waiting_checks(&store).is_empty()
        });
        assert_eq!(fs::read_dir(&store).unwrap().count(), 0, "store made again");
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
                    "damage": "`index.js` changed permissions",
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
                         permissions. The last install in /app used it, so run `npm ci` there"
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
