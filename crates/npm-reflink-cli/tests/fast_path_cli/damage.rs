use std::io::Write as _;

use super::*;

const VICTIM_FILES: &[(&str, &[u8], u32)] = &[
    (
        "package.json",
        br#"{"name":"victim","version":"1.0.0"}"#,
        0o644,
    ),
    ("index.js", b"module.exports = require('./lib');\n", 0o644),
    ("lib/index.js", b"module.exports = () => 1;\n", 0o644),
    ("bin/cli.js", b"#!/usr/bin/env node\n", 0o755),
];

struct Sandbox {
    scratch: TempDir,
    store: TempDir,
    cache: TempDir,
    integrity: Integrity,
}

impl Sandbox {
    fn new() -> Self {
        let cache = TempDir::new().unwrap();
        let (tgz, integrity) = build_tgz(VICTIM_FILES);
        write_cacache_blob(cache.path(), &integrity, &tgz);
        Self {
            scratch: TempDir::new().unwrap(),
            store: TempDir::new().unwrap(),
            cache,
            integrity,
        }
    }

    fn entry(&self) -> PathBuf {
        let entries = store_entry_dirs(self.store.path());
        assert_eq!(entries.len(), 1, "{entries:?}");
        entries.into_iter().next().unwrap()
    }

    fn install(&self, extra: &[&str]) -> (TempDir, serde_json::Value) {
        let project = TempDir::new().unwrap();
        write_json_file(
            &project.path().join("package.json"),
            &serde_json::json!({
                "name": "app",
                "version": "1.0.0",
                "dependencies": { "victim": "1.0.0" }
            }),
        );
        write_json_file(
            &project.path().join("package-lock.json"),
            &serde_json::json!({
                "name": "app",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": {
                    "": {
                        "name": "app",
                        "version": "1.0.0",
                        "dependencies": { "victim": "1.0.0" }
                    },
                    "node_modules/victim": {
                        "version": "1.0.0",
                        "resolved": "https://registry.npmjs.org/victim/-/victim-1.0.0.tgz",
                        "integrity": self.integrity.to_sri()
                    }
                }
            }),
        );
        let fake_node = self.scratch.path().join("bin/node");
        let fake_npm = self.scratch.path().join("lib/node_modules/npm");
        let mut args = extra.to_vec();
        args.extend(["--command", "ci", "--", "--no-audit"]);
        let out = run_fast_path_cli(
            project.path(),
            self.store.path(),
            self.cache.path(),
            self.scratch.path(),
            Some((&fake_node, &fake_npm)),
            &args,
            false,
        );
        assert_ok(&out, "fast-path run");
        let answer = parse_single_json_stdout(&out);
        (project, answer)
    }
}

fn installed(project: &TempDir) -> BTreeMap<String, TreeEntry> {
    snapshot_tree(&project.path().join("node_modules/victim"))
}

#[cfg(unix)]
fn unlock(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    let mode = fs::symlink_metadata(path).unwrap().permissions().mode();
    fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o200)).unwrap();
}

#[cfg(unix)]
#[test]
fn a_damaged_store_entry_is_rebuilt_from_npms_cache_before_it_is_installed() {
    type Damage = fn(&Path);
    let cases: &[(&str, Damage)] = &[
        ("emptied file", |entry| {
            unlock(&entry.join("index.js"));
            fs::write(entry.join("index.js"), "").unwrap();
        }),
        ("truncated file", |entry| {
            unlock(&entry.join("lib/index.js"));
            fs::write(entry.join("lib/index.js"), "module").unwrap();
        }),
        ("edited file of the same size", |entry| {
            unlock(&entry.join("lib/index.js"));
            fs::write(entry.join("lib/index.js"), b"module.exports = () => 2;\n").unwrap();
        }),
        ("missing file", |entry| {
            unlock(entry);
            fs::remove_file(entry.join("index.js")).unwrap();
        }),
        ("missing directory", |entry| {
            unlock(entry);
            unlock(&entry.join("lib"));
            fs::remove_dir_all(entry.join("lib")).unwrap();
        }),
        ("extra file", |entry| {
            unlock(&entry.join("lib"));
            fs::write(entry.join("lib/extra.js"), "").unwrap();
        }),
        ("extra directory", |entry| {
            unlock(entry);
            fs::create_dir(entry.join("extra")).unwrap();
        }),
        ("file replaced by a symlink", |entry| {
            unlock(entry);
            fs::remove_file(entry.join("index.js")).unwrap();
            std::os::unix::fs::symlink("lib/index.js", entry.join("index.js")).unwrap();
        }),
    ];
    for (case, damage) in cases {
        let sandbox = Sandbox::new();
        let (first, _) = sandbox.install(&[]);
        let pristine = installed(&first);
        assert_eq!(pristine.len(), 6, "{case}: {pristine:?}");
        damage(&sandbox.entry());

        let (second, answer) = sandbox.install(&[]);
        assert_eq!(answer["status"], "done", "{case}: {answer}");
        assert_eq!(installed(&second), pristine, "{case}");
        assert_eq!(
            answer["repaired"][0]["package"], "victim@1.0.0",
            "{case}: {answer}"
        );
        let (third, answer) = sandbox.install(&[]);
        assert_eq!(answer["status"], "done", "{case}: {answer}");
        assert_eq!(installed(&third), pristine, "{case}");
        assert_eq!(answer.get("repaired"), None, "{case}: {answer}");
    }
}

