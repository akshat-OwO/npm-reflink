use std::os::unix::fs::MetadataExt as _;

use super::*;

const CLI: &str = "#!/usr/bin/env node\n";
const FOLDER: &str = "packages/ws";
const PLAIN: &str = "tools/plain";

fn project_with_folders(h: &Harness, name: &str, folder_deps: &Value) -> Files {
    let manifest = json!({
        "name": "in-place",
        "version": "1.0.0",
        "dependencies": {
            "changer": "^2.0.0",
            "keep": "^1.0.0",
            "shared": "^2.0.0",
            "ws": format!("file:{FOLDER}"),
        },
        "devDependencies": { "@demo/plain": format!("./{PLAIN}") },
    });
    let folder = json!({
        "name": "ws",
        "version": "1.0.0",
        "bin": { "ws-tool": "cli.js" },
        "dependencies": folder_deps,
    });
    let files = vec![
        ("package.json".to_owned(), manifest.to_string()),
        (format!("{FOLDER}/package.json"), folder.to_string()),
        (format!("{FOLDER}/cli.js"), CLI.to_owned()),
        (
            format!("{PLAIN}/package.json"),
            json!({ "name": "@demo/plain", "type": "module" }).to_string(),
        ),
    ];
    let dir = h.dir(name);
    write_project(&dir, &files);
    h.npm(&dir, false, &["install", "--package-lock-only"]);
    let lockfile = fs::read_to_string(dir.join("package-lock.json")).unwrap();
    let locked = ("package-lock.json".to_owned(), lockfile);
    files.into_iter().chain([locked]).collect()
}

struct Step<'a> {
    label: &'a str,
    files: &'a Files,
    before: fn(&Path),
    command: &'a str,
    path: &'a str,
}

#[test]
fn folders_with_their_own_packages_install_as_with_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let old = project_with_folders(&h, "old", &json!({ "shared": "^1.0.0" }));
    let new = project_with_folders(
        &h,
        "new",
        &json!({ "changer": "^1.0.0", "parent": "1.0.0", "shared": "^1.0.0" }),
    );
    let nested = format!("{FOLDER}/node_modules/shared/package.json");
    let keep = |_: &Path| {};
    let steps = [
        Step {
            label: "fresh",
            files: &old,
            before: keep,
            command: "ci",
            path: "done",
        },
        Step {
            label: "folder tree left from before",
            files: &old,
            before: |dir| fs::remove_dir_all(dir.join("node_modules")).unwrap(),
            command: "install",
            path: "done",
        },
        Step {
            label: "unchanged",
            files: &old,
            before: keep,
            command: "install",
            path: "noop",
        },
        Step {
            label: "changed folder",
            files: &new,
            before: keep,
            command: "install",
            path: "done",
        },
        Step {
            label: "again",
            files: &new,
            before: keep,
            command: "ci",
            path: "done",
        },
        Step {
            label: "package npm didn't install",
            files: &new,
            before: |dir| {
                let stray = dir.join(FOLDER).join("node_modules/stray");
                fs::create_dir_all(&stray).unwrap();
                fs::write(stray.join("index.js"), "stray\n").unwrap();
            },
            command: "ci",
            path: "fallback",
        },
    ];
    let [vanilla, hooked] = ["vanilla", "hooked"].map(|side| h.dir(side));
    for step in steps {
        let label = step.label;
        let [plain, fast] = [(&vanilla, false), (&hooked, true)].map(|(dir, hook)| {
            write_project(dir, step.files);
            (step.before)(dir);
            h.npm(dir, hook, &[step.command])
        });
        let stderr = stderr_str(&fast);
        assert!(
            stderr.contains(&format!("fast-path status={}", step.path)),
            "{label}: {stderr}"
        );
        assert_eq!(npm_summary(&fast), npm_summary(&plain), "{label}: {stderr}");
        assert!(hooked.join(&nested).is_file(), "{label}: {stderr}");
        assert_projects_match(&vanilla, &hooked);
        let mode = |dir: &Path| {
            fs::metadata(dir.join(FOLDER).join("cli.js"))
                .unwrap()
                .mode()
        };
        assert_eq!(mode(&hooked), mode(&vanilla), "{label}: cli.js");
        assert!(!hooked.join(PLAIN).join("node_modules").exists(), "{label}");
    }
}
