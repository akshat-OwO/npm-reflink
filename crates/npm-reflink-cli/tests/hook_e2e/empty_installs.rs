use serde_json::{Value, json};

use super::*;

struct Case {
    label: &'static str,
    args: &'static [&'static str],
    npmrc: &'static str,
    leftover_link: Option<&'static str>,
    root: Value,
    locked: Value,
}

fn cases() -> Vec<Case> {
    let nothing = || json!({ "name": "nothing", "version": "1.0.0" });
    let with_dev = || {
        json!({
            "name": "nothing",
            "version": "1.0.0",
            "devDependencies": { "dev-only": "1" },
        })
    };
    let with_workspaces = || {
        json!({
            "name": "nothing",
            "version": "1.0.0",
            "workspaces": ["packages/gone"],
        })
    };
    let gone = || {
        json!({
            "node_modules/gone": { "resolved": "packages/gone", "link": true },
            "packages/gone": { "version": "1.0.0" },
        })
    };
    let with_dependencies_script = || {
        json!({
            "name": "nothing",
            "version": "1.0.0",
            "scripts": { "dependencies": "echo ran >> dependencies.log" },
        })
    };
    vec![
        Case {
            label: "install without dependencies",
            args: &["install"],
            npmrc: "",
            leftover_link: None,
            root: nothing(),
            locked: json!({}),
        },
        Case {
            label: "ci without dependencies",
            args: &["ci"],
            npmrc: "",
            leftover_link: None,
            root: nothing(),
            locked: json!({}),
        },
        Case {
            label: "ci that omits everything",
            args: &["ci", "--omit=dev"],
            npmrc: "",
            leftover_link: None,
            root: with_dev(),
            locked: json!({
                "node_modules/dev-only": {
                    "version": "1.0.0",
                    "resolved": "https://registry.npmjs.org/dev-only/-/dev-only-1.0.0.tgz",
                    "integrity": "sha512-AAAA",
                    "dev": true,
                },
            }),
        },
        Case {
            label: "ci with its workspace missing",
            args: &["ci"],
            npmrc: "",
            leftover_link: None,
            root: with_workspaces(),
            locked: gone(),
        },
        Case {
            label: "linked install without dependencies",
            args: &["install"],
            npmrc: "install-strategy=linked\n",
            leftover_link: None,
            root: nothing(),
            locked: json!({}),
        },
        Case {
            label: "install that only removes a link",
            args: &["install"],
            npmrc: "",
            leftover_link: Some("old"),
            root: with_dependencies_script(),
            locked: json!({}),
        },
    ]
}

fn write_project(dir: &Path, case: &Case) {
    fs::create_dir_all(dir.join("node_modules/.cache")).unwrap();
    fs::write(dir.join("node_modules/.cache/data"), "mine").unwrap();
    if let Some(link) = case.leftover_link {
        std::os::unix::fs::symlink("../elsewhere", dir.join("node_modules").join(link)).unwrap();
    }
    fs::write(
        dir.join(".npmrc"),
        format!("registry=http://127.0.0.1:1/\n{}", case.npmrc),
    )
    .unwrap();
    write_json_file(&dir.join("package.json"), &case.root);
    let mut packages = json!({ "": case.root });
    packages
        .as_object_mut()
        .unwrap()
        .extend(case.locked.as_object().unwrap().clone());
    write_json_file(
        &dir.join("package-lock.json"),
        &json!({
            "name": "nothing",
            "version": "1.0.0",
            "lockfileVersion": 3,
            "requires": true,
            "packages": packages,
        }),
    );
}

#[test]
fn an_install_of_nothing_leaves_the_node_modules_npm_leaves() {
    if !assert_npm_available() {
        return;
    }
    let scratch = TempDir::new().unwrap();
    let hook = write_isolated_hook(&scratch.path().join("home"));
    let cache = scratch.path().join("cache");
    for (index, case) in cases().iter().enumerate() {
        let label = case.label;
        if !case.npmrc.is_empty() && !active_npm_supports_modern_linked_layout() {
            continue;
        }
        let [vanilla, hooked, store] =
            ["vanilla", "hooked", "store"].map(|dir| scratch.path().join(format!("{dir}-{index}")));
        for dir in [&vanilla, &hooked] {
            write_project(dir, case);
        }
        let plain = isolated_npm_cmd(&vanilla, scratch.path(), &cache)
            .args(case.args)
            .output()
            .unwrap();
        let fast = hooked_npm_cmd(&hooked, scratch.path(), &cache, &store, &hook, true)
            .args(case.args)
            .output()
            .unwrap();
        assert_ok(&plain, label);
        assert_ok(&fast, label);
        let stderr = stderr_str(&fast);
        assert!(
            !stderr.contains("fast-path status=fallback"),
            "{label}: {stderr}"
        );
        assert_eq!(npm_summary(&fast), npm_summary(&plain), "{label}");
        for dir in [&vanilla, &hooked] {
            assert!(
                dir.join("node_modules/.package-lock.json").exists(),
                "{label}: no Hidden Lockfile in {}\n{stderr}",
                dir.display()
            );
        }
        let ran = |dir: &Path| fs::read_to_string(dir.join("dependencies.log")).ok();
        assert_eq!(ran(&hooked), ran(&vanilla), "{label}");
        assert_eq!(
            ran(&vanilla).is_some(),
            case.leftover_link.is_some(),
            "{label}"
        );
        assert_project_parity(&vanilla, &hooked, &[], label);
    }
}
