use std::{collections::BTreeSet, sync::Mutex};

use serde_json::{Value, json};

use super::*;

const KILLED: i32 = 86;

struct Pkg {
    name: &'static str,
    version: &'static str,
    bin: Option<&'static str>,
}

const fn pkg(name: &'static str, version: &'static str, bin: Option<&'static str>) -> Pkg {
    Pkg { name, version, bin }
}

struct Generation {
    root: &'static [(&'static str, Pkg)],
    workspace: &'static str,
}

const OLD: Generation = Generation {
    root: &[
        ("node_modules/@gone/pkg", pkg("@gone/pkg", "1.0.0", None)),
        (
            "node_modules/changer",
            pkg("changer", "1.0.0", Some("changer")),
        ),
        ("node_modules/gone", pkg("gone", "1.0.0", Some("gone"))),
        ("node_modules/keep", pkg("keep", "1.0.0", Some("keep"))),
        ("node_modules/nested", pkg("nested", "3.0.0", None)),
    ],
    workspace: "1.0.0",
};

const NEW: Generation = Generation {
    root: &[
        ("node_modules/@added/pkg", pkg("@added/pkg", "1.0.0", None)),
        (
            "node_modules/changer",
            pkg("changer", "2.0.0", Some("changer")),
        ),
        ("node_modules/keep", pkg("keep", "1.0.0", Some("keep"))),
        ("node_modules/nested", pkg("nested", "3.0.0", None)),
        ("node_modules/zeta", pkg("zeta", "1.0.0", Some("keep"))),
    ],
    workspace: "2.0.0",
};

struct Fixture {
    tmp: TempDir,
    integrities: BTreeMap<(&'static str, &'static str), String>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        discard(self.tmp.path());
    }
}

fn discard(dir: &Path) {
    fn make_writable(dir: &Path) {
        use std::os::unix::fs::PermissionsExt as _;

        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                make_writable(&entry.path());
            }
        }
    }
    make_writable(dir);
    let _ = fs::remove_dir_all(dir);
}

fn discard_project(dir: &Path) {
    discard(dir);
    discard(&dir.with_extension("store"));
}

