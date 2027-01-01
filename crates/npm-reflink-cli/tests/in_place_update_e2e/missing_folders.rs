use super::{
    linked_folders::{FOLDER, Step, locked, run_as_npm_does},
    *,
};

const OUTSIDE: &str = "../beside/ws";

fn checkout_without(
    h: &Harness,
    name: &str,
    folder: &str,
    root_deps: &Value,
    bin: &Value,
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
        "dependencies": { "changer": "^1.0.0", "shared": "^1.0.0" },
    });
    let mut files = locked(
        h,
        name,
        vec![
            ("package.json".to_owned(), manifest.to_string()),
            (format!("{folder}/package.json"), workspace.to_string()),
        ],
    );
    fs::remove_dir_all(h.dir(name).join(folder).parent().unwrap()).unwrap();
    files.retain(|(path, _)| !path.starts_with(folder));
    files
}

#[test]
fn workspaces_missing_from_the_checkout_install_as_with_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let nested = json!({ "keep": "^1.0.0", "shared": "^2.0.0", "ws": format!("file:{FOLDER}") });
    let bin = json!({ "ws-tool": "cli.js" });
    for (name, folder, root_deps, bin, repeated) in [
        ("nested", FOLDER, &nested, &json!({}), "noop"),
        ("commands", FOLDER, &nested, &bin, "done"),
        ("hoisted", FOLDER, &json!({ "ws": "*" }), &bin, "done"),
        (
            "unneeded",
            FOLDER,
            &json!({ "shared": "^2.0.0" }),
            &bin,
            "noop",
        ),
        (
            "outside",
            OUTSIDE,
            &json!({ "keep": "^1.0.0", "ws": format!("file:{OUTSIDE}") }),
            &bin,
            "done",
        ),
    ] {
        let files = checkout_without(&h, name, folder, root_deps, bin);
        let step = |label, command, path| Step {
            label,
            files: &files,
            before: |_| {},
            command,
            path,
        };
        let steps = [
            step("fresh", "ci", "done"),
            step("repeated", "install", repeated),
        ];
        run_as_npm_does(&h, name, &steps);
    }
}

#[test]
fn a_failing_script_removes_the_folders_an_install_created() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let root_deps =
        json!({ FRAGILE: "^1.0.0", "shared": "^2.0.0", "ws": format!("file:{FOLDER}") });
    let files = checkout_without(&h, "locked", FOLDER, &root_deps, &json!({}));
    for (name, had_parent) in [("nothing", false), ("parent", true)] {
        let [plain, fast] = [("vanilla", false), ("hooked", true)].map(|(side, hook)| {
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
            let left = ["node_modules", "packages", FOLDER].map(|path| dir.join(path).exists());
            (out, left)
        });
        let stderr = stderr_str(&fast.0);
        assert!(stderr.contains("fast-path status=done"), "{name}: {stderr}");
        assert!(!plain.0.status.success(), "{name}");
        assert_eq!(
            fast.0.status.code(),
            plain.0.status.code(),
            "{name}: {stderr}"
        );
        assert_eq!(fast.1, plain.1, "{name}: {stderr}");
        assert_eq!(plain.1, [false, had_parent, false], "{name}");
    }
}
