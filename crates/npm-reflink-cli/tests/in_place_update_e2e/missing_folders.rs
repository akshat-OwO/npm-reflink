use super::{
    linked_folders::{FOLDER, Step, locked, run_as_npm_does},
    *,
};

const OUTSIDE: &str = "../beside/ws";
const LINKED: &str = "tools/shared";

fn checkout_without(
    h: &Harness,
    name: &str,
    folder: &str,
    root_deps: &Value,
    bin: &Value,
    dependencies: &Value,
) -> Files {
    let manifest = json!({
        "name": "in-place",
        "version": "1.0.0",
        "workspaces": [folder],
        "dependencies": root_deps,
        "allowScripts": { FRAGILE: true },
    });
    let workspace = json!({
        "name": "ws",
        "version": "1.0.0",
        "bin": bin,
        "dependencies": dependencies,
    });
    let mut files = locked(
        h,
        name,
        vec![
            ("package.json".to_owned(), manifest.to_string()),
            (format!("{folder}/package.json"), workspace.to_string()),
            (
                format!("{LINKED}/package.json"),
                json!({ "name": "shared", "version": "1.0.0" }).to_string(),
            ),
        ],
    );
    fs::remove_dir_all(h.dir(name).join(folder).parent().unwrap()).unwrap();
    files.retain(|(path, _)| !path.starts_with(folder));
    files
}

fn forget_a_package_and_the_version(dir: &Path) {
    let path = dir.join("node_modules/.package-lock.json");
    let mut hidden: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    hidden["packages"][FOLDER] = json!({});
    hidden["packages"]
        .as_object_mut()
        .unwrap()
        .remove("node_modules/keep");
    fs::remove_dir_all(dir.join("node_modules/keep")).unwrap();
    fs::write(path, hidden.to_string()).unwrap();
}

#[test]
fn workspaces_missing_from_the_checkout_install_as_with_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let nested = json!({ "keep": "^1.0.0", "shared": "^2.0.0", "ws": format!("file:{FOLDER}") });
    let bin = json!({ "ws-tool": "cli.js" });
    let packages = json!({ "changer": "^1.0.0", "shared": "^1.0.0" });
    let keep: fn(&Path) = |_| {};
    for (name, folder, root_deps, bin, before, repeated) in [
        ("nested", FOLDER, &nested, &json!({}), keep, "noop"),
        (
            "unversioned",
            FOLDER,
            &nested,
            &json!({}),
            forget_a_package_and_the_version,
            "done",
        ),
        ("commands", FOLDER, &nested, &bin, keep, "done"),
        ("hoisted", FOLDER, &json!({ "ws": "*" }), &bin, keep, "done"),
        (
            "unneeded",
            FOLDER,
            &json!({ "shared": "^2.0.0" }),
            &bin,
            keep,
            "noop",
        ),
        (
            "outside",
            OUTSIDE,
            &json!({ "keep": "^1.0.0", "ws": format!("file:{OUTSIDE}") }),
            &bin,
            keep,
            "done",
        ),
    ] {
        let files = checkout_without(&h, name, folder, root_deps, bin, &packages);
        let step = |label, before, command, path| Step {
            label,
            files: &files,
            before,
            command,
            path,
        };
        let steps = [
            step("fresh", keep, "ci", "done"),
            step("repeated", before, "install", repeated),
        ];
        run_as_npm_does(&h, name, &steps);
    }
}

#[test]
fn a_failing_script_leaves_missing_folders_as_with_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let root_deps =
        json!({ FRAGILE: "^1.0.0", "shared": "^2.0.0", "ws": format!("file:{FOLDER}") });
    let package = json!({ "shared": "^1.0.0" });
    let link = json!({ "shared": format!("file:../../{LINKED}") });
    for (name, had_parent, dependencies, keeps) in [
        ("nothing", false, &package, false),
        ("parent", true, &package, false),
        ("link", false, &link, true),
    ] {
        let locked = format!("{name}-locked");
        let files = checkout_without(&h, &locked, FOLDER, &root_deps, &json!({}), dependencies);
        let [(npm, plain), (fast, ours)] =
            [("vanilla", false), ("hooked", true)].map(|(side, hook)| {
                let dir = h.dir(&format!("{name}-{side}"));
                write_project(&dir, &files);
                fs::write(dir.join(FAIL), "").unwrap();
                if had_parent {
                    fs::create_dir(dir.join("packages")).unwrap();
                }
                let out = h
                    .npm_cmd(&dir, hook)
                    .env("NPM_REFLINK_BUILD_CACHE", "0")
                    .arg("ci")
                    .output()
                    .unwrap();
                (out, dir)
            });
        let stderr = stderr_str(&fast);
        assert!(stderr.contains("fast-path status=done"), "{name}: {stderr}");
        assert!(!npm.status.success(), "{name}");
        assert_eq!(fast.status.code(), npm.status.code(), "{name}: {stderr}");
        let left =
            |dir: &Path| ["node_modules", "packages", FOLDER].map(|path| dir.join(path).exists());
        assert_eq!(left(&plain), [false, had_parent || keeps, keeps], "{name}");
        assert_eq!(left(&ours), left(&plain), "{name}: {stderr}");
        assert_trees_match_npm(
            &snapshot_tree(&plain.join("packages")),
            &snapshot_tree(&ours.join("packages")),
        );
    }
}