impl Fixture {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let mut integrities = BTreeMap::new();
        let nested = [pkg("nested", "1.0.0", None), pkg("nested", "2.0.0", None)];
        for package in OLD
            .root
            .iter()
            .chain(NEW.root)
            .map(|(_, p)| p)
            .chain(&nested)
        {
            let mut manifest = json!({ "name": package.name, "version": package.version });
            if let Some(bin) = package.bin {
                manifest["bin"] = json!({ bin: "cli.js" });
            }
            let index = format!("module.exports = '{}@{}';\n", package.name, package.version);
            let (tgz, integrity) = build_tgz(&[
                ("package.json", manifest.to_string().as_bytes(), 0o644),
                ("index.js", index.as_bytes(), 0o644),
                ("cli.js", b"#!/usr/bin/env node\n", 0o644),
            ]);
            write_cacache_blob(&tmp.path().join("cache"), &integrity, &tgz);
            integrities.insert((package.name, package.version), integrity.to_sri());
        }
        Self { tmp, integrities }
    }

    fn write_generation(&self, dir: &Path, generation: &Generation) {
        let locked = |package: &Pkg| {
            let base = package.name.rsplit('/').next().unwrap();
            let mut entry = json!({
                "version": package.version,
                "resolved": format!(
                    "https://registry.npmjs.org/{}/-/{base}-{}.tgz",
                    package.name, package.version
                ),
                "integrity": self.integrities[&(package.name, package.version)],
            });
            if let Some(bin) = package.bin {
                entry["bin"] = json!({ bin: "cli.js" });
            }
            entry
        };
        let deps: BTreeMap<&str, &str> = generation
            .root
            .iter()
            .map(|(_, package)| (package.name, package.version))
            .collect();
        let root = json!({
            "name": "interrupted",
            "version": "1.0.0",
            "workspaces": ["packages/*"],
            "dependencies": deps,
        });
        let workspace = json!({
            "name": "ws",
            "version": "1.0.0",
            "dependencies": { "nested": generation.workspace },
        });
        let mut packages = serde_json::Map::new();
        packages.insert(String::new(), root.clone());
        for (location, package) in generation.root {
            packages.insert((*location).to_owned(), locked(package));
        }
        packages.insert(
            "node_modules/ws".to_owned(),
            json!({ "resolved": "packages/ws", "link": true }),
        );
        packages.insert("packages/ws".to_owned(), workspace.clone());
        packages.insert(
            "packages/ws/node_modules/nested".to_owned(),
            locked(&pkg("nested", generation.workspace, None)),
        );
        write_json_file(&dir.join("package.json"), &root);
        write_json_file(&dir.join("packages/ws/package.json"), &workspace);
        write_json_file(
            &dir.join("package-lock.json"),
            &json!({
                "name": "interrupted",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": packages,
            }),
        );
    }

    fn command(&self, dir: &Path, store: &Path, args: &[&str], fault: &str) -> Command {
        let mut cmd = fast_path_cli_cmd(
            dir,
            store,
            &self.tmp.path().join("cache"),
            self.tmp.path(),
            Some((
                &self.tmp.path().join("bin/node"),
                &self.tmp.path().join("lib/node_modules/npm"),
            )),
            args,
            true,
        );
        cmd.env("HOME", self.tmp.path())
            .env("NPM_REFLINK_TEST_FAULT", fault);
        cmd
    }

    fn run(&self, dir: &Path, command: &str, fault: &str) -> std::process::Output {
        let store = dir.with_extension("store");
        self.command(dir, &store, &["--command", command], fault)
            .output()
            .unwrap()
    }

    fn install(&self, dir: &Path, command: &str) -> Value {
        let out = self.run(dir, command, "");
        assert_ok(&out, command);
        parse_single_json_stdout(&out)
    }
}

const TREES: [&str; 2] = ["node_modules", "packages/ws/node_modules"];

const DOT_FILES: [&str; 3] = [
    "node_modules/.cache/data",
    "node_modules/.vite/data",
    "packages/ws/node_modules/.cache/data",
];

type Trees = Vec<BTreeMap<String, TreeEntry>>;

fn installed(dir: &Path) -> Trees {
    TREES
        .iter()
        .map(|tree| {
            let mut entries = snapshot_tree(&dir.join(tree));
            entries.retain(|rel, _| !rel.starts_with(".cache") && !rel.starts_with(".vite"));
            entries
        })
        .collect()
}

