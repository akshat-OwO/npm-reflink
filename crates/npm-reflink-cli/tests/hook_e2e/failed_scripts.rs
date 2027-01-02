use std::{
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

use serde_json::{Map, Value, json};

use super::*;

const FAIL_IF_ASKED: &str =
    "mkdir -p \"$INIT_CWD/node_modules/.made\"; if [ -e \"$INIT_CWD/fails\" ]; then exit 3; fi";

const CHANGE_NODE_MODULES: &str =
    ". \"$INIT_CWD/change.sh\"; if [ -e \"$INIT_CWD/fails\" ]; then exit 3; fi";
const BY_NPM: &str = "status=fallback reason=\"existing-tree: node_modules holds files or links that npm keeps when a script fails\"";
const LINK_TO_THE_OTHER_PROJECT: &str =
    "rm -rf .bin @s && ln -s ../other/.bin .bin && ln -s ../other/@s @s";
const CHANGE_OLD_LINKS: &str = "rm -rf .bin/gone .bin/real .bin/tool a b c old @gone
mkdir .bin/tool old && touch .bin/tool/mine old/mine
ln -s ../mine b && ln -s ../mine/cli.js .bin/mine";
const MAKE_COMMANDS: &str = "mkdir -p .bin
ln -sf ../tool/other.js .bin/tool && ln -sf ../@s/real/./cli.js .bin/real
ln -s ../tool/cli.js .bin/custom && ln -s ../@s/real/cli.js .bin/scoped
ln -s ../c/tools/run .bin/run
rm -r @s && mkdir @s";
const MAKE_FILES_ONCE: &str = "[ -e .ran ] || { mkdir made; touch .ran made/file mine; }";
const OLD_LINKS: &[(&str, &str)] = &[
    (".bin/gone", "../gone/cli.js"),
    (".bin/kept", "../gone/cli.js"),
    (".bin/real", "../gone/cli.js"),
    (".bin/tool", "../gone/cli.js"),
    ("@gone/old", "../../packages/a"),
    ("@s/old", "../../packages/a"),
    ("a", "../packages/a"),
    ("b", "../packages/b"),
    ("old", "../packages/a"),
    ("tool", "../other"),
];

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
            "scripts": { "postinstall": FAIL_IF_ASKED },
        }),
        json!({
            "name": "badpre",
            "version": "1.0.0",
            "bin": { "badpre": "cli.js" },
            "scripts": { "preinstall": FAIL_IF_ASKED },
        }),
        json!({
            "name": "changepre",
            "version": "1.0.0",
            "scripts": { "preinstall": CHANGE_NODE_MODULES },
        }),
        json!({
            "name": "changepost",
            "version": "1.0.0",
            "scripts": { "postinstall": CHANGE_NODE_MODULES },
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
            "allowScripts": { "bad": true, "badpre": true, "changepre": true, "changepost": true },
        });
        root.as_object_mut()
            .unwrap()
            .extend(case.root.as_object().unwrap().clone());
        let mut packages = Map::new();
        packages.insert(String::new(), as_npm_saves(&root, ""));
        for (folder, manifest) in &case.workspaces {
            let name = manifest["name"].as_str().unwrap();
            packages.insert(
                format!("node_modules/{name}"),
                json!({ "resolved": folder, "link": true }),
            );
            let mut locked = as_npm_saves(manifest, folder);
            if case.stale_bin == Some(*folder) {
                locked["bin"] = json!({ "stale": "cli.js" });
            }
            packages.insert((*folder).to_owned(), locked);
            if case.missing == Some(*folder) {
                continue;
            }
            fs::create_dir_all(dir.join(folder)).unwrap();
            write_json_file(&dir.join(folder).join("package.json"), manifest);
            fs::create_dir(dir.join(folder).join("tools")).unwrap();
            for command in ["cli.js", "tools/run"] {
                fs::write(dir.join(folder).join(command), "#!/usr/bin/env node\n").unwrap();
            }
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
        write_the_other_project(&dir.join("other"));
        let change = format!("cd \"$INIT_CWD/node_modules\"\n{}\n", case.change);
        fs::write(dir.join("change.sh"), change).unwrap();
        for (link, target) in case.links_before {
            let link = dir.join("node_modules").join(link);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(target, link).unwrap();
        }
    }
}

