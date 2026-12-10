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
            let dir = self.dir(name);
            let deps: serde_json::Map<String, Value> = deps
                .iter()
                .map(|(name, range)| ((*name).to_owned(), json!(range)))
                .collect();
            let manifest = json!({ "name": "in-place", "version": "1.0.0", "dependencies": deps });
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

    #[test]
    fn in_place_update_matches_npm() {
        if !assert_npm_available() {
            return;
        }
        let h = Harness::new();
        let old = h.project_files("gen-old", OLD);
        let new = h.project_files("gen-new", NEW);

        for (label, from, to) in [("old-to-new", &old, &new), ("new-to-old", &new, &old)] {
            let vanilla = h.dir(&format!("{label}-vanilla"));
            let hooked = h.dir(&format!("{label}-hooked"));
            for (dir, is_hooked) in [(&vanilla, false), (&hooked, true)] {
                write_project(dir, from);
                h.npm(dir, is_hooked, &["ci"]);
                add_build_output(dir);
                write_project(dir, to);
            }

            let plain = h.npm(&vanilla, false, &["install"]);
            let fast = h.npm(&hooked, true, &["install"]);
            let fast_stderr = String::from_utf8_lossy(&fast.stderr);
            assert!(
                fast_stderr.contains("[npm-reflink] in-place update:")
                    && fast_stderr.contains("fast-path status=done"),
                "{label}: expected an in-place Fast-Path update:\n{fast_stderr}"
            );
            assert_eq!(summary(&fast), summary(&plain), "{label}: summary");
            assert_projects_match(&vanilla, &hooked);
            for dir in [&vanilla, &hooked] {
                assert_eq!(
                    fs::read_to_string(dir.join("node_modules/keep/build/out.txt")).unwrap(),
                    "built\n",
                    "{label}: build output of a kept package"
                );
            }

            // The updated tree is up to date for both.
            let plain = h.npm(&vanilla, false, &["install"]);
            let fast = h.npm(&hooked, true, &["install"]);
            let fast_stderr = String::from_utf8_lossy(&fast.stderr);
            assert!(
                fast_stderr.contains("fast-path status=noop"),
                "{label}: the next install must be a no-op:\n{fast_stderr}"
            );
            assert_eq!(summary(&fast), summary(&plain), "{label}: second summary");
            assert_projects_match(&vanilla, &hooked);
        }
    }
}
