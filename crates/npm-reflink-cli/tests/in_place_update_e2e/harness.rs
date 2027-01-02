use std::os::unix::fs::MetadataExt as _;

use super::*;

pub(super) struct Harness {
    pub(super) tmp: TempDir,
    pub(super) registry: LocalTarballRegistry,
    pub(super) hook: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Strategy {
    Hoisted,
    Linked,
    Shallow,
}

pub(super) type Files = Vec<(String, String)>;

impl Harness {
    pub(super) fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let registry = start_registry();
        let hook = write_isolated_hook(&tmp.path().join("home"));
        Self {
            tmp,
            registry,
            hook,
        }
    }

    pub(super) fn dir(&self, name: &str) -> PathBuf {
        self.dir_for(name, Strategy::Hoisted)
    }

    pub(super) fn dir_for(&self, name: &str, strategy: Strategy) -> PathBuf {
        let dir = self.tmp.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        let mut npmrc = format!("registry={}/\n", self.registry.url(""));
        npmrc.push_str(match strategy {
            Strategy::Hoisted => "",
            Strategy::Linked => "install-strategy=linked\n",
            Strategy::Shallow => "install-strategy=shallow\n",
        });
        fs::write(dir.join(".npmrc"), npmrc).unwrap();
        dir
    }

    pub(super) fn npm(&self, dir: &Path, hooked: bool, args: &[&str]) -> Output {
        let out = self.npm_output(dir, hooked, args);
        assert!(
            out.status.success(),
            "npm {args:?} (hooked={hooked}) failed in `{}`:\nstdout:\n{}\nstderr:\n{}",
            dir.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    pub(super) fn npm_output(&self, dir: &Path, hooked: bool, args: &[&str]) -> Output {
        self.npm_cmd(dir, hooked).args(args).output().unwrap()
    }

    pub(super) fn npm_funded(&self, dir: &Path, hooked: bool, args: &[&str]) -> Output {
        let out = self
            .npm_cmd(dir, hooked)
            .env("npm_config_fund", "true")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "npm {args:?} (hooked={hooked}) failed in `{}`:\nstdout:\n{}\nstderr:\n{}",
            dir.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    pub(super) fn npm_cmd(&self, dir: &Path, hooked: bool) -> std::process::Command {
        let cache = dir.with_extension("cache");
        if hooked {
            hooked_npm_cmd(
                dir,
                self.tmp.path(),
                &cache,
                &self.tmp.path().join("store"),
                &self.hook,
                true,
            )
        } else {
            isolated_npm_cmd(dir, self.tmp.path(), &cache)
        }
    }

    pub(super) fn project_files(&self, name: &str, deps: &[(&str, &str)]) -> Files {
        self.project_files_from(name, deps, &["install", "--package-lock-only"])
    }

    pub(super) fn installed_project_files(&self, name: &str, deps: &[(&str, &str)]) -> Files {
        self.project_files_from(name, deps, &["install"])
    }

    fn project_files_from(&self, name: &str, deps: &[(&str, &str)], install: &[&str]) -> Files {
        let dir = self.dir(name);
        let manifest = json!({
            "name": "in-place",
            "version": "1.0.0",
            "dependencies": deps_json(deps),
        });
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&manifest).unwrap() + "\n",
        )
        .unwrap();
        self.npm(&dir, false, install);
        read_files(&dir, &["package.json", "package-lock.json"])
    }

    pub(super) fn workspace_files(&self, name: &str, ws_deps: &[(&str, &str)]) -> Files {
        self.workspace_files_with(name, &[("keep", "^1.0.0")], ws_deps)
    }

    pub(super) fn workspace_files_with(
        &self,
        name: &str,
        root_deps: &[(&str, &str)],
        ws_deps: &[(&str, &str)],
    ) -> Files {
        let dir = self.dir(name);
        write_workspace(&dir);
        let ws_manifest = json!({
            "name": "ws",
            "version": "1.0.0",
            "bin": { "ws-tool": "cli.js" },
            "dependencies": deps_json(ws_deps),
        });
        fs::write(
            dir.join("packages/ws/package.json"),
            serde_json::to_string_pretty(&ws_manifest).unwrap() + "\n",
        )
        .unwrap();
        let manifest = json!({
            "name": "in-place",
            "version": "1.0.0",
            "workspaces": ["packages/*"],
            "dependencies": deps_json(root_deps),
        });
        fs::write(
            dir.join("package.json"),
            serde_json::to_string_pretty(&manifest).unwrap() + "\n",
        )
        .unwrap();
        self.npm(&dir, false, &["install", "--package-lock-only"]);
        read_files(
            &dir,
            &[
                "package.json",
                "package-lock.json",
                "packages/ws/package.json",
                "packages/ws/cli.js",
            ],
        )
    }
}

fn deps_json(deps: &[(&str, &str)]) -> serde_json::Map<String, Value> {
    deps.iter()
        .map(|(name, range)| ((*name).to_owned(), json!(range)))
        .collect()
}

fn read_files(dir: &Path, rels: &[&str]) -> Files {
    rels.iter()
        .map(|rel| {
            (
                (*rel).to_owned(),
                fs::read_to_string(dir.join(rel)).unwrap(),
            )
        })
        .collect()
}

fn write_workspace(dir: &Path) {
    let ws = dir.join("packages/ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(
        ws.join("package.json"),
        serde_json::to_string_pretty(
            &json!({ "name": "ws", "version": "1.0.0", "bin": { "ws-tool": "cli.js" } }),
        )
        .unwrap(),
    )
    .unwrap();
    fs::write(
        ws.join("cli.js"),
        "#!/usr/bin/env node\nconsole.log('ws');\n",
    )
    .unwrap();
}

pub(super) const STALE_YARN_LOCK: &str = r#"# yarn lockfile v1


parent@^1.0.0:
  version "1.0.0"
  resolved "https://registry.npmjs.org/parent/-/parent-1.0.0.tgz"
"#;

pub(super) fn with_own_script(files: &Files) -> Files {
    with_own_script_in("package.json", files)
}

pub(super) fn with_own_script_in(manifest: &str, files: &Files) -> Files {
    let mut files = files.clone();
    let (_, text) = files.iter_mut().find(|(path, _)| path == manifest).unwrap();
    let mut with_script: Value = serde_json::from_str(text).unwrap();
    with_script["scripts"] = json!({ "prepare": "node -v" });
    *text = serde_json::to_string_pretty(&with_script).unwrap() + "\n";
    files
}

pub(super) fn with_prepared_workspace(files: &Files) -> Files {
    let mut files = files.clone();
    let mut manifest: Value = serde_json::from_str(&files[0].1).unwrap();
    manifest["workspaces"] = json!(["packages/*"]);
    files[0].1 = serde_json::to_string_pretty(&manifest).unwrap() + "\n";
    let workspace = json!({
        "name": "ws",
        "version": "1.0.0",
        "scripts": { "prepare": "node -e \"require('fs').appendFileSync('prepared', '1 ')\"" },
    });
    files.push(("packages/ws/package.json".to_owned(), workspace.to_string()));
    files
}

pub(super) fn yarn_lock(dir: &Path) -> String {
    fs::read_to_string(dir.join("yarn.lock")).unwrap()
}

pub(super) fn assert_yarn_lock_warning(label: &str, dir: &Path, out: &Output, kept: bool) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        stderr
            .matches("npm warn npm-reflink found yarn.lock.")
            .count(),
        usize::from(kept),
        "{label}: yarn.lock warnings:\n{stderr}"
    );
    if kept {
        assert_eq!(yarn_lock(dir), STALE_YARN_LOCK, "{label}: yarn.lock");
    }
}

