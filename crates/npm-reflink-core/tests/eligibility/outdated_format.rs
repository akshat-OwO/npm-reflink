use super::*;

const NPMS: [&str; 3] = ["10.9.11", "11.21.3", "12.2.3"];

struct Project {
    dir: TempDir,
}

impl Project {
    fn new(version: u32, packages: Value, edit: impl FnOnce(&mut Value)) -> Self {
        let dir = TempDir::new().unwrap();
        let root = json!({
            "name": "project", "version": "1.0.0",
            "dependencies": packages.as_object().unwrap().keys()
                .map(|loc| (loc.trim_start_matches("node_modules/").to_owned(), json!("1.0.0")))
                .collect::<serde_json::Map<_, _>>(),
        });
        let mut lock = json!({
            "name": "project", "version": "1.0.0", "lockfileVersion": version, "requires": true,
            "packages": {"": root},
        });
        if packages.as_object().unwrap().is_empty() {
            lock["packages"][""]
                .as_object_mut()
                .unwrap()
                .remove("dependencies");
        } else if version == 2 {
            lock["dependencies"] = json!({"a": {"version": "1.0.0"}});
        }
        lock["packages"]
            .as_object_mut()
            .unwrap()
            .extend(packages.as_object().unwrap().clone());
        edit(&mut lock);
        write_json(&dir.path().join("package.json"), &root);
        write_json(&dir.path().join("package-lock.json"), &lock);
        Self { dir }
    }

    fn with_a(version: u32, edit: impl FnOnce(&mut Value)) -> Self {
        Self::new(
            version,
            json!({"node_modules/a": reg_entry("a", "1.0.0")}),
            edit,
        )
    }

    fn npmrc(self, text: &str) -> Self {
        fs::write(self.dir.path().join(".npmrc"), text).unwrap();
        self
    }

    fn assert_refused(&self, version: &str, env: &BTreeMap<String, String>) {
        for npm in NPMS {
            let (_npm_dir, runtime) = npm_runtime_with_version(npm);
            for argv in [&["install"][..], &["install", "--no-save"], &["ci"]] {
                let decision =
                    eval_dir_rt(self.dir.path(), argv, linux_glibc(), env, Some(&runtime));
                assert!(
                    matches!(&decision, Eligibility::Ineligible(IneligibleReason::LockfileFormatMismatch { detail }) if detail.contains(&format!("npm doesn't accept `lockfile-version={version}`"))),
                    "npm {npm} {argv:?}: {decision:?}"
                );
            }
        }
    }

    fn assert_left_to_npm(&self, why: &str) {
        for npm in NPMS {
            let decision = eval_with_npm(self.dir.path(), npm, &["install"]);
            assert!(
                matches!(&decision, Eligibility::Ineligible(IneligibleReason::LockfileFormatMismatch { detail }) if detail.contains(why)),
                "npm {npm}: {decision:?}"
            );
            for argv in [&["ci"][..], &["install", "--no-save"]] {
                self.assert_eligible(npm, argv);
            }
        }
    }

    fn assert_corrected(&self, expected: &Self, converted: Option<(u32, u32)>) {
        let expected = fs::read_to_string(expected.dir.path().join("package-lock.json")).unwrap();
        let expected: Value = serde_json::from_str(&expected).unwrap();
        for npm in NPMS {
            let Eligibility::Eligible(plan) = eval_with_npm(self.dir.path(), npm, &["install"])
            else {
                panic!("npm {npm} leaves the lockfile to npm")
            };
            for save in [&plan.lockfile_save, &plan.noop_lockfile_save] {
                let save = save.as_deref().expect("a saved lockfile");
                let saved: Value = serde_json::from_str(&save.contents).unwrap();
                assert_eq!(saved, expected, "npm {npm}");
                assert_eq!(save.converted, converted, "npm {npm}");
            }
            for argv in [&["ci"][..], &["install", "--no-save"]] {
                self.assert_eligible(npm, argv);
            }
        }
    }

    fn assert_stays(&self) {
        for npm in NPMS {
            for argv in [&["install"][..], &["ci"]] {
                self.assert_eligible(npm, argv);
            }
        }
    }

    fn assert_eligible(&self, npm: &str, argv: &[&str]) {
        match eval_with_npm(self.dir.path(), npm, argv) {
            Eligibility::Eligible(plan) => {
                assert!(
                    plan.lockfile_save.is_none() && plan.noop_lockfile_save.is_none(),
                    "npm {npm} {argv:?} saves the lockfile"
                );
            }
            other => panic!("npm {npm} {argv:?}: {other:?}"),
        }
    }
}

fn unchanged(_: &mut Value) {}

fn without(field: &'static str) -> impl FnOnce(&mut Value) {
    move |lock| {
        lock.as_object_mut().unwrap().remove(field);
    }
}

