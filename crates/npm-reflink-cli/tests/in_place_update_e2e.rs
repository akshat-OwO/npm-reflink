//! Fast-Path in-place updates, end to end: real npm with `hook.cjs` and a local registry. An
//! `npm install` whose lockfile changed under an installed `node_modules` must leave the same
//! tree, lockfiles and summary as vanilla npm, keep the packages it doesn't replace (build output
//! included), and leave a tree the next install finds up to date.

#![cfg(unix)]

#[cfg(test)]
mod common;

#[cfg(test)]
mod in_place {
    use std::{
        collections::BTreeMap,
        fs,
        path::{Path, PathBuf},
        process::Output,
        time::SystemTime,
    };

    use serde_json::{Value, json};
    use tempfile::TempDir;

    use crate::common::*;

    struct Pkg {
        name: &'static str,
        version: &'static str,
        deps: &'static [(&'static str, &'static str)],
        bin: Option<&'static str>,
    }

    /// Packages whose manifest declares their command's target as `./cli.js`. npm normalizes the
    /// `bin` (to `cli.js`) when it reads the packument and when it links the package, so a
    /// lockfile an older npm saved can keep the raw one (see [`Harness::project_files`]), which
    /// npm then saves normalized only for the packages it links. [`RAW_OLD`] and [`RAW_NEW`] keep
    /// one, replace one and add one. npm 11.0 to 11.19 check the `.bin` paths of a kept package's
    /// raw `bin` keys, so the Fast-Path leaves such an update to npm there
    /// ([`RAW_BIN_DECLINE`]).
    const DOTTED_BIN: &[&str] = &["dotkeep", "dotbin", "dotadd"];

    /// Why the Fast-Path leaves an update of a tree with a raw `bin` to npm 11.0 to 11.19.
    const RAW_BIN_DECLINE: &str =
        "in-place update: this npm checks a kept package's raw `bin` keys";

    /// The package whose packument lists its dependencies as published, `via` before `leaf`,
    /// where `via` depends on `leaf` too: npm's `linked` store key walks them in that order (and
    /// meets `leaf` through `via`), while the lockfile npm saves sorts them.
    const ORDERER: &str = "orderer";

    const PACKAGES: &[Pkg] = &[
        Pkg {
            name: "keep",
            version: "1.0.0",
            deps: &[],
            bin: None,
        },
        Pkg {
            name: "changer",
            version: "1.0.0",
            deps: &[],
            bin: Some("changer"),
        },
        Pkg {
            name: "changer",
            version: "2.0.0",
            deps: &[],
            bin: Some("changer2"),
        },
        Pkg {
            name: "gone",
            version: "1.0.0",
            deps: &[],
            bin: Some("gone"),
        },
        Pkg {
            name: "@gone/pkg",
            version: "1.0.0",
            deps: &[],
            bin: None,
        },
        Pkg {
            name: "added",
            version: "1.0.0",
            deps: &[],
            bin: Some("added"),
        },
        Pkg {
            name: "@scope/extra",
            version: "1.0.0",
            deps: &[],
            bin: None,
        },
        Pkg {
            name: "shared",
            version: "1.0.0",
            deps: &[],
            bin: Some("shared"),
        },
        Pkg {
            name: "shared",
            version: "2.0.0",
            deps: &[],
            bin: Some("shared"),
        },
        // `parent@1.0.0` nests `shared@1`; `parent@1.1.0` uses the root `shared@2`.
        Pkg {
            name: "parent",
            version: "1.0.0",
            deps: &[("shared", "^1.0.0")],
            bin: None,
        },
        Pkg {
            name: "parent",
            version: "1.1.0",
            deps: &[("shared", "^2.0.0")],
            bin: None,
        },
        // Nests `shared@1` in both trees.
        Pkg {
            name: "holder",
            version: "1.0.0",
            deps: &[("shared", "^1.0.0")],
            bin: None,
        },
        // Both declare the `tool` command.
        Pkg {
            name: "tool-a",
            version: "1.0.0",
            deps: &[],
            bin: Some("tool"),
        },
        Pkg {
            name: "tool-z",
            version: "1.0.0",
            deps: &[],
            bin: Some("tool"),
        },
        // Links `tool-a` into its own `.bin` under `install-strategy=linked`.
        Pkg {
            name: "uses-tool",
            version: "1.0.0",
            deps: &[("tool-a", "^1.0.0")],
            bin: None,
        },
        // Has an `install` script (see [`SCRIPTED`]).
        Pkg {
            name: SCRIPTED,
            version: "1.0.0",
            deps: &[],
            bin: None,
        },
        // See [`PREBUILT`] and [`UNLISTED`].
        Pkg {
            name: PREBUILT,
            version: "1.0.0",
            deps: &[],
            bin: None,
        },
        Pkg {
            name: UNLISTED,
            version: "1.0.0",
            deps: &[],
            bin: None,
        },
        // Optionally depends on [`FOREIGN`], which only AIX can install.
        Pkg {
            name: PICKS_FOREIGN,
            version: "1.0.0",
            deps: &[],
            bin: None,
        },
        Pkg {
            name: FOREIGN,
            version: "1.0.0",
            deps: &[],
            bin: None,
        },
        // See [`DOTTED_BIN`].
        Pkg {
            name: "dotkeep",
            version: "1.0.0",
            deps: &[],
            bin: Some("dotkeep"),
        },
        Pkg {
            name: "dotbin",
            version: "1.0.0",
            deps: &[],
            bin: Some("dotbin"),
        },
        Pkg {
            name: "dotbin",
            version: "2.0.0",
            deps: &[],
            bin: Some("dotbin"),
        },
        Pkg {
            name: "dotadd",
            version: "1.0.0",
            deps: &[],
            bin: Some("dotadd"),
        },
        // See [`ORDERER`].
        Pkg {
            name: ORDERER,
            version: "1.0.0",
            deps: &[("via", "^1.0.0"), ("leaf", "^1.0.0")],
            bin: None,
        },
        Pkg {
            name: "via",
            version: "1.0.0",
            deps: &[("leaf", "^1.0.0")],
            bin: None,
        },
        Pkg {
            name: "leaf",
            version: "1.0.0",
            deps: &[],
            bin: None,
        },
    ];

    /// A package with the optional dependency [`FOREIGN`]. Both declare `funding`.
    const PICKS_FOREIGN: &str = "picks-foreign";

    /// A package whose manifest says it runs on AIX alone, so Arborist marks it inert here.
    const FOREIGN: &str = "foreign-os";

    /// The package whose manifest declares an `install` script that writes `installed.txt`.
    const SCRIPTED: &str = "scripted";

    /// The package whose registry manifest declares an `install` script (`node-gyp rebuild`, as
    /// `npm publish` adds for a `binding.gyp`) that its tarball's `package.json` doesn't, as
    /// `fsevents` ships a prebuilt addon. Arborist resolves it from that manifest, so the
    /// lockfile records `hasInstallScript`. A `linked` reify then reads the scripts of each store
    /// package from its unpacked `package.json`, so npm's Hidden Lockfile doesn't.
    const PREBUILT: &str = "prebuilt";

    /// [`PREBUILT`] the other way round: the tarball's `package.json` declares an `install` script
    /// its registry manifest doesn't, so the lockfile has no `hasInstallScript`, while npm's
    /// `linked` Hidden Lockfile records it from the unpacked package.
    const UNLISTED: &str = "unlisted";

    /// Every `bin` here is normalized: the update replaces, removes and adds packages with
    /// commands, which every npm the Fast-Path supports lets it update in place.
    const OLD: &[(&str, &str)] = &[
        ("keep", "^1.0.0"),
        ("changer", "1.0.0"),
        ("gone", "^1.0.0"),
        ("@gone/pkg", "^1.0.0"),
        ("parent", "1.0.0"),
        ("holder", "^1.0.0"),
        ("shared", "^2.0.0"),
    ];

    const NEW: &[(&str, &str)] = &[
        ("keep", "^1.0.0"),
        ("changer", "2.0.0"),
        ("added", "^1.0.0"),
        ("@scope/extra", "^1.0.0"),
        ("parent", "1.1.0"),
        ("holder", "^1.0.0"),
        ("shared", "^2.0.0"),
        (ORDERER, "^1.0.0"),
    ];

    /// [`OLD`] and [`NEW`] in small, with the raw `bin` of each [`DOTTED_BIN`] package.
    const RAW_OLD: &[(&str, &str)] = &[
        ("keep", "^1.0.0"),
        ("changer", "1.0.0"),
        ("dotkeep", "^1.0.0"),
        ("dotbin", "1.0.0"),
    ];

    const RAW_NEW: &[(&str, &str)] = &[
        ("keep", "^1.0.0"),
        ("changer", "2.0.0"),
        ("dotkeep", "^1.0.0"),
        ("dotbin", "2.0.0"),
        ("dotadd", "^1.0.0"),
    ];

    /// [`NEW`] with a package whose optional dependency this platform can't install, as most real
    /// projects have (`esbuild`'s platform packages, for example).
    const NEW_WITH_FOREIGN: &[(&str, &str)] = &[
        ("keep", "^1.0.0"),
        ("changer", "2.0.0"),
        ("added", "^1.0.0"),
        ("@scope/extra", "^1.0.0"),
        ("parent", "1.1.0"),
        ("holder", "^1.0.0"),
        ("shared", "^2.0.0"),
        (ORDERER, "^1.0.0"),
        (PICKS_FOREIGN, "^1.0.0"),
    ];

    const ONE_TOOL: &[(&str, &str)] = &[("keep", "^1.0.0"), ("tool-a", "^1.0.0")];

    const TWO_TOOLS: &[(&str, &str)] = &[
        ("keep", "^1.0.0"),
        ("tool-a", "^1.0.0"),
        ("tool-z", "^1.0.0"),
    ];