fn write_the_other_project(dir: &Path) {
    fs::create_dir_all(dir.join(".bin")).unwrap();
    fs::create_dir_all(dir.join("@s/real")).unwrap();
    write_json_file(
        &dir.join("package.json"),
        &json!({ "name": "other", "version": "1.0.0", "bin": { "tool": "cli.js" } }),
    );
    for file in ["cli.js", "@s/real/package.json"] {
        fs::write(dir.join(file), "{}").unwrap();
    }
    for bin in ["real", "tool"] {
        symlink(format!("../{bin}/cli.js"), dir.join(".bin").join(bin)).unwrap();
    }
}

fn as_npm_saves(manifest: &Value, folder: &str) -> Value {
    let mut entry = manifest.clone();
    let fields = entry.as_object_mut().unwrap();
    fields.remove("allowScripts");
    if let Some(scripts) = fields.remove("scripts")
        && scripts.get("postinstall").is_some()
    {
        fields.insert("hasInstallScript".to_owned(), json!(true));
    }
    if folder.rsplit_once('/').map(|(_, base)| base) == manifest["name"].as_str() {
        fields.remove("name");
    }
    entry
}

fn tarball_route(manifest: &Value) -> String {
    let name = manifest["name"].as_str().unwrap();
    let base = name.rsplit('/').next().unwrap();
    let version = manifest["version"].as_str().unwrap();
    format!("/{name}/-/{base}-{version}.tgz")
}

