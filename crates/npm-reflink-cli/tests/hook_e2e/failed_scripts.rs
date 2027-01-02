use std::path::PathBuf;

use serde_json::{Map, Value, json};

use super::*;

fn registry_packages() -> Vec<Value> {
    vec![
        json!({ "name": "tool", "version": "1.0.0", "bin": { "tool": "cli.js" } }),
        json!({ "name": "tool", "version": "2.0.0", "bin": { "tool": "cli.js" } }),
        json!({ "name": "@s/real", "version": "1.0.0", "bin": { "real": "cli.js" } }),
        json!({ "name": "@t/foreign", "version": "1.0.0", "os": ["npm-reflink-nowhere"] }),
        json!({
            "name": "bad",
            "version": "1.0.0",
            "bin": { "bad": "cli.js" },
            "scripts": { "postinstall": "exit 3" },
        }),
        json!({
            "name": "badpre",
            "version": "1.0.0",
            "bin": { "badpre": "cli.js" },
            "scripts": { "preinstall": "exit 3" },
        }),
    ]
}

struct Served {
    registry: LocalTarballRegistry,
    integrities: BTreeMap<String, String>,
}

impl Served {
    fn start() -> Self {
        let mut routes = BTreeMap::new();
        let mut integrities = BTreeMap::new();
        for manifest in registry_packages() {
            let (tgz, integrity) = build_tgz(&[
                ("package.json", manifest.to_string().as_bytes(), 0o644),
                ("cli.js", b"#!/usr/bin/env node\n", 0o644),
            ]);
            let route = tarball_route(&manifest);
            integrities.insert(route.clone(), integrity.to_sri());
            routes.insert(route, tgz);
        }
        Self {
            registry: LocalTarballRegistry::start(routes),
            integrities,
        }
    }

    fn locked(&self, name: &str, version: &str) -> Value {
        let mut entry = registry_packages()
            .into_iter()
            .find(|manifest| manifest["name"] == name && manifest["version"] == version)
            .unwrap();
        let route = tarball_route(&entry);
        let fields = entry.as_object_mut().unwrap();
        fields.remove("name");
        if fields.remove("scripts").is_some() {
            fields.insert("hasInstallScript".to_owned(), json!(true));
        }
        if fields.contains_key("os") {
            fields.insert("optional".to_owned(), json!(true));
        }
        fields.insert("resolved".to_owned(), json!(self.registry.url(&route)));
        fields.insert("integrity".to_owned(), json!(self.integrities[&route]));
        entry
    }

    fn write_project(&self, dir: &Path, case: &Case) {
        let mut root = json!({
            "name": "failing",
            "version": "1.0.0",
            "workspaces": case.workspaces.iter().map(|(folder, _)| folder).collect::<Vec<_>>(),
            "allowScripts": { "bad": true, "badpre": true },
        });
        root.as_object_mut()
            .unwrap()
            .extend(case.root.as_object().unwrap().clone());
        let mut packages = Map::new();
        packages.insert(String::new(), root.clone());
        for (folder, manifest) in &case.workspaces {
            let name = manifest["name"].as_str().unwrap();
            packages.insert(
                format!("node_modules/{name}"),
                json!({ "resolved": folder, "link": true }),
            );
            packages.insert((*folder).to_owned(), manifest.clone());
            if case.missing == Some(*folder) {
                continue;
            }
            fs::create_dir_all(dir.join(folder)).unwrap();
            write_json_file(&dir.join(folder).join("package.json"), manifest);
            fs::write(dir.join(folder).join("cli.js"), "#!/usr/bin/env node\n").unwrap();
        }
        for (location, version) in case.packages {
            let (_, name) = location.rsplit_once("node_modules/").unwrap();
            packages.insert((*location).to_owned(), self.locked(name, version));
        }
        write_json_file(&dir.join("package.json"), &root);
        write_json_file(
            &dir.join("package-lock.json"),
            &json!({
                "name": "failing",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": packages,
            }),
        );
        fs::write(
            dir.join(".npmrc"),
            format!(
                "registry={}/\n{}",
                self.registry.url(""),
                if case.linked {
                    "install-strategy=linked\n"
                } else {
                    ""
                }
            ),
        )
        .unwrap();
        if case.over_a_tree {
            fs::create_dir_all(dir.join("node_modules/.cache")).unwrap();
            fs::write(dir.join("node_modules/.cache/data"), "mine").unwrap();
        }
    }
}

