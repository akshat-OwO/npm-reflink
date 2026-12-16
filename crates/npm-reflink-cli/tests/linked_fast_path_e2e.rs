//! End-to-end parity tests for `install-strategy=linked` on the Fast-Path Install across
//! modern npm 11 and npm 12+ (and clean Extract Hook fallback on npm 10).

#[cfg(test)]
mod common;

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Output,
};

use common::*;
use serde_json::{Value, json};

#[cfg(test)]
struct LinkedPkg {
    name: &'static str,
    version: &'static str,
    manifest: Value,
    files: Vec<(&'static str, &'static [u8], u32)>,
}

/// A lifecycle script that appends one JSON line to `$INIT_CWD/scripts.log`: the event, the
/// package, and the environment npm gives the script, with paths relative to `INIT_CWD`.
#[cfg(test)]
const SCRIPT_ENV_LOGGER: &str = r#"node -e "const e = process.env, p = require('path'), rel = (v) => v === undefined ? '<unset>' : v.split(p.delimiter).map((s) => s.startsWith(e.INIT_CWD) ? p.relative(e.INIT_CWD, s) : s).join(p.delimiter); require('fs').appendFileSync(p.join(e.INIT_CWD, 'scripts.log'), JSON.stringify([e.npm_lifecycle_event, e.npm_package_name, rel(process.cwd()), rel(e.npm_package_json), rel(e.npm_package_resolved), rel(e.npm_package_integrity), e.npm_package_optional, e.npm_package_dev, e.npm_package_peer, e.npm_package_dev_optional, rel(e.NODE_PATH)]) + '\n')""#;

/// A lifecycle script that appends one JSON line to `$INIT_CWD/bins.log`: the event, the package,
/// and where the `tool` bin points at the root and in `bin-host`'s store folder.
#[cfg(test)]
const BIN_OBSERVER: &str = r#"node -e "const fs = require('fs'), p = require('path'), nm = p.join(process.env.INIT_CWD, 'node_modules'), read = (f) => { try { return fs.readlinkSync(f); } catch { return null; } }; let store = []; try { store = fs.readdirSync(p.join(nm, '.store')).filter((d) => d.startsWith('bin-host@')).sort().map((d) => read(p.join(nm, '.store', d, 'node_modules/.bin/tool'))); } catch {} fs.appendFileSync(p.join(process.env.INIT_CWD, 'bins.log'), JSON.stringify([process.env.npm_lifecycle_event, process.env.npm_package_name, read(p.join(nm, '.bin/tool')), store]) + '\n')""#;

#[cfg(test)]
fn linked_fixture_packages() -> Vec<LinkedPkg> {
    vec![
        LinkedPkg {
            name: "@scope/cli",
            version: "1.0.0",
            manifest: json!({
                "bin": { "scope-cli": "bin/cli.js" }
            }),
            files: vec![
                ("index.js", b"module.exports = 'scope-cli';\n", 0o644),
                (
                    "bin/cli.js",
                    b"#!/usr/bin/env node\nconsole.log('scope-cli');\n",
                    0o644,
                ),
            ],
        },
        LinkedPkg {
            name: "@scope/lib",
            version: "1.0.0",
            manifest: json!({
                "dependencies": { "@scope/cli": "^1.0.0" }
            }),
            files: vec![("index.js", b"module.exports = 'scope-lib';\n", 0o644)],
        },
        LinkedPkg {
            name: "shared-leaf",
            version: "1.0.0",
            manifest: json!({}),
            files: vec![("index.js", b"module.exports = 'shared';\n", 0o644)],
        },
        // Non-alphabetical dependency key order (`z-branch` before `a-branch`) to test exact
        // `treeverse.depth` diamond traversal order in `.store/<key>` hashing.
        LinkedPkg {
            name: "z-branch",
            version: "1.0.0",
            manifest: json!({
                "dependencies": { "shared-leaf": "^1.0.0" }
            }),
            files: vec![("index.js", b"module.exports = 'z';\n", 0o644)],
        },
        LinkedPkg {
            name: "a-branch",
            version: "1.0.0",
            manifest: json!({
                "dependencies": { "shared-leaf": "^1.0.0" }
            }),
            files: vec![("index.js", b"module.exports = 'a';\n", 0o644)],
        },
        LinkedPkg {
            name: "diamond-top",
            version: "1.0.0",
            manifest: json!({
                "dependencies": {
                    "z-branch": "^1.0.0",
                    "a-branch": "^1.0.0"
                }
            }),
            files: vec![("index.js", b"module.exports = 'diamond';\n", 0o644)],
        },
        // Mutual dependency cycle: `cyc-a <-> cyc-b`.
        LinkedPkg {
            name: "cyc-a",
            version: "1.0.0",
            manifest: json!({
                "dependencies": { "cyc-b": "^1.0.0" }
            }),
            files: vec![("index.js", b"module.exports = 'cyc-a';\n", 0o644)],
        },
        LinkedPkg {
            name: "cyc-b",
            version: "1.0.0",
            manifest: json!({
                "dependencies": { "cyc-a": "^1.0.0" }
            }),
            files: vec![("index.js", b"module.exports = 'cyc-b';\n", 0o644)],
        },
        // Optional peer declared only in `peerDependenciesMeta`.
        LinkedPkg {
            name: "opt-peer",
            version: "1.0.0",
            manifest: json!({}),
            files: vec![("index.js", b"module.exports = 'opt-peer';\n", 0o644)],
        },
        LinkedPkg {
            name: "opt-consumer",
            version: "1.0.0",
            manifest: json!({
                "peerDependenciesMeta": {
                    "opt-peer": { "optional": true }
                }
            }),
            files: vec![("index.js", b"module.exports = 'opt-consumer';\n", 0o644)],
        },
        // Real target of an `npm:` alias dependency.
        LinkedPkg {
            name: "real-pkg",
            version: "1.0.0",
            manifest: json!({
                "bin": { "real-bin": "bin.js" }
            }),
            files: vec![
                ("index.js", b"module.exports = 'real';\n", 0o644),
                (
                    "bin.js",
                    b"#!/usr/bin/env node\nconsole.log('real');\n",
                    0o644,
                ),
            ],
        },
        // Dev-only package to verify `--omit=dev`.
        LinkedPkg {
            name: "dev-tool",
            version: "1.0.0",
            manifest: json!({}),
            files: vec![("index.js", b"module.exports = 'dev';\n", 0o644)],
        },
        // Package whose postinstall script requires its sibling dependency and checks NODE_PATH.
        LinkedPkg {
            name: "scripted-consumer",
            version: "1.0.0",
            manifest: json!({
                "dependencies": { "shared-leaf": "^1.0.0" },
                "scripts": {
                    "postinstall": "node -e \"const fs = require('fs'); const leaf = require('shared-leaf'); const hasNodePath = Boolean(process.env.NODE_PATH && process.env.NODE_PATH.includes('.store')); fs.writeFileSync('built.json', JSON.stringify({ leaf, hasNodePath, integrity: process.env.npm_package_integrity }));\""
                }
            }),
            files: vec![("index.js", b"module.exports = 'scripted';\n", 0o644)],
        },
        // A retained package with a platform-compatible transitive optional dependency and a
        // platform-incompatible (inert) one: under `--omit=optional`, npm skips `opt-leaf` but
        // still hashes it into `opt-host`'s `node_modules/.store` key; `opt-inert` never counts.
        LinkedPkg {
            name: "opt-leaf",
            version: "1.0.0",
            manifest: json!({}),
            files: vec![("index.js", b"module.exports = 'opt-leaf';\n", 0o644)],
        },
        LinkedPkg {
            name: "opt-inert",
            version: "1.0.0",
            manifest: json!({ "os": ["aix"] }),
            files: vec![("index.js", b"module.exports = 'opt-inert';\n", 0o644)],
        },
        LinkedPkg {
            name: "opt-host",
            version: "1.0.0",
            manifest: json!({
                "optionalDependencies": { "opt-leaf": "^1.0.0", "opt-inert": "^1.0.0" }
            }),
            files: vec![("index.js", b"module.exports = 'opt-host';\n", 0o644)],
        },
        // A retained package whose peer is reachable only through it: under `--omit=peer`, npm
        // skips `peer-leaf` but still hashes it into `peer-host`'s key.
        LinkedPkg {
            name: "peer-leaf",
            version: "1.0.0",
            manifest: json!({}),
            files: vec![("index.js", b"module.exports = 'peer-leaf';\n", 0o644)],
        },
        LinkedPkg {
            name: "peer-host",
            version: "1.0.0",
            manifest: json!({
                "peerDependencies": { "peer-leaf": "^1.0.0" }
            }),
            files: vec![("index.js", b"module.exports = 'peer-host';\n", 0o644)],
        },
        // An optional dependency shipping an `npm-shrinkwrap.json` with a required registry child:
        // under `--omit=optional`, npm still expands its inner graph into the outer one.
        LinkedPkg {
            name: "sw-child",
            version: "1.0.0",
            manifest: json!({}),
            files: vec![("index.js", b"module.exports = 'sw-child';\n", 0o644)],
        },
        LinkedPkg {
            name: "sw-pkg",
            version: "1.0.0",
            manifest: json!({
                "dependencies": { "sw-child": "^1.0.0" },
                "_hasShrinkwrap": true
            }),
            files: vec![
                ("index.js", b"module.exports = 'sw-pkg';\n", 0o644),
                (
                    "npm-shrinkwrap.json",
                    b"{\"name\":\"sw-pkg\",\"version\":\"1.0.0\",\"lockfileVersion\":3,\"requires\":true,\"packages\":{\"\":{\"name\":\"sw-pkg\",\"version\":\"1.0.0\",\"dependencies\":{\"sw-child\":\"^1.0.0\"}},\"node_modules/sw-child\":{\"version\":\"1.0.0\"}}}\n",
                    0o644,
                ),
            ],
        },
        LinkedPkg {
            name: "sw-host",
            version: "1.0.0",
            manifest: json!({
                "optionalDependencies": { "sw-pkg": "^1.0.0" }
            }),
            files: vec![("index.js", b"module.exports = 'sw-host';\n", 0o644)],
        },
        // Package with `bundleDependencies` to verify clean pre-touch fallback under `linked`.
        // A registry package whose dependencies resolve to workspace links: a required one and an
        // optional one (`linked_optional_workspace_dependencies_match_vanilla`).
        LinkedPkg {
            name: "ws-needer",
            version: "1.0.0",
            manifest: json!({
                "dependencies": { "ws-plain": "^1.0.0" },
                "optionalDependencies": { "ws-opt": "^2.0.0" }
            }),
            files: vec![("index.js", b"module.exports = 'ws-needer';\n", 0o644)],
        },
        // A package and its dependency declaring the same bin, the package sorting first (as
        // `@playwright/test` and `playwright` do). Their bins are executable in the tarball, as
        // `npm pack` writes them (#122).
        LinkedPkg {
            name: "pw-core",
            version: "1.0.0",
            manifest: json!({ "bin": { "pw": "cli.js" } }),
            files: vec![("cli.js", b"#!/usr/bin/env node\nconsole.log('pw-core');\n", 0o755)],
        },
        LinkedPkg {
            name: "a-pw-test",
            version: "1.0.0",
            manifest: json!({
                "bin": { "pw": "cli.js" },
                "dependencies": { "pw-core": "1.0.0" }
            }),
            files: vec![(
                "cli.js",
                b"#!/usr/bin/env node\nconsole.log('a-pw-test');\n",
                0o755,
            )],
        },
        // Two packages declaring the same bins, with tarballs that store them without every
        // execute bit, as a package published from Windows can (#122). `a-mode` sorts first and
        // wins each `.bin` link, so only `bin-links` touches its bins; `mode-core` loses them.
        LinkedPkg {
            name: "a-mode",
            version: "1.0.0",
            manifest: json!({
                "bin": { "mode": "cli.js", "mode-owner": "bin/crlf.js" }
            }),
            files: vec![
                ("cli.js", b"#!/usr/bin/env node\nconsole.log('a-mode');\n", 0o644),
                (
                    "bin/crlf.js",
                    b"#!/usr/bin/env node\r\nconsole.log('a-mode crlf');\r\n",
                    0o644,
                ),
            ],
        },
        LinkedPkg {
            name: "mode-core",
            version: "1.0.0",
            manifest: json!({
                "bin": { "mode": "cli.js", "mode-owner": "bin/owner.js" }
            }),
            files: vec![
                ("cli.js", b"#!/usr/bin/env node\nconsole.log('mode-core');\n", 0o644),
                (
                    "bin/owner.js",
                    b"#!/usr/bin/env node\nconsole.log('mode-core owner');\n",
                    0o744,
                ),
                ("lib.js", b"module.exports = 'mode-core';\n", 0o644),
            ],
        },
        // Declares a bin its registry manifest leaves out (see `PACKUMENT_OMITS_BIN`), so pacote
        // never marks it executable when it extracts by manifest.
        LinkedPkg {
            name: "mode-drift",
            version: "1.0.0",
            manifest: json!({
                "bin": { "mode": "cli.js" }
            }),
            files: vec![(
                "cli.js",
                b"#!/usr/bin/env node\nconsole.log('mode-drift');\n",
                0o644,
            )],
        },
        // Declares no bin in its tarball's `package.json`, while its registry manifest adds one
        // (see `PACKUMENT_ONLY_BIN`), so pacote marks it executable only when extracting by
        // manifest (no `resolved`).
        LinkedPkg {
            name: "mode-manifest-only",
            version: "1.0.0",
            manifest: json!({}),
            files: vec![(
                "cli.js",
                b"#!/usr/bin/env node\nconsole.log('mode-manifest-only');\n",
                0o644,
            )],
        },
        // Sorts after the `ws-tool` workspace, which declares the same bin.
        LinkedPkg {
            name: "zz-tool",
            version: "1.0.0",
            manifest: json!({ "bin": { "tool": "cli.js" } }),
            files: vec![("cli.js", b"#!/usr/bin/env node\nconsole.log('zz-tool');\n", 0o755)],
        },
        // A store package with a script that depends on the `ws-scripted` workspace, so a store
        // link inside its `.store` folder targets the workspace.
        LinkedPkg {
            name: "ws-scripted-user",
            version: "1.0.0",
            manifest: json!({
                "dependencies": { "ws-scripted": "^1.0.0" },
                "scripts": { "postinstall": SCRIPT_ENV_LOGGER }
            }),
            files: vec![(
                "index.js",
                b"module.exports = 'ws-scripted-user';\n",
                0o644,
            )],
        },
        // Declares the `ws-tool` workspace's bin and depends on the workspace, so under `linked`
        // a store link inside its store folder targets the workspace.
        LinkedPkg {
            name: "bin-host",
            version: "1.0.0",
            manifest: json!({
                "bin": { "tool": "cli.js" },
                "dependencies": { "ws-tool": "^1.0.0" }
            }),
            files: vec![(
                "cli.js",
                b"#!/usr/bin/env node\nconsole.log('bin-host');\n",
                0o755,
            )],
        },
        LinkedPkg {
            name: "bundled-host",
            version: "1.0.0",
            manifest: json!({
                "dependencies": { "inner-bundled": "1.0.0" },
                "bundleDependencies": ["inner-bundled"]
            }),
            files: vec![
                ("index.js", b"module.exports = 'bundled-host';\n", 0o644),
                (
                    "node_modules/inner-bundled/package.json",
                    b"{\"name\":\"inner-bundled\",\"version\":\"1.0.0\"}\n",
                    0o644,
                ),
                (
                    "node_modules/inner-bundled/index.js",
                    b"module.exports = 'inner';\n",
                    0o644,
                ),
            ],
        },
    ]
}

