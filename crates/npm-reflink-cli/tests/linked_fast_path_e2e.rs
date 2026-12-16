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
        // A bin that is executable in the tarball, as `npm pack` writes it (#122).
        LinkedPkg {
            name: "pw-core",
            version: "1.0.0",
            manifest: json!({ "bin": { "pw": "cli.js" } }),
            files: vec![(
                "cli.js",
                b"#!/usr/bin/env node\nconsole.log('pw-core');\n",
                0o755,
            )],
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
            files: vec![("index.js", b"module.exports = 'ws-scripted-user';\n", 0o644)],
        },
        // Competing provider of `tool` bin for repeat-install bin-phase ordering checks.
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
    ]
}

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
        assert_ok(&out, &format!("vanilla npm {args:?}"));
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
            assert_ok(&out, &format!("vanilla npm {args:?}"));
            return Some(out);
        }
        let v_err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(
            npm_error_lines(&v_err).iter().any(|l| l == old_npm_error),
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
        assert_ok(&out, &format!("hooked npm {args:?}"));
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
        assert_eq!(
            npm_summary(&cold_out),
            npm_summary(&v_out),
            "added summary count mismatch"
        );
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

    // Run Fast-Path `ci --ignore-scripts` over the existing workspace `node_modules` trees so old
    // workspace trees are actually replaced and no post-script timestamp refresh runs: removing an
    // old workspace tree bumps the workspace directory mtime, so the post-cleanup Hidden Lockfile
    // refresh must keep the Hidden Lockfile at least as new for the next `npm install` to noop.
    for ws in ["packages/ws-declared", "packages/ws-undeclared"] {
        assert!(
            warm.join(ws).join("node_modules").is_dir(),
            "expected existing workspace tree at {ws}/node_modules before replacement ci"
        );
    }
    let replace_out = h.hooked(
        &warm,
        &["ci", "--ignore-scripts", "--no-audit", "--no-fund"],
    );
    let replace_err = String::from_utf8_lossy(&replace_out.stderr);
    if modern {
        assert!(
            replace_err.contains("fast-path status=done"),
            "expected warm replacement linked Fast-Path done:\n{replace_err}"
        );
    }
    let mtime = |rel: &str| fs::metadata(warm.join(rel)).unwrap().modified().unwrap();
    for ws in ["packages/ws-declared", "packages/ws-undeclared"] {
        assert!(
            mtime(ws) <= mtime("node_modules/.package-lock.json"),
            "{ws} is newer than the Hidden Lockfile after replacing its node_modules"
        );
    }
    let after_replace_out = h.hooked(
        &warm,
        &["install", "--ignore-scripts", "--no-audit", "--no-fund"],
    );
    let after_replace_err = String::from_utf8_lossy(&after_replace_out.stderr);
    if modern {
        assert!(
            after_replace_err.contains("fast-path status=noop"),
            "expected repeat linked npm install noop after workspace replacement:\n{after_replace_err}"
        );
    }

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

    // 1. Start hoisted, then `npm ci --install-strategy=linked` replaces the hoisted tree via
    //    Fast-Path `done` on modern npm.
    let proj2 = h.path("switch-ci");
    copy_dir_recursive(&template, &proj2);
    let out = h.hooked(&proj2, &["ci", "--no-audit", "--no-fund"]);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("fast-path status=done"),
        "initial hoisted ci should take Fast-Path"
    );
    assert!(!proj2.join("node_modules/.store").exists());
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