fn with(field: &'static str, value: Value) -> impl FnOnce(&mut Value) {
    move |lock| lock[field] = value
}

#[test]
fn npm_install_corrects_an_outdated_lockfile_header() {
    for version in [2, 3] {
        let current = Project::with_a(version, unchanged);
        for edit in [with("requires", json!(false)), with("requires", json!({}))] {
            Project::with_a(version, edit).assert_corrected(&current, None);
        }
        Project::with_a(version, without("requires")).assert_corrected(&current, None);
    }
    let empty = Project::new(2, json!({}), unchanged);
    for legacy in [json!({"a": {"version": "1.0.0"}}), json!({})] {
        Project::new(2, json!({}), with("dependencies", legacy)).assert_corrected(&empty, None);
    }
    let v3 = Project::with_a(3, unchanged);
    for legacy in [json!({"a": {"version": "1.0.0"}}), json!({}), Value::Null] {
        Project::with_a(3, with("dependencies", legacy)).assert_corrected(&v3, None);
    }
    Project::with_a(2, unchanged)
        .npmrc("lockfile-version=3\n")
        .assert_corrected(&v3, Some((2, 3)));
    for field in ["requires", "dependencies"] {
        Project::with_a(2, without(field))
            .npmrc("lockfile-version=3\n")
            .assert_corrected(&v3, Some((2, 3)));
    }
}

#[test]
fn npm_install_leaves_a_lockfile_with_a_rebuilt_legacy_tree_to_npm() {
    for (from, to) in [(3, 2), (3, 1), (2, 1)] {
        Project::with_a(from, unchanged)
            .npmrc(&format!("lockfile-version={to}\n"))
            .assert_left_to_npm(&format!("lockfile-version={to}"));
    }
    Project::with_a(2, without("dependencies")).assert_left_to_npm("rebuilds the legacy");
    for legacy in [json!({}), json!([]), json!("a"), json!(1), json!(false)] {
        Project::with_a(2, with("dependencies", legacy)).assert_left_to_npm("rebuilds the legacy");
    }
}

#[test]
fn an_invalid_lockfile_version_is_left_to_npm() {
    for version in ["latest", "4", "0", "-3", "3x", "03", "2.5"] {
        Project::with_a(3, unchanged)
            .npmrc(&format!("lockfile-version={version}\n"))
            .assert_refused(version, &empty_env());
    }
    Project::with_a(3, unchanged)
        .npmrc("lockfile-version=${FORMAT}\n")
        .assert_refused("null", &env_map(&[("FORMAT", "null")]));
}

#[test]
fn an_overridden_lockfile_version_npm_warns_about_is_left_to_npm() {
    let project = Project::with_a(3, unchanged);
    let user = project.dir.path().join("user-npmrc");
    let env = env_map(&[
        ("npm_config_userconfig", user.to_str().unwrap()),
        ("FORMAT", "null"),
    ]);
    for winner in ["3", "null"] {
        fs::write(
            project.dir.path().join(".npmrc"),
            format!("lockfile-version={winner}\n"),
        )
        .unwrap();
        for hidden in ["4", "latest"] {
            fs::write(&user, format!("lockfile-version={hidden}\n")).unwrap();
            project.assert_refused(hidden, &env);
        }
        for hidden in ["2", "null", "${FORMAT}"] {
            fs::write(&user, format!("lockfile-version={hidden}\n")).unwrap();
            for npm in NPMS {
                let (_npm_dir, runtime) = npm_runtime_with_version(npm);
                let decision = eval_dir_rt(
                    project.dir.path(),
                    &["install"],
                    linux_glibc(),
                    &env,
                    Some(&runtime),
                );
                assert!(
                    matches!(&decision, Eligibility::Eligible(plan) if plan.lockfile_save.is_none()),
                    "npm {npm} {hidden} below {winner}: {decision:?}"
                );
            }
        }
    }
}

#[test]
fn npm_install_keeps_the_fast_path_for_a_format_npm_writes() {
    for version in [2, 3] {
        Project::with_a(version, unchanged).assert_stays();
        Project::new(version, json!({}), unchanged).assert_stays();
        for npmrc in [version.to_string(), "null".to_owned()] {
            Project::with_a(version, unchanged)
                .npmrc(&format!("lockfile-version={npmrc}\n"))
                .assert_stays();
        }
    }
}