fn leftovers(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let rel = entry.path().strip_prefix(root).unwrap().to_path_buf();
            if entry
                .file_name()
                .to_string_lossy()
                .contains(".npm-reflink-")
            {
                out.push(rel.to_string_lossy().into_owned());
            } else if entry.file_type().unwrap().is_dir() {
                walk(root, &entry.path(), out);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

fn partial_store_entries(store: &Path) -> Vec<String> {
    let mut staged = Vec::new();
    for shard in fs::read_dir(store.join("v2/packages"))
        .into_iter()
        .flatten()
    {
        for entry in fs::read_dir(shard.unwrap().path()).unwrap() {
            let path = entry.unwrap().path();
            if path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".tmp-")
            {
                staged.push(path.display().to_string());
            }
        }
    }
    store_entry_dirs(store)
        .iter()
        .filter(|entry| {
            ["package.json", "index.js", "cli.js"]
                .iter()
                .any(|file| !entry.join(file).is_file())
        })
        .map(|entry| entry.display().to_string())
        .chain(staged)
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Start {
    OldTree,
    LargeOldTree,
    DotEntriesOnly,
}

struct Scenario {
    label: &'static str,
    start: Start,
    command: &'static str,
    given: &'static str,
}

fn prepare(f: &Fixture, dir: &Path, scenario: &Scenario) {
    fs::create_dir_all(dir).unwrap();
    f.write_generation(dir, &OLD);
    if scenario.start != Start::DotEntriesOnly {
        assert_eq!(f.install(dir, "ci")["status"], "done");
    }
    f.write_generation(dir, &NEW);
    for file in DOT_FILES {
        fs::create_dir_all(dir.join(file).parent().unwrap()).unwrap();
        fs::write(dir.join(file), file).unwrap();
    }
    if scenario.start == Start::LargeOldTree {
        for stray in 0..16 {
            fs::create_dir(dir.join(format!("node_modules/stray-{stray}"))).unwrap();
        }
    }
    if scenario.start != Start::DotEntriesOnly {
        fs::File::open(dir.join("node_modules/.package-lock.json"))
            .unwrap()
            .set_modified(SystemTime::now())
            .unwrap();
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[derive(Clone)]
struct Hit {
    outcome: String,
    at: String,
}

fn trace(f: &Fixture, dir: &Path, scenario: &Scenario) -> Vec<Hit> {
    prepare(f, dir, scenario);
    let out = f.run(dir, scenario.command, &format!("trace,{}", scenario.given));
    let stderr = stderr_str(&out);
    let fails = scenario.given.contains("=ENOSPC");
    assert_eq!(
        out.status.success(),
        !fails,
        "{}:\n{stderr}",
        scenario.label
    );
    let lines: Vec<&str> = stderr
        .lines()
        .filter_map(|line| line.strip_prefix("[npm-reflink] test fault: "))
        .collect();
    let first = lines
        .iter()
        .position(|line| line.starts_with("injected "))
        .map_or(0, |at| at + 1);
    lines[first..]
        .iter()
        .map(|line| {
            let (outcome, at) = line.split_once(' ').unwrap();
            Hit {
                outcome: outcome.to_owned(),
                at: at.to_owned(),
            }
        })
        .collect()
}

const UNTRUSTED: [&str; 4] = [
    "in-place update: nothing to change, but the tree isn't up to date",
    "in-place update: node_modules is not a folder",
    "in-place update: node_modules has no Hidden Lockfile",
    "in-place update: node_modules doesn't match its Hidden Lockfile",
];

fn check_next_install(f: &Fixture, dir: &Path, scenario: &Scenario, expected: &[Trees]) -> String {
    let out = f.run(dir, "install", "");
    let stderr = stderr_str(&out);
    if !out.status.success() {
        return format!("the next install failed:\n{stderr}");
    }
    let answer = parse_single_json_stdout(&out);
    let mut problems = Vec::new();
    match answer["status"].as_str().unwrap() {
        "done" | "noop" => {
            if !expected.contains(&installed(dir)) {
                problems.push(format!("{} left a wrong tree", answer["status"]));
            }
        }
        _ => {
            if !UNTRUSTED.iter().any(|why| stderr.contains(why)) {
                problems.push(format!("the mixed tree went unnoticed:\n{stderr}"));
            }
        }
    }
    let left = leftovers(dir);
    if !left.is_empty() {
        problems.push(format!("{} left {left:?}", answer["status"]));
    }
    if scenario.command == "install" {
        for file in DOT_FILES {
            if fs::read_to_string(dir.join(file)).ok().as_deref() != Some(file) {
                problems.push(format!("{} lost {file}", answer["status"]));
            }
        }
    }
    problems.join("; ")
}

fn check_next_ci(f: &Fixture, dir: &Path, expected: &[Trees]) -> String {
    let out = f.run(dir, "ci", "");
    if !out.status.success() {
        return format!("the next ci failed:\n{}", stderr_str(&out));
    }
    let mut problems = Vec::new();
    let status = &parse_single_json_stdout(&out)["status"];
    if *status != "done" || !expected.contains(&installed(dir)) {
        problems.push(format!("ci status {status} left a wrong tree"));
    }
    let left = leftovers(dir);
    if !left.is_empty() {
        problems.push(format!("ci left {left:?}"));
    }
    problems.join("; ")
}

const SCENARIOS: &[Scenario] = &[
    Scenario {
        label: "ci over a large tree",
        start: Start::LargeOldTree,
        command: "ci",
        given: "",
    },
    Scenario {
        label: "ci",
        start: Start::OldTree,
        command: "ci",
        given: "",
    },
    Scenario {
        label: "ci without exchange",
        start: Start::OldTree,
        command: "ci",
        given: "no-exchange",
    },
    Scenario {
        label: "install",
        start: Start::DotEntriesOnly,
        command: "install",
        given: "",
    },
    Scenario {
        label: "install without exchange",
        start: Start::DotEntriesOnly,
        command: "install",
        given: "no-exchange",
    },
    Scenario {
        label: "in place",
        start: Start::OldTree,
        command: "install",
        given: "",
    },
    Scenario {
        label: "in place without exchange",
        start: Start::OldTree,
        command: "install",
        given: "no-exchange",
    },
    Scenario {
        label: "rollback of ci",
        start: Start::OldTree,
        command: "ci",
        given: "tree-exchanged@2=ENOSPC",
    },
    Scenario {
        label: "rollback of install",
        start: Start::DotEntriesOnly,
        command: "install",
        given: "dot-entry-moved@3=ENOSPC",
    },
    Scenario {
        label: "rollback of install without exchange",
        start: Start::DotEntriesOnly,
        command: "install",
        given: "no-exchange,dot-entry-moved@3=ENOSPC",
    },
    Scenario {
        label: "rollback in place",
        start: Start::OldTree,
        command: "install",
        given: "in-place-hidden-lockfile=ENOSPC",
    },
    Scenario {
        label: "rollback in place without exchange",
        start: Start::OldTree,
        command: "install",
        given: "no-exchange,in-place-hidden-lockfile=ENOSPC",
    },
];

fn for_each_case<T: Sync>(cases: &[T], run: impl Fn(usize, &T) -> Option<String> + Sync) {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let failures = Mutex::new(Vec::new());
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 8));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(case) = cases.get(at) else {
                        break;
                    };
                    if let Some(failure) = run(at, case) {
                        failures.lock().unwrap().push((at, failure));
                    }
                }
            });
        }
    });
    let mut failures = failures.into_inner().unwrap();
    failures.sort();
    let report: Vec<String> = failures.into_iter().map(|(_, text)| text).collect();
    assert!(
        report.is_empty(),
        "{} of {} cases failed:\n{}",
        report.len(),
        cases.len(),
        report.join("\n")
    );
}

