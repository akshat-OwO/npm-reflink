use super::*;

struct LinkedPkg {
    pub(super) name: &'static str,
    pub(super) version: &'static str,
    manifest: Value,
    files: Vec<(&'static str, &'static [u8], u32)>,
}

pub(super) const SCRIPT_ENV_LOGGER: &str = r#"node -e "const e = process.env, p = require('path'), rel = (v) => v === undefined ? '<unset>' : v.split(p.delimiter).map((s) => s.startsWith(e.INIT_CWD) ? p.relative(e.INIT_CWD, s) : s).join(p.delimiter); require('fs').appendFileSync(p.join(e.INIT_CWD, 'scripts.log'), JSON.stringify([e.npm_lifecycle_event, e.npm_package_name, rel(process.cwd()), rel(e.npm_package_json), rel(e.npm_package_resolved), rel(e.npm_package_integrity), e.npm_package_optional, e.npm_package_dev, e.npm_package_peer, e.npm_package_dev_optional, rel(e.NODE_PATH)]) + '\n')""#;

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
        LinkedPkg {
            name: "dev-tool",
            version: "1.0.0",
            manifest: json!({}),
            files: vec![("index.js", b"module.exports = 'dev';\n", 0o644)],
        },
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
        LinkedPkg {
            name: "ws-needer",
            version: "1.0.0",
            manifest: json!({
                "dependencies": { "ws-plain": "^1.0.0" },
                "optionalDependencies": { "ws-opt": "^2.0.0" }
            }),
            files: vec![("index.js", b"module.exports = 'ws-needer';\n", 0o644)],
        },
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
        LinkedPkg {
            name: "ws-scripted-user",
            version: "1.0.0",
            manifest: json!({
                "dependencies": { "ws-scripted": "^1.0.0" },
                "scripts": { "postinstall": SCRIPT_ENV_LOGGER }
            }),
            files: vec![("index.js", b"module.exports = 'ws-scripted-user';\n", 0o644)],
        },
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
            name: "scripted-leaf",
            version: "1.0.0",
            manifest: json!({
                "scripts": { "postinstall": "echo leaf" }
            }),
            files: vec![("index.js", b"module.exports = 'leaf';\n", 0o644)],
        },
        LinkedPkg {
            name: "scripted-wrapper",
            version: "1.0.0",
            manifest: json!({
                "dependencies": { "scripted-leaf": "1.0.0" }
            }),
            files: vec![("index.js", b"module.exports = 'wrapper';\n", 0o644)],
        },
        LinkedPkg {
            name: "gyp-scripted",
            version: "1.0.0",
            manifest: json!({
                "scripts": { "postinstall": "echo gp" }
            }),
            files: vec![
                ("index.js", b"module.exports = 'gp';\n", 0o644),
                ("binding.gyp", b"{}\n", 0o644),
            ],
        },
    ]
}

pub(super) const FAIL_IF_ASKED: &str = "if [ -e \"$INIT_CWD/fails\" ]; then exit 3; fi";

fn linked_back_packages() -> Vec<LinkedPkg> {
    let package = |name, version, manifest| LinkedPkg {
        name,
        version,
        manifest,
        files: vec![("cli.js", b"#!/usr/bin/env node\n", 0o644)],
    };
    vec![
        package(
            "back-user",
            "1.0.0",
            json!({ "dependencies": { "back-target": "2.0.0" } }),
        ),
        package(
            "back-target",
            "1.0.0",
            json!({ "optionalDependencies": { "back-skipped": "1.0.0" } }),
        ),
        package(
            "back-target",
            "2.0.0",
            json!({ "dependencies": { "back-tool": "1.0.0" } }),
        ),
        package(
            "back-tool",
            "1.0.0",
            json!({ "dependencies": { "back-target": "1.0.0" }, "bin": { "back-tool": "cli.js" } }),
        ),
        package("back-tool", "2.0.0", json!({})),
        package(
            "back-skipped",
            "1.0.0",
            json!({
                "os": ["npm-reflink-nowhere"],
                "dependencies": { "back-target": "2.0.0" },
            }),
        ),
        package("back-skipped", "2.0.0", json!({})),
        package(
            "back-fails",
            "1.0.0",
            json!({ "scripts": { "postinstall": FAIL_IF_ASKED } }),
        ),
        package(
            "back-fails",
            "2.0.0",
            json!({ "scripts": { "preinstall": FAIL_IF_ASKED } }),
        ),
    ]
}

pub(super) fn start_linked_registry() -> LocalTarballRegistry {
    LocalTarballRegistry::start_with(|base| {
        let mut routes: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut packuments: BTreeMap<&'static str, Value> = BTreeMap::new();

        for pkg in linked_fixture_packages()
            .into_iter()
            .chain(linked_back_packages())
        {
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
