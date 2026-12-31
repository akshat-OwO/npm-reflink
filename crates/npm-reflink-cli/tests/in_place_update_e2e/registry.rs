use super::*;

struct Pkg {
    pub(super) name: &'static str,
    pub(super) version: &'static str,
    pub(super) deps: &'static [(&'static str, &'static str)],
    pub(super) bin: Option<&'static str>,
}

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
        name: "@gone/pkg",
        version: "2.0.0",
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
    Pkg {
        name: "holder",
        version: "1.0.0",
        deps: &[("shared", "^1.0.0")],
        bin: None,
    },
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
    Pkg {
        name: "uses-tool",
        version: "1.0.0",
        deps: &[("tool-a", "^1.0.0")],
        bin: None,
    },
    Pkg {
        name: SCRIPTED,
        version: "1.0.0",
        deps: &[],
        bin: None,
    },
    Pkg {
        name: FRAGILE,
        version: "1.0.0",
        deps: &[],
        bin: None,
    },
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
    Pkg {
        name: PICKS_FOREIGN,
        version: "1.0.0",
        deps: &[],
        bin: None,
    },
    Pkg {
        name: FOREIGN,
        version: "1.0.0",
        deps: &[("gone", "^1.0.0"), ("@gone/pkg", "^2.0.0")],
        bin: None,
    },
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
    Pkg {
        name: MAY_WATCH,
        version: "1.0.0",
        deps: &[],
        bin: None,
    },
    Pkg {
        name: "watcher",
        version: "1.0.0",
        deps: &[("watcher-only", "^1.0.0")],
        bin: Some("watcher"),
    },
    Pkg {
        name: "watcher-only",
        version: "1.0.0",
        deps: &[],
        bin: Some("watcher-only"),
    },
    Pkg {
        name: WATCHER_FOREIGN,
        version: "1.0.0",
        deps: &[],
        bin: None,
    },
    Pkg {
        name: "watcher",
        version: "2.0.0",
        deps: &[],
        bin: Some("watcher"),
    },
    Pkg {
        name: "watches",
        version: "1.0.0",
        deps: &[("watcher", "^2.0.0")],
        bin: None,
    },
    Pkg {
        name: BUNDLER,
        version: "1.0.0",
        deps: &[(BUNDLED, "1.0.0")],
        bin: None,
    },
    Pkg {
        name: BUNDLER,
        version: "2.0.0",
        deps: &[(BUNDLED, "2.0.0")],
        bin: None,
    },
];

pub(super) const BUNDLER: &str = "bundler";

const BUNDLED: &str = "bundled";

pub(super) const MAY_WATCH: &str = "may-watch";

const WATCHER_FOREIGN: &str = "watcher-foreign-os";

pub(super) const UNNEEDED_OPTIONAL_PEER: &[(&str, &str)] =
    &[(MAY_WATCH, "^1.0.0"), ("watches", "^1.0.0")];

pub(super) const PICKS_FOREIGN: &str = "picks-foreign";

const FOREIGN: &str = "foreign-os";

pub(super) const SCRIPTED: &str = "scripted";

pub(super) const FRAGILE: &str = "fragile";

pub(super) const FAIL: &str = "fail.txt";

pub(super) const PREBUILT: &str = "prebuilt";

pub(super) const UNLISTED: &str = "unlisted";

pub(super) const OLD: &[(&str, &str)] = &[
    ("keep", "^1.0.0"),
    ("changer", "1.0.0"),
    ("gone", "^1.0.0"),
    ("@gone/pkg", "^1.0.0"),
    ("parent", "1.0.0"),
    ("holder", "^1.0.0"),
    ("shared", "^2.0.0"),
];

pub(super) const NEW: &[(&str, &str)] = &[
    ("keep", "^1.0.0"),
    ("changer", "2.0.0"),
    ("added", "^1.0.0"),
    ("@scope/extra", "^1.0.0"),
    ("parent", "1.1.0"),
    ("holder", "^1.0.0"),
    ("shared", "^2.0.0"),
    (ORDERER, "^1.0.0"),
];