const STEPS: [&str; 30] = [
    "bin-link-staged",
    "bin-linked",
    "dot-entry-moved",
    "dot-entry-restored",
    "hidden-lockfile-written",
    "in-place-bin-aside",
    "in-place-bin-retired",
    "in-place-bins-linked",
    "in-place-committed",
    "in-place-hidden-lockfile",
    "in-place-package-beside",
    "in-place-removed",
    "ingest-finalized",
    "ingest-staged",
    "old-tree-parked",
    "old-tree-removed",
    "old-trees-discarded",
    "package-materialized",
    "rollback-aside",
    "rollback-exchanged",
    "rollback-put-back",
    "rollback-restored",
    "rollback-withdrawn",
    "staging-created",
    "swap-aside",
    "swap-placed",
    "tree-exchanged",
    "tree-placed",
    "tree-published",
    "workspaces-published",
];

fn expected_trees(f: &Fixture) -> [Trees; 2] {
    let fresh = f.tmp.path().join("fresh");
    f.write_generation(&fresh, &NEW);
    assert_eq!(f.install(&fresh, "ci")["status"], "done");
    let updated = f.tmp.path().join("updated");
    f.write_generation(&updated, &OLD);
    f.install(&updated, "ci");
    f.write_generation(&updated, &NEW);
    assert_eq!(f.install(&updated, "install")["status"], "done");
    [installed(&fresh), installed(&updated)]
}

