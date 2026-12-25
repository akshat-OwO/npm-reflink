use super::*;
use crate::{
    hidden_lockfile::{SW_KEY_ORDER, stringify_nice},
    json_format::JsonFormat,
};

#[test]
fn a_repeated_install_restores_the_layout_npm_gives_the_lockfile() {
    let root = json!({
        "name": "project",
        "dependencies": {"peers": "1.0.0"}, "optionalDependencies": {"host": "1.0.0"},
    });
    let host = json!({"bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"}});
    let inner = json!({"version": "1.0.0", "inBundle": true, "optional": true});
    let packages = json!({
        "": root,
        HOST: package("host", host.clone()),
        INNER: inner,
        "node_modules/peers": package("peers", json!({"peerDependencies": {"host": "1.0.0"}})),
    });
    let installed = json!({HOST: with_flags(package("host", host), &["optional"]), INNER: inner});
    let lock = |packages: &Value| json!({"name": "project", "lockfileVersion": 3, "requires": true, "packages": packages});
    let dir = TempDir::new().unwrap();
    let dir = dir.path();
    write(dir, "package.json", &root);
    write(dir, HIDDEN_LOCKFILE_REL, &lock(&installed));
    let by_npm = stringify_nice(&lock(&packages), SW_KEY_ORDER, &JsonFormat::default()).unwrap();
    let manifests = ProjectManifests::load_from_dir(dir).unwrap();
    let saved = |raw: &str| {
        fs::write(dir.join("package-lock.json"), raw).unwrap();
        let mut plan = planned(dir, NPM_12, "install");
        assert!(!plan.recomputed.is_empty());
        plan.use_installed_bundles(dir, raw, &manifests, None)
            .unwrap();
        plan.write_lockfile_saves(raw, &manifests.root_format);
        plan.noop_lockfile_save.map(|save| save.contents)
    };
    assert_eq!(saved(&by_npm), None);

    let line = "      \"inBundle\": true,\n";
    for (layout, to) in [
        ("two more spaces", "        \"inBundle\": true,\n"),
        ("one space less", "     \"inBundle\": true,\n"),
        ("a tab", "\t\"inBundle\": true,\n"),
        ("a blank line", "      \"inBundle\": true,\n\n"),
        ("a line of spaces", "      \"inBundle\": true,\n      \n"),
        ("another line break", "      \"inBundle\": true,\r\n"),
        ("a space at the end", "      \"inBundle\": true, \n"),
        (
            "a comma on its own line",
            "      \"inBundle\": true\n      ,\n",
        ),
    ] {
        let changed = by_npm.replace(line, to);
        assert_ne!(changed, by_npm, "{layout}");
        assert_eq!(saved(&changed).as_ref(), Some(&by_npm), "{layout}");
    }
    for (layout, changed) in [
        ("other line breaks", by_npm.replace('\n', "\r\n")),
        ("no last line break", by_npm.trim_end().to_owned()),
        ("a blank last line", format!("{by_npm}\n")),
    ] {
        assert_eq!(saved(&changed).as_ref(), Some(&by_npm), "{layout}");
    }
}