    fn start_registry() -> LocalTarballRegistry {
        LocalTarballRegistry::start_with(|base| {
            let mut routes = BTreeMap::new();
            let mut packuments: BTreeMap<&str, Value> = BTreeMap::new();
            for pkg in PACKAGES {
                let deps: serde_json::Map<String, Value> = pkg
                    .deps
                    .iter()
                    .map(|(name, range)| ((*name).to_owned(), json!(range)))
                    .collect();
                let mut manifest = json!({
                    "name": pkg.name,
                    "version": pkg.version,
                    "license": "MIT",
                    "dependencies": deps,
                });
                if let Some(bin) = pkg.bin {
                    let target = if DOTTED_BIN.contains(&pkg.name) {
                        "./cli.js"
                    } else {
                        "cli.js"
                    };
                    manifest["bin"] = json!({ bin: target });
                }
                if pkg.name == PICKS_FOREIGN {
                    manifest["optionalDependencies"] = json!({ FOREIGN: "^1.0.0" });
                }
                if pkg.name == FOREIGN {
                    manifest["os"] = json!(["aix"]);
                }
                // npm 11 and later leave the inert one out of the install's funding count.
                if pkg.name == PICKS_FOREIGN || pkg.name == FOREIGN {
                    manifest["funding"] = json!(format!("https://example.com/fund/{}", pkg.name));
                }
                if pkg.name == SCRIPTED {
                    manifest["scripts"] = json!({
                        "install": "node -e \"require('fs').writeFileSync('installed.txt', '')\""
                    });
                }
                let mut unpacked = manifest.clone();
                if pkg.name == UNLISTED {
                    unpacked["scripts"] = json!({ "install": "node -v" });
                }
                let pkg_bytes = serde_json::to_vec_pretty(&unpacked).unwrap();
                let index = format!("module.exports = '{}@{}';\n", pkg.name, pkg.version);
                let cli = format!("#!/usr/bin/env node\nconsole.log('{}');\n", pkg.name);
                let (tgz, integrity) = build_tgz(&[
                    ("package.json", &pkg_bytes, 0o644),
                    ("index.js", index.as_bytes(), 0o644),
                    ("cli.js", cli.as_bytes(), 0o644),
                ]);
                let basename = pkg.name.rsplit('/').next().unwrap();
                let tarball = format!("/{}/-/{basename}-{}.tgz", pkg.name, pkg.version);
                manifest["dist"] = json!({
                    "tarball": format!("{base}{tarball}"),
                    "integrity": integrity.to_sri(),
                });
                routes.insert(tarball, tgz);
                if pkg.name == PREBUILT {
                    manifest["scripts"] = json!({ "install": "node-gyp rebuild" });
                    manifest["gypfile"] = json!(true);
                }
                let packument = packuments.entry(pkg.name).or_insert_with(
                    || json!({ "name": pkg.name, "dist-tags": {}, "versions": {} }),
                );
                packument["versions"][pkg.version] = manifest;
                packument["dist-tags"]["latest"] = json!(pkg.version);
            }
            for (name, packument) in packuments {
                let mut text = serde_json::to_string(&packument).unwrap();
                if name == ORDERER {
                    // `serde_json` sorts a map's keys: list them as published instead.
                    text = text.replace(
                        r#""dependencies":{"leaf":"^1.0.0","via":"^1.0.0"}"#,
                        r#""dependencies":{"via":"^1.0.0","leaf":"^1.0.0"}"#,
                    );
                    assert!(text.contains(r#"{"via":"^1.0.0","leaf""#), "{text}");
                }
                routes.insert(format!("/{}", name.replace('/', "%2f")), text.into_bytes());
            }
            routes
        })
    }

    struct Harness {
        tmp: TempDir,
        registry: LocalTarballRegistry,
        hook: PathBuf,
    }

    /// The install strategy a project's `.npmrc` sets.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Strategy {
        Hoisted,
        Linked,
    }

    /// A project's files: each path relative to the project, and its contents.
    type Files = Vec<(String, String)>;

    impl Harness {
        fn new() -> Self {
            let tmp = TempDir::new().unwrap();
            let registry = start_registry();
            let hook = write_isolated_hook(&tmp.path().join("home"));
            Self {
                tmp,
                registry,
                hook,
            }
        }

        fn dir(&self, name: &str) -> PathBuf {
            self.dir_for(name, Strategy::Hoisted)
        }

        fn dir_for(&self, name: &str, strategy: Strategy) -> PathBuf {
            let dir = self.tmp.path().join(name);
            fs::create_dir_all(&dir).unwrap();
            let mut npmrc = format!("registry={}/\n", self.registry.url(""));
            if strategy == Strategy::Linked {
                npmrc.push_str("install-strategy=linked\n");
            }
            fs::write(dir.join(".npmrc"), npmrc).unwrap();
            dir
        }

        fn npm(&self, dir: &Path, hooked: bool, args: &[&str]) -> Output {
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

        /// [`Harness::npm`], whether it succeeds or not.
        fn npm_output(&self, dir: &Path, hooked: bool, args: &[&str]) -> Output {
            self.npm_cmd(dir, hooked).args(args).output().unwrap()
        }

        /// [`Harness::npm`] with npm's `fund` config on, so npm reports how many packages of the
        /// installed tree are looking for funding.
        fn npm_funded(&self, dir: &Path, hooked: bool, args: &[&str]) -> Output {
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

        /// The npm command each run of `dir` uses, with npm-reflink's hook when `hooked`.
        fn npm_cmd(&self, dir: &Path, hooked: bool) -> std::process::Command {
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

        /// The `package.json` and `package-lock.json` vanilla npm writes for `deps`, with the raw
        /// `bin` of each [`DOTTED_BIN`] package.
        fn project_files(&self, name: &str, deps: &[(&str, &str)]) -> Files {
            self.project_files_with(name, deps, false)
        }

        /// [`Harness::project_files`], with the workspace [`write_workspace`] writes when
        /// `workspace` is set.
        fn project_files_with(&self, name: &str, deps: &[(&str, &str)], workspace: bool) -> Files {
            let dir = self.dir(name);
            let mut manifest = json!({
                "name": "in-place",
                "version": "1.0.0",
                "dependencies": deps_json(deps),
            });
            if workspace {
                manifest["workspaces"] = json!(["packages/*"]);
                write_workspace(&dir);
            }
            fs::write(
                dir.join("package.json"),
                serde_json::to_string_pretty(&manifest).unwrap() + "\n",
            )
            .unwrap();
            self.npm(&dir, false, &["install", "--package-lock-only"]);
            let mut files = read_files(&dir, &["package.json", "package-lock.json"]);
            for name in DOTTED_BIN {
                files[1].1 = files[1].1.replace(
                    &format!("\"{name}\": \"cli.js\""),
                    &format!("\"{name}\": \"./cli.js\""),
                );
            }
            files
        }

        /// The files of a project that depends on `keep` and has the workspace `packages/ws`
        /// (see [`write_workspace`]) depending on `ws_deps`, with the lockfile vanilla npm writes.
        fn workspace_files(&self, name: &str, ws_deps: &[(&str, &str)]) -> Files {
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
                "dependencies": { "keep": "^1.0.0" },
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

    /// The workspace `packages/ws`, which declares the `ws-tool` command.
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

    fn write_project(dir: &Path, files: &Files) {
        for (rel, contents) in files {
            let path = dir.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
    }

    /// Writes build output into `node_modules/keep` (its store entry under
    /// `install-strategy=linked`) and then touches the Hidden Lockfile, as an install script would
    /// before npm saves it.
    fn add_build_output(dir: &Path) {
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

    /// Checks the build output [`add_build_output`] wrote into `keep`: the hooked run leaves it as
    /// npm's does, and keeps it where `kept` says npm and the Fast-Path keep `keep`. npm 11.1's
    /// `linked` update replaces `keep`'s store entry, so the output is gone from both trees.
    fn assert_build_output_like_npm(label: &str, vanilla: &Path, hooked: &Path, kept: bool) {
        let read =
            |dir: &Path| fs::read_to_string(dir.join("node_modules/keep/build/out.txt")).ok();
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

    /// npm's closing summary line without its duration.
    fn summary(out: &Output) -> String {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let line = stdout
            .lines()
            .rev()
            .find(|line| {
                ["added ", "removed ", "changed ", "up to date"]
                    .iter()
                    .any(|start| line.starts_with(start))
            })
            .unwrap_or_else(|| panic!("no summary line in:\n{stdout}"));
        line.rsplit_once(" in ")
            .map_or(line, |(head, _)| head)
            .to_owned()
    }

    /// npm's funding lines (`N packages are looking for funding`).
    fn funding(out: &Output) -> Vec<String> {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|line| line.contains("looking for funding"))
            .map(str::to_owned)
            .collect()
    }

    fn assert_projects_match(vanilla: &Path, hooked: &Path) {
        for tree in ["node_modules", "packages/ws/node_modules"] {
            assert_trees_match_npm(
                &snapshot_tree(&vanilla.join(tree)),
                &snapshot_tree(&hooked.join(tree)),
                false,
            );
        }
        for file in [
            "package.json",
            "package-lock.json",
            "node_modules/.package-lock.json",
        ] {
            assert_eq!(
                fs::read_to_string(hooked.join(file)).unwrap(),
                fs::read_to_string(vanilla.join(file)).unwrap(),
                "{file} differs from vanilla npm"
            );
        }
    }

    /// [`check_update_in`] a `hoisted` project.
    fn check_update(h: &Harness, label: &str, from: &Files, to: &Files) -> (PathBuf, PathBuf) {
        check_update_in(h, Strategy::Hoisted, label, from, to)
    }

    /// Installs `from` with vanilla and hooked npm under `strategy`, adds build output to `keep`,
    /// and then [`check_next`] to `to`. Returns the vanilla and hooked projects.
    fn check_update_in(
        h: &Harness,
        strategy: Strategy,
        label: &str,
        from: &Files,
        to: &Files,
    ) -> (PathBuf, PathBuf) {
        check_update_expecting(h, strategy, label, from, to, expect(strategy))
    }

    /// [`check_update_in`], where the hooked update must do what `expect` says.
    fn check_update_expecting(
        h: &Harness,
        strategy: Strategy,
        label: &str,
        from: &Files,
        to: &Files,
        expect: Expect,
    ) -> (PathBuf, PathBuf) {
        let vanilla = h.dir_for(&format!("{label}-vanilla"), strategy);
        let hooked = h.dir_for(&format!("{label}-hooked"), strategy);
        for (dir, is_hooked) in [(&vanilla, false), (&hooked, true)] {
            write_project(dir, from);
            h.npm(dir, is_hooked, &["ci"]);
            add_build_output(dir);
        }
        check_next_expecting(h, label, &vanilla, &hooked, to, expect);
        (vanilla, hooked)
    }

    /// What the hooked run of an update must do with the tree.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum Expect {
        /// Update it in place with the Fast-Path.
        InPlace,
        /// Leave it to npm, saying why.
        Decline(&'static str),
        /// Leave it to npm.
        Npm,
    }

    /// What the Fast-Path does with an update of a tree of `strategy` with the active npm.
    fn expect(strategy: Strategy) -> Expect {
        if strategy == Strategy::Hoisted || active_npm_supports_linked_in_place() {
            Expect::InPlace
        } else {
            Expect::Npm
        }
    }

    /// [`expect`] for a tree whose lockfile keeps a raw `bin` (see [`DOTTED_BIN`]): npm 10
    /// normalizes it as it loads the lockfile and npm 11.20 and later as they check `.bin`
    /// paths, while npm 11.0 to 11.19 check its raw keys, which the in-place update leaves to npm.
    fn expect_raw_bins(strategy: Strategy) -> Expect {
        match expect(strategy) {
            Expect::InPlace
                if !active_npm_node_constructor_normalizes_bin()
                    && !active_npm_bin_paths_normalizes_bin(strategy == Strategy::Linked) =>
            {
                Expect::Decline(RAW_BIN_DECLINE)
            }
            other => other,
        }
    }

    /// Switches both installed projects to `to` and runs `npm install` twice, with
    /// [`expect`]ations for `strategy`. See [`check_next_expecting`].
    fn check_next(
        h: &Harness,
        strategy: Strategy,
        label: &str,
        vanilla: &Path,
        hooked: &Path,
        to: &Files,
    ) {
        check_next_expecting(h, label, vanilla, hooked, to, expect(strategy));
    }

    /// Switches both installed projects to `to` and runs `npm install` twice. Each run must leave
    /// what vanilla npm leaves. The first must do what `expect` says; where that is
    /// [`Expect::InPlace`], the second must be a no-op where npm's is up to date.
    fn check_next_expecting(
        h: &Harness,
        label: &str,
        vanilla: &Path,
        hooked: &Path,
        to: &Files,
        expect: Expect,
    ) {
        for dir in [vanilla, hooked] {
            write_project(dir, to);
        }

        let plain = h.npm(vanilla, false, &["install"]);
        let fast = h.npm(hooked, true, &["install"]);
        let fast_stderr = String::from_utf8_lossy(&fast.stderr);
        let in_place = fast_stderr.contains("[npm-reflink] in-place update: added=")
            && fast_stderr.contains("fast-path status=done");
        assert_eq!(
            in_place,
            expect == Expect::InPlace,
            "{label}: in-place Fast-Path update ({expect:?}):\n{fast_stderr}"
        );
        if let Expect::Decline(why) = expect {
            assert!(
                fast_stderr.contains(why) && fast_stderr.contains("fast-path status=fallback"),
                "{label}: expected the update to leave the tree to npm ({why}):\n{fast_stderr}"
            );
        }
        assert_eq!(summary(&fast), summary(&plain), "{label}: summary");
        assert_projects_match(vanilla, hooked);
        assert_build_output_like_npm(label, vanilla, hooked, expect == Expect::InPlace);

        // The next install changes what npm's changes, and nothing when npm's is up to date.
        let plain = h.npm(vanilla, false, &["install"]);
        let fast = h.npm(hooked, true, &["install"]);
        let fast_stderr = String::from_utf8_lossy(&fast.stderr);
        if summary(&plain) == "up to date" && expect == Expect::InPlace {
            assert!(
                fast_stderr.contains("fast-path status=noop"),
                "{label}: the next install must be a no-op:\n{fast_stderr}"
            );
        }
        assert_eq!(summary(&fast), summary(&plain), "{label}: second summary");
        assert_projects_match(vanilla, hooked);
    }

    #[test]
    fn in_place_update_matches_npm() {
        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let old = h.project_files("gen-old", OLD);
        let new = h.project_files("gen-new", NEW);
        check_update(&h, "old-to-new", &old, &new);
        check_update(&h, "new-to-old", &new, &old);
    }

    /// A lockfile that keeps the raw `bin` of packages the update keeps, replaces, adds and
    /// removes (see [`DOTTED_BIN`]), `hoisted` and `linked`: where the active npm checks `.bin`
    /// paths with normalized keys, the Fast-Path updates the tree in place, and npm saves the
    /// `bin` normalized only for the packages it links. npm 11.0 to 11.19 check raw keys, so the
    /// update falls back before it changes anything, and npm's install leaves the same tree.
    #[test]
    fn in_place_update_with_raw_bins_matches_npm() {
        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let old = h.project_files("gen-raw-old", RAW_OLD);
        let new = h.project_files("gen-raw-new", RAW_NEW);
        for strategy in [Strategy::Hoisted, Strategy::Linked] {
            let label = match strategy {
                Strategy::Hoisted => "raw",
                Strategy::Linked => "raw-linked",
            };
            let expect = expect_raw_bins(strategy);
            for (from, to, direction) in [(&old, &new, "old-to-new"), (&new, &old, "new-to-old")] {
                check_update_expecting(
                    &h,
                    strategy,
                    &format!("{label}-{direction}"),
                    from,
                    to,
                    expect,
                );
            }
        }
    }

    /// npm retires every `.bin` path of a package it removes or replaces, and relinks only the
    /// packages it adds or replaces, with `force`. So an added package takes a command a kept
    /// package declares too, and removing it takes the command away from both.
    #[test]
    fn in_place_update_links_a_shared_command_as_npm_does() {
        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let one = h.project_files("gen-one", ONE_TOOL);
        let two = h.project_files("gen-two", TWO_TOOLS);
        let (vanilla, hooked) = check_update(&h, "add-tool", &one, &two);
        // Removing the added package retires `.bin/tool` with it, though the kept package declares
        // it too. npm's next install then replaces the kept package to link it again.
        check_next(
            &h,
            Strategy::Hoisted,
            "remove-taken-tool",
            &vanilla,
            &hooked,
            &one,
        );
        // After `npm ci`, the command is the kept package's, which sorts first.
        check_update(&h, "remove-tool", &two, &one);
    }

    /// npm replaces a symlinked `node_modules` with a folder and leaves the folder it pointed to
    /// alone, so the update must not write through the link.
    #[test]
    fn in_place_update_leaves_a_symlinked_node_modules_to_npm() {
        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let old = h.project_files("gen-old", OLD);
        let new = h.project_files("gen-new", NEW);
        let mut targets = Vec::new();
        for (name, is_hooked) in [("symlink-vanilla", false), ("symlink-hooked", true)] {
            let dir = h.dir(name);
            write_project(&dir, &old);
            h.npm(&dir, is_hooked, &["ci"]);
            let target = h.dir(&format!("{name}-elsewhere")).join("node_modules");
            fs::rename(dir.join("node_modules"), &target).unwrap();
            std::os::unix::fs::symlink(&target, dir.join("node_modules")).unwrap();
            let before = snapshot_tree(&target);
            write_project(&dir, &new);
            let out = h.npm(&dir, is_hooked, &["install"]);
            if is_hooked {
                let stderr = String::from_utf8_lossy(&out.stderr);
                assert!(
                    stderr.contains("in-place update: node_modules is not a folder"),
                    "expected the update to refuse:\n{stderr}"
                );
            }
            assert_eq!(
                snapshot_tree(&target),
                before,
                "{name}: the symlink's target must be left alone"
            );
            targets.push(dir);
        }
        assert_projects_match(&targets[0], &targets[1]);
    }

    /// `bin-links` fixes a bin's target only when it links it. Adding an unrelated package leaves
    /// a workspace's link in place, so its script keeps its bytes and mode, CRLF hashbang
    /// included.
    #[test]
    fn in_place_update_leaves_a_linked_workspace_bin_alone() {
        use std::os::unix::fs::PermissionsExt as _;

        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let one = h.project_files_with("gen-ws-one", &[("keep", "^1.0.0")], true);
        let two = h.project_files_with(
            "gen-ws-two",
            &[("keep", "^1.0.0"), ("added", "^1.0.0")],
            true,
        );
        let edited = "#!/usr/bin/env node\r\nconsole.log('edited');\r\n";
        let mut dirs = Vec::new();
        for (name, is_hooked) in [("ws-vanilla", false), ("ws-hooked", true)] {
            let dir = h.dir(name);
            write_workspace(&dir);
            write_project(&dir, &one);
            h.npm(&dir, is_hooked, &["ci"]);
            // Rewriting the file in place leaves the workspace folder's mtime alone.
            let cli = dir.join("packages/ws/cli.js");
            fs::write(&cli, edited).unwrap();
            fs::set_permissions(&cli, fs::Permissions::from_mode(0o644)).unwrap();
            write_project(&dir, &two);
            let out = h.npm(&dir, is_hooked, &["install", "--timing"]);
            assert_timing(&dir, &out);
            if is_hooked {
                let stderr = String::from_utf8_lossy(&out.stderr);
                assert!(
                    stderr.contains("[npm-reflink] in-place update: added=1"),
                    "expected an in-place Fast-Path update:\n{stderr}"
                );
            }
            dirs.push((dir, out));
        }
        let [(vanilla, plain), (hooked, fast)] = &dirs[..] else {
            unreachable!()
        };
        assert_eq!(summary(fast), summary(plain));
        assert_projects_match(vanilla, hooked);
        for dir in [vanilla, hooked] {
            let cli = dir.join("packages/ws/cli.js");
            assert_eq!(
                fs::read_to_string(&cli).unwrap(),
                edited,
                "{}",
                cli.display()
            );
            assert_eq!(
                fs::metadata(&cli).unwrap().permissions().mode() & 0o777,
                0o644,
                "{}",
                cli.display()
            );
        }
    }

    /// `install-strategy=linked`: npm keeps every store entry still on disk (build output
    /// included), adds the missing ones, re-points the links, and sweeps the store entries, links
    /// (and empty `@scope` folders) and `.bin` entries the new tree doesn't use. Its summary counts
    /// only the store packages it adds or extracts again.
    #[test]
    fn linked_in_place_update_matches_npm() {
        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let old = h.project_files("gen-old", OLD);
        let new = h.project_files("gen-new", NEW);
        check_update_in(&h, Strategy::Linked, "linked-old-to-new", &old, &new);
        check_update_in(&h, Strategy::Linked, "linked-new-to-old", &new, &old);
    }

    /// npm's rebuild links the bins of every link again with `force`, and its sweep removes the
    /// ones no link declares. A store entry npm keeps is still extracted again (`CHANGE`) when a
    /// new dependent's store entry lacks the `.bin` link to it, which the summary counts.
    #[test]
    fn linked_in_place_update_links_bins_as_npm_does() {
        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let one = h.project_files("gen-one", ONE_TOOL);
        let two = h.project_files("gen-two", TWO_TOOLS);
        let uses = h.project_files(
            "gen-uses",
            &[
                ("keep", "^1.0.0"),
                ("tool-a", "^1.0.0"),
                ("uses-tool", "^1.0.0"),
            ],
        );
        let (vanilla, hooked) =
            check_update_in(&h, Strategy::Linked, "linked-add-tool", &one, &two);
        check_next(
            &h,
            Strategy::Linked,
            "linked-remove-tool",
            &vanilla,
            &hooked,
            &one,
        );
        check_next(
            &h,
            Strategy::Linked,
            "linked-uses-tool",
            &vanilla,
            &hooked,
            &uses,
        );
    }

    /// A workspace's links live in its own `node_modules`, which npm updates and sweeps as the
    /// project's: a changed and an added dependency, a removed one and a removed scoped one.
    #[test]
    fn linked_in_place_update_relinks_a_workspace_as_npm_does() {
        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let one = h.workspace_files(
            "gen-ws-one",
            &[
                ("changer", "1.0.0"),
                ("gone", "^1.0.0"),
                ("@gone/pkg", "^1.0.0"),
            ],
        );
        let two = h.workspace_files("gen-ws-two", &[("changer", "2.0.0"), ("added", "^1.0.0")]);
        check_update_in(&h, Strategy::Linked, "linked-ws-one-to-two", &one, &two);
        check_update_in(&h, Strategy::Linked, "linked-ws-two-to-one", &two, &one);
    }

    /// npm runs (or reports) the install script of a store package it adds, so the update falls
    /// back before it changes `node_modules`, and npm's install keeps the other store entries.
    #[test]
    fn linked_in_place_update_leaves_an_install_script_to_npm() {
        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let one = h.project_files("gen-plain", &[("keep", "^1.0.0")]);
        let two = h.project_files("gen-scripted", &[("keep", "^1.0.0"), (SCRIPTED, "^1.0.0")]);
        let mut dirs = Vec::new();
        for (name, is_hooked) in [("scripted-vanilla", false), ("scripted-hooked", true)] {
            let dir = h.dir_for(name, Strategy::Linked);
            write_project(&dir, &one);
            h.npm(&dir, is_hooked, &["ci"]);
            add_build_output(&dir);
            write_project(&dir, &two);
            let out = h.npm(&dir, is_hooked, &["install"]);
            if is_hooked {
                let stderr = String::from_utf8_lossy(&out.stderr);
                assert!(
                    stderr.contains("fast-path status=fallback")
                        && !stderr.contains("in-place update: added="),
                    "expected a fallback to npm:\n{stderr}"
                );
                if active_npm_supports_linked_in_place() {
                    assert!(
                        stderr.contains("in-place update: store package `")
                            && stderr.contains("` has install scripts"),
                        "expected the update to refuse the install script:\n{stderr}"
                    );
                }
            }
            dirs.push((dir, out));
        }
        let [(vanilla, plain), (hooked, fast)] = &dirs[..] else {
            unreachable!()
        };
        assert_eq!(summary(fast), summary(plain));
        assert_projects_match(vanilla, hooked);
        assert_build_output_like_npm(
            "scripted",
            vanilla,
            hooked,
            active_npm_supports_linked_in_place(),
        );
    }

    /// `files` without its lockfile: switching an installed project to it leaves the project's
    /// lockfile out of sync with `package.json`.
    fn manifest_only(files: &Files) -> Files {
        files
            .iter()
            .filter(|(rel, _)| rel != "package-lock.json")
            .cloned()
            .collect()
    }

    /// Whether the post-resolve Fast-Path Install (Arborist resolves, the Fast-Path installs)
    /// installed the hooked run's tree.
    fn post_resolved(stderr: &str) -> bool {
        stderr.contains("post-resolve fast-path: status=done")
            && stderr.contains("fast-path status=done")
    }

    /// Whether the post-resolve Fast-Path Install arms for a tree of `strategy` with the active
    /// npm.
    fn resolves_with_fast_path(strategy: Strategy) -> bool {
        expect(strategy) == Expect::InPlace
    }

    /// Installs `from` with vanilla and hooked npm under `strategy` and adds build output to
    /// `keep`. Then switches both to `to`, whose `package.json` the project's lockfile is out of
    /// date with, and runs `npm install` twice. The first must resolve with npm and update the tree in place
    /// with the Fast-Path, leaving what vanilla npm leaves (the lockfile Arborist saves
    /// included); the second must be a no-op where npm's is up to date.
    fn check_resolve_in(h: &Harness, strategy: Strategy, label: &str, from: &Files, to: &Files) {
        check_resolve_expecting(h, strategy, label, from, to, expect(strategy));
    }

    /// [`check_resolve_in`], where the post-resolve Fast-Path must do what `expect` says once it
    /// arms: install the tree, or decline before it changes anything, so npm's reify installs it.
    fn check_resolve_expecting(
        h: &Harness,
        strategy: Strategy,
        label: &str,
        from: &Files,
        to: &Files,
        expect: Expect,
    ) {
        let vanilla = h.dir_for(&format!("{label}-vanilla"), strategy);
        let hooked = h.dir_for(&format!("{label}-hooked"), strategy);
        for (dir, is_hooked) in [(&vanilla, false), (&hooked, true)] {
            write_project(dir, from);
            h.npm(dir, is_hooked, &["ci"]);
            add_build_output(dir);
            write_project(dir, to);
        }

        // With `fund` on, npm counts the funded packages of the tree reify returns.
        let plain = h.npm_funded(&vanilla, false, &["install"]);
        let fast = h.npm_funded(&hooked, true, &["install"]);
        let fast_stderr = String::from_utf8_lossy(&fast.stderr);
        assert_eq!(funding(&fast), funding(&plain), "{label}: funding");
        if to
            .iter()
            .any(|(rel, text)| rel == "package.json" && text.contains(PICKS_FOREIGN))
        {
            assert!(
                !funding(&plain).is_empty(),
                "{label}: vanilla npm reports funding:\n{}",
                String::from_utf8_lossy(&plain.stdout)
            );
        }
        // npm 10's linked trees aren't eligible for any reason, so nothing arms there.
        assert_eq!(
            fast_stderr.contains("post-resolve fast-path"),
            resolves_with_fast_path(strategy),
            "{label}: the out-of-date lockfile must arm the post-resolve Fast-Path:\n{fast_stderr}"
        );
        let resolved = post_resolved(&fast_stderr)
            && fast_stderr.contains("[npm-reflink] in-place update: added=");
        assert_eq!(
            resolved,
            expect == Expect::InPlace,
            "{label}: post-resolve in-place update ({expect:?}):\n{fast_stderr}"
        );
        if let Expect::Decline(why) = expect {
            assert!(
                fast_stderr.contains(why)
                    && fast_stderr.contains("post-resolve fast-path: fallback: status=fallback"),
                "{label}: expected the post-resolve Fast-Path to decline ({why}):\n{fast_stderr}"
            );
        }
        assert_eq!(summary(&fast), summary(&plain), "{label}: summary");
        assert_projects_match(&vanilla, &hooked);
        assert_build_output_like_npm(label, &vanilla, &hooked, expect == Expect::InPlace);

        let plain = h.npm(&vanilla, false, &["install"]);
        let fast = h.npm(&hooked, true, &["install"]);
        let fast_stderr = String::from_utf8_lossy(&fast.stderr);
        if summary(&plain) == "up to date" && expect == Expect::InPlace {
            // A linked Hidden Lockfile records `integrity` for the store packages Arborist
            // resolved from a packument, which npm's next reify drops again (it loads every node
            // from the lockfile), so that install rewrites it without touching a package.
            let noop = fast_stderr.contains("fast-path status=noop")
                || (strategy == Strategy::Linked
                    && fast_stderr
                        .contains("[npm-reflink] in-place update: added=0 changed=0 removed=0 "));
            assert!(
                noop,
                "{label}: the next install must be a no-op:\n{fast_stderr}"
            );
        }
        assert_eq!(summary(&fast), summary(&plain), "{label}: second summary");
        assert_projects_match(&vanilla, &hooked);
    }

    /// `npm install` after `package.json` changed (#146): npm's Arborist resolves the new tree,
    /// and the Fast-Path updates `node_modules` in place, adding, replacing (one nested package
    /// moves to the root) and removing packages, scoped ones included, and leaving out the
    /// optional package Arborist marks inert on this platform, while Arborist saves the lockfile.
    /// Every file, both lockfiles and the summary match vanilla npm's, the `linked` store key of
    /// a package whose packument lists its dependencies unsorted (see [`ORDERER`]) included.
    #[test]
    fn post_resolve_update_matches_npm() {
        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let old = h.project_files("gen-old", OLD);
        let new = manifest_only(&h.project_files("gen-new", NEW_WITH_FOREIGN));
        for (strategy, label) in [
            (Strategy::Hoisted, "resolve"),
            (Strategy::Linked, "resolve-linked"),
        ] {
            check_resolve_in(&h, strategy, &format!("{label}-old-to-new"), &old, &new);
        }
    }

    /// [`post_resolve_update_matches_npm`] from a lockfile that keeps raw `bin`s (see
    /// [`DOTTED_BIN`]): to a `package.json` alone, and to one with one more dependency than its
    /// lockfile, whose packages Arborist takes from that lockfile, `bin` as it is. Every file,
    /// both lockfiles and the summary match vanilla npm's, with the `bin` npm normalizes only for
    /// the packages it links. npm 11.0 to 11.19 check raw `bin` keys, so the post-resolve
    /// Fast-Path declines there before it changes anything, and npm's reify installs the tree.
    #[test]
    fn post_resolve_update_with_raw_bins_matches_npm() {
        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let old = h.project_files("gen-raw-old", RAW_OLD);
        let new = manifest_only(&h.project_files("gen-raw-new", RAW_NEW));
        let next = {
            let mut deps = RAW_NEW.to_vec();
            deps.push(("leaf", "^1.0.0"));
            let mut files = manifest_only(&h.project_files("gen-raw-next", &deps));
            files.extend(
                h.project_files("gen-raw-lock", RAW_NEW)
                    .into_iter()
                    .filter(|(rel, _)| rel == "package-lock.json"),
            );
            files
        };
        for (strategy, label) in [
            (Strategy::Hoisted, "resolve-raw"),
            (Strategy::Linked, "resolve-raw-linked"),
        ] {
            let expect = expect_raw_bins(strategy);
            check_resolve_expecting(
                &h,
                strategy,
                &format!("{label}-old-to-new"),
                &old,
                &new,
                expect,
            );
            check_resolve_expecting(&h, strategy, &format!("{label}-next"), &old, &next, expect);
        }
    }

    fn assert_timing(dir: &Path, out: &Output) {
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("npm timing npm Completed in"), "{stderr}");
        let logs = dir.with_extension("cache").join("_logs");
        let files: Vec<_> = fs::read_dir(&logs)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|p| p.to_string_lossy().ends_with("-timing.json"))
            .collect();
        assert_eq!(files.len(), 1, "{stderr}");
        let report: Value = serde_json::from_slice(&fs::read(&files[0]).unwrap()).unwrap();
        for key in ["metadata", "timers", "unfinishedTimers"] {
            assert!(report[key].is_object(), "{report}");
        }
        assert!(report["timers"]["npm"].is_number(), "{report}");
        let debug = fs::read_dir(logs)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|p| p.to_string_lossy().ends_with(".log"))
            .map(|p| fs::read_to_string(p).unwrap())
            .any(|log| {
                log.contains("Timing info written to:") && log.contains("timing npm Completed in")
            });
        assert!(
            debug,
            "missing npm timing entries in the debug log: {stderr}"
        );
    }

    #[test]
    fn timing_and_prefer_online_keep_the_lockfile_fast_path() {
        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let old = h.project_files("gen-old", OLD);
        for (label, args) in [
            ("config", &["ci"][..]),
            ("before", &["--prefer-online", "--timing", "ci"][..]),
            ("after", &["ci", "--prefer-online", "--timing"][..]),
        ] {
            let vanilla = h.dir(&format!("{label}-vanilla"));
            let hooked = h.dir(&format!("{label}-hooked"));
            for (dir, is_hooked) in [(&vanilla, false), (&hooked, true)] {
                write_project(dir, &old);
                if label == "config" {
                    let rc = dir.join(".npmrc");
                    let registry = fs::read_to_string(&rc).unwrap();
                    fs::write(rc, format!("{registry}prefer-online=true\ntiming=true\n")).unwrap();
                }
                let out = h.npm(dir, is_hooked, args);
                if is_hooked {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    assert!(stderr.contains("fast-path status=done"), "{stderr}");
                }
                assert_timing(dir, &out);
            }
            assert_projects_match(&vanilla, &hooked);
        }
    }

    /// `npm install` without a lockfile or `node_modules`, with every package in the Package
    /// Store: Arborist resolves and writes `package-lock.json`, and the Fast-Path installs the
    /// whole tree, `hoisted` and `linked`.
    #[test]
    fn post_resolve_without_lockfile_matches_npm() {
        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let new = h.project_files("gen-new", NEW_WITH_FOREIGN);
        // Fills the Package Store.
        let warm = h.dir("warm");
        write_project(&warm, &new);
        h.npm(&warm, true, &["ci"]);
        for strategy in [Strategy::Hoisted, Strategy::Linked] {
            let label = match strategy {
                Strategy::Hoisted => "nolock",
                Strategy::Linked => "nolock-linked",
            };
            let vanilla = h.dir_for(&format!("{label}-vanilla"), strategy);
            let hooked = h.dir_for(&format!("{label}-hooked"), strategy);
            for dir in [&vanilla, &hooked] {
                write_project(dir, &manifest_only(&new));
            }
            let args = ["install", "--prefer-online", "--timing"];
            let plain = h.npm(&vanilla, false, &args);
            let fast = h.npm(&hooked, true, &args);
            assert_timing(&hooked, &fast);
            let fast_stderr = String::from_utf8_lossy(&fast.stderr);
            assert_eq!(
                post_resolved(&fast_stderr),
                resolves_with_fast_path(strategy),
                "{label}: post-resolve Fast-Path Install:\n{fast_stderr}"
            );
            assert_eq!(summary(&fast), summary(&plain), "{label}: summary");
            assert_projects_match(&vanilla, &hooked);
        }
    }

    /// `npm install` without a lockfile, with [`PREBUILT`] and [`UNLISTED`] in the Package Store:
    /// the post-resolve Fast-Path writes the Hidden Lockfile npm writes, where a `linked` store
    /// package takes `hasInstallScript` from its unpacked `package.json` as well as from the node
    /// it was built from, not from the lockfile. The next `npm install` and an `npm ci` from the
    /// lockfile Arborist saved then match npm too. With scripts on, where npm 12 blocks both
    /// packages' scripts and reports them from the lockfile and the manifest, not the tarball,
    /// every run leaves the same project and report as vanilla npm. Older npm would run them.
    #[test]
    fn post_resolve_takes_store_install_scripts_from_the_tarball() {
        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let files = h.project_files(
            "gen-tarball-scripts",
            &[
                ("keep", "^1.0.0"),
                (PREBUILT, "^1.0.0"),
                (UNLISTED, "^1.0.0"),
            ],
        );
        let lock: Value = serde_json::from_str(&files[1].1).unwrap();
        let locked = |name: &str| {
            lock["packages"][format!("node_modules/{name}")]
                .get("hasInstallScript")
                .cloned()
        };
        assert_eq!(
            locked(PREBUILT),
            Some(json!(true)),
            "the manifest's install script"
        );
        assert_eq!(locked(UNLISTED), None, "no install script in the manifest");
        // Fills the Package Store.
        let warm = h.dir("tarball-scripts-warm");
        write_project(&warm, &files);
        h.npm(&warm, true, &["ci", "--ignore-scripts"]);
        let script_modes: &[bool] = if npm_major_version().is_some_and(|major| major >= 12) {
            &[false, true]
        } else {
            &[false]
        };
        for strategy in [Strategy::Hoisted, Strategy::Linked] {
            for &scripts in script_modes {
                let label = format!(
                    "tarball-scripts{}{}",
                    if strategy == Strategy::Linked {
                        "-linked"
                    } else {
                        ""
                    },
                    if scripts { "-on" } else { "" },
                );
                let flags: &[&str] = if scripts { &[] } else { &["--ignore-scripts"] };
                let run = |dir: &Path, hooked: bool, command: &str| {
                    let mut args = vec![command];
                    args.extend_from_slice(flags);
                    h.npm(dir, hooked, &args)
                };
                let vanilla = h.dir_for(&format!("{label}-vanilla"), strategy);
                let hooked = h.dir_for(&format!("{label}-hooked"), strategy);
                for dir in [&vanilla, &hooked] {
                    write_project(dir, &manifest_only(&files));
                }
                let plain = run(&vanilla, false, "install");
                let fast = run(&hooked, true, "install");
                let fast_stderr = String::from_utf8_lossy(&fast.stderr);
                if !scripts {
                    assert_eq!(
                        post_resolved(&fast_stderr),
                        resolves_with_fast_path(strategy),
                        "{label}: post-resolve Fast-Path Install:\n{fast_stderr}"
                    );
                }
                // npm 10 writes its own linked layout, which the Fast-Path leaves to npm.
                if strategy == Strategy::Linked && resolves_with_fast_path(strategy) {
                    let hidden: Value = serde_json::from_str(
                        &fs::read_to_string(vanilla.join("node_modules/.package-lock.json"))
                            .unwrap(),
                    )
                    .unwrap();
                    let store_flag = |name: &str| {
                        hidden["packages"]
                            .as_object()
                            .unwrap()
                            .iter()
                            .find(|(key, _)| key.ends_with(&format!("/node_modules/{name}")))
                            .map(|(_, entry)| entry.get("hasInstallScript").cloned())
                            .unwrap_or_else(|| panic!("{label}: no store entry for {name}"))
                    };
                    assert_eq!(store_flag(PREBUILT), None, "{label}: {PREBUILT}");
                    assert_eq!(
                        store_flag(UNLISTED),
                        Some(json!(true)),
                        "{label}: {UNLISTED}"
                    );
                }
                assert_same_run(&plain, &fast, &vanilla, &hooked, &label);

                // The next install over the tree, and one from scratch, load every node from the
                // lockfile Arborist saved.
                let plain = run(&vanilla, false, "install");
                let fast = run(&hooked, true, "install");
                assert_same_run(&plain, &fast, &vanilla, &hooked, &format!("{label}: next"));
                for dir in [&vanilla, &hooked] {
                    fs::remove_dir_all(dir.join("node_modules")).unwrap();
                }
                let plain = run(&vanilla, false, "ci");
                let fast = run(&hooked, true, "ci");
                if !scripts {
                    let fast_stderr = String::from_utf8_lossy(&fast.stderr);
                    assert_eq!(
                        fast_stderr.contains("fast-path status=done"),
                        strategy == Strategy::Hoisted || active_npm_supports_modern_linked_layout(),
                        "{label}: npm ci takes the Fast-Path:\n{fast_stderr}"
                    );
                }
                assert_same_run(&plain, &fast, &vanilla, &hooked, &format!("{label}: ci"));
            }
        }
    }

    /// Asserts that the hooked run left the project vanilla npm left, with the same summary and
    /// the same install-script report (npm 12 lists the scripts it blocked).
    fn assert_same_run(plain: &Output, fast: &Output, vanilla: &Path, hooked: &Path, label: &str) {
        let scripts_report = |out: &Output| -> Vec<String> {
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .filter(|line| line.starts_with("npm warn install-scripts"))
                .map(str::to_owned)
                .collect()
        };
        assert_eq!(summary(fast), summary(plain), "{label}: summary");
        assert_eq!(
            scripts_report(fast),
            scripts_report(plain),
            "{label}: install scripts"
        );
        assert_projects_match(vanilla, hooked);
    }

    /// A package the new tree adds runs an install script (or npm 12 reports it), so the
    /// post-resolve Fast-Path declines before it changes anything, and npm's reify installs the
    /// tree Arborist already resolved: the same tree, lockfiles, summary and script output as
    /// vanilla npm, with the kept package's build output.
    #[test]
    fn post_resolve_leaves_an_install_script_to_npm() {
        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let one = h.project_files("gen-plain", &[("keep", "^1.0.0")]);
        let two = h.project_files("gen-scripted", &[("keep", "^1.0.0"), (SCRIPTED, "^1.0.0")]);
        let mut dirs = Vec::new();
        for (name, is_hooked) in [("scripted-vanilla", false), ("scripted-hooked", true)] {
            let dir = h.dir(name);
            write_project(&dir, &one);
            h.npm(&dir, is_hooked, &["ci"]);
            add_build_output(&dir);
            write_project(&dir, &manifest_only(&two));
            let out = h.npm(&dir, is_hooked, &["install"]);
            if is_hooked {
                let stderr = String::from_utf8_lossy(&out.stderr);
                assert!(
                    stderr.contains("post-resolve fast-path: fallback: status=fallback")
                        && !stderr.contains("post-resolve fast-path: status="),
                    "expected the post-resolve Fast-Path to decline:\n{stderr}"
                );
            }
            dirs.push((dir, out));
        }
        let [(vanilla, plain), (hooked, fast)] = &dirs[..] else {
            unreachable!()
        };
        assert_eq!(summary(fast), summary(plain));
        assert_projects_match(vanilla, hooked);
        for dir in [vanilla, hooked] {
            assert_eq!(
                fs::read_to_string(dir.join("node_modules/keep/build/out.txt")).unwrap(),
                "built\n",
                "build output of a kept package"
            );
        }
        assert_eq!(
            hooked
                .join("node_modules")
                .join(SCRIPTED)
                .join("installed.txt")
                .exists(),
            vanilla
                .join("node_modules")
                .join(SCRIPTED)
                .join("installed.txt")
                .exists(),
            "the install script ran as with vanilla npm"
        );
    }

    /// A fresh Hidden Lockfile whose link points at a missing target makes npm's `loadActual`
    /// throw `EMISSINGTARGET` during reify. The post-resolve Fast-Path must leave that file to
    /// npm's loader, so the hooked install fails as vanilla npm's does, without touching
    /// `node_modules` or the lockfile.
    #[test]
    fn post_resolve_keeps_a_hidden_lockfile_error() {
        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let old = h.project_files("gen-old", OLD);
        let new = h.project_files("gen-new", NEW);
        let mut runs = Vec::new();
        for (name, is_hooked) in [("missing-vanilla", false), ("missing-hooked", true)] {
            let dir = h.dir(name);
            write_project(&dir, &old);
            h.npm(&dir, is_hooked, &["ci"]);
            let hidden = dir.join("node_modules/.package-lock.json");
            let mut data: Value =
                serde_json::from_str(&fs::read_to_string(&hidden).unwrap()).unwrap();
            data["packages"]["node_modules/dangling"] =
                json!({ "resolved": "dangling-target", "link": true });
            std::os::unix::fs::symlink("../dangling-target", dir.join("node_modules/dangling"))
                .unwrap();
            fs::write(
                &hidden,
                format!("{}\n", serde_json::to_string_pretty(&data).unwrap()),
            )
            .unwrap();
            fs::File::options()
                .write(true)
                .open(&hidden)
                .unwrap()
                .set_modified(SystemTime::now() + std::time::Duration::from_secs(3600))
                .unwrap();
            write_project(&dir, &manifest_only(&new));
            let before = snapshot_tree(&dir.join("node_modules"));
            let out = h.npm_output(&dir, is_hooked, &["install"]);
            runs.push((dir, out, before));
        }
        let [(vanilla, plain, plain_before), (hooked, fast, fast_before)] = &runs[..] else {
            unreachable!()
        };
        let plain_stderr = String::from_utf8_lossy(&plain.stderr);
        let fast_stderr = String::from_utf8_lossy(&fast.stderr);
        let errors = |stderr: &str| -> Vec<String> {
            stderr
                .lines()
                .filter(|line| line.starts_with("npm error") && !line.contains("complete log"))
                .map(str::to_owned)
                .collect()
        };
        assert_eq!(
            fast.status.code(),
            plain.status.code(),
            "exit code\nvanilla: {plain_stderr}\nhooked: {fast_stderr}"
        );
        assert_eq!(errors(&fast_stderr), errors(&plain_stderr), "npm errors");
        if !plain.status.success() {
            // npm 10's loader throws a `TypeError` on the dangling link instead.
            assert!(
                plain_stderr.contains("EMISSINGTARGET")
                    || plain_stderr
                        .contains("Cannot read properties of undefined (reading 'extraneous')"),
                "vanilla npm's error:\n{plain_stderr}"
            );
            assert!(
                fast_stderr.contains(
                    "post-resolve fast-path: fallback: Hidden Lockfile needs npm's loader"
                ),
                "the post-resolve Fast-Path must leave the Hidden Lockfile to npm:\n{fast_stderr}"
            );
            for (dir, before) in [(vanilla, plain_before), (hooked, fast_before)] {
                assert_eq!(
                    &snapshot_tree(&dir.join("node_modules")),
                    before,
                    "node_modules must be left as it was"
                );
                assert_eq!(
                    fs::read_to_string(dir.join("package-lock.json")).unwrap(),
                    old.iter()
                        .find(|(rel, _)| rel == "package-lock.json")
                        .map(|(_, text)| text.clone())
                        .unwrap(),
                    "the lockfile must be left as it was"
                );
            }
        }
        assert_projects_match(vanilla, hooked);
    }

    /// `files` with an `extraneous` lockfile entry under a folder the lockfile doesn't list, as
    /// npm keeps one after it removes the parent. npm never installs it, and keeps it in the
    /// lockfile it saves.
    fn with_orphan(files: &Files) -> Files {
        files
            .iter()
            .map(|(rel, text)| {
                if rel != "package-lock.json" {
                    return (rel.clone(), text.clone());
                }
                let start = text.find("    \"node_modules/keep\": {").unwrap();
                let len = text[start..].find("\n    }").unwrap() + "\n    }".len();
                let keep = &text[start..start + len];
                let orphan = keep
                    .replace(
                        "\"node_modules/keep\"",
                        "\"node_modules/lost/node_modules/keep\"",
                    )
                    .replace(
                        "\n      \"license\"",
                        "\n      \"extraneous\": true,\n      \"license\"",
                    );
                assert!(orphan.contains("\"extraneous\": true"), "{orphan}");
                let at = start + len;
                let text = format!("{},\n{orphan}{}", &text[..at], &text[at..]);
                (rel.clone(), text)
            })
            .collect()
    }

    /// An orphaned `extraneous` entry (see [`with_orphan`]) stays out of npm's diff. A `linked`
    /// Hidden Lockfile leaves it out, so the Fast-Path updates the tree in place, before npm
    /// resolves and after. A `hoisted` one lists it, which makes npm read `node_modules` again,
    /// so the update leaves the tree to npm, and an out-of-date lockfile doesn't arm the
    /// post-resolve Fast-Path.
    #[test]
    fn in_place_update_keeps_an_orphaned_entry_as_npm_does() {
        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let one = with_orphan(&h.project_files("gen-one", ONE_TOOL));
        let two = with_orphan(&h.project_files("gen-two", TWO_TOOLS));
        check_update_in(&h, Strategy::Linked, "orphan-linked", &one, &two);
        check_resolve_in(
            &h,
            Strategy::Linked,
            "orphan-resolve-linked",
            &one,
            &manifest_only(&two),
        );

        for (label, to, refusal) in [
            (
                "orphan",
                two.clone(),
                "in-place update: node_modules doesn't match its Hidden Lockfile",
            ),
            (
                "orphan-resolve",
                manifest_only(&two),
                "post-resolve fast-path: off (the Hidden Lockfile lists extraneous entries npm \
                 never installs)",
            ),
        ] {
            let mut dirs = Vec::new();
            for (side, is_hooked) in [("vanilla", false), ("hooked", true)] {
                let dir = h.dir(&format!("{label}-{side}"));
                write_project(&dir, &one);
                h.npm(&dir, is_hooked, &["ci"]);
                assert!(
                    fs::read_to_string(dir.join("node_modules/.package-lock.json"))
                        .unwrap()
                        .contains("\"node_modules/lost/node_modules/keep\""),
                    "{label}: npm lists the orphaned entry in a hoisted Hidden Lockfile"
                );
                write_project(&dir, &to);
                let out = h.npm(&dir, is_hooked, &["install"]);
                if is_hooked {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    assert!(
                        stderr.contains(refusal)
                            && stderr.contains("fast-path status=fallback")
                            && !stderr.contains("in-place update: added="),
                        "{label}: expected the update to leave the tree to npm:\n{stderr}"
                    );
                }
                dirs.push((dir, out));
            }
            let [(vanilla, plain), (hooked, fast)] = &dirs[..] else {
                unreachable!()
            };
            assert_eq!(summary(fast), summary(plain), "{label}: summary");
            assert_projects_match(vanilla, hooked);
            assert!(
                fs::read_to_string(vanilla.join("package-lock.json"))
                    .unwrap()
                    .contains("\"node_modules/lost/node_modules/keep\""),
                "{label}: npm keeps the orphaned entry"
            );
        }
    }

    /// The root's `os` rules this platform out, and the Hidden Lockfile isn't JSON. npm's reify
    /// reads that file without throwing and then fails resolving the tree (`EBADPLATFORM`). The
    /// post-resolve Fast-Path must leave the whole reify to npm before it resolves anything:
    /// Arborist keeps the tree it resolved even when it then throws, and a reify on top of it
    /// would install that tree instead of failing.
    #[test]
    fn post_resolve_keeps_a_root_platform_error() {
        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let manifest = json!({
            "name": "in-place",
            "version": "1.0.0",
            "os": ["aix"],
            "dependencies": { "keep": "^1.0.0" },
        });
        let mut runs = Vec::new();
        for (name, is_hooked) in [("platform-vanilla", false), ("platform-hooked", true)] {
            let dir = h.dir(name);
            fs::write(
                dir.join("package.json"),
                serde_json::to_string_pretty(&manifest).unwrap() + "\n",
            )
            .unwrap();
            fs::create_dir_all(dir.join("node_modules")).unwrap();
            fs::write(dir.join("node_modules/.package-lock.json"), "{ not json\n").unwrap();
            let before = snapshot_tree(&dir.join("node_modules"));
            let out = h.npm_output(&dir, is_hooked, &["install"]);
            runs.push((dir, out, before));
        }
        let [(vanilla, plain, _), (hooked, fast, fast_before)] = &runs[..] else {
            unreachable!()
        };
        let plain_stderr = String::from_utf8_lossy(&plain.stderr);
        let fast_stderr = String::from_utf8_lossy(&fast.stderr);
        assert!(
            !plain.status.success() && plain_stderr.contains("EBADPLATFORM"),
            "vanilla npm's error:\n{plain_stderr}"
        );
        assert_eq!(
            fast.status.code(),
            plain.status.code(),
            "exit code\nvanilla: {plain_stderr}\nhooked: {fast_stderr}"
        );
        let errors = |stderr: &str| -> Vec<String> {
            stderr
                .lines()
                .filter(|line| line.starts_with("npm error") && !line.contains("complete log"))
                .map(str::to_owned)
                .collect()
        };
        assert_eq!(errors(&fast_stderr), errors(&plain_stderr), "npm errors");
        assert!(
            fast_stderr
                .contains("post-resolve fast-path: fallback: Hidden Lockfile needs npm's loader"),
            "the post-resolve Fast-Path must leave the Hidden Lockfile to npm:\n{fast_stderr}"
        );
        assert_eq!(
            &snapshot_tree(&hooked.join("node_modules")),
            fast_before,
            "node_modules must be left as it was"
        );
        for dir in [vanilla, hooked] {
            assert!(
                !dir.join("package-lock.json").exists(),
                "no lockfile is saved"
            );
        }
    }

    /// Runs `npm-reflink fast-path` for `npm install` in `dir` as the hook would, with
    /// `NPM_REFLINK_TEST_FAULT` set to `fault`.
    fn fast_path_install(h: &Harness, dir: &Path, fault: &str) -> Output {
        let (node, npm_dir) = detect_active_npm_runtime().expect("active npm runtime");
        let mut cmd = fast_path_cli_cmd(
            dir,
            &h.tmp.path().join("store"),
            &dir.with_extension("cache"),
            h.tmp.path(),
            Some((&node, &npm_dir)),
            &["--command", "install"],
            true,
        );
        cmd.env("HOME", h.tmp.path().join("home"))
            .env("NPM_REFLINK_TEST_FAULT", fault);
        cmd.output().unwrap()
    }

    /// An in-place update whose Hidden Lockfile can't be swapped in, after every package, link and
    /// `.bin` entry is in place, rolls all of them back: `node_modules` (the old Hidden Lockfile,
    /// `.bin` and a kept package's build output included) is left exactly as it was, with nothing
    /// of the run's left over, and the run fails without an answer.
    #[test]
    fn in_place_update_rolls_back_when_the_hidden_lockfile_fails() {
        if !assert_npm_available() || !cfg!(debug_assertions) {
            return;
        }
        let h = Harness::new();
        let old = h.project_files("gen-old", OLD);
        let new = h.project_files("gen-new", NEW);
        // Fills the Package Store with every package of the update.
        let warm = h.dir("rollback-warm");
        write_project(&warm, &new);
        h.npm(&warm, true, &["ci"]);
        for strategy in [Strategy::Hoisted, Strategy::Linked] {
            if expect(strategy) != Expect::InPlace {
                continue;
            }
            let label = match strategy {
                Strategy::Hoisted => "rollback",
                Strategy::Linked => "rollback-linked",
            };
            let dir = h.dir_for(label, strategy);
            write_project(&dir, &old);
            h.npm(&dir, true, &["ci"]);
            add_build_output(&dir);
            write_project(&dir, &new);
            let before = snapshot_tree(&dir.join("node_modules"));
            assert!(
                before.keys().any(|rel| rel.starts_with(".bin/")),
                "{label}: the tree links commands"
            );

            let failed = fast_path_install(&h, &dir, "in-place-hidden-lockfile");
            let stderr = String::from_utf8_lossy(&failed.stderr);
            assert_eq!(failed.status.code(), Some(1), "{label}:\n{stderr}");
            assert!(
                stderr.contains("injected fault") && failed.stdout.is_empty(),
                "{label}: the run fails at the Hidden Lockfile, without an answer:\n{stderr}"
            );
            assert_eq!(
                snapshot_tree(&dir.join("node_modules")),
                before,
                "{label}: node_modules must be left as it was"
            );
        }
    }

    /// The `--staging-tag` the tests that drive a post-resolve run themselves pass.
    const STAGING_TAG: &str = "0123456789abcdef0123456789abcdef";

    /// Every staging or displaced tree (`.npm-reflink-tmp-`, `.npm-reflink-old-`) in the project
    /// at `dir`, relative to `dir`.
    fn reflink_temps(dir: &Path) -> Vec<String> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
            let Ok(entries) = fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.contains(".npm-reflink-tmp-") || name.contains(".npm-reflink-old-") {
                    let rel = path.strip_prefix(root).unwrap();
                    out.push(rel.to_string_lossy().replace('\\', "/"));
                } else if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    walk(root, &path, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, dir, &mut out);
        out.sort();
        out
    }

    /// The post-resolve run (`--resolved-lockfile-stdin`) asks before it first changes
    /// `node_modules` and waits for the hook's grant, as `runPostResolve` in `hook.cjs` drives it.
    /// Before that, it creates nothing in `node_modules`, and each staging tree it creates is one
    /// it announced (`--staging-tag`) beside it, so the hook can remove what a kill leaves. When
    /// `stdin` closes instead (the hook's timeout fired before it read the question), the run
    /// ends without an answer and leaves `node_modules` exactly as it was, with no staging tree
    /// left behind. Granted, it updates the tree.
    #[test]
    fn post_resolve_run_publishes_only_once_granted() {
        use std::{
            io::{BufRead as _, BufReader, Read as _, Write as _},
            process::Stdio,
        };

        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let old = h.project_files("gen-old", OLD);
        let new = h.project_files("gen-new", NEW);
        let lock = new
            .iter()
            .find(|(rel, _)| rel == "package-lock.json")
            .map(|(_, text)| text.clone())
            .unwrap();
        // Fills the Package Store with every package of the update.
        let warm = h.dir("grant-warm");
        write_project(&warm, &new);
        h.npm(&warm, true, &["ci"]);
        let (node, npm_dir) = detect_active_npm_runtime().expect("active npm runtime");
        for grant in [false, true] {
            let label = if grant { "granted" } else { "refused" };
            let dir = h.dir(label);
            write_project(&dir, &old);
            h.npm(&dir, true, &["ci"]);
            write_project(&dir, &manifest_only(&new));
            let before = snapshot_tree(&dir.join("node_modules"));
            let log = dir.with_extension("stderr");
            let mut child = fast_path_cli_cmd(
                &dir,
                &h.tmp.path().join("store"),
                &dir.with_extension("cache"),
                h.tmp.path(),
                Some((&node, &npm_dir)),
                &[
                    "--command",
                    "install",
                    "--resolved-lockfile-stdin",
                    "--staging-tag",
                    STAGING_TAG,
                ],
                true,
            )
            .env("HOME", h.tmp.path().join("home"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
            let marker = format!(".npm-reflink-tmp-{}-{STAGING_TAG}", child.id());
            let mut stdin = child.stdin.take().unwrap();
            write!(stdin, "{}\n{lock}", lock.len()).unwrap();
            stdin.flush().unwrap();
            let mut stdout = BufReader::new(child.stdout.take().unwrap());
            let (tx, rx) = std::sync::mpsc::channel();
            // Every staging notice, then the question.
            let reader = std::thread::spawn(move || {
                let mut announced = Vec::new();
                let res = loop {
                    let mut line = String::new();
                    match stdout.read_line(&mut line) {
                        Ok(n) if n > 0 && line.starts_with("{\"notice\":\"staging\"") => {
                            announced.push(line);
                        }
                        Ok(_) => break Ok((line, announced, stdout)),
                        Err(err) => break Err(err),
                    }
                };
                let _ = tx.send(res);
            });
            let stderr = || fs::read_to_string(&log).unwrap_or_default();
            let (asked, announced, mut stdout) =
                match rx.recv_timeout(std::time::Duration::from_secs(30)) {
                    Ok(res) => {
                        reader.join().unwrap();
                        res.unwrap()
                    }
                    Err(err) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        drop(stdin);
                        let _ = reader.join();
                        panic!(
                            "{label}: timed out waiting for publication notice ({err}):\n{}",
                            stderr()
                        );
                    }
                };
            assert_eq!(
                asked,
                "{\"notice\":\"publishing\"}\n",
                "{label}: the run asks first:\n{}",
                stderr()
            );
            let announced: Vec<String> = announced
                .iter()
                .map(|line| {
                    let notice: Value = serde_json::from_str(line).unwrap();
                    notice["path"].as_str().unwrap().to_owned()
                })
                .collect();
            assert!(
                !announced.is_empty()
                    && announced
                        .iter()
                        .all(|rel| rel.starts_with(&format!("node_modules{marker}"))),
                "{label}: each staging tree is announced beside node_modules: {announced:?}"
            );
            assert_eq!(
                reflink_temps(&dir),
                announced,
                "{label}: the run created only the staging trees it announced"
            );
            assert_eq!(
                snapshot_tree(&dir.join("node_modules")),
                before,
                "{label}: nothing changes in node_modules before the grant"
            );
            if grant {
                stdin.write_all(b"{\"publish\":true}\n").unwrap();
            }
            drop(stdin);
            let (tx, rx) = std::sync::mpsc::channel();
            let reader = std::thread::spawn(move || {
                let mut answer = String::new();
                let res = stdout.read_to_string(&mut answer).map(|_| answer);
                let _ = tx.send(res);
            });
            let answer = match rx.recv_timeout(std::time::Duration::from_secs(30)) {
                Ok(res) => {
                    reader.join().unwrap();
                    res.unwrap()
                }
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    panic!(
                        "{label}: timed out waiting for fast-path answer ({err}):\n{}",
                        stderr()
                    );
                }
            };
            let status = child.wait().unwrap();
            let stderr = stderr();
            if grant {
                assert!(status.success(), "{label}:\n{stderr}");
                let answer: Value = serde_json::from_str(&answer).unwrap();
                assert_eq!(answer["status"], "done", "{label}:\n{stderr}");
                assert!(
                    stderr.contains("post-resolve: publication granted in ")
                        && dir.join("node_modules/added").is_dir()
                        && !dir.join("node_modules/gone").exists(),
                    "{label}: the run updates the tree:\n{stderr}"
                );
            } else {
                assert_eq!(status.code(), Some(1), "{label}:\n{stderr}");
                assert!(
                    answer.is_empty() && stderr.contains("post-resolve: publication refused in "),
                    "{label}: the run ends without an answer:\n{answer}\n{stderr}"
                );
                assert_eq!(
                    snapshot_tree(&dir.join("node_modules")),
                    before,
                    "{label}: node_modules must be left as it was"
                );
            }
            assert_eq!(
                reflink_temps(&dir),
                Vec::<String>::new(),
                "{label}: the run removes its staging trees"
            );
        }

        // A post-resolve no-op whose Hidden Lockfile needs reformatting must stay read-only and
        // decline rather than rewriting the Hidden Lockfile without a publication grant.
        let dir = h.dir("noop-compact-hidden");
        write_project(&dir, &old);
        h.npm(&dir, true, &["ci"]);
        let old_lock = old
            .iter()
            .find(|(rel, _)| rel == "package-lock.json")
            .map(|(_, text)| text.clone())
            .unwrap();
        fs::remove_file(dir.join("package-lock.json")).unwrap();
        let hidden_path = dir.join("node_modules/.package-lock.json");
        let parsed_hidden: Value =
            serde_json::from_str(&fs::read_to_string(&hidden_path).unwrap()).unwrap();
        let compact_hidden = serde_json::to_string(&parsed_hidden).unwrap();
        fs::write(&hidden_path, &compact_hidden).unwrap();
        let log = dir.with_extension("stderr");
        let mut child = fast_path_cli_cmd(
            &dir,
            &h.tmp.path().join("store"),
            &dir.with_extension("cache"),
            h.tmp.path(),
            Some((&node, &npm_dir)),
            &["--command", "install", "--resolved-lockfile-stdin"],
            true,
        )
        .env("HOME", h.tmp.path().join("home"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
        {
            let mut stdin = child.stdin.take().unwrap();
            write!(stdin, "{}\n{old_lock}", old_lock.len()).unwrap();
            stdin.flush().unwrap();
        }
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut answer = String::new();
            let res = stdout.read_to_string(&mut answer).map(|_| answer);
            let _ = tx.send(res);
        });
        let answer = match rx.recv_timeout(std::time::Duration::from_secs(30)) {
            Ok(res) => {
                reader.join().unwrap();
                res.unwrap()
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                panic!(
                    "noop-compact-hidden: timed out waiting for answer ({err}):\n{}",
                    fs::read_to_string(&log).unwrap_or_default()
                );
            }
        };
        let status = child.wait().unwrap();
        let stderr = fs::read_to_string(&log).unwrap_or_default();
        assert!(status.success(), "noop-compact-hidden:\n{stderr}");
        let parsed: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(
            parsed["status"], "fallback",
            "noop-compact-hidden:\n{stderr}"
        );
        assert_eq!(
            fs::read_to_string(&hidden_path).unwrap(),
            compact_hidden,
            "post-resolve no-op must not rewrite the Hidden Lockfile without a grant"
        );
    }

    /// The post-resolve run fails at the Hidden Lockfile and rolls back: npm's reify installs the
    /// tree instead, as vanilla npm does. A run that stops after it committed (killed, say)
    /// fails the install instead: npm never reifies over a tree the run changed, and leaves
    /// `package-lock.json` alone. Running the install again leaves what vanilla npm leaves. A run
    /// the hook let publish outlives the hook's timeout (`NPM_REFLINK_TIMEOUT_MS`) before its
    /// first swap and finishes on the Fast-Path: the hook never ends a run between its swaps.
    #[test]
    fn post_resolve_never_reifies_over_a_run_that_stopped_publishing() {
        if !assert_npm_available() || !cfg!(debug_assertions) {
            return;
        }
        let h = Harness::new();
        let old = h.project_files("gen-old", OLD);
        let new = manifest_only(&h.project_files("gen-new", NEW));
        let vanilla = h.dir("stopped-vanilla");
        write_project(&vanilla, &old);
        h.npm(&vanilla, false, &["ci"]);
        write_project(&vanilla, &new);
        let plain = h.npm(&vanilla, false, &["install"]);

        let rolled_back = h.dir("stopped-rolled-back");
        let stopped = h.dir("stopped-committed");
        let slow = h.dir("stopped-slow");
        for dir in [&rolled_back, &stopped, &slow] {
            write_project(dir, &old);
            h.npm(dir, true, &["ci"]);
            write_project(dir, &new);
        }
        let npm_with_fault = |dir: &Path, fault: &str| {
            h.npm_cmd(dir, true)
                .env("NPM_REFLINK_TEST_FAULT", fault)
                .arg("install")
                .output()
                .unwrap()
        };

        let fast = h
            .npm_cmd(&slow, true)
            .env("NPM_REFLINK_TIMEOUT_MS", "3000")
            .env("NPM_REFLINK_TEST_SESSION_PUBLISH_DELAY_MS", "5000")
            .arg("install")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&fast.stderr);
        assert!(
            fast.status.success()
                && stderr.contains("post-resolve: publication granted in ")
                && stderr.contains("test delay: NPM_REFLINK_TEST_SESSION_PUBLISH_DELAY_MS=5000")
                && post_resolved(&stderr),
            "the granted run outlives the timeout and installs the tree:\n{stderr}"
        );
        assert_eq!(summary(&fast), summary(&plain), "summary");
        assert_projects_match(&vanilla, &slow);

        let fast = npm_with_fault(&rolled_back, "in-place-hidden-lockfile");
        let stderr = String::from_utf8_lossy(&fast.stderr);
        assert!(
            fast.status.success()
                && stderr.contains(
                    "post-resolve fast-path: fallback: fast-path exited with status 1, rolled back"
                )
                && !stderr.contains("post-resolve fast-path: status="),
            "the rolled-back run declines and npm installs:\n{stderr}"
        );
        assert_eq!(summary(&fast), summary(&plain), "summary");
        assert_projects_match(&vanilla, &rolled_back);

        let lock_before = fs::read_to_string(stopped.join("package-lock.json")).unwrap();
        let fast = npm_with_fault(&stopped, "in-place-committed");
        let stderr = String::from_utf8_lossy(&fast.stderr);
        assert!(
            !fast.status.success()
                && stderr.contains("the Fast-Path Install stopped while it updated node_modules")
                && stderr.contains("fast-path exited with status 86")
                && !stderr.contains("post-resolve fast-path: fallback"),
            "the install fails without npm's reify:\n{stderr}"
        );
        assert_eq!(
            fs::read_to_string(stopped.join("package-lock.json")).unwrap(),
            lock_before,
            "package-lock.json is left alone"
        );
        h.npm(&stopped, true, &["install"]);
        assert_projects_match(&vanilla, &stopped);
    }

    /// The hook's timeout ends a post-resolve run that staged its packages and never asked to
    /// publish with `SIGTERM`, which skips the run's own cleanup. The hook then removes every
    /// staging tree the run announced before npm's reify installs: hoisted and `linked` updates
    /// in place and a fresh install all leave what vanilla npm leaves, with no staging tree
    /// beside or inside a `node_modules`.
    #[test]
    fn post_resolve_removes_what_a_run_it_ended_staged() {
        if !assert_npm_available() || !cfg!(debug_assertions) {
            return;
        }
        let h = Harness::new();
        let old = h.project_files("gen-old", OLD);
        let new = manifest_only(&h.project_files("gen-new", NEW));
        // Fills the Package Store, so the fresh install is a post-resolve one too.
        let warm = h.dir("ended-warm");
        write_project(&warm, &new);
        h.npm(&warm, true, &["install"]);
        for (label, strategy, fresh) in [
            ("ended", Strategy::Hoisted, false),
            ("ended-linked", Strategy::Linked, false),
            ("ended-fresh", Strategy::Hoisted, true),
        ] {
            if !resolves_with_fast_path(strategy) {
                continue;
            }
            let vanilla = h.dir_for(&format!("{label}-vanilla"), strategy);
            let hooked = h.dir_for(&format!("{label}-hooked"), strategy);
            for (dir, is_hooked) in [(&vanilla, false), (&hooked, true)] {
                if !fresh {
                    write_project(dir, &old);
                    h.npm(dir, is_hooked, &["ci"]);
                }
                write_project(dir, &new);
            }
            let plain = h.npm(&vanilla, false, &["install"]);
            let fast = h
                .npm_cmd(&hooked, true)
                .env("NPM_REFLINK_TIMEOUT_MS", "3000")
                .env("NPM_REFLINK_TEST_POST_RESOLVE_ASK_DELAY_MS", "60000")
                .arg("install")
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&fast.stderr);
            assert_eq!(
                reflink_temps(&hooked),
                Vec::<String>::new(),
                "{label}: no staging tree is left:\n{stderr}"
            );
            assert!(
                fast.status.success()
                    && stderr.contains("test delay: NPM_REFLINK_TEST_POST_RESOLVE_ASK_DELAY_MS")
                    && stderr.contains(
                        "post-resolve fast-path: fallback: fast-path timed out after 3000 ms"
                    )
                    && stderr.contains("post-resolve fast-path: removing ")
                    && !stderr.contains("post-resolve: publication granted"),
                "{label}: the hook ends the run, removes its staging trees and npm installs:\n{stderr}"
            );
            assert_eq!(summary(&fast), summary(&plain), "{label}: summary");
            assert_projects_match(&vanilla, &hooked);
        }
    }
}
