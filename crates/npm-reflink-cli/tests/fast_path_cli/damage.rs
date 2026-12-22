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
        let (third, answer) = sandbox.install(&[]);
        assert_eq!(answer["status"], "done", "{case}: {answer}");
        assert_eq!(installed(&third), pristine, "{case}");
    }
}