#[test]
fn an_install_killed_at_any_step_is_repaired_by_the_next_one() {
    if !cfg!(debug_assertions) {
        return;
    }
    let f = Fixture::new();
    let expected = expected_trees(&f);

    let mut cases = Vec::new();
    let mut seen = BTreeSet::new();
    for (index, scenario) in SCENARIOS.iter().enumerate() {
        let hits = trace(&f, &f.tmp.path().join(format!("trace-{index}")), scenario);
        assert!(!hits.is_empty(), "{}: no step was traced", scenario.label);
        for hit in hits.into_iter().filter(|hit| hit.outcome != "failed") {
            seen.insert(hit.at.split('@').next().unwrap().to_owned());
            for next in ["install", "ci"] {
                cases.push((scenario, hit.at.clone(), next));
            }
        }
    }
    assert_eq!(seen, STEPS.iter().map(|step| (*step).to_owned()).collect());
    for_each_case(&cases, |index, (scenario, at, next)| {
        let dir = f.tmp.path().join(format!("killed-{index}"));
        prepare(&f, &dir, scenario);
        let out = f.run(&dir, scenario.command, &format!("{},{at}", scenario.given));
        let label = format!("{} killed at {at}, then {next}", scenario.label);
        if out.status.code() != Some(KILLED) {
            return Some(format!("{label}: not killed: {}", stderr_str(&out)));
        }
        let problems = if *next == "install" {
            check_next_install(&f, &dir, scenario, &expected)
        } else {
            check_next_ci(&f, &dir, &expected)
        };
        discard_project(&dir);
        (!problems.is_empty()).then(|| format!("{label}: {problems}"))
    });
}

#[test]
fn a_disk_that_fills_at_any_step_keeps_the_old_tree_and_the_store_whole() {
    if !cfg!(debug_assertions) {
        return;
    }
    let f = Fixture::new();
    let expected = expected_trees(&f);
    let mut cases = Vec::new();
    for (index, scenario) in SCENARIOS.iter().enumerate() {
        let hits = trace(&f, &f.tmp.path().join(format!("trace-{index}")), scenario);
        for hit in hits.into_iter().filter(|hit| hit.outcome == "done") {
            cases.push((scenario, hit.at));
        }
    }
    for_each_case(&cases, |index, (scenario, at)| {
        let dir = f.tmp.path().join(format!("full-{index}"));
        prepare(&f, &dir, scenario);
        let before = installed(&dir);
        let out = f.run(
            &dir,
            scenario.command,
            &format!("trace,{},{at}=ENOSPC", scenario.given),
        );
        let label = format!("{} with a full disk at {at}", scenario.label);
        let mut problems = Vec::new();
        let stderr = stderr_str(&out);
        if !stderr.contains(&format!("test fault: injected {at}\n")) {
            problems.push("the injected fault never fired".to_owned());
        }
        if stderr.contains("os error 28") {
            problems.push(format!("the real disk is full:\n{stderr}"));
        }
        let failed_twice = scenario.given.contains("=ENOSPC");
        if !failed_twice {
            let after = installed(&dir);
            if out.status.success() && !expected.contains(&after) {
                problems.push("reported success over a wrong tree".to_owned());
            }
            if !out.status.success() && after != before {
                problems.push("failed without putting the old tree back".to_owned());
            }
            if !out.status.success() && !out.stdout.is_empty() {
                problems.push("failed with an answer".to_owned());
            }
            let left = leftovers(&dir);
            if !left.is_empty() {
                problems.push(format!("left {left:?}"));
            }
        }
        let partial = partial_store_entries(&dir.with_extension("store"));
        if !partial.is_empty() {
            problems.push(format!("left {partial:?} in the store"));
        }
        let next = check_next_install(&f, &dir, scenario, &expected);
        if !next.is_empty() {
            problems.push(format!("then install: {next}"));
        }
        discard_project(&dir);
        (!problems.is_empty()).then(|| format!("{label}: {}", problems.join("; ")))
    });
}

