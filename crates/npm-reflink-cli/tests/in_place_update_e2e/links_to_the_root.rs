use std::os::unix::fs::MetadataExt as _;

use super::*;

const CLI: &str = "#!/usr/bin/env node\n";
const RECORD: &str = r#"
const fs = require('node:fs');
const { env } = process;
const link = (path) => {
  try {
    return fs.readlinkSync(path);
  } catch (err) {
    return err.code;
  }
};
const seen = {
  event: env.npm_lifecycle_event,
  bin: env.npm_package_bin_self,
  resolved: env.npm_package_resolved,
  dev: env.npm_package_dev,
  link: link('node_modules/@demo/self'),
  command: link('node_modules/.bin/self'),
};
fs.appendFileSync('events.log', `${JSON.stringify(seen)}\n`);
"#;

fn depending_on_itself(files: &Files) -> Files {
    let itself = json!({ "@demo/self": "file:." });
    let mut manifest: Value = serde_json::from_str(&files[0].1).unwrap();
    manifest["name"] = json!("@demo/self");
    manifest["bin"] = json!("cli.js");
    manifest["devDependencies"] = itself.clone();
    let mut lockfile: Value = serde_json::from_str(&files[1].1).unwrap();
    lockfile["name"] = json!("@demo/self");
    let root = &mut lockfile["packages"][""];
    root["name"] = json!("@demo/self");
    root["bin"] = json!({ "self": "cli.js" });
    root["devDependencies"] = itself;
    lockfile["packages"]["node_modules/@demo/self"] = json!({ "resolved": "", "link": true });
    let record = |event: &str| (event.to_owned(), json!("node record.js"));
    let events = ["prepare", "install", "postinstall"].map(record);
    manifest["scripts"] = Value::Object(events.into_iter().collect());
    vec![
        ("package.json".to_owned(), manifest.to_string()),
        ("package-lock.json".to_owned(), lockfile.to_string()),
        ("cli.js".to_owned(), CLI.to_owned()),
        ("record.js".to_owned(), RECORD.to_owned()),
    ]
}

#[test]
fn a_project_that_depends_on_itself_installs_as_with_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let files = depending_on_itself(&h.project_files("source", &[("keep", "^1.0.0")]));
    for (label, steps) in [
        ("scripts", &[&["ci"][..], &["install"]][..]),
        ("ignored", &[&["ci", "--ignore-scripts"]]),
    ] {
        let [vanilla, hooked] = ["vanilla", "hooked"].map(|side| h.dir(&format!("{label}-{side}")));
        for dir in [&vanilla, &hooked] {
            write_project(dir, &files);
        }
        for args in steps {
            let case = format!("{label} {args:?}");
            let plain = h.npm(&vanilla, false, args);
            let fast = h.npm(&hooked, true, args);
            let stderr = stderr_str(&fast);
            let path = if args == &["install"] { "noop" } else { "done" };
            assert!(
                stderr.contains(&format!("fast-path status={path}")),
                "{case}: {stderr}"
            );
            assert_eq!(npm_summary(&fast), npm_summary(&plain), "{case}");
            assert_projects_match(&vanilla, &hooked);
            let read = |dir: &Path, file: &str| fs::read_to_string(dir.join(file)).ok();
            assert_eq!(
                read(&hooked, "events.log"),
                read(&vanilla, "events.log"),
                "{case}"
            );
            let link = fs::read_link(hooked.join("node_modules/@demo/self")).unwrap();
            assert_eq!(link, Path::new("../.."), "{case}");
            for (file, text) in &files {
                let kept = read(&hooked, file);
                if file == "package-lock.json" {
                    assert_eq!(kept, read(&vanilla, file), "{case}");
                } else {
                    assert_eq!(kept.as_ref(), Some(text), "{case}: {file}");
                }
            }
            let mode = |dir: &Path| fs::metadata(dir.join("cli.js")).unwrap().mode();
            assert_eq!(mode(&hooked), mode(&vanilla), "{case}: cli.js");
        }
    }
}

#[test]
fn an_unsaved_link_to_the_root_leaves_its_flags_as_with_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let files = h.project_files("source", &[("keep", "^1.0.0")]);
    let mut manifest: Value = serde_json::from_str(&files[0].1).unwrap();
    manifest["devDependencies"] = json!({ "in-place": "file:." });
    let linked = vec![("package.json".to_owned(), manifest.to_string())];
    let [vanilla, hooked] = ["vanilla", "hooked"].map(|side| h.dir(side));
    for (edit, args, path) in [
        (&files, &["ci"][..], "done"),
        (&linked, &["install", "--no-save"], "done-after-resolve"),
    ] {
        for dir in [&vanilla, &hooked] {
            write_project(dir, edit);
        }
        let plain = h.npm(&vanilla, false, args);
        let fast = h.npm(&hooked, true, args);
        let stderr = stderr_str(&fast);
        assert!(
            stderr.contains(&format!("fast-path status={path}")),
            "{args:?}: {stderr}"
        );
        assert_eq!(npm_summary(&fast), npm_summary(&plain), "{args:?}");
        assert_projects_match(&vanilla, &hooked);
    }
    let link = fs::read_link(hooked.join("node_modules/in-place")).unwrap();
    assert_eq!(link, Path::new(".."));
}