pub(super) fn write_project(dir: &Path, files: &Files) {
    for (rel, contents) in files {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
}

pub(super) fn add_build_output(dir: &Path) {
    let build = dir.join("node_modules/keep/build");
    fs::create_dir_all(&build).unwrap();
    fs::write(build.join("out.txt"), "built\n").unwrap();
    fs::File::options()
        .write(true)
        .open(dir.join("node_modules/.package-lock.json"))
        .unwrap()
        .set_modified(SystemTime::now())
        .unwrap();
}

pub(super) fn assert_build_output_like_npm(label: &str, vanilla: &Path, hooked: &Path, kept: bool) {
    let read = |dir: &Path| fs::read_to_string(dir.join("node_modules/keep/build/out.txt")).ok();
    assert_eq!(
        read(hooked),
        read(vanilla),
        "{label}: build output of a kept package"
    );
    if kept {
        assert_eq!(
            read(hooked).as_deref(),
            Some("built\n"),
            "{label}: build output of a kept package"
        );
    }
}

pub(super) fn funding(out: &Output) -> Vec<String> {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.contains("looking for funding"))
        .map(str::to_owned)
        .collect()
}

pub(super) fn assert_projects_match(vanilla: &Path, hooked: &Path) {
    for tree in ["node_modules", "packages/ws/node_modules"] {
        assert_trees_match_npm(
            &snapshot_tree(&vanilla.join(tree)),
            &snapshot_tree(&hooked.join(tree)),
        );
    }
    for file in ["package.json", "package-lock.json"] {
        assert_eq!(
            fs::read_to_string(hooked.join(file)).unwrap(),
            fs::read_to_string(vanilla.join(file)).unwrap(),
            "{file} differs from vanilla npm"
        );
    }
    assert_eq!(
        fs::read_to_string(hooked.join("node_modules/.package-lock.json")).ok(),
        fs::read_to_string(vanilla.join("node_modules/.package-lock.json")).ok(),
        "node_modules/.package-lock.json differs from vanilla npm"
    );
}

pub(super) fn shared_or_read_only(dir: &Path) -> Vec<PathBuf> {
    fn add(dir: &Path, found: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let meta = fs::symlink_metadata(entry.path()).unwrap();
            if meta.is_dir() {
                add(&entry.path(), found);
            } else if meta.is_file() && (meta.nlink() > 1 || meta.mode() & 0o200 == 0) {
                found.push(entry.path());
            }
        }
    }
    let mut found = Vec::new();
    add(&dir.join("node_modules"), &mut found);
    found
}
