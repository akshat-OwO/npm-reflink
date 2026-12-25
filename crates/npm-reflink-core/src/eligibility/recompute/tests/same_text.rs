use super::*;
use crate::{
    hidden_lockfile::{SW_KEY_ORDER, stringify_nice},
    json_format::JsonFormat,
};

struct Lockfiles {
    package_lock: Value,
    hidden: Value,
}

fn by_npm(lockfile: &Value) -> String {
    stringify_nice(lockfile, SW_KEY_ORDER, &JsonFormat::default()).unwrap()
}

fn lockfiles(edit: impl FnOnce(&mut Lockfiles)) -> [String; 2] {
    let host = json!({"bundleDependencies": ["inner"], "dependencies": {"inner": "1.0.0"}});
    let lock = |packages: Value| {
        let lock = json!({"name": "project", "lockfileVersion": 3, "requires": true});
        with_fields(lock, json!({"packages": packages}))
    };
    let packages = json!({
        HOST: with_flags(entry("host", host), &["dev"]),
        INNER: {"version": "1.0.0", "inBundle": true},
        "node_modules/other": entry("other", json!({})),
    });
    let mut both = Lockfiles {
        hidden: lock(packages.clone()),
        package_lock: lock(with_fields(json!({"": root()}), packages)),
    };
    edit(&mut both);
    [by_npm(&both.package_lock), by_npm(&both.hidden)]
}

fn root() -> Value {
    json!({
        "name": "project",
        "dependencies": {"other": "1.0.0"},
        "devDependencies": {"host": "1.0.0"},
    })
}

fn in_both(lockfiles: &mut Lockfiles, edit: impl Fn(&mut Value)) {
    edit(&mut lockfiles.package_lock["packages"]);
    edit(&mut lockfiles.hidden["packages"]);
}

#[derive(Debug, PartialEq)]
struct Saves {
    package_lock: Option<String>,
    keeps_hidden: bool,
    hidden: String,
}

fn install([package_lock, hidden]: &[String; 2], root: &Value, reads_text: bool) -> (bool, Saves) {
    let dir = TempDir::new().unwrap();
    let dir = dir.path();
    write(dir, "package.json", root);
    write(dir, "folders/own/package.json", &json!({"name": "own"}));
    fs::write(dir.join("package-lock.json"), package_lock).unwrap();
    fs::create_dir_all(dir.join("node_modules")).unwrap();
    fs::write(dir.join(HIDDEN_LOCKFILE_REL), hidden).unwrap();
    let mut plan = planned(dir, NPM_12, "install");
    plan.recomputed.repeats_installed &= reads_text;
    let manifests = ProjectManifests::load_from_dir(dir).unwrap();
    let takes_text = plan.keeps_both_lockfiles(hidden, package_lock);
    plan.use_installed_bundles(dir, package_lock, &manifests, None)
        .unwrap();
    plan.write_lockfile_saves(package_lock, &manifests.root_format);
    let hidden = format_hidden_lockfile_with_mode(
        package_lock,
        &plan,
        &manifests,
        HiddenBinMode::PreserveRaw,
    );
    let saves = Saves {
        keeps_hidden: plan.recomputed.keeps_hidden_lockfile(false),
        hidden: hidden.unwrap(),
        package_lock: plan.noop_lockfile_save.map(|save| save.contents),
    };
    (takes_text, saves)
}

fn assert_saves_as_without_the_text(case: &str, lockfiles: &[String; 2], root: &Value) -> Saves {
    let (takes_text, saves) = install(lockfiles, root, true);
    let (_, expected) = install(lockfiles, root, false);
    assert_eq!(saves, expected, "{case}");
    assert_eq!(takes_text, case.starts_with("nothing changed"), "{case}");
    saves
}