#[derive(Default)]
struct Case {
    label: &'static str,
    command: &'static str,
    linked: bool,
    over_a_tree: bool,
    links_before: &'static [(&'static str, &'static str)],
    change: &'static str,
    later_exit_codes: &'static [i32],
    npm_installs_from: Option<usize>,
    root: Value,
    workspaces: Vec<(&'static str, Value)>,
    missing: Option<&'static str>,
    stale_bin: Option<&'static str>,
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
            over_a_tree: true,
            later_exit_codes: &[3, 0],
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
            packages: &[
                ("node_modules/@s/real", "1.0.0"),
                ("node_modules/bad", "1.0.0"),
                ("node_modules/tool", "1.0.0"),
                ("packages/p/node_modules/tool", "2.0.0"),
            ],
            npm_keeps: &[".bin/bad", ".bin/real", ".bin/tool", "p"],
            ..Case::default()
        },
        Case {
            label: "a dependency's preinstall",
            command: "install",
            over_a_tree: true,
            later_exit_codes: &[3, 0],
            root: json!({ "dependencies": { "badpre": "1", "tool": "1" } }),
            workspaces: vec![(
                "packages/w",
                workspace("@s/w", json!({ "bin": { "w": "cli.js" } })),
            )],
            packages: &[
                ("node_modules/badpre", "1.0.0"),
                ("node_modules/tool", "1.0.0"),
            ],
            npm_keeps: &[".cache/data", "@s/w"],
            ..Case::default()
        },
        Case {
            label: "a workspace's prepare",
            command: "ci",
            over_a_tree: true,
            later_exit_codes: &[3, 0],
            root: json!({
                "dependencies": { "tool": "1" },
                "optionalDependencies": { "@t/foreign": "1" },
            }),
            workspaces: vec![
                (
                    "packages/a",
                    workspace(
                        "a",
                        json!({ "bin": { "a": "cli.js" }, "scripts": { "prepare": FAIL_IF_ASKED } }),
                    ),
                ),
                ("packages/b", workspace("@t/b", json!({}))),
            ],
            packages: &[
                ("node_modules/@t/foreign", "1.0.0"),
                ("node_modules/tool", "1.0.0"),
            ],
            npm_keeps: &[".bin/tool", "a"],
            ..Case::default()
        },
        Case {
            label: "the first ci of a project with only workspaces",
            command: "ci",
            later_exit_codes: &[3, 0],
            root: json!({}),
            workspaces: vec![
                (
                    "packages/a",
                    workspace(
                        "a",
                        json!({ "bin": { "a": "cli.js" }, "scripts": { "postinstall": FAIL_IF_ASKED } }),
                    ),
                ),
                ("packages/b", workspace("b", json!({}))),
            ],
            npm_keeps: &[".bin/a", "a", "b"],
            ..Case::default()
        },
        Case {
            label: "a project with a missing workspace",
            command: "ci",
            over_a_tree: true,
            later_exit_codes: &[3, 0],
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
            ..Case::default()
        },
        Case {
            label: "a linked install",
            command: "ci",
            linked: true,
            over_a_tree: true,
            later_exit_codes: &[3, 0],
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
            packages: &[
                ("node_modules/bad", "1.0.0"),
                ("node_modules/tool", "2.0.0"),
            ],
            npm_keeps: &[".bin/bad", "bad"],
            ..Case::default()
        },
        Case {
            label: "a postinstall over the links of a failed install",
            command: "install",
            over_a_tree: true,
            links_before: &[
                (".bin/gone", "../gone/cli.js"),
                (".bin/w", "../@s/w/cli.js"),
                ("@s/w", "../../packages/w"),
                ("old", "../packages/gone"),
                ("tool", "../other"),
            ],
            later_exit_codes: &[3, 0],
            root: json!({ "dependencies": { "@s/real": "1", "bad": "1", "tool": "1" } }),
            workspaces: vec![(
                "packages/w",
                workspace("@s/w", json!({ "bin": { "w": "cli.js" } })),
            )],
            packages: &[
                ("node_modules/@s/real", "1.0.0"),
                ("node_modules/bad", "1.0.0"),
                ("node_modules/tool", "1.0.0"),
            ],
            npm_keeps: &[
                ".bin/bad",
                ".bin/gone",
                ".bin/real",
                ".bin/w",
                "@s/w",
                "old",
                "tool",
            ],
            ..Case::default()
        },
        Case {
            label: "a preinstall over the links of a failed install",
            command: "install",
            over_a_tree: true,
            links_before: &[
                (".bin/gone", "../gone/cli.js"),
                (".bin/tool", "../tool/cli.js"),
                ("old", "../packages/gone"),
            ],
            later_exit_codes: &[3, 0],
            root: json!({ "dependencies": { "badpre": "1", "tool": "1" } }),
            packages: &[
                ("node_modules/badpre", "1.0.0"),
                ("node_modules/tool", "1.0.0"),
            ],
            npm_keeps: &[".bin/gone", ".bin/tool", "old"],
            ..Case::default()
        },
        Case {
            label: "a linked install over links",
            command: "install",
            linked: true,
            over_a_tree: true,
            links_before: &[("tool", "../other")],
            later_exit_codes: &[3, 0],
            root: json!({ "dependencies": { "bad": "1", "tool": "1" } }),
            packages: &[
                ("node_modules/bad", "1.0.0"),
                ("node_modules/tool", "1.0.0"),
            ],
            npm_keeps: &["bad", "tool"],
            ..Case::default()
        },
        Case {
            label: "a preinstall that links to another project",
            command: "install",
            over_a_tree: true,
            change: LINK_TO_THE_OTHER_PROJECT,
            root: json!({ "dependencies": { "@s/real": "1", "changepre": "1", "tool": "1" } }),
            packages: &[
                ("node_modules/@s/real", "1.0.0"),
                ("node_modules/changepre", "1.0.0"),
                ("node_modules/tool", "1.0.0"),
            ],
            npm_keeps: &[".bin"],
            ..Case::default()
        },
        Case {
            label: "a preinstall that changes old links",
            command: "install",
            over_a_tree: true,
            links_before: OLD_LINKS,
            change: CHANGE_OLD_LINKS,
            root: json!({ "dependencies": { "@s/real": "1", "changepre": "1", "tool": "1" } }),
            workspaces: vec![
                ("packages/a", workspace("a", json!({}))),
                ("packages/b", workspace("b", json!({}))),
                (
                    "packages/c",
                    workspace("c", json!({ "bin": { "c": "cli.js" } })),
                ),
            ],
            packages: &[
                ("node_modules/@s/real", "1.0.0"),
                ("node_modules/changepre", "1.0.0"),
                ("node_modules/tool", "1.0.0"),
            ],
            npm_keeps: &[
                ".bin/kept",
                ".bin/mine",
                "@gone",
                "@s/old",
                "b",
                "old",
                "tool",
            ],
            ..Case::default()
        },
        Case {
            label: "a postinstall that changes old links",
            command: "install",
            over_a_tree: true,
            links_before: OLD_LINKS,
            change: CHANGE_OLD_LINKS,
            root: json!({ "dependencies": { "@s/real": "1", "changepost": "1", "tool": "1" } }),
            workspaces: vec![
                ("packages/a", workspace("a", json!({}))),
                ("packages/b", workspace("b", json!({}))),
                (
                    "packages/c",
                    workspace("c", json!({ "bin": { "c": "cli.js" } })),
                ),
            ],
            packages: &[
                ("node_modules/@s/real", "1.0.0"),
                ("node_modules/changepost", "1.0.0"),
                ("node_modules/tool", "1.0.0"),
            ],
            npm_keeps: &[
                ".bin/kept",
                ".bin/mine",
                "@gone",
                "@s/old",
                "b",
                "old",
                "tool",
            ],
            ..Case::default()
        },
        Case {
            label: "a linked install whose preinstall changes the links it replaced",
            command: "install",
            linked: true,
            over_a_tree: true,
            links_before: &[
                (".bin/real", "../gone/cli.js"),
                (".bin/tool", "../gone/cli.js"),
                ("tool", "../other"),
            ],
            change: "rm -rf .bin/real .bin/tool tool; ln -s ../mine/cli.js .bin/tool",
            root: json!({ "dependencies": { "@s/real": "1", "changepre": "1", "tool": "1" } }),
            packages: &[
                ("node_modules/@s/real", "1.0.0"),
                ("node_modules/changepre", "1.0.0"),
                ("node_modules/tool", "1.0.0"),
            ],
            npm_keeps: &[".bin/tool", "@s/real", "changepre"],
            ..Case::default()
        },
        Case {
            label: "a linked install whose preinstall deletes old links",
            command: "install",
            linked: true,
            over_a_tree: true,
            links_before: &[
                (".bin/gone", "../gone/cli.js"),
                ("old", "../packages/gone"),
                ("stays", "../packages/gone"),
            ],
            change: "rm .bin/gone old",
            npm_installs_from: Some(0),
            root: json!({ "dependencies": { "@s/real": "1", "changepre": "1", "tool": "1" } }),
            packages: &[
                ("node_modules/@s/real", "1.0.0"),
                ("node_modules/changepre", "1.0.0"),
                ("node_modules/tool", "1.0.0"),
            ],
            npm_keeps: &["@s/real", "changepre", "stays"],
            ..Case::default()
        },
        Case {
            label: "installs after a postinstall that made files",
            command: "install",
            over_a_tree: true,
            change: MAKE_FILES_ONCE,
            later_exit_codes: &[3, 0],
            npm_installs_from: Some(1),
            root: json!({ "dependencies": { "changepost": "1", "tool": "1" } }),
            packages: &[
                ("node_modules/changepost", "1.0.0"),
                ("node_modules/tool", "1.0.0"),
            ],
            npm_keeps: &["made/file", "mine"],
            ..Case::default()
        },
        Case {
            label: "a prepare that makes commands of its own",
            command: "install",
            over_a_tree: true,
            change: "rm a; ln -s ../a/cli.js .bin/custom; ln -s ../b/cli.js .bin/alias",
            stale_bin: Some("packages/b"),
            root: json!({ "dependencies": { "tool": "1" } }),
            workspaces: vec![
                (
                    "packages/a",
                    workspace(
                        "a",
                        json!({ "scripts": { "prepare": CHANGE_NODE_MODULES } }),
                    ),
                ),
                (
                    "packages/b",
                    workspace("b", json!({ "bin": { "b": "cli.js" } })),
                ),
            ],
            packages: &[("node_modules/tool", "1.0.0")],
            npm_keeps: &[".bin/alias", ".bin/custom", ".bin/tool", "b"],
            ..Case::default()
        },
        Case {
            label: "a preinstall that makes commands of its own",
            command: "install",
            over_a_tree: true,
            change: MAKE_COMMANDS,
            stale_bin: Some("packages/b"),
            root: json!({ "dependencies": { "@s/real": "1", "changepre": "1", "tool": "1" } }),
            workspaces: vec![
                (
                    "packages/b",
                    workspace("b", json!({ "bin": { "b": "cli.js" } })),
                ),
                (
                    "packages/c",
                    workspace("c", json!({ "directories": { "bin": "tools" } })),
                ),
            ],
            packages: &[
                ("node_modules/@s/real", "1.0.0"),
                ("node_modules/changepre", "1.0.0"),
                ("node_modules/tool", "1.0.0"),
            ],
            npm_keeps: &[
                ".bin/run",
                ".bin/custom",
                ".bin/real",
                ".bin/scoped",
                ".bin/tool",
                "b",
            ],
            ..Case::default()
        },
    ]
}