#[test]
fn a_valid_lockfile_version_is_read_as_npm_reads_it() {
    let project = Project::with_a(3, unchanged);
    for (npmrc, name, value) in [
        ("lockfile-version=${FORMAT}\n", "FORMAT", "3"),
        ("lockfile-version=\"3\"\n", "UNUSED", ""),
        ("", "npm_config_lockfile_version", " 3 "),
        ("", "npm_config_lockfile_version", ""),
    ] {
        fs::write(project.dir.path().join(".npmrc"), npmrc).unwrap();
        let env = BTreeMap::from([(name.to_owned(), value.to_owned())]);
        for npm in NPMS {
            let (_npm_dir, runtime) = npm_runtime_with_version(npm);
            for argv in [&["install"][..], &["ci"]] {
                let decision = eval_dir_rt(
                    project.dir.path(),
                    argv,
                    linux_glibc(),
                    &env,
                    Some(&runtime),
                );
                assert!(
                    matches!(&decision, Eligibility::Eligible(plan) if plan.lockfile_save.is_none()),
                    "npm {npm} {argv:?} {npmrc:?} {name}={value:?}: {decision:?}"
                );
            }
        }
    }
}

#[test]
fn format_package_lock_false_saves_compact_json_on_install_only() {
    let assert_compact_save = |project: &Project, argv: &[&str], env: &BTreeMap<String, String>| {
        for npm in NPMS {
            let (_npm_dir, runtime) = npm_runtime_with_version(npm);
            let Eligibility::Eligible(plan) =
                eval_dir_rt(project.dir.path(), argv, linux_glibc(), env, Some(&runtime))
            else {
                panic!("npm {npm} {argv:?}: expected eligible");
            };
            assert!(!plan.format_package_lock, "npm {npm} {argv:?}");
            for save in [&plan.lockfile_save, &plan.noop_lockfile_save] {
                let save = save.as_deref().expect("expected compact lockfile save");
                assert!(
                    !save.contents.contains('\n'),
                    "npm {npm}: {}",
                    save.contents
                );
                assert!(!save.contents.ends_with('\n'), "npm {npm}");
                let parsed: Value = serde_json::from_str(&save.contents).unwrap();
                assert_eq!(parsed["lockfileVersion"], json!(3));
            }
        }
    };

    let from_npmrc = Project::with_a(3, unchanged).npmrc("format-package-lock=false\n");
    assert_compact_save(&from_npmrc, &["install"], &empty_env());
    for argv in [&["ci"][..], &["install", "--no-save"]] {
        for npm in NPMS {
            from_npmrc.assert_eligible(npm, argv);
        }
    }

    let from_cli = Project::with_a(3, unchanged);
    for argv in [
        &["install", "--no-format-package-lock"][..],
        &["install", "--format-package-lock=false"],
        &["--no-format-package-lock", "install"],
    ] {
        assert_compact_save(&from_cli, argv, &empty_env());
    }

    let from_env = Project::with_a(3, unchanged);
    assert_compact_save(
        &from_env,
        &["install"],
        &env_map(&[("npm_config_format_package_lock", "false")]),
    );

    for npm in NPMS {
        let (_npm_dir, runtime) = npm_runtime_with_version(npm);
        let Eligibility::Eligible(plan) = eval_dir_rt(
            from_npmrc.dir.path(),
            &["install", "--format-package-lock"],
            linux_glibc(),
            &empty_env(),
            Some(&runtime),
        ) else {
            panic!("npm {npm}: expected eligible");
        };
        assert!(plan.format_package_lock);
        assert!(plan.lockfile_save.is_none());
        assert!(plan.noop_lockfile_save.is_none());
    }

    let already_compact = Project::with_a(3, unchanged).npmrc("format-package-lock=false\n");
    let raw = fs::read_to_string(already_compact.dir.path().join("package-lock.json")).unwrap();
    let val: Value = serde_json::from_str(&raw).unwrap();
    let Eligibility::Eligible(initial) =
        eval_with_npm(already_compact.dir.path(), "11.21.3", &["install"])
    else {
        panic!("expected eligible");
    };
    let compact_text = initial.lockfile_save.unwrap().contents;
    assert_eq!(serde_json::from_str::<Value>(&compact_text).unwrap(), val);
    fs::write(
        already_compact.dir.path().join("package-lock.json"),
        &compact_text,
    )
    .unwrap();
    for npm in NPMS {
        already_compact.assert_eligible(npm, &["install"]);
    }

    let reindented = Project::with_a(3, unchanged);
    fs::write(
        reindented.dir.path().join("package-lock.json"),
        &compact_text,
    )
    .unwrap();
    for npm in NPMS {
        let Eligibility::Eligible(plan) = eval_with_npm(reindented.dir.path(), npm, &["install"])
        else {
            panic!("npm {npm}: expected eligible");
        };
        let save = plan.lockfile_save.as_deref().expect("expected re-indent");
        assert!(save.contents.ends_with('\n'), "npm {npm}");
        assert!(save.contents.contains("\n  \"name\": "), "npm {npm}");
    }
}