#[test]
fn a_repeated_install_reads_bundles_again_unless_both_lockfiles_list_the_same() {
    let nothing_changed = lockfiles(|_| {});
    let saves = assert_saves_as_without_the_text("nothing changed", &nothing_changed, &root());
    let expected = Saves {
        package_lock: None,
        keeps_hidden: true,
        hidden: nothing_changed[1].clone(),
    };
    assert_eq!(saves, expected);

    let skipped = || {
        let skipped = entry("skipped", json!({"os": ["npm-reflink-nowhere"]}));
        with_flags(skipped, &["optional"])
    };
    for name in ["a-skipped", "skipped"] {
        let root = with_fields(root(), json!({"optionalDependencies": {name: "1.0.0"}}));
        let lockfiles = lockfiles(|both| {
            both.package_lock["packages"][""] = root.clone();
            both.package_lock["packages"][format!("node_modules/{name}")] = skipped();
        });
        let case = format!("nothing changed, {name} isn't installed");
        let saves = assert_saves_as_without_the_text(&case, &lockfiles, &root);
        assert_eq!(saves.package_lock, None, "{case}");
        assert!(saves.keeps_hidden, "{case}");
    }

    let last_is_skipped = with_fields(
        root(),
        json!({"optionalDependencies": {"skipped": "1.0.0"}}),
    );
    let version_2 = lockfiles(|both| {
        both.package_lock["lockfileVersion"] = json!(2);
        both.package_lock["packages"][""] = last_is_skipped.clone();
        both.package_lock["packages"]["node_modules/skipped"] = skipped();
        both.package_lock["dependencies"] = json!({
            "host": {
                "version": "1.0.0",
                "dev": true,
                "requires": {"inner": "1.0.0"},
                "dependencies": {"inner": {"version": "1.0.0", "bundled": true}},
            },
            "other": {"version": "1.0.0"},
            "skipped": {"version": "1.0.0", "optional": true},
        });
    });
    assert_saves_as_without_the_text("lockfileVersion 2", &version_2, &last_is_skipped);

    let extra = || with_flags(entry("extra", json!({})), &["optional"]);
    let with_extra = with_fields(root(), json!({"optionalDependencies": {"extra": "1.0.0"}}));
    let with_both = with_fields(
        root(),
        json!({"optionalDependencies": {"extra": "1.0.0", "skipped": "1.0.0"}}),
    );
    let with_link = with_fields(
        root(),
        json!({"dependencies": {"other": "1.0.0", "own": "file:folders/own"}}),
    );
    let link = json!({"resolved": "folders/own", "link": true});
    for (case, root, lockfiles) in [
        (
            "only package-lock.json lists a package",
            &with_extra,
            lockfiles(|both| {
                both.package_lock["packages"][""] = with_extra.clone();
                both.package_lock["packages"]["node_modules/extra"] = extra();
            }),
        ),
        (
            "only the Hidden Lockfile lists a package",
            &root(),
            lockfiles(|both| both.hidden["packages"]["node_modules/extra"] = extra()),
        ),
        (
            "both list a skipped package",
            &with_extra,
            lockfiles(|both| {
                both.package_lock["packages"][""] = with_extra.clone();
                in_both(both, |packages| {
                    packages["node_modules/extra"] =
                        with_fields(extra(), json!({"os": ["npm-reflink-nowhere"]}));
                });
            }),
        ),
        (
            "both list a skipped package, and only package-lock.json an installed one",
            &with_both,
            lockfiles(|both| {
                both.package_lock["packages"][""] = with_both.clone();
                in_both(both, |packages| {
                    packages["node_modules/skipped"] = skipped();
                });
                both.package_lock["packages"]["node_modules/extra"] = extra();
            }),
        ),
        (
            "a linked folder",
            &with_link,
            lockfiles(|both| {
                both.package_lock["packages"][""] = with_link.clone();
                in_both(both, |packages| {
                    packages["node_modules/own"] = link.clone();
                    packages["folders/own"] = json!({});
                });
            }),
        ),
        (
            "another field",
            &root(),
            lockfiles(|both| both.hidden["packages"][INNER]["license"] = json!("MIT")),
        ),
        (
            "another project name",
            &root(),
            lockfiles(|both| both.hidden["name"] = json!("renamed")),
        ),
    ] {
        assert_saves_as_without_the_text(case, &lockfiles, root);
    }
}

#[test]
fn a_repeated_install_corrects_what_both_lockfiles_have_wrong() {
    let prod = json!({"name": "project", "dependencies": {"host": "1.0.0", "other": "1.0.0"}});
    let outdated = lockfiles(|both| {
        both.package_lock["packages"][""] = prod.clone();
        in_both(both, |packages| {
            packages[HOST].as_object_mut().unwrap().remove("dev");
            packages[INNER]["dev"] = json!(true);
        });
    });
    let saves = assert_saves_as_without_the_text("an outdated mark", &outdated, &prod);
    let corrected: Value = serde_json::from_str(&saves.package_lock.unwrap()).unwrap();
    assert_eq!(corrected["packages"][INNER]["dev"], Value::Null);
    assert!(!saves.keeps_hidden);

    let inner = "    \"node_modules/host/node_modules/inner\": {\n      \"version\": \"1.0.0\",\n      \"inBundle\": true\n    },\n";
    let nothing_changed = lockfiles(|_| {});
    let host = "    \"node_modules/host\": {";
    for (case, before, first) in [
        ("another order", format!("{inner}{host}"), ""),
        ("listed twice", format!("{inner}{host}"), inner),
    ] {
        let changed = nothing_changed.clone().map(|text| {
            assert!(text.contains(inner) && text.contains(host), "{text}");
            text.replacen(inner, first, 1).replacen(host, &before, 1)
        });
        let saves = assert_saves_as_without_the_text(case, &changed, &root());
        assert_eq!(
            saves.package_lock.as_ref(),
            Some(&nothing_changed[0]),
            "{case}"
        );
    }
}