#[test]
fn a_script_rollback_killed_at_any_step_is_repaired_by_the_next_install() {
    use std::{io::Write as _, process::Stdio};

    if !cfg!(debug_assertions) {
        return;
    }
    let f = Fixture::new();
    let expected = expected_trees(&f);
    let roll_back = |dir: &Path, scenario: &Scenario, fault: &str| {
        prepare(&f, dir, scenario);
        let published = f.install(dir, scenario.command)["publishedTrees"].to_string();
        let mut child = Command::new(bin_path())
            .args([
                "rollback-publication",
                "--command",
                scenario.command,
                "--cwd",
            ])
            .arg(dir)
            .env("NPM_REFLINK_TEST_FAULT", fault)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(published.as_bytes()).unwrap();
        drop(stdin);
        child.wait_with_output().unwrap()
    };
    let mut cases = Vec::new();
    for (index, scenario) in SCENARIOS[1..5].iter().enumerate() {
        let dir = f.tmp.path().join(format!("trace-{index}"));
        let out = roll_back(&dir, scenario, &format!("trace,{}", scenario.given));
        assert_ok(&out, scenario.label);
        assert_eq!(parse_single_json_stdout(&out)["rolledBack"], true);
        let stderr = stderr_str(&out);
        let steps: Vec<&str> = stderr
            .lines()
            .filter_map(|line| line.strip_prefix("[npm-reflink] test fault: "))
            .filter_map(|line| line.strip_prefix("done ").or(line.strip_prefix("passed ")))
            .collect();
        for step in ["rollback-lockfile-removed@1", "old-tree-removed@1"] {
            assert!(steps.contains(&step), "{steps:?}");
        }
        for at in steps {
            for action in ["", "=ENOSPC"] {
                cases.push((scenario, format!("{at}{action}")));
            }
        }
    }
    for_each_case(&cases, |index, (scenario, fault)| {
        let dir = f.tmp.path().join(format!("rolled-back-{index}"));
        roll_back(&dir, scenario, &format!("{},{fault}", scenario.given));
        let problems = check_next_install(&f, &dir, scenario, &expected);
        discard_project(&dir);
        (!problems.is_empty())
            .then(|| format!("rollback of {} at {fault}: {problems}", scenario.label))
    });
}

#[test]
fn a_worker_killed_while_it_places_a_package_leaves_nothing_npm_trusts() {
    use std::{io::Write as _, process::Stdio};

    if !cfg!(debug_assertions) {
        return;
    }
    let f = Fixture::new();
    let integrity = &f.integrities[&("keep", "1.0.0")];
    let extract = |dir: &Path, fault: &str| {
        let dest = dir.join("node_modules/keep");
        f.write_generation(dir, &NEW);
        fs::create_dir_all(dest.join("node_modules/nested")).unwrap();
        let mut worker = Command::new(bin_path())
            .arg("worker")
            .env("HOME", f.tmp.path())
            .env("NPM_REFLINK_DIR", dir.with_extension("store"))
            .env("npm_config_cache", f.tmp.path().join("cache"))
            .env("NPM_REFLINK_TEST_FAULT", fault)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = worker.stdin.take().unwrap();
        let request = json!({ "id": 1, "op": "extract", "integrity": integrity, "dest": dest });
        writeln!(stdin, "{request}").unwrap();
        drop(stdin);
        worker.wait_with_output().unwrap()
    };
    let steps = [
        "extract-staged@1",
        "extract-entry-moved@1",
        "extract-entry-moved@2",
        "extract-entry-moved@3",
    ];
    for (index, step) in steps.iter().enumerate() {
        let dir = f.tmp.path().join(format!("worker-{index}"));
        let out = extract(&dir, step);
        assert_eq!(
            out.status.code(),
            Some(KILLED),
            "{step}:\n{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            stderr_str(&out)
        );
        let keep = dir.join("node_modules/keep");
        if keep.join("package.json").exists() {
            assert!(
                keep.join("index.js").exists() && keep.join("cli.js").exists(),
                "{step}: npm would take the partial package for a whole one"
            );
        }
        assert_ok(&f.run(&dir, "install", ""), step);
        assert_eq!(leftovers(&dir), Vec::<String>::new(), "{step}");
    }
}