/// Packages whose registry manifest leaves out the `bin` their tarball's `package.json` declares.
#[cfg(test)]
const PACKUMENT_OMITS_BIN: &[&str] = &["mode-drift"];

/// Packages whose registry manifest declares a `bin` absent from their tarball's `package.json`.
#[cfg(test)]
const PACKUMENT_ONLY_BIN: &[(&str, &str, &str)] = &[("mode-manifest-only", "mode", "cli.js")];

#[cfg(test)]
fn start_linked_registry() -> LocalTarballRegistry {
    LocalTarballRegistry::start_with(|base| {
        let mut routes: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut packuments: BTreeMap<&'static str, Value> = BTreeMap::new();

        for pkg in linked_fixture_packages() {
            let mut manifest = pkg.manifest.clone();
            let obj = manifest.as_object_mut().unwrap();
            obj.insert("name".to_owned(), json!(pkg.name));
            obj.insert("version".to_owned(), json!(pkg.version));
            let pkg_json = serde_json::to_vec(&manifest).unwrap();

            let mut entries: Vec<(&str, &[u8], u32)> =
                vec![("package.json", pkg_json.as_slice(), 0o644)];
            entries.extend(pkg.files.iter().copied());
            let (tgz, integrity) = build_tgz(&entries);

            let basename = pkg.name.rsplit('/').next().unwrap();
            let tarball_path = format!("/{}/-/{basename}-{}.tgz", pkg.name, pkg.version);
            manifest["dist"] = json!({
                "tarball": format!("{base}{tarball_path}"),
                "integrity": integrity.to_sri(),
            });
            if manifest.get("scripts").is_some() {
                manifest["hasInstallScript"] = json!(true);
            }
            if PACKUMENT_OMITS_BIN.contains(&pkg.name) {
                manifest.as_object_mut().unwrap().remove("bin");
            }
            if let Some(&(_, bin_name, bin_target)) = PACKUMENT_ONLY_BIN
                .iter()
                .find(|&&(name, _, _)| name == pkg.name)
            {
                manifest["bin"] = json!({ bin_name: bin_target });
            }
            routes.insert(tarball_path, tgz);

            let packument = packuments
                .entry(pkg.name)
                .or_insert_with(|| json!({"name": pkg.name, "dist-tags": {}, "versions": {}}));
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

#[cfg(test)]
struct LinkedHarness {
    tmp: tempfile::TempDir,
    registry: LocalTarballRegistry,
    hook: PathBuf,
    store: PathBuf,
}

#[cfg(test)]
impl LinkedHarness {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let registry = start_linked_registry();
        let hook = write_isolated_hook(&tmp.path().join("home"));
        let store = tmp.path().join("store");
        Self {
            tmp,
            registry,
            hook,
            store,
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.tmp.path().join(rel)
    }

    fn write_npmrc_at(&self, dir: &Path, extra: &str) {
        fs::create_dir_all(dir).unwrap();
        self.write_npmrc(dir, extra);
    }

    fn write_npmrc(&self, dir: &Path, extra: &str) {
        fs::write(
            dir.join(".npmrc"),
            format!("registry={}/\n{extra}", self.registry.url("")),
        )
        .unwrap();
    }

    /// Runs plain npm, which may fail.
    fn vanilla_output(&self, dir: &Path, args: &[&str]) -> Output {
        let cache = dir.with_extension("vanilla-cache");
        isolated_npm_cmd(dir, self.tmp.path(), &cache)
            .args(args)
            .output()
            .unwrap()
    }

    fn vanilla(&self, dir: &Path, args: &[&str]) -> Output {
        let out = self.vanilla_output(dir, args);
        assert!(
            out.status.success(),
            "vanilla npm {args:?} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    /// Runs plain npm like [`Self::vanilla`], or returns `None` when an npm without the modern
    /// linked layout fails with `old_npm_error`, as npm 11.1's `linked` reifier does on some
    /// workspace graphs (`Cannot read properties of undefined`). Any other failure fails the test,
    /// so a fixture error that fails plain and hooked npm alike can't pass for it. The hooked run
    /// must then fail the same way from the same project and leave the same files, because the
    /// Fast-Path leaves such an npm's `linked` installs to npm before it changes anything. Modern
    /// npm must succeed.
    fn vanilla_unless_npm_fails(
        &self,
        dir: &Path,
        args: &[&str],
        old_npm_error: &str,
    ) -> Option<Output> {
        let hooked = dir.with_extension("hooked-copy");
        copy_dir_recursive(dir, &hooked);
        let out = self.vanilla_output(dir, args);
        if out.status.success() || active_npm_supports_modern_linked_layout() {
            fs::remove_dir_all(&hooked).unwrap();
            assert!(
                out.status.success(),
                "vanilla npm {args:?} failed:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            return Some(out);
        }
        let v_err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(
            npm_error_lines(&v_err).contains(&old_npm_error),
            "vanilla npm {args:?} failed without `{old_npm_error}`:\n{v_err}"
        );
        let hooked_out = self.hooked_output(&hooked, args);
        let h_err = String::from_utf8_lossy(&hooked_out.stderr);
        assert_eq!(
            hooked_out.status.code(),
            out.status.code(),
            "npm {args:?} exit code:\nvanilla: {v_err}\nhooked: {h_err}"
        );
        assert_eq!(
            npm_error_lines(&h_err),
            npm_error_lines(&v_err),
            "npm {args:?} errors"
        );
        assert!(
            !h_err.contains("fast-path status=done"),
            "npm {args:?}: the Fast-Path must leave this install to npm:\n{h_err}"
        );
        let node_modules = |root: &Path| {
            let path = root.join("node_modules");
            path.exists().then(|| snapshot_tree(&path))
        };
        assert_eq!(
            node_modules(&hooked),
            node_modules(dir),
            "npm {args:?}: node_modules"
        );
        assert_eq!(
            fs::read(hooked.join("package-lock.json")).ok(),
            fs::read(dir.join("package-lock.json")).ok(),
            "npm {args:?}: package-lock.json"
        );
        None
    }

    /// Runs npm with the hook, which may fail.
    fn hooked_output(&self, dir: &Path, args: &[&str]) -> Output {
        self.hooked_output_with_env(dir, args, &[])
    }

    fn hooked_output_with_env(&self, dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
        let cache = self.path("shared-hook-cache");
        hooked_npm_cmd(dir, self.tmp.path(), &cache, &self.store, &self.hook, true)
            .args(args)
            .envs(env.iter().copied())
            .output()
            .unwrap()
    }

    fn hooked(&self, dir: &Path, args: &[&str]) -> Output {
        self.hooked_with_env(dir, args, &[])
    }

    fn hooked_with_env(&self, dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
        let out = self.hooked_output_with_env(dir, args, env);
        assert!(
            out.status.success(),
            "hooked npm {args:?} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }
}

#[cfg(test)]
fn assert_dir_parity(vanilla: &Path, hooked: &Path, label: &str) {
    let v_nm = vanilla.join("node_modules");
    let h_nm = hooked.join("node_modules");
    assert_eq!(
        v_nm.exists(),
        h_nm.exists(),
        "{label}: node_modules existence"
    );
    if v_nm.exists() {
        assert_trees_match_npm(&snapshot_tree(&v_nm), &snapshot_tree(&h_nm), false);
    }
    let v_lock = fs::read_to_string(vanilla.join("package-lock.json")).unwrap();
    let h_lock = fs::read_to_string(hooked.join("package-lock.json")).unwrap();
    assert_eq!(v_lock, h_lock, "{label}: package-lock.json");
}

#[cfg(test)]
fn assert_ws_nm_parity(vanilla: &Path, hooked: &Path, ws_rel: &str, label: &str) {
    let v_nm = vanilla.join(ws_rel).join("node_modules");
    let h_nm = hooked.join(ws_rel).join("node_modules");
    assert_eq!(
        v_nm.exists(),
        h_nm.exists(),
        "{label}: {ws_rel}/node_modules existence"
    );
    if v_nm.exists() {
        assert_trees_match_npm(&snapshot_tree(&v_nm), &snapshot_tree(&h_nm), false);
    }
}

#[test]
fn linked_fast_path_matches_vanilla_across_complex_graph() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let modern = active_npm_supports_modern_linked_layout();

    let template = h.path("template");
    fs::create_dir_all(template.join("packages/ws-declared/bin")).unwrap();
    fs::create_dir_all(template.join("packages/ws-undeclared")).unwrap();
    h.write_npmrc(&template, "install-strategy=linked\n");
    fs::write(
        template.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "linked-monorepo",
            "version": "1.0.0",
            "workspaces": ["packages/*"],
            "dependencies": {
                "@scope/lib": "^1.0.0",
                "diamond-top": "^1.0.0",
                "cyc-a": "^1.0.0",
                "opt-consumer": "^1.0.0",
                "opt-peer": "^1.0.0",
                "my-alias": "npm:real-pkg@^1.0.0",
                "scripted-consumer": "^1.0.0",
                "ws-declared": "*"
            },
            "devDependencies": {
                "dev-tool": "^1.0.0"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        template.join("packages/ws-declared/package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "ws-declared",
            "version": "1.0.0",
            "bin": { "ws-bin": "bin/run.js" },
            "dependencies": { "@scope/cli": "^1.0.0" },
            "scripts": {
                "postinstall": "node -e \"require('fs').writeFileSync('ws-declared.ok', '1')\""
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        template.join("packages/ws-declared/bin/run.js"),
        "#!/usr/bin/env node\nconsole.log('ws');\n",
    )
    .unwrap();
    fs::write(
        template.join("packages/ws-undeclared/package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "ws-undeclared",
            "version": "1.0.0",
            "dependencies": {
                "@scope/cli": "^1.0.0",
                "ws-declared": "*"
            },
            "scripts": {
                "postinstall": "node -e \"require('fs').writeFileSync('ws-undeclared.ok', '1')\""
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Generate lockfile with vanilla npm.
    h.vanilla(
        &template,
        &["install", "--package-lock-only", "--no-audit", "--no-fund"],
    );

    // Vanilla `npm ci`.
    let vanilla = h.path("vanilla");
    copy_dir_recursive(&template, &vanilla);
    let v_out = h.vanilla(&vanilla, &["ci", "--no-audit", "--no-fund"]);
    assert!(
        vanilla.join("node_modules/.store").is_dir(),
        "vanilla npm must create node_modules/.store"
    );

    // Hooked `npm ci` (cold Package Store: prefetch + done on modern npm; fallback on npm 10).
    let cold = h.path("cold");
    copy_dir_recursive(&template, &cold);
    let cold_out = h.hooked(&cold, &["ci", "--no-audit", "--no-fund"]);
    let cold_err = String::from_utf8_lossy(&cold_out.stderr);
    if modern {
        assert!(
            cold_err.contains("fast-path status=prefetch")
                && cold_err.contains("fast-path status=done"),
            "expected cold linked Fast-Path prefetch+done:\n{cold_err}"
        );
        // Check summary `added N packages` matches vanilla npm.
        let v_first = String::from_utf8_lossy(&v_out.stdout)
            .lines()
            .find(|l| l.starts_with("added "))
            .map(|l| l.split(" in ").next().unwrap_or(l).to_owned());
        let c_first = String::from_utf8_lossy(&cold_out.stdout)
            .lines()
            .find(|l| l.starts_with("added "))
            .map(|l| l.split(" in ").next().unwrap_or(l).to_owned());
        assert_eq!(c_first, v_first, "added summary count mismatch");
    } else {
        assert!(
            cold_err.contains("fast-path status=fallback")
                && cold_err.contains("unsupported install-strategy"),
            "expected npm 10 fallback:\n{cold_err}"
        );
    }
    assert_dir_parity(&vanilla, &cold, "cold linked ci");
    assert_ws_nm_parity(&vanilla, &cold, "packages/ws-declared", "cold linked ci");
    assert_ws_nm_parity(&vanilla, &cold, "packages/ws-undeclared", "cold linked ci");
    // npm 11 runs both workspaces' scripts; npm 12 skips them under `linked`.
    for marker in [
        "packages/ws-declared/ws-declared.ok",
        "packages/ws-undeclared/ws-undeclared.ok",
    ] {
        assert_eq!(
            cold.join(marker).is_file(),
            vanilla.join(marker).is_file(),
            "cold linked ci: {marker}"
        );
    }

    // Warm worktree `npm ci`: direct Fast-Path `done` on modern npm.
    let warm = h.path("warm");
    copy_dir_recursive(&template, &warm);
    let warm_out = h.hooked(&warm, &["ci", "--no-audit", "--no-fund"]);
    let warm_err = String::from_utf8_lossy(&warm_out.stderr);
    if modern {
        assert!(
            warm_err.contains("fast-path status=done")
                && !warm_err.contains("fast-path status=prefetch"),
            "expected warm linked Fast-Path done without prefetch:\n{warm_err}"
        );
    }
    assert_dir_parity(&vanilla, &warm, "warm linked ci");
    assert_ws_nm_parity(&vanilla, &warm, "packages/ws-declared", "warm linked ci");
    assert_ws_nm_parity(&vanilla, &warm, "packages/ws-undeclared", "warm linked ci");

    // Repeat `npm install` on the warm tree: `fast-path status=noop` on modern npm.
    let noop_out = h.hooked(&warm, &["install", "--no-audit", "--no-fund"]);
    let noop_err = String::from_utf8_lossy(&noop_out.stderr);
    if modern {
        assert!(
            noop_err.contains("fast-path status=noop"),
            "expected repeat linked npm install noop:\n{noop_err}"
        );
    }
    assert_dir_parity(&vanilla, &warm, "repeat linked install noop");

    // `--omit=dev` parity.
    let omit_vanilla = h.path("omit-vanilla");
    let omit_hooked = h.path("omit-hooked");
    copy_dir_recursive(&template, &omit_vanilla);
    copy_dir_recursive(&template, &omit_hooked);
    if h.vanilla_unless_npm_fails(
        &omit_vanilla,
        &["ci", "--omit=dev", "--no-audit", "--no-fund"],
        "npm error Cannot read properties of undefined (reading 'isProjectRoot')",
    )
    .is_none()
    {
        return;
    }
    let omit_out = h.hooked(
        &omit_hooked,
        &["ci", "--omit=dev", "--no-audit", "--no-fund"],
    );
    let omit_err = String::from_utf8_lossy(&omit_out.stderr);
    if modern {
        assert!(
            omit_err.contains("fast-path status=done"),
            "expected linked --omit=dev Fast-Path done:\n{omit_err}"
        );
    }
    assert_dir_parity(&omit_vanilla, &omit_hooked, "linked ci --omit=dev");
    assert_ws_nm_parity(
        &omit_vanilla,
        &omit_hooked,
        "packages/ws-declared",
        "linked ci --omit=dev",
    );
    assert_ws_nm_parity(
        &omit_vanilla,
        &omit_hooked,
        "packages/ws-undeclared",
        "linked ci --omit=dev",
    );
}

/// Arborist omits only root and workspace edges; a retained package keeps its edges to omitted
/// (but not inert) packages in its `node_modules/.store` key (`isolated-reifier.js#L225-L292`).
#[test]
fn linked_omit_keeps_omitted_transitive_deps_in_store_keys() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let modern = active_npm_supports_modern_linked_layout();

    let template = h.path("omit-template");
    fs::create_dir_all(&template).unwrap();
    h.write_npmrc(&template, "install-strategy=linked\n");
    fs::write(
        template.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "linked-omit",
            "version": "1.0.0",
            "dependencies": {
                "opt-host": "^1.0.0",
                "peer-host": "^1.0.0"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    h.vanilla(
        &template,
        &["install", "--package-lock-only", "--no-audit", "--no-fund"],
    );

    for flag in ["--omit=optional", "--omit=peer"] {
        let label = format!("linked ci {flag}");
        let tag = flag.trim_start_matches("--omit=");
        let vanilla = h.path(&format!("omit-{tag}-vanilla"));
        let hooked = h.path(&format!("omit-{tag}-hooked"));
        copy_dir_recursive(&template, &vanilla);
        copy_dir_recursive(&template, &hooked);
        h.vanilla(&vanilla, &["ci", flag, "--no-audit", "--no-fund"]);
        let out = h.hooked(&hooked, &["ci", flag, "--no-audit", "--no-fund"]);
        let err = String::from_utf8_lossy(&out.stderr);
        if modern {
            assert!(
                err.contains("fast-path status=done"),
                "expected {label} Fast-Path done:\n{err}"
            );
        }
        assert_dir_parity(&vanilla, &hooked, &label);

        // A hooked repeat install with the same flag recognizes the tree plain npm built.
        let npm_tree = snapshot_tree(&vanilla.join("node_modules"));
        let npm_lock = fs::read_to_string(vanilla.join("package-lock.json")).unwrap();
        let repeat = h.hooked(&vanilla, &["install", flag, "--no-audit", "--no-fund"]);
        let repeat_err = String::from_utf8_lossy(&repeat.stderr);
        if modern {
            assert!(
                repeat_err.contains("fast-path status=noop"),
                "expected repeat {label} over npm's tree to be a no-op:\n{repeat_err}"
            );
        }
        assert_eq!(
            snapshot_tree(&vanilla.join("node_modules")),
            npm_tree,
            "repeat {label} must leave npm's tree unchanged"
        );
        assert_eq!(
            fs::read_to_string(vanilla.join("package-lock.json")).unwrap(),
            npm_lock,
            "repeat {label} must leave package-lock.json unchanged"
        );
    }
}

#[test]
fn linked_and_hoisted_strategy_switching_matches_vanilla() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let modern = active_npm_supports_modern_linked_layout();

    let template = h.path("switch-template");
    fs::create_dir_all(&template).unwrap();
    h.write_npmrc(&template, "");
    fs::write(
        template.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "switch-app",
            "version": "1.0.0",
            "dependencies": {
                "@scope/lib": "^1.0.0",
                "shared-leaf": "^1.0.0"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    h.vanilla(
        &template,
        &["install", "--package-lock-only", "--no-audit", "--no-fund"],
    );

    // 1. Start hoisted, then switch to linked via CLI flag `--install-strategy=linked`.
    let proj = h.path("switch-proj");
    copy_dir_recursive(&template, &proj);
    let out = h.hooked(&proj, &["ci", "--no-audit", "--no-fund"]);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("fast-path status=done"),
        "initial hoisted ci should take Fast-Path"
    );
    assert!(!proj.join("node_modules/.store").exists());

    // `npm install --install-strategy=linked` over a hoisted tree must NOT return `noop`; it must
    // detect the mismatch (`existing-tree`) and hand off cleanly to npm.
    let sw_install = h.hooked(
        &proj,
        &[
            "install",
            "--install-strategy=linked",
            "--no-audit",
            "--no-fund",
        ],
    );
    let sw_err = String::from_utf8_lossy(&sw_install.stderr);
    assert!(
        !sw_err.contains("fast-path status=noop"),
        "switching hoisted -> linked via npm install must not noop:\n{sw_err}"
    );
    assert!(
        proj.join("node_modules/.store").is_dir(),
        "switched tree must now have node_modules/.store"
    );

    // `npm ci --install-strategy=linked` replaces hoisted tree via Fast-Path `done` on modern npm.
    let proj2 = h.path("switch-ci");
    copy_dir_recursive(&template, &proj2);
    h.hooked(&proj2, &["ci", "--no-audit", "--no-fund"]);
    let ci_linked = h.hooked(
        &proj2,
        &["ci", "--install-strategy=linked", "--no-audit", "--no-fund"],
    );
    let ci_err = String::from_utf8_lossy(&ci_linked.stderr);
    if modern {
        assert!(
            ci_err.contains("fast-path status=done"),
            "npm ci --install-strategy=linked should take Fast-Path:\n{ci_err}"
        );
    }

    let vanilla_linked = h.path("vanilla-linked");
    copy_dir_recursive(&template, &vanilla_linked);
    h.vanilla(
        &vanilla_linked,
        &["ci", "--install-strategy=linked", "--no-audit", "--no-fund"],
    );
    assert_dir_parity(&vanilla_linked, &proj2, "ci --install-strategy=linked");

    // 2. Switch linked -> hoisted via `npm install`: must detect mismatch and not `noop`.
    let back_install = h.hooked(&proj2, &["install", "--no-audit", "--no-fund"]);
    let back_err = String::from_utf8_lossy(&back_install.stderr);
    assert!(
        !back_err.contains("fast-path status=noop"),
        "switching linked -> hoisted via npm install must not noop:\n{back_err}"
    );
    // npm 11+ removes stale `node_modules/.store` when switching back to hoisted; npm 10 leaves
    // it behind in vanilla npm too.
    if modern {
        assert!(
            !proj2.join("node_modules/.store").exists(),
            "switched hoisted tree must not retain .store"
        );
    }

    // 3. Stale/orphaned `.store` entry invalidates linked `noop`.
    if modern {
        let stale = h.path("stale-store");
        copy_dir_recursive(&template, &stale);
        h.write_npmrc(&stale, "install-strategy=linked\n");
        h.hooked(&stale, &["ci", "--no-audit", "--no-fund"]);
        fs::create_dir_all(stale.join("node_modules/.store/orphan@1.0.0-abc/node_modules/orphan"))
            .unwrap();
        let after = h.hooked(&stale, &["install", "--no-audit", "--no-fund"]);
        let after_err = String::from_utf8_lossy(&after.stderr);
        assert!(
            !after_err.contains("fast-path status=noop"),
            "orphaned .store dir must invalidate linked noop:\n{after_err}"
        );
        // Where the Fast-Path updates a linked tree in place, it sweeps the orphan as npm does.
        let expected = if active_npm_supports_linked_in_place() {
            "fast-path status=done"
        } else {
            "fast-path status=fallback"
        };
        assert!(after_err.contains(expected), "{expected}:\n{after_err}");
        assert!(
            !stale.join("node_modules/.store/orphan@1.0.0-abc").exists(),
            "the install should remove orphaned .store dir"
        );
    }
}

#[test]
fn linked_unsupported_cases_fall_back_cleanly_with_parity() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();

    // Case 1: `bundleDependencies` under `install-strategy=linked` falls back cleanly.
    let bundled_tpl = h.path("bundled-tpl");
    fs::create_dir_all(&bundled_tpl).unwrap();
    h.write_npmrc(&bundled_tpl, "install-strategy=linked\nallow-remote=all\n");
    fs::write(
        bundled_tpl.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "linked-bundled",
            "version": "1.0.0",
            "dependencies": { "bundled-host": "^1.0.0" }
        }))
        .unwrap(),
    )
    .unwrap();
    h.vanilla(
        &bundled_tpl,
        &["install", "--package-lock-only", "--no-audit", "--no-fund"],
    );

    let bv = h.path("bundled-vanilla");
    let bh = h.path("bundled-hooked");
    copy_dir_recursive(&bundled_tpl, &bv);
    copy_dir_recursive(&bundled_tpl, &bh);
    h.vanilla(&bv, &["ci", "--no-audit", "--no-fund"]);
    let bh_out = h.hooked(&bh, &["ci", "--no-audit", "--no-fund"]);
    let bh_err = String::from_utf8_lossy(&bh_out.stderr);
    assert!(
        bh_err.contains("fast-path status=fallback"),
        "bundleDependencies under linked must fall back:\n{bh_err}"
    );
    assert_dir_parity(&bv, &bh, "linked bundleDependencies fallback");

    // Case 2: `--legacy-peer-deps` under `install-strategy=linked` falls back cleanly.
    let lpd_tpl = h.path("lpd-tpl");
    fs::create_dir_all(&lpd_tpl).unwrap();
    h.write_npmrc(&lpd_tpl, "install-strategy=linked\n");
    fs::write(
        lpd_tpl.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "linked-lpd",
            "version": "1.0.0",
            "dependencies": { "shared-leaf": "^1.0.0" }
        }))
        .unwrap(),
    )
    .unwrap();
    h.vanilla(
        &lpd_tpl,
        &["install", "--package-lock-only", "--no-audit", "--no-fund"],
    );

    let lv = h.path("lpd-vanilla");
    let lh = h.path("lpd-hooked");
    copy_dir_recursive(&lpd_tpl, &lv);
    copy_dir_recursive(&lpd_tpl, &lh);
    h.vanilla(
        &lv,
        &["ci", "--legacy-peer-deps", "--no-audit", "--no-fund"],
    );
    let lh_out = h.hooked(
        &lh,
        &["ci", "--legacy-peer-deps", "--no-audit", "--no-fund"],
    );
    let lh_err = String::from_utf8_lossy(&lh_out.stderr);
    assert!(
        lh_err.contains("fast-path status=fallback"),
        "legacy-peer-deps under linked must fall back:\n{lh_err}"
    );
    assert_dir_parity(&lv, &lh, "linked legacy-peer-deps fallback");

    // Case 3: an omitted optional dependency with a nested shrinkwrap falls back cleanly, since
    // npm expands its inner graph into the store even when `omit` skips the package itself.
    let sw_tpl = h.path("sw-tpl");
    fs::create_dir_all(&sw_tpl).unwrap();
    h.write_npmrc(&sw_tpl, "install-strategy=linked\n");
    fs::write(
        sw_tpl.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "linked-omitted-shrinkwrap",
            "version": "1.0.0",
            "dependencies": { "sw-host": "^1.0.0" }
        }))
        .unwrap(),
    )
    .unwrap();
    h.vanilla(
        &sw_tpl,
        &["install", "--package-lock-only", "--no-audit", "--no-fund"],
    );
    let sw_lock: Value =
        serde_json::from_str(&fs::read_to_string(sw_tpl.join("package-lock.json")).unwrap())
            .unwrap();
    // npm 12 no longer records or expands nested shrinkwraps; the case exists only where the
    // lockfile records one.
    let nested_shrinkwrap =
        sw_lock["packages"]["node_modules/sw-pkg"]["hasShrinkwrap"] == json!(true);

    let sv = h.path("sw-vanilla");
    let sh = h.path("sw-hooked");
    copy_dir_recursive(&sw_tpl, &sv);
    copy_dir_recursive(&sw_tpl, &sh);
    h.vanilla(&sv, &["ci", "--omit=optional", "--no-audit", "--no-fund"]);
    let sh_out = h.hooked(&sh, &["ci", "--omit=optional", "--no-audit", "--no-fund"]);
    let sh_err = String::from_utf8_lossy(&sh_out.stderr);
    if nested_shrinkwrap {
        assert!(
            sh_err.contains("fast-path status=fallback"),
            "omitted nested shrinkwrap under linked must fall back:\n{sh_err}"
        );
    }
    assert_dir_parity(&sv, &sh, "linked omitted nested shrinkwrap fallback");
}

#[test]
fn linked_git_dependency_uses_fast_path_and_matches_vanilla() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let modern = active_npm_supports_modern_linked_layout();

    // Create a local Git repository dependency.
    let git_repo = h.path("git-dep-repo");
    fs::create_dir_all(&git_repo).unwrap();
    fs::write(
        git_repo.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "linked-git-dep",
            "version": "1.0.0",
            "main": "index.js"
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(git_repo.join("index.js"), "module.exports = 'from-git';\n").unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&git_repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    git(&["init", "-b", "main"]);
    git(&["add", "."]);
    git(&["commit", "-m", "init"]);
    let sha = git(&["rev-parse", "HEAD"]);
    let git_url = format!(
        "git+file://{}#{sha}",
        git_repo.canonicalize().unwrap().display()
    );

    let tpl = h.path("git-tpl");
    fs::create_dir_all(&tpl).unwrap();
    h.write_npmrc(&tpl, "install-strategy=linked\nallow-git=all\n");
    fs::write(
        tpl.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "linked-git-app",
            "version": "1.0.0",
            "dependencies": {
                "linked-git-dep": git_url,
                "shared-leaf": "^1.0.0"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    h.vanilla(
        &tpl,
        &["install", "--package-lock-only", "--no-audit", "--no-fund"],
    );

    let vanilla = h.path("git-vanilla");
    let first = h.path("git-first");
    let second = h.path("git-second");
    for d in [&vanilla, &first, &second] {
        copy_dir_recursive(&tpl, d);
    }

    h.vanilla(&vanilla, &["ci", "--no-audit", "--no-fund"]);
    let first_out = h.hooked(&first, &["ci", "--no-audit", "--no-fund"]);
    let first_err = String::from_utf8_lossy(&first_out.stderr);
    if modern {
        assert!(
            first_err.contains("fast-path status=done"),
            "expected linked Git dep first install to finish on Fast-Path:\n{first_err}"
        );
    }
    assert_dir_parity(&vanilla, &first, "linked git dep first ci");

    let second_out = h.hooked(&second, &["ci", "--no-audit", "--no-fund"]);
    let second_err = String::from_utf8_lossy(&second_out.stderr);
    if modern {
        assert!(
            second_err.contains("fast-path status=done")
                && !second_err.contains("fast-path status=prefetch"),
            "expected linked Git dep warm install to hit Git Memo without prefetch:\n{second_err}"
        );
    }
    assert_dir_parity(&vanilla, &second, "linked git dep warm ci");
}

/// Arborist turns an optional edge to a workspace (an `optionalDependencies` entry or an optional
/// peer, on the root, a workspace or a registry package) into an external proxy with no store
/// entry, so npm links nothing for it, while the proxy still feeds the parent's store key.
#[test]
fn linked_optional_workspace_dependencies_match_vanilla() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let modern = active_npm_supports_modern_linked_layout();

    let template = h.path("optws-template");
    h.write_npmrc_at(&template, "install-strategy=linked\n");
    // Each script appends its package name to `scripts.log` in the project root.
    let log_script = |name: &str| {
        format!(
            "node -e \"require('fs').appendFileSync(require('path').join(process.env.INIT_CWD, 'scripts.log'), '{name}\\n')\""
        )
    };
    let write_json = |rel: &str, value: Value| {
        let path = template.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, serde_json::to_string_pretty(&value).unwrap()).unwrap();
    };
    write_json(
        "package.json",
        json!({
            "name": "linked-optional-workspaces",
            "version": "1.0.0",
            "workspaces": ["packages/*"],
            "dependencies": { "ws-needer": "^1.0.0" },
            "optionalDependencies": { "ws-opt": "*" }
        }),
    );
    write_json(
        "packages/ws-opt/package.json",
        json!({
            "name": "ws-opt",
            "version": "2.0.0",
            "bin": { "ws-opt": "bin/run.js" },
            "scripts": { "postinstall": log_script("ws-opt") }
        }),
    );
    fs::create_dir_all(template.join("packages/ws-opt/bin")).unwrap();
    fs::write(
        template.join("packages/ws-opt/bin/run.js"),
        "#!/usr/bin/env node\nconsole.log('ws-opt');\n",
    )
    .unwrap();
    // `ws-needer`'s store link targets this workspace, so npm runs its script through that link.
    write_json(
        "packages/ws-plain/package.json",
        json!({
            "name": "ws-plain",
            "version": "1.0.0",
            "scripts": { "postinstall": log_script("ws-plain") }
        }),
    );
    write_json(
        "packages/ws-optional-consumer/package.json",
        json!({
            "name": "ws-optional-consumer",
            "version": "1.0.0",
            "optionalDependencies": { "ws-opt": "*" },
            "scripts": { "postinstall": log_script("ws-optional-consumer") }
        }),
    );
    write_json(
        "packages/ws-peer-consumer/package.json",
        json!({
            "name": "ws-peer-consumer",
            "version": "1.0.0",
            "peerDependencies": { "ws-opt": "^2.0.0" },
            "peerDependenciesMeta": { "ws-opt": { "optional": true } },
            "scripts": { "postinstall": log_script("ws-peer-consumer") }
        }),
    );
    if h.vanilla_unless_npm_fails(
        &template,
        &["install", "--package-lock-only", "--no-audit", "--no-fund"],
        "npm error Cannot read properties of undefined (reading 'binPaths')",
    )
    .is_none()
    {
        return;
    }
    let lock: Value =
        serde_json::from_str(&fs::read_to_string(template.join("package-lock.json")).unwrap())
            .unwrap();
    assert_eq!(
        lock["packages"]["node_modules/ws-needer"]["optionalDependencies"]["ws-opt"],
        json!("^2.0.0"),
        "ws-needer's optional dependency must resolve to the workspace link"
    );
    assert!(
        lock["packages"]
            .get("node_modules/ws-needer/node_modules/ws-opt")
            .is_none()
    );

    let workspaces = [
        "packages/ws-opt",
        "packages/ws-plain",
        "packages/ws-optional-consumer",
        "packages/ws-peer-consumer",
    ];
    let assert_parity = |vanilla: &Path, hooked: &Path, label: &str| {
        assert_dir_parity(vanilla, hooked, label);
        for ws in workspaces {
            assert_ws_nm_parity(vanilla, hooked, ws, label);
        }
        assert_eq!(
            fs::read_to_string(vanilla.join("node_modules/.package-lock.json")).ok(),
            fs::read_to_string(hooked.join("node_modules/.package-lock.json")).ok(),
            "{label}: Hidden Lockfile"
        );
        let scripts = |dir: &Path| {
            let log = fs::read_to_string(dir.join("scripts.log")).unwrap_or_default();
            let mut lines: Vec<String> = log.lines().map(str::to_owned).collect();
            lines.sort();
            lines
        };
        assert_eq!(scripts(vanilla), scripts(hooked), "{label}: scripts run");
    };
    let added = |out: &Output| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .find(|l| l.starts_with("added ") || l.starts_with("up to date"))
            .map(|l| l.split(" in ").next().unwrap_or(l).to_owned())
    };

    for flags in [&[][..], &["--omit=optional"]] {
        let tag = if flags.is_empty() {
            "all"
        } else {
            "omit-optional"
        };
        let label = format!("linked optional workspace deps ({tag})");
        let ci: Vec<&str> = ["ci"]
            .iter()
            .chain(flags)
            .chain(&["--no-audit", "--no-fund"])
            .copied()
            .collect();

        let vanilla = h.path(&format!("optws-{tag}-vanilla"));
        copy_dir_recursive(&template, &vanilla);
        let v_out = h.vanilla(&vanilla, &ci);
        // The optional edges link nothing; `ws-needer`'s required edge and the root's declared
        // workspace are linked.
        let store_siblings = vanilla.join("node_modules/ws-needer/..");
        assert!(store_siblings.join("ws-plain").is_symlink(), "{label}");
        assert_eq!(
            vanilla.join("node_modules/ws-opt").is_symlink(),
            flags.is_empty(),
            "{label}"
        );
        for unlinked in [
            store_siblings.join("ws-opt"),
            vanilla.join("packages/ws-optional-consumer/node_modules/ws-opt"),
            vanilla.join("packages/ws-peer-consumer/node_modules/ws-opt"),
        ] {
            assert!(!unlinked.exists(), "{label}: {}", unlinked.display());
        }

        // Cold, then warm, Package Store.
        for run in ["cold", "warm"] {
            let hooked = h.path(&format!("optws-{tag}-{run}"));
            copy_dir_recursive(&template, &hooked);
            let out = h.hooked(&hooked, &ci);
            let err = String::from_utf8_lossy(&out.stderr);
            if modern {
                assert!(
                    err.contains("fast-path status=done"),
                    "{label} {run}: expected Fast-Path done:\n{err}"
                );
                assert_eq!(added(&out), added(&v_out), "{label} {run}: summary");
            }
            assert_eq!(
                out.status.code(),
                v_out.status.code(),
                "{label} {run}: exit code"
            );
            assert_parity(&vanilla, &hooked, &format!("{label} {run}"));
        }

        // A repeat `npm install` over the tree plain npm built is a no-op.
        let mut install: Vec<&str> = vec!["install"];
        install.extend(flags);
        install.extend(["--no-audit", "--no-fund"]);
        let npm_tree = snapshot_tree(&vanilla.join("node_modules"));
        let repeat = h.hooked(&vanilla, &install);
        let repeat_err = String::from_utf8_lossy(&repeat.stderr);
        if modern {
            assert!(
                repeat_err.contains("fast-path status=noop"),
                "{label}: expected repeat install no-op:\n{repeat_err}"
            );
        }
        assert_eq!(
            snapshot_tree(&vanilla.join("node_modules")),
            npm_tree,
            "{label}: repeat install must leave npm's tree unchanged"
        );
    }
}

#[cfg(test)]
fn write_json_at(dir: &Path, rel: &str, value: &Value) {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_string_pretty(value).unwrap()).unwrap();
}

#[cfg(test)]
fn read_scripts_log(dir: &Path) -> Vec<String> {
    fs::read_to_string(dir.join("scripts.log"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
fn sorted(mut lines: Vec<String>) -> Vec<String> {
    lines.sort();
    lines
}

/// npm runs a linked workspace's scripts once per link to it (#119): each store link to it runs
/// `preinstall`, `install` and `postinstall` in the deps pass, without `prepare`, and only a
/// workspace link that no store link replaced runs `prepare` too, in the links pass. A workspace
/// the root declares as a required dependency therefore never runs `prepare`.
#[test]
fn linked_store_linked_workspace_scripts_match_vanilla() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let modern = active_npm_supports_modern_linked_layout();

    let template = h.path("wsscripts-template");
    h.write_npmrc_at(&template, "install-strategy=linked\n");
    let all_scripts = json!({
        "preinstall": SCRIPT_ENV_LOGGER,
        "prepare": SCRIPT_ENV_LOGGER,
        "install": SCRIPT_ENV_LOGGER,
        "postinstall": SCRIPT_ENV_LOGGER,
    });
    write_json_at(
        &template,
        "package.json",
        &json!({
            "name": "linked-workspace-scripts",
            "version": "1.0.0",
            "workspaces": ["packages/*"],
            "dependencies": { "ws-scripted": "*", "ws-scripted-user": "^1.0.0" }
        }),
    );
    write_json_at(
        &template,
        "packages/ws-scripted/package.json",
        &json!({
            "name": "ws-scripted",
            "version": "1.0.0",
            "bin": { "ws-scripted": "cli.js" },
            "scripts": all_scripts,
        }),
    );
    fs::write(
        template.join("packages/ws-scripted/cli.js"),
        "#!/usr/bin/env node\nconsole.log('ws-scripted');\n",
    )
    .unwrap();
    write_json_at(
        &template,
        "packages/ws-required-consumer/package.json",
        &json!({
            "name": "ws-required-consumer",
            "version": "1.0.0",
            "dependencies": { "ws-scripted": "*" }
        }),
    );
    write_json_at(
        &template,
        "packages/ws-optional-consumer/package.json",
        &json!({
            "name": "ws-optional-consumer",
            "version": "1.0.0",
            "optionalDependencies": { "ws-scripted": "*" }
        }),
    );
    write_json_at(
        &template,
        "packages/ws-undeclared-scripted/package.json",
        &json!({
            "name": "ws-undeclared-scripted",
            "version": "1.0.0",
            "scripts": { "prepare": SCRIPT_ENV_LOGGER, "postinstall": SCRIPT_ENV_LOGGER }
        }),
    );
    if h.vanilla_unless_npm_fails(
        &template,
        &[
            "install",
            "--package-lock-only",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ],
        "npm error Cannot read properties of undefined (reading 'binPaths')",
    )
    .is_none()
    {
        return;
    }

    let workspaces = [
        "packages/ws-scripted",
        "packages/ws-required-consumer",
        "packages/ws-optional-consumer",
        "packages/ws-undeclared-scripted",
    ];
    let assert_parity = |vanilla: &Path, hooked: &Path, label: &str| {
        assert_dir_parity(vanilla, hooked, label);
        for ws in workspaces {
            assert_ws_nm_parity(vanilla, hooked, ws, label);
        }
    };
    let status = |out: &Output| {
        let err = String::from_utf8_lossy(&out.stderr);
        ["done", "noop", "fallback"]
            .into_iter()
            .find(|s| err.contains(&format!("fast-path status={s}")))
            .map(str::to_owned)
    };

    // npm 12 runs a linked workspace's scripts only with `--dangerously-allow-all-scripts`.
    for (tag, extra) in [
        ("default", &[][..]),
        ("allow-all", &["--dangerously-allow-all-scripts"][..]),
    ] {
        let label = format!("linked workspace scripts ({tag})");
        let with = |args: &[&'static str]| -> Vec<&'static str> {
            args.iter()
                .chain(extra)
                .chain(&["--no-audit", "--no-fund"])
                .copied()
                .collect()
        };
        // `--foreground-scripts` runs one script at a time, so the order is npm's queue order.
        let ci = with(&["ci", "--foreground-scripts"]);

        let vanilla = h.path(&format!("wsscripts-{tag}-vanilla"));
        copy_dir_recursive(&template, &vanilla);
        let v_out = h.vanilla(&vanilla, &ci);
        let v_log = read_scripts_log(&vanilla);
        if modern && !extra.is_empty() {
            let events = |name: &str| -> Vec<String> {
                v_log
                    .iter()
                    .filter_map(|line| {
                        let entry: Value = serde_json::from_str(line).unwrap();
                        (entry[1] == name).then(|| entry[0].as_str().unwrap().to_owned())
                    })
                    .collect()
            };
            // Three store links reach `ws-scripted`: the root's, the required consumer's and the
            // one in `ws-scripted-user`'s store folder. The optional consumer's edge links
            // nothing.
            assert_eq!(
                events("ws-scripted"),
                ["preinstall", "install", "postinstall"]
                    .iter()
                    .flat_map(|event| [*event; 3])
                    .collect::<Vec<_>>(),
                "{label}: npm's runs of a store-linked workspace"
            );
            assert_eq!(
                events("ws-undeclared-scripted"),
                ["prepare", "postinstall"],
                "{label}: npm's runs of an undeclared workspace"
            );
        }

        for run in ["cold", "warm"] {
            let hooked = h.path(&format!("wsscripts-{tag}-{run}"));
            copy_dir_recursive(&template, &hooked);
            let out = h.hooked(&hooked, &ci);
            if modern {
                assert_eq!(
                    status(&out).as_deref(),
                    Some("done"),
                    "{label} {run}: expected Fast-Path done:\n{}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
            assert_eq!(out.status.code(), v_out.status.code(), "{label} {run}");
            assert_parity(&vanilla, &hooked, &format!("{label} {run}"));
            assert_eq!(
                read_scripts_log(&hooked),
                v_log,
                "{label} {run}: scripts run, their order and environment"
            );
        }

        // A repeat `npm install` rebuilds every link again, so the same scripts run. npm runs
        // them in parallel here, so compare them sorted.
        for args in [&["install"][..], &["install", "--ignore-scripts"]] {
            let install = with(args);
            // Continue the first repeat from the untouched reference above. The
            // ignore-scripts case still starts from its own plain npm ci.
            let v_repeat = if args.len() == 1 {
                vanilla.clone()
            } else {
                let dir = h.path(&format!("wsscripts-{tag}-ignore-vanilla"));
                copy_dir_recursive(&template, &dir);
                h.vanilla(&dir, &ci);
                dir
            };
            let h_repeat = h.path(&format!("wsscripts-{tag}-{}-hooked", args.len()));
            copy_dir_recursive(&template, &h_repeat);
            h.vanilla(&h_repeat, &ci);
            for dir in [&v_repeat, &h_repeat] {
                fs::remove_file(dir.join("scripts.log")).ok();
            }
            h.vanilla(&v_repeat, &install);
            let out = h.hooked(&h_repeat, &install);
            if modern {
                assert_eq!(
                    status(&out).as_deref(),
                    Some("noop"),
                    "{label} {args:?}: expected a no-op:\n{}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
            assert_parity(&v_repeat, &h_repeat, &format!("{label} {args:?}"));
            assert_eq!(
                sorted(read_scripts_log(&h_repeat)),
                sorted(read_scripts_log(&v_repeat)),
                "{label} {args:?}: scripts run"
            );
        }
    }
}

/// A repeat `npm install` rebuilds every unchanged link the project manages, and `bin-links`
/// links a non-top node's bins with `force`, so a link can re-point a `.bin` entry that a package
/// claimed first in `npm ci` (#120). Under `linked`, `a-pw-test`'s store folder gets `pw-core`'s
/// `pw` through its store link. Under `hoisted`, workspace links re-point root `.bin` entries.
#[test]
fn repeat_install_relinks_competing_bins_like_vanilla() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let modern = active_npm_supports_modern_linked_layout();

    for strategy in ["linked", "hoisted"] {
        let label = format!("competing bins ({strategy})");
        let template = h.path(&format!("bins-{strategy}-template"));
        h.write_npmrc_at(&template, &format!("install-strategy={strategy}\n"));
        write_json_at(
            &template,
            "package.json",
            &json!({
                "name": "competing-bins",
                "version": "1.0.0",
                "workspaces": ["packages/*"],
                "dependencies": { "a-pw-test": "1.0.0", "zz-tool": "1.0.0", "ws-tool": "*" },
                "optionalDependencies": { "ws-pw-opt": "*" }
            }),
        );
        // Under `linked`, `ws-tool`'s dependency gives it a `node_modules` tree.
        for (ws, bin, deps) in [
            ("ws-tool", "tool", json!({ "zz-tool": "1.0.0" })),
            ("ws-pw-opt", "pw", json!({})),
        ] {
            write_json_at(
                &template,
                &format!("packages/{ws}/package.json"),
                &json!({
                    "name": ws,
                    "version": "1.0.0",
                    "bin": { bin: "cli.js" },
                    "dependencies": deps
                }),
            );
            fs::write(
                template.join(format!("packages/{ws}/cli.js")),
                format!("#!/usr/bin/env node\nconsole.log('{ws}');\n"),
            )
            .unwrap();
        }
        h.vanilla(
            &template,
            &["install", "--package-lock-only", "--no-audit", "--no-fund"],
        );
        let fast = modern || strategy == "hoisted";
        let expect = |out: &Output, status: &str, what: &str| {
            if fast {
                let err = String::from_utf8_lossy(&out.stderr);
                assert!(
                    err.contains(&format!("fast-path status={status}")),
                    "{label} {what}: expected Fast-Path {status}:\n{err}"
                );
            }
        };
        let ci = ["ci", "--no-audit", "--no-fund"];

        let vanilla = h.path(&format!("bins-{strategy}-vanilla"));
        copy_dir_recursive(&template, &vanilla);
        h.vanilla(&vanilla, &ci);
        let hooked = h.path(&format!("bins-{strategy}-hooked"));
        copy_dir_recursive(&template, &hooked);
        let out = h.hooked(&hooked, &ci);
        expect(&out, "done", "ci");
        assert_dir_parity(&vanilla, &hooked, &format!("{label} ci"));
        let ci_tree = snapshot_tree(&vanilla.join("node_modules"));

        // A Fast-Path `npm ci` over an existing tree removes the workspace trees it replaced,
        // which updates their workspace directories. A later `npm install` must still find the
        // tree up to date, so no workspace directory may be newer than the Hidden Lockfile (npm
        // allows 10 ms, which removing a large tree can exceed).
        let mtime = |rel: &str| fs::metadata(hooked.join(rel)).unwrap().modified().unwrap();
        for (args, status) in [
            (&ci[..], "done"),
            (&["install", "--no-audit", "--no-fund"], "noop"),
        ] {
            let out = h.hooked(&hooked, args);
            expect(&out, status, &format!("{args:?} over an existing tree"));
            if status == "done" {
                assert_dir_parity(
                    &vanilla,
                    &hooked,
                    &format!("{label} ci over an existing tree"),
                );
            }
            let lockfile = mtime("node_modules/.package-lock.json");
            for ws in ["packages/ws-tool", "packages/ws-pw-opt"] {
                assert!(
                    mtime(ws) <= lockfile,
                    "{label} {args:?}: {ws} is newer than the Hidden Lockfile"
                );
            }
        }

        // The hooked repeat installs run over the tree plain npm built.
        let v_repeat = h.path(&format!("bins-{strategy}-vanilla-repeat"));
        copy_dir_recursive(&template, &v_repeat);
        h.vanilla(&v_repeat, &ci);
        for args in [
            &["install"][..],
            &["install", "--ignore-scripts"],
            &["install"],
        ] {
            let install: Vec<&str> = args
                .iter()
                .chain(&["--no-audit", "--no-fund"])
                .copied()
                .collect();
            h.vanilla(&v_repeat, &install);
            let out = h.hooked(&vanilla, &install);
            expect(&out, "noop", &format!("{args:?}"));
            assert_dir_parity(&v_repeat, &vanilla, &format!("{label} {args:?}"));
        }
        // The fixture reaches the case the Fast-Path must mirror: npm's repeat install re-pointed
        // a `.bin` link. npm 11.1's `linked` reifier doesn't, and the hook leaves those
        // installs to npm.
        if fast {
            assert_ne!(
                snapshot_tree(&v_repeat.join("node_modules")),
                ci_tree,
                "{label}: npm's repeat install should re-point a .bin link"
            );
        }
    }
}

/// npm links each `rebuild.js` pass's bins after the pass's `preinstall` scripts (and, in the
/// links pass, `prepare`), and before its `install` and `postinstall` (`#build`). A repeat
/// `npm install` rebuilds every unchanged link, so the `ws-tool` workspace link re-points the
/// `tool` bin that `bin-host` claimed first in `npm ci`: its `preinstall` and `prepare` still see
/// `bin-host`'s, and its `install` and `postinstall` its own. Under `hoisted` that is the root
/// `.bin` in the links pass. Under `linked`, it is the store link in `bin-host`'s store folder,
/// in the deps pass, where the workspace's scripts run for each store link to it. A pass whose
/// only scripts run before its bin phase still links it, and a failing `preinstall` stops the
/// install before it.
#[test]
fn repeat_install_relinks_bins_between_scripts_like_vanilla() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let modern = active_npm_supports_modern_linked_layout();
    let fail = format!("{BIN_OBSERVER} && node -e \"process.exit(1)\"");

    for strategy in ["hoisted", "linked"] {
        let fast = modern || strategy == "hoisted";
        for (variant, scripts) in [
            (
                "all",
                json!({
                    "preinstall": BIN_OBSERVER,
                    "prepare": BIN_OBSERVER,
                    "install": BIN_OBSERVER,
                    "postinstall": BIN_OBSERVER,
                }),
            ),
            ("preinstall-only", json!({ "preinstall": BIN_OBSERVER })),
            (
                "failing-preinstall",
                json!({ "preinstall": fail, "install": BIN_OBSERVER }),
            ),
        ] {
            let name = format!("binphase-{strategy}-{variant}");
            let template = h.path(&format!("{name}-template"));
            h.write_npmrc_at(&template, &format!("install-strategy={strategy}\n"));
            write_json_at(
                &template,
                "package.json",
                &json!({
                    "name": "bin-phase",
                    "version": "1.0.0",
                    "workspaces": ["packages/*"],
                    "dependencies": { "bin-host": "1.0.0", "ws-tool": "*" }
                }),
            );
            write_json_at(
                &template,
                "packages/ws-tool/package.json",
                &json!({
                    "name": "ws-tool",
                    "version": "1.0.0",
                    "bin": { "tool": "cli.js" },
                    "scripts": scripts,
                }),
            );
            // Not executable, so linking the bin has to fix its mode as `bin-links` does.
            let cli = template.join("packages/ws-tool/cli.js");
            fs::write(&cli, "#!/usr/bin/env node\nconsole.log('ws-tool');\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(&cli, fs::Permissions::from_mode(0o644)).unwrap();
            }
            h.vanilla(
                &template,
                &[
                    "install",
                    "--package-lock-only",
                    "--ignore-scripts",
                    "--no-audit",
                    "--no-fund",
                ],
            );

            // npm 12 runs a linked workspace's scripts only with `--dangerously-allow-all-scripts`.
            let tags: &[(&str, &[&'static str])] = if strategy == "linked" {
                &[
                    ("default", &[]),
                    ("allow-all", &["--dangerously-allow-all-scripts"]),
                ]
            } else {
                &[("default", &[])]
            };
            for (tag, extra) in tags {
                let label = format!("bin phase ({strategy}, {variant}, {tag})");
                // `--foreground-scripts` runs one script at a time, in npm's queue order.
                let with = |command: &'static str| -> Vec<&'static str> {
                    [command, "--foreground-scripts"]
                        .iter()
                        .chain(extra.iter())
                        .chain(&["--no-audit", "--no-fund"])
                        .copied()
                        .collect()
                };
                let vanilla = h.path(&format!("{name}-{tag}-vanilla"));
                let hooked = h.path(&format!("{name}-{tag}-hooked"));
                let mut ci = with("ci");
                if variant == "failing-preinstall" {
                    ci.push("--ignore-scripts");
                }
                for dir in [&vanilla, &hooked] {
                    copy_dir_recursive(&template, dir);
                    h.vanilla(dir, &ci);
                    fs::remove_file(dir.join("bins.log")).ok();
                }
                let v_out = h.vanilla_output(&vanilla, &with("install"));
                let out = h.hooked_output(&hooked, &with("install"));
                if fast {
                    let err = String::from_utf8_lossy(&out.stderr);
                    assert!(
                        err.contains("fast-path status=noop"),
                        "{label}: expected a no-op:\n{err}"
                    );
                }
                assert_eq!(
                    out.status.code(),
                    v_out.status.code(),
                    "{label}: exit code\n{}",
                    String::from_utf8_lossy(&out.stderr)
                );
                assert_dir_parity(&vanilla, &hooked, &label);
                assert_ws_nm_parity(&vanilla, &hooked, "packages/ws-tool", &label);
                let v_log = fs::read_to_string(vanilla.join("bins.log")).unwrap_or_default();
                assert_eq!(
                    fs::read_to_string(hooked.join("bins.log")).unwrap_or_default(),
                    v_log,
                    "{label}: what each script saw"
                );
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    let mode = |dir: &Path| {
                        fs::metadata(dir.join("packages/ws-tool/cli.js"))
                            .unwrap()
                            .permissions()
                            .mode()
                            & 0o777
                    };
                    assert_eq!(mode(&hooked), mode(&vanilla), "{label}: bin target mode");
                }

                // The fixture reaches the case: npm's scripts saw `tool` switch providers. npm 12
                // skips a linked workspace's scripts by default.
                if fast && variant == "all" && (strategy == "hoisted" || !extra.is_empty()) {
                    let seen: Vec<(String, Value)> = v_log
                        .lines()
                        .map(|line| {
                            let entry: Value = serde_json::from_str(line).unwrap();
                            let at = if strategy == "linked" {
                                entry[3].clone()
                            } else {
                                entry[2].clone()
                            };
                            (entry[0].as_str().unwrap().to_owned(), at)
                        })
                        .collect();
                    let target = |event: &str| {
                        seen.iter()
                            .find(|(ev, _)| ev == event)
                            .map(|(_, at)| at.to_string())
                            .unwrap_or_default()
                    };
                    assert!(
                        target("preinstall").contains("bin-host")
                            && target("install").contains("ws-tool"),
                        "{label}: npm's scripts should see the bin phase re-point `tool`: {seen:?}"
                    );
                }
            }
        }
    }
}

/// A Fast-Path Install links every bin before any script runs, except one whose target is still
/// missing, as `bin-links` skips those. npm links a pass's bins after its `preinstall` scripts
/// (and, in the links pass, `prepare`), so a bin target a `preinstall` creates is linked, and made
/// executable, before `install` runs. Under `hoisted` the workspace link is in the links pass,
/// and under `linked` the store link to it in the deps pass.
#[test]
fn preinstall_created_bins_link_like_vanilla() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let modern = active_npm_supports_modern_linked_layout();
    let observe = r#"node -e "const fs = require('fs'), p = require('path'), link = p.join(process.env.INIT_CWD, 'node_modules/.bin/made'); let seen = null; try { seen = fs.readlinkSync(link); } catch {} fs.appendFileSync(p.join(process.env.INIT_CWD, 'bins.log'), JSON.stringify([process.env.npm_lifecycle_event, seen]) + '\n')""#;
    let create = format!(
        "{observe} && node -e \"require('fs').writeFileSync('made.js', '#!/usr/bin/env node\\n', {{ mode: 0o644 }})\""
    );

    for strategy in ["hoisted", "linked"] {
        let label = format!("preinstall-created bin ({strategy})");
        let template = h.path(&format!("made-{strategy}-template"));
        h.write_npmrc_at(&template, &format!("install-strategy={strategy}\n"));
        write_json_at(
            &template,
            "package.json",
            &json!({
                "name": "made-bins",
                "version": "1.0.0",
                "workspaces": ["packages/*"],
                "dependencies": { "ws-made": "*" }
            }),
        );
        write_json_at(
            &template,
            "packages/ws-made/package.json",
            &json!({
                "name": "ws-made",
                "version": "1.0.0",
                "bin": { "made": "made.js" },
                "scripts": { "preinstall": create, "install": observe }
            }),
        );
        h.vanilla(
            &template,
            &[
                "install",
                "--package-lock-only",
                "--ignore-scripts",
                "--no-audit",
                "--no-fund",
            ],
        );
        let ci = [
            "ci",
            "--foreground-scripts",
            "--dangerously-allow-all-scripts",
            "--no-audit",
            "--no-fund",
        ];
        let vanilla = h.path(&format!("made-{strategy}-vanilla"));
        copy_dir_recursive(&template, &vanilla);
        h.vanilla(&vanilla, &ci);
        let hooked = h.path(&format!("made-{strategy}-hooked"));
        copy_dir_recursive(&template, &hooked);
        let out = h.hooked(&hooked, &ci);
        if modern || strategy == "hoisted" {
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(
                err.contains("fast-path status=done"),
                "{label}: expected Fast-Path done:\n{err}"
            );
        }
        assert_dir_parity(&vanilla, &hooked, &label);
        let v_log = fs::read_to_string(vanilla.join("bins.log")).unwrap_or_default();
        assert_eq!(
            fs::read_to_string(hooked.join("bins.log")).unwrap_or_default(),
            v_log,
            "{label}: what each script saw"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |dir: &Path| {
                fs::metadata(dir.join("packages/ws-made/made.js"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777
            };
            assert_eq!(mode(&hooked), mode(&vanilla), "{label}: bin target mode");
        }
        if modern || strategy == "hoisted" {
            assert!(
                v_log.contains(r#"["install","../ws-made/made.js"]"#),
                "{label}: npm should link the bin before `install`: {v_log}"
            );
        }
    }
}

/// On a repeat `npm install`, a workspace's `prepare` script can delete a `.bin` symlink that was
/// already pointing at the expected target before scripts ran. npm's links-pass bin phase re-links
/// it before `install` runs, so `install` can invoke the bin and succeed; the Fast-Path must keep
/// deferred bin candidates so `linkBinPhase` restores the link on disk too.
#[test]
fn repeat_install_restores_bin_removed_by_prepare_like_vanilla() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let template = h.path("prepare-removed-bin-template");
    h.write_npmrc_at(&template, "install-strategy=hoisted\n");
    write_json_at(
        &template,
        "package.json",
        &json!({
            "name": "prepare-removed-bin",
            "version": "1.0.0",
            "workspaces": ["packages/*"],
        }),
    );
    write_json_at(
        &template,
        "packages/ws-tool/package.json",
        &json!({
            "name": "ws-tool",
            "version": "1.0.0",
            "bin": { "tool": "cli.js" },
            "scripts": {
                "prepare": "node -e \"require('fs').rmSync(require('path').join(process.env.INIT_CWD, 'node_modules/.bin/tool'), { force: true })\"",
                "install": "tool"
            },
        }),
    );
    let cli = template.join("packages/ws-tool/cli.js");
    fs::write(
        &cli,
        "#!/usr/bin/env node\nrequire('fs').appendFileSync(require('path').join(process.env.INIT_CWD, 'ran.log'), 'ok\\n');\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).unwrap();
    }
    h.vanilla(
        &template,
        &[
            "install",
            "--package-lock-only",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ],
    );

    let vanilla = h.path("prepare-removed-bin-vanilla");
    let hooked = h.path("prepare-removed-bin-hooked");
    for dir in [&vanilla, &hooked] {
        copy_dir_recursive(&template, dir);
        h.vanilla(dir, &["ci", "--ignore-scripts", "--no-audit", "--no-fund"]);
    }

    let v_out = h.vanilla_output(&vanilla, &["install", "--no-audit", "--no-fund"]);
    let out = h.hooked_output(&hooked, &["install", "--no-audit", "--no-fund"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("fast-path status=noop"),
        "expected no-op:\n{err}"
    );
    assert_eq!(
        out.status.code(),
        v_out.status.code(),
        "exit code mismatch:\nvanilla: {}\nhooked: {err}",
        String::from_utf8_lossy(&v_out.stderr)
    );
    assert!(
        v_out.status.success(),
        "vanilla should succeed:\n{}",
        String::from_utf8_lossy(&v_out.stderr)
    );
    assert_eq!(
        fs::read_to_string(hooked.join("ran.log")).unwrap_or_default(),
        fs::read_to_string(vanilla.join("ran.log")).unwrap_or_default(),
        "tool execution log"
    );
    assert_dir_parity(&vanilla, &hooked, "prepare-removed-bin");
}

/// Asserts that every file both trees hold has the same execute bits. [`assert_dir_parity`]
/// accepts extra execute bits on a file hardlinked to the Package Store, so this checks them
/// exactly.
#[cfg(test)]
fn assert_exec_bits_match(vanilla: &Path, hooked: &Path, label: &str) {
    let v_tree = snapshot_tree(&vanilla.join("node_modules"));
    let h_tree = snapshot_tree(&hooked.join("node_modules"));
    for (rel, entry) in &v_tree {
        if let (TreeEntry::File { mode: vm, .. }, Some(TreeEntry::File { mode: hm, .. })) =
            (entry, h_tree.get(rel))
        {
            assert_eq!(
                hm & 0o111,
                vm & 0o111,
                "{label}: execute bits of `{rel}`: npm={vm:#o}, hooked={hm:#o}"
            );
        }
    }
}

/// Removes `resolved` from every lockfile entry, as `omit-lockfile-registry-resolved` writes it.
/// npm then extracts each package by manifest, which marks its declared bins executable.
#[cfg(test)]
fn strip_lockfile_resolved(project: &Path) {
    let lock_path = project.join("package-lock.json");
    let raw = fs::read_to_string(&lock_path).unwrap();
    // Drops whole lines, so the rest keeps npm's key order and formatting. `integrity` always
    // follows `resolved`, so no entry ends up with a trailing comma.
    let stripped: String = raw
        .split_inclusive('\n')
        .filter(|line| !line.trim_start().starts_with("\"resolved\": "))
        .collect();
    assert_ne!(stripped, raw, "the lockfile should have `resolved` fields");
    let lock: Value = serde_json::from_str(&stripped).unwrap();
    assert!(
        lock["packages"]
            .as_object()
            .unwrap()
            .values()
            .all(|entry| entry.get("resolved").is_none())
    );
    fs::write(&lock_path, stripped).unwrap();
}

/// Adds `bin` to the lockfile entry at `location`, which must end with its `integrity`, where npm
/// writes it: as npm records it from a `package.json` that declares a bin the registry manifest
/// leaves out.
#[cfg(test)]
fn add_lockfile_bin(project: &Path, location: &str, bin: &str, target: &str) {
    let lock_path = project.join("package-lock.json");
    let raw = fs::read_to_string(&lock_path).unwrap();
    let header = format!("    \"{location}\": {{\n");
    let start = raw.find(&header).unwrap() + header.len();
    let end = start + raw[start..].find("\n    }").unwrap();
    let last_line = raw[start..end].rsplit('\n').next().unwrap();
    assert!(last_line.trim_start().starts_with("\"integrity\": "));
    let added = format!(
        "{},\n      \"bin\": {{\n        \"{bin}\": \"{target}\"\n      }}{}",
        &raw[..end],
        &raw[end..]
    );
    let lock: Value = serde_json::from_str(&added).unwrap();
    assert_eq!(lock["packages"][location]["bin"][bin], json!(target));
    fs::write(&lock_path, added).unwrap();
}

#[test]
fn bins_stored_without_execute_bits_keep_npm_modes() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let modern = active_npm_supports_modern_linked_layout();
    let mode = |path: PathBuf| {
        use std::os::unix::fs::PermissionsExt as _;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    };

    for strategy in ["hoisted", "linked"] {
        let template = h.path(&format!("mode-{strategy}-template"));
        h.write_npmrc_at(&template, &format!("install-strategy={strategy}\n"));
        fs::write(
            template.join("package.json"),
            serde_json::to_string_pretty(&json!({
                "name": "mode-app",
                "version": "1.0.0",
                "dependencies": {
                    "a-mode": "1.0.0",
                    "mode-core": "1.0.0",
                    "mode-drift": "1.0.0",
                    "mode-manifest-only": "1.0.0"
                }
            }))
            .unwrap(),
        )
        .unwrap();
        h.vanilla(
            &template,
            &["install", "--package-lock-only", "--no-audit", "--no-fund"],
        );
        // Strip the bin block npm copied from the registry packument into `package-lock.json`
        // for `mode-manifest-only` (preserving npm's key order), so neither the lockfile nor the
        // tarball declares a bin while the registry manifest still does.
        {
            let lock_path = template.join("package-lock.json");
            let raw = fs::read_to_string(&lock_path).unwrap();
            let header = "    \"node_modules/mode-manifest-only\": {\n";
            let start = raw.find(header).unwrap() + header.len();
            let end = start + raw[start..].find("\n    }").unwrap();
            let bin_block = ",\n      \"bin\": {\n        \"mode\": \"cli.js\"\n      }";
            let entry_slice = &raw[start..end];
            assert!(
                entry_slice.ends_with(bin_block),
                "expected trailing bin block in mode-manifest-only: {entry_slice}"
            );
            let stripped = format!("{}{}", &raw[..end - bin_block.len()], &raw[end..]);
            let lock: Value = serde_json::from_str(&stripped).unwrap();
            assert!(
                lock["packages"]["node_modules/mode-manifest-only"]
                    .get("bin")
                    .is_none()
            );
            fs::write(&lock_path, stripped).unwrap();
        }
        let bare = h.path(&format!("mode-{strategy}-bare-template"));
        copy_dir_recursive(&template, &bare);
        strip_lockfile_resolved(&bare);
        // The lockfile declares `mode-drift`'s bin, which its registry manifest leaves out.
        add_lockfile_bin(&bare, "node_modules/mode-drift", "mode", "cli.js");
        // npm reads a package's registry manifest from the packument when the lockfile has no
        // `resolved`, as the Fast-Path Install does: cache them as a warm npm cache holds them.
        let cache = h.path("shared-hook-cache");
        let warm = h.path(&format!("mode-{strategy}-warm"));
        copy_dir_recursive(&bare, &warm);
        let out = isolated_npm_cmd(&warm, h.tmp.path(), &cache)
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "warming npm's cache failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );

        // Without a lockfile npm resolves the tree itself, with the Extract Hook only.
        let fresh = h.path(&format!("mode-{strategy}-fresh-template"));
        copy_dir_recursive(&template, &fresh);
        fs::remove_file(fresh.join("package-lock.json")).unwrap();

        let runs: [(&str, &Path, &str, bool); 7] = [
            ("ci", &template, "ci", true),
            ("install", &template, "install", true),
            ("ci without resolved", &bare, "ci", true),
            ("install without resolved", &bare, "install", true),
            ("ci with the Extract Hook", &template, "ci", false),
            ("ci without resolved, Extract Hook", &bare, "ci", false),
            ("install without a lockfile", &fresh, "install", false),
        ];
        // The Fast-Path and Extract Hook variants differ only on the hooked side.
        // Keep one read-only plain tree per command and template within this strategy.
        let mut references = BTreeMap::new();
        for (run, src, command, fast_path) in runs {
            let by_manifest = src == bare.as_path();
            let label = format!("{strategy} {run}");
            eprintln!("run: {label}");
            let slug = label.replace([' ', ','], "-");
            let vanilla = references.entry((src, command)).or_insert_with(|| {
                let dir = h.path(&format!("{slug}-vanilla"));
                copy_dir_recursive(src, &dir);
                h.vanilla(&dir, &[command, "--no-audit", "--no-fund"]);
                dir
            });
            let hooked = h.path(&format!("{slug}-hooked"));
            copy_dir_recursive(src, &hooked);
            let mut cmd = hooked_npm_cmd(&hooked, h.tmp.path(), &cache, &h.store, &h.hook, true);
            if !fast_path {
                cmd.env("NPM_REFLINK_FAST_PATH", "0");
            }
            let out = cmd
                .args([command, "--no-audit", "--no-fund"])
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                out.status.success(),
                "{label}: hooked npm failed:\n{stderr}"
            );
            if fast_path && (strategy == "hoisted" || modern) {
                assert!(
                    stderr.contains("fast-path status=done"),
                    "{label}: expected the Fast-Path Install:\n{stderr}"
                );
            } else if !fast_path && !(strategy == "linked" && by_manifest) {
                // Under `linked`, Arborist extracts a package without `resolved` with no
                // integrity either, which the Extract Hook leaves to npm.
                assert!(
                    stderr.contains("extract hit (store"),
                    "{label}: expected Extract Hook hits from the Package Store:\n{stderr}"
                );
            }

            assert_dir_parity(vanilla, &hooked, &label);
            assert_exec_bits_match(vanilla, &hooked, &label);

            // The fixture must keep testing bins that lose their links: npm leaves them as the
            // tarball stores them, unless it extracts the package by manifest. Under `linked`,
            // npm also links each store package's bins in its own store folder, so none loses.
            // Only execute bits are compared, since the umask decides the rest.
            let core = vanilla.join("node_modules/mode-core");
            assert_eq!(
                (
                    mode(core.join("cli.js")) & 0o111,
                    mode(core.join("bin/owner.js")) & 0o111
                ),
                if by_manifest || strategy == "linked" {
                    (0o111, 0o111)
                } else {
                    (0, 0o100)
                },
                "{label}: npm's modes for mode-core's bins"
            );
            // A losing bin that the lockfile and the tarball declare but the registry manifest
            // does not stays as the tarball stores it, even by manifest.
            if strategy == "hoisted" {
                assert_eq!(
                    mode(vanilla.join("node_modules/mode-drift/cli.js")) & 0o111,
                    0,
                    "{label}: npm's mode for mode-drift's bin"
                );
                // Conversely, a bin declared only in the registry manifest (absent from both
                // lockfile and tarball `package.json`) becomes executable when extracting by
                // manifest (`resolved` absent), and stays non-executable when `resolved` is set.
                assert_eq!(
                    mode(vanilla.join("node_modules/mode-manifest-only/cli.js")) & 0o111,
                    if by_manifest { 0o111 } else { 0 },
                    "{label}: npm's mode for mode-manifest-only's bin"
                );
            }
        }

        // After the Store has been warmed by the runs above, `ci without resolved` stays on the
        // Fast-Path even with a completely empty npm cache (via `<store>/v2/manifest-bins`), and
        // the Package Store entry for `mode-manifest-only` retains its non-executable tarball
        // mode (never mutated by `bin-links` on a fresh linked install).
        let store = npm_reflink_core::store::Store::new(&h.store);
        let lock_val: Value =
            serde_json::from_str(&fs::read_to_string(bare.join("package-lock.json")).unwrap())
                .unwrap();
        let manifest_only_int = npm_reflink_core::store::Integrity::parse(
            lock_val["packages"]["node_modules/mode-manifest-only"]["integrity"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        let stored_manifest_only = store
            .lookup(&manifest_only_int)
            .expect("mode-manifest-only must be in the Package Store");
        assert_eq!(
            mode(stored_manifest_only.path().join("cli.js")) & 0o111,
            0,
            "{strategy}: Store Entry for mode-manifest-only/cli.js must keep non-executable mode"
        );

        if strategy == "hoisted" || modern {
            let empty_cache = h.path(&format!("mode-{strategy}-empty-cache"));
            let warm_bare = h.path(&format!("mode-{strategy}-warm-bare-empty-cache"));
            let vanilla_bare = &references[&(bare.as_path(), "ci")];
            copy_dir_recursive(&bare, &warm_bare);
            let out = hooked_npm_cmd(
                &warm_bare,
                h.tmp.path(),
                &empty_cache,
                &h.store,
                &h.hook,
                true,
            )
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                out.status.success(),
                "{strategy} warm empty-cache failed:\n{stderr}"
            );
            assert!(
                stderr.contains("fast-path status=done"),
                "{strategy}: warm Store with empty npm cache must stay on Fast-Path:\n{stderr}"
            );
            assert_dir_parity(
                vanilla_bare,
                &warm_bare,
                &format!("{strategy} warm empty-cache"),
            );
            assert_exec_bits_match(
                vanilla_bare,
                &warm_bare,
                &format!("{strategy} warm empty-cache"),
            );
        }
    }
}

/// Builds before Store Entries kept the tarball's bin modes left their entries in
/// `v2/entries` and `v2/writable-entries`, with every bin a package declares made executable at
/// Ingestion: `0o555` in a read-only entry, `0o755` in a writable one (APFS). An install after the
/// upgrade must not take those modes for a bin that loses its `.bin` link.
#[cfg(unix)]
#[test]
fn upgrade_from_a_store_with_promoted_bins_keeps_npm_modes() {
    use std::os::unix::fs::PermissionsExt as _;

    use npm_reflink_core::store::{EntryKind, Integrity, Store};

    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let template = h.path("upgrade-template");
    h.write_npmrc_at(&template, "install-strategy=hoisted\n");
    fs::write(
        template.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "upgrade-app",
            "version": "1.0.0",
            "dependencies": { "a-mode": "1.0.0", "mode-core": "1.0.0", "shared-leaf": "1.0.0" }
        }))
        .unwrap(),
    )
    .unwrap();
    h.vanilla(
        &template,
        &["install", "--package-lock-only", "--no-audit", "--no-fund"],
    );
    let lock: Value =
        serde_json::from_str(&fs::read_to_string(template.join("package-lock.json")).unwrap())
            .unwrap();
    let integrity_of = |name: &str| {
        Integrity::parse(
            lock["packages"][format!("node_modules/{name}")]["integrity"]
                .as_str()
                .unwrap(),
        )
        .unwrap()
    };
    let store = Store::new(&h.store);
    let cache = h.path("upgrade-cache");
    let hooked_ci = |project: &Path| {
        let out = hooked_npm_cmd(project, h.tmp.path(), &cache, &h.store, &h.hook, true)
            .args(["ci", "--no-audit", "--no-fund"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "hooked npm ci failed:\n{stderr}");
        assert!(
            stderr.contains("fast-path status=done"),
            "expected the Fast-Path Install:\n{stderr}"
        );
    };

    // An install fills the Package Store, which then gets the layout and bin modes an older
    // build left.
    let seed = h.path("upgrade-seed");
    copy_dir_recursive(&template, &seed);
    hooked_ci(&seed);
    for kind in [EntryKind::ReadOnly, EntryKind::Writable] {
        if store.entries_dir_of(kind).is_dir() {
            fs::rename(
                store.entries_dir_of(kind),
                store.legacy_entries_dir_of(kind),
            )
            .unwrap();
        }
    }
    let legacy_entry = |name: &str| {
        let hex = integrity_of(name).hex();
        [EntryKind::Writable, EntryKind::ReadOnly]
            .into_iter()
            .map(|kind| {
                (
                    kind,
                    store
                        .legacy_entries_dir_of(kind)
                        .join(&hex[..2])
                        .join(&hex[2..]),
                )
            })
            .find(|(_, path)| path.is_dir())
    };
    for name in ["a-mode", "mode-core"] {
        let (kind, entry) = legacy_entry(name).expect("an entry the install published");
        let promoted = if kind == EntryKind::Writable {
            0o755
        } else {
            0o555
        };
        let pkg: Value =
            serde_json::from_str(&fs::read_to_string(entry.join("package.json")).unwrap()).unwrap();
        for target in pkg["bin"].as_object().unwrap().values() {
            let file = entry.join(target.as_str().unwrap());
            fs::set_permissions(&file, fs::Permissions::from_mode(promoted)).unwrap();
        }
    }
    assert!(legacy_entry("shared-leaf").is_some());

    // The upgraded install matches plain npm.
    let vanilla = h.path("upgrade-vanilla");
    let hooked = h.path("upgrade-hooked");
    copy_dir_recursive(&template, &vanilla);
    copy_dir_recursive(&template, &hooked);
    h.vanilla(&vanilla, &["ci", "--no-audit", "--no-fund"]);
    hooked_ci(&hooked);
    assert_dir_parity(&vanilla, &hooked, "upgrade");
    assert_exec_bits_match(&vanilla, &hooked, "upgrade");
    let mode = |path: PathBuf| fs::metadata(path).unwrap().permissions().mode();
    for project in [&vanilla, &hooked] {
        assert_eq!(
            mode(project.join("node_modules/mode-core/cli.js")) & 0o111,
            0,
            "the losing bin keeps the tarball's mode in {}",
            project.display()
        );
    }

    // An entry without execute bits is copied/cloned into the new directory while keeping the
    // legacy path intact for concurrent older readers until `gc`. One whose bins an older build
    // may have made executable is ingested again, and `gc` evicts the old one once it goes unused.
    let current_entry = |name: &str| store.lookup(&integrity_of(name));
    assert!(
        legacy_entry("shared-leaf").is_some(),
        "kept for concurrent older readers until gc"
    );
    assert!(current_entry("shared-leaf").is_some());
    for name in ["a-mode", "mode-core"] {
        assert!(legacy_entry(name).is_some(), "{name}: left for gc");
        let entry = current_entry(name).expect("ingested again");
        assert_eq!(mode(entry.path().join("cli.js")) & 0o111, 0, "{name}");
    }
}

/// Whether the active npm's `isolated-reifier.js` has one of the module-level `getKey` texts the
/// hook caches (npm 10.9.5+, 11.11.1+, 12+). Older releases keep npm's own `getKey`.
#[cfg(test)]
fn active_npm_has_cacheable_get_key() -> bool {
    let Some(version) = npm_version() else {
        return false;
    };
    let parts: Vec<u32> = version
        .split(['.', '-'])
        .take(3)
        .map(|p| p.parse().unwrap_or(0))
        .collect();
    let (major, minor, patch) = (parts[0], parts[1], parts[2]);
    match major {
        10 => (minor, patch) >= (9, 5),
        11 => (minor, patch) >= (11, 1),
        m => m >= 12,
    }
}

#[cfg(test)]
fn store_names(project: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(project.join("node_modules/.store"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Whether the hook should skip linked `loadActual` on the active npm: its `reify.js` passes the
/// hook's audit. Every hand-audited build must pass, so a broken audit can't silently turn the
/// skip off; any other build may pass or fall back to npm's own `loadActual`.
#[cfg(test)]
fn active_npm_skips_linked_load_actual() -> bool {
    let Some(reify_js) = common::active_npm_reify_js_path() else {
        return false;
    };
    let accepted = common::hook_accepts_linked_reify(&reify_js);
    if let Some(versions) = common::verified_linked_reify(&fs::read_to_string(&reify_js).unwrap()) {
        assert!(
            accepted,
            "the hook rejects the audited reify.js of npm {versions}"
        );
    }
    accepted
}

/// A linked install that reaches Arborist (no lockfile, then an out-of-date lockfile update over
/// the existing linked tree and Hidden Lockfile) loads the hook's cached `getKey` (ADR 0008),
/// skips `loadActual`'s discarded tree walk on unfiltered linked `reify()`, and ends in the same
/// tree, store names, Hidden Lockfile and `package-lock.json` as plain npm.
#[test]
fn linked_npm_path_caches_get_key_with_parity() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let template = h.path("getkey-tpl");
    fs::create_dir_all(&template).unwrap();
    h.write_npmrc(&template, "install-strategy=linked\n");
    fs::write(
        template.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "linked-getkey",
            "version": "1.0.0",
            "dependencies": {
                "@scope/lib": "^1.0.0",
                "diamond-top": "^1.0.0",
                "cyc-a": "^1.0.0",
                "opt-consumer": "^1.0.0",
                "opt-peer": "^1.0.0",
                "my-alias": "npm:real-pkg@^1.0.0"
            },
            "devDependencies": { "dev-tool": "^1.0.0" }
        }))
        .unwrap(),
    )
    .unwrap();

    let vanilla = h.path("getkey-vanilla");
    let hooked = h.path("getkey-hooked");
    copy_dir_recursive(&template, &vanilla);
    copy_dir_recursive(&template, &hooked);
    h.vanilla(&vanilla, &["install", "--no-audit", "--no-fund"]);
    let out = h.hooked(&hooked, &["install", "--no-audit", "--no-fund"]);
    let stderr = String::from_utf8_lossy(&out.stderr);

    if active_npm_has_cacheable_get_key() {
        assert!(
            stderr.contains("hook getKey cache applied"),
            "npm {:?} ships a getKey text the hook must cache; add the new text to the hook (ADR \
             0008) or confirm npm caches it itself:\n{stderr}",
            npm_version()
        );
    } else {
        assert!(!stderr.contains("hook getKey cache applied"), "{stderr}");
    }
    // An unfamiliar `reify.js` falls back to npm's own `loadActual`; parity still applies below.
    let expects_load_actual_skip = active_npm_skips_linked_load_actual();
    if expects_load_actual_skip {
        assert!(
            stderr.contains("hook linked loadActual skipped: unfiltered linked reify"),
            "npm {:?} passes the reify.js audit but the hook did not skip linked \
             loadActual:\n{stderr}",
            npm_version()
        );
    } else {
        assert!(
            !stderr.contains("hook linked loadActual skipped"),
            "{stderr}"
        );
    }
    assert!(!store_names(&vanilla).is_empty());
    assert_eq!(store_names(&vanilla), store_names(&hooked), "store names");
    assert_eq!(
        fs::read(vanilla.join("node_modules/.package-lock.json")).unwrap(),
        fs::read(hooked.join("node_modules/.package-lock.json")).unwrap(),
        "Hidden Lockfile"
    );
    assert_dir_parity(&vanilla, &hooked, "linked getKey cache");

    // Incremental `update` over the populated linked tree and Hidden Lockfile: add a dependency
    // with a bin and remove `dev-tool` so `package.json` and `package-lock.json` are out of sync.
    let updated_pkg = serde_json::to_string_pretty(&json!({
        "name": "linked-getkey",
        "version": "1.0.0",
        "dependencies": {
            "@scope/lib": "^1.0.0",
            "diamond-top": "^1.0.0",
            "cyc-a": "^1.0.0",
            "opt-consumer": "^1.0.0",
            "opt-peer": "^1.0.0",
            "my-alias": "npm:real-pkg@^1.0.0",
            "pw-core": "^1.0.0"
        }
    }))
    .unwrap();
    fs::write(vanilla.join("package.json"), &updated_pkg).unwrap();
    fs::write(hooked.join("package.json"), &updated_pkg).unwrap();
    h.vanilla(&vanilla, &["install", "--no-audit", "--no-fund"]);
    // The post-resolve Fast-Path Install would take this update without `loadActual`; with it off,
    // npm's reify does, which is what this step checks.
    let update_out = h.hooked_with_env(
        &hooked,
        &["install", "--no-audit", "--no-fund"],
        &[("NPM_REFLINK_POST_RESOLVE", "0")],
    );
    let update_stderr = String::from_utf8_lossy(&update_out.stderr);
    if expects_load_actual_skip {
        assert!(
            update_stderr.contains("hook linked loadActual skipped: unfiltered linked reify"),
            "linked update over existing tree did not skip loadActual:\n{update_stderr}"
        );
    } else {
        assert!(
            !update_stderr.contains("hook linked loadActual skipped"),
            "{update_stderr}"
        );
    }
    assert_eq!(
        store_names(&vanilla),
        store_names(&hooked),
        "updated store names"
    );
    assert_eq!(
        fs::read(vanilla.join("node_modules/.package-lock.json")).unwrap(),
        fs::read(hooked.join("node_modules/.package-lock.json")).unwrap(),
        "updated Hidden Lockfile"
    );
    assert_dir_parity(&vanilla, &hooked, "linked update with loadActual skip");
}

/// Lists `stderr`'s `npm error` lines without the debug log path, which names each run's cache.
#[cfg(test)]
fn npm_error_lines(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter(|line| line.starts_with("npm error") && !line.contains("complete log"))
        .collect()
}

/// A fresh Hidden Lockfile whose link points at a missing target makes plain npm's linked
/// `update` fail with `EMISSINGTARGET` before it changes `node_modules`. The hook's linked
/// `loadActual` skip must hand that file to npm's loader so the hooked run fails the same way.
#[test]
fn linked_update_keeps_hidden_lockfile_missing_target_error() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let template = h.path("missing-target-tpl");
    fs::create_dir_all(&template).unwrap();
    h.write_npmrc(&template, "install-strategy=linked\n");
    fs::write(
        template.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "linked-missing-target",
            "version": "1.0.0",
            "dependencies": { "diamond-top": "^1.0.0" }
        }))
        .unwrap(),
    )
    .unwrap();
    let vanilla = h.path("missing-target-vanilla");
    let hooked = h.path("missing-target-hooked");
    copy_dir_recursive(&template, &vanilla);
    copy_dir_recursive(&template, &hooked);
    h.vanilla(&vanilla, &["install", "--no-audit", "--no-fund"]);
    h.hooked(&hooked, &["install", "--no-audit", "--no-fund"]);

    // Pullfrog's case: `node_modules/gone` exists, as a symlink whose store entry was deleted, and
    // the Hidden Lockfile, newer than every directory, links it to that missing entry.
    let gone = "node_modules/.store/gone@1.0.0-0123456789abcdef/node_modules/gone";
    for project in [&vanilla, &hooked] {
        let hidden = project.join("node_modules/.package-lock.json");
        let mut data: Value = serde_json::from_str(&fs::read_to_string(&hidden).unwrap()).unwrap();
        data["packages"]["node_modules/gone"] = json!({ "resolved": gone, "link": true });
        std::os::unix::fs::symlink(
            gone.trim_start_matches("node_modules/"),
            project.join("node_modules/gone"),
        )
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
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(3600))
            .unwrap();
    }

    let v_out = h.vanilla_output(&vanilla, &["update", "--no-audit", "--no-fund"]);
    let h_out = h.hooked_output(&hooked, &["update", "--no-audit", "--no-fund"]);
    let v_err = String::from_utf8_lossy(&v_out.stderr);
    let h_err = String::from_utf8_lossy(&h_out.stderr);
    if active_npm_reads_linked_hidden_lockfile() {
        assert!(
            !v_out.status.success() && v_err.contains("EMISSINGTARGET"),
            "plain npm {:?} must reject the fresh Hidden Lockfile:\n{v_err}",
            npm_version()
        );
    }
    assert_eq!(
        v_out.status.code(),
        h_out.status.code(),
        "exit code\nvanilla: {v_err}\nhooked: {h_err}"
    );
    assert_eq!(
        npm_error_lines(&v_err),
        npm_error_lines(&h_err),
        "npm errors"
    );
    if !v_out.status.success() {
        assert!(
            !h_err.contains("hook linked loadActual skipped"),
            "the hook skipped a Hidden Lockfile npm rejects:\n{h_err}"
        );
        if active_npm_skips_linked_load_actual() {
            assert!(
                h_err
                    .contains("linked loadActual skip fell back: Hidden Lockfile needs npm loader"),
                "{h_err}"
            );
        }
    }
    assert_eq!(
        fs::read(vanilla.join("node_modules/.package-lock.json")).unwrap(),
        fs::read(hooked.join("node_modules/.package-lock.json")).unwrap(),
        "Hidden Lockfile"
    );
    assert_dir_parity(
        &vanilla,
        &hooked,
        "linked update with a missing link target",
    );
}