fn tarball_route(manifest: &Value) -> String {
    let name = manifest["name"].as_str().unwrap();
    let base = name.rsplit('/').next().unwrap();
    let version = manifest["version"].as_str().unwrap();
    format!("/{name}/-/{base}-{version}.tgz")
}

struct Case {
    label: &'static str,
    command: &'static str,
    linked: bool,
    over_a_tree: bool,
    root: Value,
    workspaces: Vec<(&'static str, Value)>,
    missing: Option<&'static str>,
    packages: &'static [(&'static str, &'static str)],
    npm_keeps: &'static [&'static str],
}

fn workspace(name: &str, more: Value) -> Value {
    let mut manifest = json!({ "name": name, "version": "1.0.0" });
    manifest
        .as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    manifest
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            label: "a dependency's postinstall",
            command: "ci",
            linked: false,
            over_a_tree: true,
            root: json!({ "dependencies": { "@s/real": "1", "bad": "1", "tool": "1" } }),
            workspaces: vec![
                (
                    "packages/w",
                    workspace("@s/w", json!({ "bin": { "w": "cli.js" } })),
                ),
                (
                    "packages/p",
                    workspace(
                        "p",
                        json!({ "bin": { "p": "cli.js" }, "dependencies": { "tool": "2" } }),
                    ),
                ),
            ],
            missing: None,
            packages: &[
                ("node_modules/@s/real", "1.0.0"),
                ("node_modules/bad", "1.0.0"),
                ("node_modules/tool", "1.0.0"),
                ("packages/p/node_modules/tool", "2.0.0"),
            ],
            npm_keeps: &[".bin/bad", ".bin/real", ".bin/tool", "p"],
        },
        Case {
            label: "a dependency's preinstall",
            command: "install",
            linked: false,
            over_a_tree: true,
            root: json!({ "dependencies": { "badpre": "1", "tool": "1" } }),
            workspaces: vec![(
                "packages/w",
                workspace("@s/w", json!({ "bin": { "w": "cli.js" } })),
            )],
            missing: None,
            packages: &[
                ("node_modules/badpre", "1.0.0"),
                ("node_modules/tool", "1.0.0"),
            ],
            npm_keeps: &[".cache/data", "@s/w"],
        },
        Case {
            label: "a workspace's prepare",
            command: "ci",
            linked: false,
            over_a_tree: true,
            root: json!({
                "dependencies": { "tool": "1" },
                "optionalDependencies": { "@t/foreign": "1" },
            }),
            workspaces: vec![
                (
                    "packages/a",
                    workspace(
                        "a",
                        json!({ "bin": { "a": "cli.js" }, "scripts": { "prepare": "exit 3" } }),
                    ),
                ),
                ("packages/b", workspace("@t/b", json!({}))),
            ],
            missing: None,
            packages: &[
                ("node_modules/@t/foreign", "1.0.0"),
                ("node_modules/tool", "1.0.0"),
            ],
            npm_keeps: &[".bin/tool", "a"],
        },
        Case {
            label: "the first ci of a project with only workspaces",
            command: "ci",
            linked: false,
            over_a_tree: false,
            root: json!({}),
            workspaces: vec![
                (
                    "packages/a",
                    workspace(
                        "a",
                        json!({ "bin": { "a": "cli.js" }, "scripts": { "postinstall": "exit 3" } }),
                    ),
                ),
                ("packages/b", workspace("b", json!({}))),
            ],
            missing: None,
            packages: &[],
            npm_keeps: &[".bin/a", "a", "b"],
        },
        Case {
            label: "a project with a missing workspace",
            command: "ci",
            linked: false,
            over_a_tree: true,
            root: json!({ "dependencies": { "bad": "1" } }),
            workspaces: vec![
                (
                    "packages/x",
                    workspace("x", json!({ "dependencies": { "tool": "1" } })),
                ),
                ("packages/y", workspace("y", json!({}))),
            ],
            missing: Some("packages/x"),
            packages: &[
                ("node_modules/bad", "1.0.0"),
                ("node_modules/tool", "1.0.0"),
            ],
            npm_keeps: &[".bin/bad", "y"],
        },
        Case {
            label: "a linked install",
            command: "ci",
            linked: true,
            over_a_tree: true,
            root: json!({ "dependencies": { "bad": "1" } }),
            workspaces: vec![
                (
                    "packages/a",
                    workspace("a", json!({ "bin": { "a": "cli.js" } })),
                ),
                (
                    "packages/b",
                    workspace(
                        "b",
                        json!({
                            "bin": { "b": "cli.js" },
                            "dependencies": { "a": "1", "tool": "2" },
                        }),
                    ),
                ),
            ],
            missing: None,
            packages: &[
                ("node_modules/bad", "1.0.0"),
                ("node_modules/tool", "2.0.0"),
            ],
            npm_keeps: &[".bin/bad", "bad"],
        },
    ]
}

