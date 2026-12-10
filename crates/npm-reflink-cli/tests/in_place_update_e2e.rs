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
    ];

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
                    manifest["bin"] = json!({ bin: "cli.js" });
                }
                let pkg_bytes = serde_json::to_vec_pretty(&manifest).unwrap();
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
                let packument = packuments.entry(pkg.name).or_insert_with(
                    || json!({ "name": pkg.name, "dist-tags": {}, "versions": {} }),
                );
                packument["versions"][pkg.version] = manifest;
                packument["dist-tags"]["latest"] = json!(pkg.version);
            }
            for (name, packument) in packuments {
                routes.insert(
                    format!("/{}", name.replace('/', "%2f")),
                    serde_json::to_vec(&packument).unwrap(),
                );
            }
            routes
        })
    }

    struct Harness {
        tmp: TempDir,
        registry: LocalTarballRegistry,
        hook: PathBuf,
    }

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
            let dir = self.tmp.path().join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join(".npmrc"),
                format!("registry={}/\n", self.registry.url("")),
            )
            .unwrap();
            dir
        }

        fn npm(&self, dir: &Path, hooked: bool, args: &[&str]) -> Output {
            let cache = dir.with_extension("cache");
            let mut cmd = if hooked {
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
            };
            let out = cmd.args(args).output().unwrap();
            assert!(
                out.status.success(),
                "npm {args:?} (hooked={hooked}) failed in `{}`:\nstdout:\n{}\nstderr:\n{}",
                dir.display(),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            out
        }

        /// The `package.json` and `package-lock.json` vanilla npm writes for `deps`.
        fn project_files(&self, name: &str, deps: &[(&str, &str)]) -> (String, String) {
            self.project_files_with(name, deps, false)
        }

        /// [`Harness::project_files`], with the workspace [`write_workspace`] writes when
        /// `workspace` is set.
        fn project_files_with(
            &self,
            name: &str,
            deps: &[(&str, &str)],
            workspace: bool,
        ) -> (String, String) {
            let dir = self.dir(name);
            let deps: serde_json::Map<String, Value> = deps
                .iter()
                .map(|(name, range)| ((*name).to_owned(), json!(range)))
                .collect();
            let mut manifest =
                json!({ "name": "in-place", "version": "1.0.0", "dependencies": deps });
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
            (
                fs::read_to_string(dir.join("package.json")).unwrap(),
                fs::read_to_string(dir.join("package-lock.json")).unwrap(),
            )
        }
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

    fn write_project(dir: &Path, (manifest, lock): &(String, String)) {
        fs::write(dir.join("package.json"), manifest).unwrap();
        fs::write(dir.join("package-lock.json"), lock).unwrap();
    }

    /// Writes build output into `node_modules/keep` and then touches the Hidden Lockfile, as an
    /// install script would before npm saves it.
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

    fn assert_projects_match(vanilla: &Path, hooked: &Path) {
        assert_trees_match_npm(
            &snapshot_tree(&vanilla.join("node_modules")),
            &snapshot_tree(&hooked.join("node_modules")),
            false,
        );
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

    /// Installs `from` with vanilla and hooked npm, adds build output to `keep`, and then
    /// [`check_next`] to `to`. Returns the vanilla and hooked projects.
    fn check_update(
        h: &Harness,
        label: &str,
        from: &(String, String),
        to: &(String, String),
    ) -> (PathBuf, PathBuf) {
        let vanilla = h.dir(&format!("{label}-vanilla"));
        let hooked = h.dir(&format!("{label}-hooked"));
        for (dir, is_hooked) in [(&vanilla, false), (&hooked, true)] {
            write_project(dir, from);
            h.npm(dir, is_hooked, &["ci"]);
            add_build_output(dir);
        }
        check_next(h, label, &vanilla, &hooked, to);
        (vanilla, hooked)
    }

    /// Switches both installed projects to `to` and runs `npm install` twice. Each run must leave
    /// what vanilla npm leaves. The first must update in place, and the second must be a no-op
    /// where npm's is up to date.
    fn check_next(h: &Harness, label: &str, vanilla: &Path, hooked: &Path, to: &(String, String)) {
        for dir in [vanilla, hooked] {
            write_project(dir, to);
        }

        let plain = h.npm(vanilla, false, &["install"]);
        let fast = h.npm(hooked, true, &["install"]);
        let fast_stderr = String::from_utf8_lossy(&fast.stderr);
        let in_place = fast_stderr.contains("[npm-reflink] in-place update: added=")
            && fast_stderr.contains("fast-path status=done");
        assert!(
            in_place,
            "{label}: expected an in-place Fast-Path update:\n{fast_stderr}"
        );
        assert_eq!(summary(&fast), summary(&plain), "{label}: summary");
        assert_projects_match(vanilla, hooked);
        for dir in [vanilla, hooked] {
            assert_eq!(
                fs::read_to_string(dir.join("node_modules/keep/build/out.txt")).unwrap(),
                "built\n",
                "{label}: build output of a kept package"
            );
        }

        // The next install changes what npm's changes, and nothing when npm's is up to date.
        let plain = h.npm(vanilla, false, &["install"]);
        let fast = h.npm(hooked, true, &["install"]);
        let fast_stderr = String::from_utf8_lossy(&fast.stderr);
        if summary(&plain) == "up to date" {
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
        check_next(&h, "remove-taken-tool", &vanilla, &hooked, &one);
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
            let out = h.npm(&dir, is_hooked, &["install"]);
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
}