struct Sides {
    vanilla: PathBuf,
    hooked: PathBuf,
    label: String,
}

impl Sides {
    fn assert_same_trees(&self, case: &Case, stderr: &str) {
        let label = &self.label;
        let folders = case.workspaces.iter().map(|(folder, _)| *folder);
        for folder in folders.chain([""]) {
            let [(npm_has_it, npm), (has_it, ours)] = [&self.vanilla, &self.hooked].map(|dir| {
                let tree = dir.join(folder).join("node_modules");
                (tree.exists(), snapshot_tree(&tree))
            });
            assert_eq!(has_it, npm_has_it, "{label}: `{folder}`\n{stderr}");
            assert_trees_match_npm(&npm, &ours);
        }
        let [npm, ours] =
            [&self.vanilla, &self.hooked].map(|dir| snapshot_tree(&dir.join("other")));
        assert_trees_match_npm(&npm, &ours);
        assert_eq!(
            find_reflink_leftovers(&self.hooked),
            Vec::<PathBuf>::new(),
            "{label}"
        );
    }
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
    let npm_counts_skipped = !npm_is_before([11, 3, 0]) && npm_is_before([11, 6, 2]);
    for (index, case) in cases().iter().enumerate() {
        if case.linked && !active_npm_supports_modern_linked_layout() {
            continue;
        }
        let side = |name: &str| scratch.path().join(format!("{name}-{index}"));
        let sides = Sides {
            vanilla: side("vanilla"),
            hooked: side("hooked"),
            label: case.label.to_owned(),
        };
        for dir in [&sides.vanilla, &sides.hooked] {
            served.write_project(dir, case);
        }
        let run = |command: &str, code: i32, by_npm: bool| {
            let plain = isolated_npm_cmd(&sides.vanilla, scratch.path(), &side("vanilla-cache"))
                .arg(command)
                .output()
                .unwrap();
            let fast = hooked_npm_cmd(
                &sides.hooked,
                scratch.path(),
                &side("hooked-cache"),
                &side("store"),
                &hook,
                true,
            )
            .arg(command)
            .output()
            .unwrap();
            let label = format!("{}: {command}", case.label);
            let (npm_stderr, stderr) = (stderr_str(&plain), stderr_str(&fast));
            assert_eq!(plain.status.code(), Some(code), "{label}: {npm_stderr}");
            assert_eq!(fast.status.code(), Some(code), "{label}: {stderr}");
            let status = if by_npm { BY_NPM } else { "status=done" };
            assert!(
                stderr.contains(&format!("fast-path {status}")),
                "{label}: {stderr}"
            );
            if !(npm_counts_skipped && case.root.get("optionalDependencies").is_some()) {
                assert_eq!(npm_summary(&fast), npm_summary(&plain), "{label}: {stderr}");
            }
            sides.assert_same_trees(case, &stderr);
        };

        for dir in [&sides.vanilla, &sides.hooked] {
            fs::write(dir.join("fails"), "").unwrap();
        }
        let by_npm = |index| case.npm_installs_from.is_some_and(|from| index >= from);
        run(case.command, 3, by_npm(0));
        let kept = snapshot_tree(&sides.vanilla.join("node_modules"));
        for entry in case.npm_keeps {
            assert!(
                kept.contains_key(*entry),
                "{}: npm keeps {entry}",
                case.label
            );
        }

        for (earlier, code) in case.later_exit_codes.iter().enumerate() {
            if *code == 0 {
                for dir in [&sides.vanilla, &sides.hooked] {
                    fs::remove_file(dir.join("fails")).unwrap();
                }
            }
            run("install", *code, by_npm(earlier + 1));
        }
    }
}
