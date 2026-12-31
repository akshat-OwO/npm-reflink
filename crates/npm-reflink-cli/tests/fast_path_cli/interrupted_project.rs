use npm_reflink_testing::remove_tree;
use serde_json::{Value, json};

use super::*;

pub(super) struct Pkg {
    pub(super) name: &'static str,
    pub(super) version: &'static str,
    pub(super) bin: Option<&'static str>,
}

pub(super) const fn pkg(
    name: &'static str,
    version: &'static str,
    bin: Option<&'static str>,
) -> Pkg {
    Pkg { name, version, bin }
}

pub(super) struct Generation {
    pub(super) root: &'static [(&'static str, Pkg)],
    pub(super) workspace: &'static str,
    pub(super) skipped: Option<&'static str>,
}

pub(super) const OLD: Generation = Generation {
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
    skipped: None,
};

pub(super) const NEW: Generation = Generation {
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
    skipped: Some("@skipped/pkg"),
};

pub(super) struct Fixture {
    pub(super) tmp: TempDir,
    pub(super) integrities: BTreeMap<(&'static str, &'static str), String>,
    links_the_folder: bool,
}

pub(super) fn discard_project(dir: &Path) {
    let _ = remove_tree(dir);
    let _ = remove_tree(&dir.with_extension("store"));
}

impl Fixture {
    pub(super) fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let npm_dir = tmp.path().join("lib/node_modules/npm");
        fs::create_dir_all(&npm_dir).unwrap();
        fs::write(
            npm_dir.join("package.json"),
            r#"{"name":"npm","version":"10.9.11"}"#,
        )
        .unwrap();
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
        Self {
            tmp,
            integrities,
            links_the_folder: false,
        }
    }

    pub(super) fn with_linked_folder() -> Self {
        Self {
            links_the_folder: true,
            ..Self::new()
        }
    }

    pub(super) fn dot_files(&self) -> &'static [&'static str] {
        let (in_the_root, _) = DOT_FILES.split_at(2);
        if self.links_the_folder {
            in_the_root
        } else {
            &DOT_FILES
        }
    }

    pub(super) fn write_generation(&self, dir: &Path, generation: &Generation) {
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
        let mut root = json!({
            "name": "interrupted",
            "version": "1.0.0",
            "workspaces": ["packages/*"],
            "dependencies": deps,
        });
        if self.links_the_folder {
            root.as_object_mut().unwrap().remove("workspaces");
            root["dependencies"]["ws"] = json!("file:packages/ws");
        }
        if let Some(skipped) = generation.skipped {
            root["optionalDependencies"] = json!({ skipped: "1.0.0" });
        }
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
        if let Some(skipped) = generation.skipped {
            packages.insert(
                format!("node_modules/{skipped}"),
                json!({
                    "version": "1.0.0",
                    "resolved": format!("https://registry.npmjs.org/{skipped}/-/pkg-1.0.0.tgz"),
                    "integrity": self.integrities[&("keep", "1.0.0")],
                    "optional": true,
                    "os": ["npm-reflink-nowhere"],
                }),
            );
        }
        packages.insert(
            "node_modules/ws".to_owned(),
            json!({ "resolved": "packages/ws", "link": true }),
        );
        let mut locked_folder = workspace.clone();
        if self.links_the_folder {
            locked_folder.as_object_mut().unwrap().remove("name");
        }
        packages.insert("packages/ws".to_owned(), locked_folder);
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

    pub(super) fn command(&self, dir: &Path, store: &Path, args: &[&str], fault: &str) -> Command {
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

    pub(super) fn run(&self, dir: &Path, command: &str, fault: &str) -> std::process::Output {
        let store = dir.with_extension("store");
        self.command(dir, &store, &["--command", command], fault)
            .output()
            .unwrap()
    }

    pub(super) fn install(&self, dir: &Path, command: &str) -> Value {
        let out = self.run(dir, command, "");
        assert_ok(&out, command);
        parse_single_json_stdout(&out)
    }
}

pub(super) const TREES: [&str; 2] = ["node_modules", "packages/ws/node_modules"];

pub(super) const DOT_FILES: [&str; 3] = [
    "node_modules/.cache/data",
    "node_modules/.vite/data",
    "packages/ws/node_modules/.cache/data",
];

pub(super) type Trees = Vec<BTreeMap<String, TreeEntry>>;

pub(super) fn installed(dir: &Path) -> Trees {
    TREES
        .iter()
        .map(|tree| {
            let mut entries = snapshot_tree(&dir.join(tree));
            entries.retain(|rel, _| !rel.starts_with(".cache") && !rel.starts_with(".vite"));
            entries
        })
        .collect()
}

pub(super) fn leftovers(dir: &Path) -> Vec<String> {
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

pub(super) fn partial_store_entries(store: &Path) -> Vec<String> {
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