pub(super) const NEW_WITH_FOREIGN: &[(&str, &str)] = &[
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

pub(super) const ONE_TOOL: &[(&str, &str)] = &[("keep", "^1.0.0"), ("tool-a", "^1.0.0")];

pub(super) const TWO_TOOLS: &[(&str, &str)] = &[
    ("keep", "^1.0.0"),
    ("tool-a", "^1.0.0"),
    ("tool-z", "^1.0.0"),
];

pub(super) fn start_registry() -> LocalTarballRegistry {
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
            if pkg.name == PICKS_FOREIGN {
                manifest["optionalDependencies"] = json!({ FOREIGN: "^1.0.0" });
            }
            if pkg.name == MAY_WATCH {
                manifest["peerDependencies"] = json!({ "watcher": "^1.0.0" });
                manifest["peerDependenciesMeta"] = json!({ "watcher": { "optional": true } });
            }
            if (pkg.name, pkg.version) == ("watcher", "1.0.0") {
                manifest["optionalDependencies"] = json!({ WATCHER_FOREIGN: "^1.0.0" });
            }
            if pkg.name == FOREIGN || pkg.name == WATCHER_FOREIGN {
                manifest["os"] = json!(["aix"]);
            }
            if pkg.name == PICKS_FOREIGN || pkg.name == FOREIGN {
                manifest["funding"] = json!(format!("https://example.com/fund/{}", pkg.name));
            }
            if pkg.name == "holder" {
                manifest["deprecated"] = json!(true);
                manifest["funding"] = json!({ "url": ["https://example.com/fund/holder"] });
            }
            if pkg.name == SCRIPTED {
                manifest["scripts"] = json!({
                    "install": "node -e \"require('fs').writeFileSync('installed.txt', '')\""
                });
            }
            if pkg.name == FRAGILE {
                let fails = format!(
                    "node -e \"process.exitCode = require('fs').existsSync(process.env.INIT_CWD + '/{FAIL}') ? 1 : 0\""
                );
                manifest["scripts"] = json!({ "postinstall": fails });
            }
            let mut bundled_files: Vec<(String, Vec<u8>)> = Vec::new();
            if let (BUNDLER, [(_, bundled_version)]) = (pkg.name, pkg.deps) {
                manifest["bundleDependencies"] = json!([BUNDLED]);
                let bundled = json!({
                    "name": BUNDLED,
                    "version": bundled_version,
                    "license": "MIT",
                    "bin": { BUNDLED: "./cli.js" },
                });
                bundled_files.push((
                    format!("node_modules/{BUNDLED}/package.json"),
                    serde_json::to_vec_pretty(&bundled).unwrap(),
                ));
                bundled_files.push((
                    format!("node_modules/{BUNDLED}/cli.js"),
                    format!("#!/usr/bin/env node\nconsole.log('{BUNDLED}@{bundled_version}');\n")
                        .into_bytes(),
                ));
            }
            let mut unpacked = manifest.clone();
            if pkg.name == UNLISTED {
                unpacked["scripts"] = json!({ "install": "node -v" });
            }
            let pkg_bytes = serde_json::to_vec_pretty(&unpacked).unwrap();
            let index = format!("module.exports = '{}@{}';\n", pkg.name, pkg.version);
            let cli = format!("#!/usr/bin/env node\nconsole.log('{}');\n", pkg.name);
            let mut files: Vec<(&str, &[u8], u32)> = vec![
                ("package.json", &pkg_bytes, 0o644),
                ("index.js", index.as_bytes(), 0o644),
                ("cli.js", cli.as_bytes(), 0o644),
            ];
            files.extend(
                bundled_files
                    .iter()
                    .map(|(path, bytes)| (path.as_str(), bytes.as_slice(), 0o644)),
            );
            let (tgz, integrity) = build_tgz(&files);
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
            let packument = packuments
                .entry(pkg.name)
                .or_insert_with(|| json!({ "name": pkg.name, "dist-tags": {}, "versions": {} }));
            packument["versions"][pkg.version] = manifest;
            packument["dist-tags"]["latest"] = json!(pkg.version);
        }
        for (name, packument) in packuments {
            let mut text = serde_json::to_string(&packument).unwrap();
            if name == ORDERER {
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