#[cfg(unix)]
#[test]
fn linked_git_dependency_uses_fast_path_and_matches_vanilla() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let modern = active_npm_supports_modern_linked_layout();

    let git_url = bare_git_dependency(
        h.tmp.path(),
        "linked-git-dep",
        &[
            (
                "package.json",
                r#"{"name":"linked-git-dep","version":"1.0.0","main":"index.js"}"#,
            ),
            ("index.js", "module.exports = 'from-git';\n"),
        ],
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
    let write_json = |rel: &str, value: Value| write_json_file(&template.join(rel), &value);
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

        // The first flag runs on a cold Package Store, the second on a warm one.
        let hooked = h.path(&format!("optws-{tag}-hooked"));
        copy_dir_recursive(&template, &hooked);
        let out = h.hooked(&hooked, &ci);
        let err = String::from_utf8_lossy(&out.stderr);
        if modern {
            assert!(
                err.contains("fast-path status=done"),
                "{label}: expected Fast-Path done:\n{err}"
            );
            assert_eq!(npm_summary(&out), npm_summary(&v_out), "{label}: summary");
        }
        assert_eq!(out.status.code(), v_out.status.code(), "{label}: exit code");
        assert_parity(&vanilla, &hooked, &label);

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
    write_json_file(
        &template.join("package.json"),
        &json!({
            "name": "linked-workspace-scripts",
            "version": "1.0.0",
            "workspaces": ["packages/*"],
            "dependencies": { "ws-scripted": "*", "ws-scripted-user": "^1.0.0" }
        }),
    );
    write_json_file(
        &template.join("packages/ws-scripted/package.json"),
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
    write_json_file(
        &template.join("packages/ws-required-consumer/package.json"),
        &json!({
            "name": "ws-required-consumer",
            "version": "1.0.0",
            "dependencies": { "ws-scripted": "*" }
        }),
    );
    write_json_file(
        &template.join("packages/ws-optional-consumer/package.json"),
        &json!({
            "name": "ws-optional-consumer",
            "version": "1.0.0",
            "optionalDependencies": { "ws-scripted": "*" }
        }),
    );
    write_json_file(
        &template.join("packages/ws-undeclared-scripted/package.json"),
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

        let hooked = h.path(&format!("wsscripts-{tag}-hooked"));
        copy_dir_recursive(&template, &hooked);
        let out = h.hooked(&hooked, &ci);
        if modern {
            assert_eq!(
                status(&out).as_deref(),
                Some("done"),
                "{label}: expected Fast-Path done:\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        assert_eq!(out.status.code(), v_out.status.code(), "{label}");
        assert_parity(&vanilla, &hooked, &label);
        assert_eq!(
            read_scripts_log(&hooked),
            v_log,
            "{label}: scripts run, their order and environment"
        );

        // A repeat `npm install` over the tree plain npm built rebuilds every link again, so the
        // same scripts run. npm runs them in parallel here, so compare them sorted.
        let install = with(&["install"]);
        let h_repeat = h.path(&format!("wsscripts-{tag}-repeat"));
        copy_dir_recursive(&template, &h_repeat);
        h.vanilla(&h_repeat, &ci);
        for dir in [&vanilla, &h_repeat] {
            fs::remove_file(dir.join("scripts.log")).ok();
        }
        h.vanilla(&vanilla, &install);
        let out = h.hooked(&h_repeat, &install);
        if modern {
            assert_eq!(
                status(&out).as_deref(),
                Some("noop"),
                "{label} repeat install: expected a no-op:\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        assert_parity(&vanilla, &h_repeat, &format!("{label} repeat install"));
        assert_eq!(
            sorted(read_scripts_log(&h_repeat)),
            sorted(read_scripts_log(&vanilla)),
            "{label} repeat install: scripts run"
        );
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

/// On a repeat `npm install`, `hook.cjs` must relink competing bins after `preinstall` and before
/// `install` (matching npm's `rebuild.js` `#build` phase): `ws-tool`'s `preinstall` still sees
/// `bin-host`'s `.bin/tool`, while its `install` sees its own.
#[test]
fn repeat_install_relinks_bins_between_scripts_like_vanilla() {
    if !assert_npm_available() {
        return;
    }
    const BIN_OBSERVER: &str = r#"node -e "const fs = require('fs'), p = require('path'), nm = p.join(process.env.INIT_CWD, 'node_modules'); let target = null; try { target = fs.readlinkSync(p.join(nm, '.bin/tool')); } catch {} fs.appendFileSync(p.join(process.env.INIT_CWD, 'bins.log'), JSON.stringify([process.env.npm_lifecycle_event, target]) + '\n')""#;
    let h = LinkedHarness::new();
    let template = h.path("binphase-template");
    h.write_npmrc_at(&template, "install-strategy=hoisted\n");
    write_json_file(
        &template.join("package.json"),
        &json!({
            "name": "bin-phase",
            "version": "1.0.0",
            "workspaces": ["packages/*"],
            "dependencies": { "bin-host": "1.0.0", "ws-tool": "*" }
        }),
    );
    write_json_file(
        &template.join("packages/ws-tool/package.json"),
        &json!({
            "name": "ws-tool",
            "version": "1.0.0",
            "bin": { "tool": "cli.js" },
            "scripts": { "preinstall": BIN_OBSERVER, "install": BIN_OBSERVER },
        }),
    );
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

    let vanilla = h.path("binphase-vanilla");
    let hooked = h.path("binphase-hooked");
    for dir in [&vanilla, &hooked] {
        copy_dir_recursive(&template, dir);
        h.vanilla(
            dir,
            &["ci", "--foreground-scripts", "--no-audit", "--no-fund"],
        );
        fs::remove_file(dir.join("bins.log")).ok();
    }
    let install_args = ["install", "--foreground-scripts", "--no-audit", "--no-fund"];
    let v_out = h.vanilla_output(&vanilla, &install_args);
    let h_out = h.hooked_output(&hooked, &install_args);
    if active_npm_has_lifecycle_api() {
        let err = String::from_utf8_lossy(&h_out.stderr);
        assert!(
            err.contains("fast-path status=noop"),
            "expected repeat install noop:\n{err}"
        );
    }
    assert_eq!(h_out.status.code(), v_out.status.code());
    assert_dir_parity(&vanilla, &hooked, "bin phase repeat install");
    let v_log = fs::read_to_string(vanilla.join("bins.log")).unwrap_or_default();
    assert_eq!(
        fs::read_to_string(hooked.join("bins.log")).unwrap_or_default(),
        v_log,
        "bin targets observed by scripts differ from vanilla npm"
    );
    let seen: Vec<(String, String)> = v_log
        .lines()
        .map(|line| {
            let entry: Value = serde_json::from_str(line).unwrap();
            (
                entry[0].as_str().unwrap().to_owned(),
                entry[1].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    let target = |event: &str| {
        seen.iter()
            .find(|(ev, _)| ev == event)
            .map(|(_, at)| at.as_str())
            .unwrap_or_default()
    };
    assert!(
        target("preinstall").contains("bin-host") && target("install").contains("ws-tool"),
        "expected scripts to observe bin switch between preinstall and install: {seen:?}"
    );
}