#[cfg(unix)]
#[test]
fn an_edit_through_one_projects_node_modules_stays_in_that_project() {
    let sandbox = Sandbox::new();
    let (editor, _) = sandbox.install(&[]);
    let pristine = installed(&editor);
    let edited = editor.path().join("node_modules/victim/index.js");
    unlock(&edited);
    fs::write(&edited, "module.exports = 'edited';\n").unwrap();

    let (next, answer) = sandbox.install(&[]);
    assert_eq!(answer["status"], "done", "{answer}");
    assert_eq!(installed(&next), pristine);
    assert_eq!(
        fs::read_to_string(&edited).unwrap(),
        "module.exports = 'edited';\n"
    );
}

#[cfg(unix)]
#[test]
fn a_damaged_store_entry_npms_cache_lacks_is_asked_for_again() {
    let sandbox = Sandbox::new();
    sandbox.install(&[]);
    unlock(&sandbox.entry().join("index.js"));
    fs::write(sandbox.entry().join("index.js"), "").unwrap();
    fs::remove_dir_all(sandbox.cache.path().join("_cacache")).unwrap();

    let (project, answer) = sandbox.install(&["--prefetch"]);
    assert_eq!(answer["status"], "prefetch", "{answer}");
    assert_eq!(answer["repaired"][0]["package"], "victim@1.0.0", "{answer}");
    assert!(!project.path().join("node_modules").exists());
    assert_eq!(
        store_entry_dirs(sandbox.store.path()),
        Vec::<PathBuf>::new()
    );
}

#[cfg(unix)]
#[test]
fn a_store_without_records_keeps_the_fast_path_and_settles_afterwards() {
    use std::process::Stdio;

    let sandbox = Sandbox::new();
    let (first, _) = sandbox.install(&[]);
    let pristine = installed(&first);
    let entry = sandbox.entry();
    let record = entry.with_extension("record");
    fs::remove_file(&record).unwrap();
    unlock(&entry.join("index.js"));
    fs::write(entry.join("index.js"), "").unwrap();

    let (_, answer) = sandbox.install(&[]);
    assert_eq!(answer["status"], "done", "{answer}");
    assert_eq!(answer.get("repaired"), None, "{answer}");
    assert!(!record.exists(), "npm has not exited yet");

    let mut settle = Command::new(bin_path())
        .args(["settle-store", "--store-dir"])
        .arg(sandbox.store.path())
        .arg("--cacache-dir")
        .arg(sandbox.cache.path().join("_cacache"))
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let kind = entry
        .ancestors()
        .nth(2)
        .and_then(Path::file_name)
        .unwrap()
        .to_str()
        .unwrap();
    writeln!(
        settle.stdin.take().unwrap(),
        "{kind} {}",
        sandbox.integrity.to_sri()
    )
    .unwrap();
    assert!(settle.wait().unwrap().success());
    assert!(record.exists());

    let (after, answer) = sandbox.install(&[]);
    assert_eq!(answer["status"], "done", "{answer}");
    assert_eq!(answer.get("repaired"), None, "{answer}");
    assert_eq!(installed(&after), pristine);
}
