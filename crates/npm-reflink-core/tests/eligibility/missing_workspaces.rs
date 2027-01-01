use super::*;

type Setup = (&'static str, fn(&Path), bool);

const NPM: [&str; 3] = ["10.9.11", "11.21.3", "12.2.3"];

struct Checkout {
    dir: TempDir,
    folder: &'static str,
}

impl Checkout {
    fn new(folder: &'static str, root: Value, entry: Value, packages: Value) -> Self {
        let dir = TempDir::new().unwrap();
        let mut manifest = json!({"name": "root", "version": "1.0.0", "workspaces": [folder]});
        manifest
            .as_object_mut()
            .unwrap()
            .extend(root.as_object().unwrap().clone());
        let mut lock = json!({
            "name": "root", "version": "1.0.0", "lockfileVersion": 3, "requires": true,
            "packages": {
                "": manifest,
                folder: entry,
                "node_modules/ws": {"resolved": folder, "link": true},
            },
        });
        lock["packages"]
            .as_object_mut()
            .unwrap()
            .extend(packages.as_object().unwrap().clone());
        let checkout = Self { dir, folder };
        write_json(&checkout.cwd().join("package.json"), &manifest);
        write_json(&checkout.cwd().join("package-lock.json"), &lock);
        checkout
    }

    fn cwd(&self) -> PathBuf {
        self.dir.path().join("app")
    }

    fn eval(&self, npm: &str, args: &[&str]) -> Eligibility {
        eval_with_npm(&self.cwd(), npm, args)
    }

    fn paths(&self, npm: &str, args: &[&str]) -> Vec<String> {
        let decision = self.eval(npm, args);
        assert!(
            decision.is_eligible(),
            "npm {npm} {args:?} `{}`: {decision:?}",
            self.folder
        );
        planned_paths(&decision).into_iter().collect()
    }
}

fn entry(extra: Value) -> Value {
    let mut entry = json!({"version": "1.0.0", "dependencies": {"is-odd": "1.0.0"}});
    entry
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    entry
}

fn needs(spec: &str) -> Value {
    json!({"dependencies": {"ws": spec}})
}

fn odd(at: &str) -> Value {
    json!({at: reg_entry("is-odd", "1.0.0")})
}

#[test]
fn a_missing_workspace_something_needs_keeps_its_link_and_packages() {
    let link = "node_modules/ws";
    for (folder, root, entry, packages, expected) in [
        (
            "packages/ws",
            needs("*"),
            entry(json!({})),
            odd("node_modules/is-odd"),
            vec!["node_modules/is-odd", link],
        ),
        (
            "packages/ws",
            needs("^1.0.0"),
            entry(json!({})),
            odd("packages/ws/node_modules/is-odd"),
            vec![link, "packages/ws/node_modules/is-odd"],
        ),
        (
            "packages/other",
            needs("file:packages/other"),
            entry(json!({"name": "ws", "bin": {"ws": "cli.js"}})),
            odd("node_modules/is-odd"),
            vec!["node_modules/is-odd", link],
        ),
        (
            "../beside/ws",
            needs("file:../beside/ws"),
            entry(json!({"bin": {"ws": "cli.js"}})),
            json!({}),
            vec![link],
        ),
    ] {
        let checkout = Checkout::new(folder, root, entry, packages);
        for npm in NPM {
            for command in ["ci", "install"] {
                assert_eq!(checkout.paths(npm, &[command]), expected, "npm {npm}");
            }
        }
    }
}

#[test]
fn a_missing_workspace_nothing_needs_is_left_out_with_its_packages() {
    for (folder, at) in [
        ("packages/ws", "node_modules/is-odd"),
        ("packages/ws", "packages/ws/node_modules/is-odd"),
        ("../beside/ws", "node_modules/is-odd"),
    ] {
        let mut packages = json!({"node_modules/is-number": reg_entry("is-number", "7.0.0")});
        if folder.starts_with("packages") {
            packages[at] = reg_entry("is-odd", "1.0.0");
        }
        let root = json!({"dependencies": {"is-number": "7.0.0"}});
        let checkout = Checkout::new(folder, root, entry(json!({})), packages);
        for npm in NPM {
            for command in ["ci", "install"] {
                let paths = checkout.paths(npm, &[command]);
                assert_eq!(paths, ["node_modules/is-number"], "npm {npm} `{at}`");
                let Eligibility::Eligible(plan) = checkout.eval(npm, &[command]) else {
                    unreachable!()
                };
                let kept: &[&str] = if npm == "10.9.11" { &[folder] } else { &[] };
                assert_eq!(plan.orphaned_extraneous, kept, "npm {npm} `{at}`");
            }
        }
    }
}

#[test]
fn a_missing_workspace_npm_may_treat_otherwise_falls_back() {
    let inside = odd("node_modules/is-odd");
    let scripts = json!({"hasInstallScript": true});
    for (label, spec, extra, args, eligible) in [
        ("scripts run", "*", scripts.clone(), &["ci"][..], false),
        (
            "scripts ignored",
            "*",
            scripts,
            &["ci", "--ignore-scripts"],
            true,
        ),
        (
            "linked",
            "*",
            json!({}),
            &["ci", "--install-strategy=linked"],
            false,
        ),
        ("other version", "^2.0.0", json!({}), &["ci"], false),
        ("registry", "npm:ws@1.0.0", json!({}), &["ci"], false),
        (
            "list of commands",
            "*",
            json!({"bin": "cli.js"}),
            &["ci"],
            false,
        ),
    ] {
        let checkout = Checkout::new("packages/ws", needs(spec), entry(extra), inside.clone());
        for npm in NPM {
            let decision = checkout.eval(npm, args);
            assert_eq!(
                decision.is_eligible(),
                eligible,
                "{label}, npm {npm}: {decision:?}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn only_a_folder_that_is_really_missing_counts_as_missing() {
    let setups: [Setup; 6] = [
        ("nothing", |_| {}, true),
        (
            "parent only",
            |cwd| fs::create_dir(cwd.join("packages")).unwrap(),
            true,
        ),
        (
            "files without a manifest",
            |cwd| {
                fs::create_dir_all(cwd.join("packages/ws")).unwrap();
                fs::write(cwd.join("packages/ws/readme.md"), "kept").unwrap();
            },
            true,
        ),
        (
            "file",
            |cwd| fs::write(cwd.join("packages"), "file").unwrap(),
            false,
        ),
        (
            "dangling symlink",
            |cwd| {
                fs::create_dir(cwd.join("packages")).unwrap();
                std::os::unix::fs::symlink("gone", cwd.join("packages/ws")).unwrap();
            },
            false,
        ),
        (
            "parent behind a symlink",
            |cwd| {
                fs::create_dir(cwd.join("real")).unwrap();
                std::os::unix::fs::symlink("real", cwd.join("packages")).unwrap();
            },
            false,
        ),
    ];
    for (label, prepare, eligible) in setups {
        let checkout = Checkout::new(
            "packages/ws",
            needs("*"),
            entry(json!({})),
            odd("node_modules/is-odd"),
        );
        prepare(&checkout.cwd());
        for npm in NPM {
            let decision = checkout.eval(npm, &["ci"]);
            assert_eq!(
                decision.is_eligible(),
                eligible,
                "{label}, npm {npm}: {decision:?}"
            );
        }
    }
}

#[test]
fn an_empty_entry_stands_in_for_the_manifest_only_when_npm_keeps_it() {
    let gyp = Some("binding.gyp");
    let funding = json!({"funding": "https://x.test"});
    for (label, entry, file, args, eligible) in [
        ("empty", json!({}), Some("readme.md"), &["ci"][..], true),
        ("built with node-gyp", json!({}), gyp, &["ci"], false),
        (
            "marked as built",
            json!({}),
            gyp,
            &["ci", "--ignore-scripts"],
            false,
        ),
        ("funding npm rewrites", funding, None, &["ci"], false),
    ] {
        let checkout = Checkout::new("packages/ws", needs("file:packages/ws"), entry, json!({}));
        if let Some(file) = file {
            let folder = checkout.cwd().join("packages/ws");
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join(file), "{}").unwrap();
        }
        for npm in NPM {
            let decision = checkout.eval(npm, args);
            assert_eq!(
                decision.is_eligible(),
                eligible,
                "{label}, npm {npm}: {decision:?}"
            );
        }
    }
}