#[test]
fn a_failed_script_leaves_the_links_npm_leaves() {
    if !assert_npm_available()
        || skip_without_npm_lifecycle_api("a_failed_script_leaves_the_links_npm_leaves")
    {
        return;
    }
    let served = Served::start();
    let scratch = TempDir::new().unwrap();
    let hook = write_isolated_hook(&scratch.path().join("home"));
    for (index, case) in cases().iter().enumerate() {
        if case.linked && !active_npm_supports_modern_linked_layout() {
            continue;
        }
        let label = case.label;
        let side = |name: &str| scratch.path().join(format!("{name}-{index}"));
        let [vanilla, hooked] = ["vanilla", "hooked"].map(side);
        for dir in [&vanilla, &hooked] {
            served.write_project(dir, case);
        }
        let plain = isolated_npm_cmd(&vanilla, scratch.path(), &side("vanilla-cache"))
            .arg(case.command)
            .output()
            .unwrap();
        let fast = hooked_npm_cmd(
            &hooked,
            scratch.path(),
            &side("hooked-cache"),
            &side("store"),
            &hook,
            true,
        )
        .arg(case.command)
        .output()
        .unwrap();
        let stderr = stderr_str(&fast);
        assert_eq!(
            plain.status.code(),
            Some(3),
            "{label}: {}",
            stderr_str(&plain)
        );
        assert_eq!(fast.status.code(), Some(3), "{label}: {stderr}");
        assert!(
            stderr.contains("fast-path status=done"),
            "{label}: {stderr}"
        );

        let kept = snapshot_tree(&vanilla.join("node_modules"));
        for entry in case.npm_keeps {
            assert!(kept.contains_key(*entry), "{label}: npm keeps {entry}");
        }
        let folders = case.workspaces.iter().map(|(folder, _)| *folder);
        for folder in folders.chain([""]) {
            let [npm, ours] = [&vanilla, &hooked].map(|dir| {
                let tree = dir.join(folder).join("node_modules");
                tree.exists().then(|| snapshot_tree(&tree))
            });
            assert_eq!(ours, npm, "{label}: `{folder}`\n{stderr}");
        }
        assert_eq!(
            find_reflink_leftovers(&hooked),
            Vec::<PathBuf>::new(),
            "{label}"
        );
    }
}
