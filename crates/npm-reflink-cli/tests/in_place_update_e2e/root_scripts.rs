use npm_reflink_core::fast_path::PackageMaterializer as _;

use super::*;

fn supports_own_files_xattr(dir: &Path) -> bool {
    let probe = dir.join("xattr-probe");
    fs::create_dir_all(&probe).unwrap();
    let materializer = npm_reflink_fs::Materializer::new();
    let record = b"probe";
    materializer.write_own_files_record(&probe, record);
    let supported = materializer.own_files_record(&probe).as_deref() == Some(record);
    let _ = fs::remove_dir(&probe);
    supported
}

const EDIT_KEPT_AND_ADDED: &str = r#"
const fs = require('fs');
for (const file of ['node_modules/keep/index.js', 'node_modules/added/index.js']) {
  if (fs.existsSync(file)) {
    fs.appendFileSync(file, 'edited\n');
  }
}
fs.appendFileSync('ran.log', `${process.env.npm_lifecycle_event || ''}\n`);
"#;

fn with_root_script(files: &Files, event: &str, cmd: &str) -> Files {
    let mut files = files.clone();
    let mut manifest: Value = serde_json::from_str(&files[0].1).unwrap();
    manifest["scripts"] = json!({ event: cmd });
    files[0].1 = serde_json::to_string_pretty(&manifest).unwrap() + "\n";
    files.push(("edit.js".to_owned(), EDIT_KEPT_AND_ADDED.to_owned()));
    files
}

fn assert_root_script_ran(dir: &Path, expected: &str, label: &str) {
    assert_eq!(
        fs::read_to_string(dir.join("ran.log")).unwrap_or_default(),
        expected,
        "{label}: ran.log"
    );
}

#[test]
fn root_scripts_update_in_place_on_direct_and_post_resolve_paths() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let xattr_supported = supports_own_files_xattr(h.tmp.path());
    let old = h.project_files("rs-old", OLD);
    let new = h.project_files("rs-new", &[OLD, &[("added", "^1.0.0")]].concat());
    let other = h.dir("rs-other");
    write_project(&other, &new);
    h.npm(&other, true, &["ci"]);
    let others = snapshot_tree(&other.join("node_modules"));

    for (label, strategy, post_resolve_edit, event) in [
        (
            "direct-hoisted-postinstall",
            Strategy::Hoisted,
            false,
            "postinstall",
        ),
        ("direct-linked-prepare", Strategy::Linked, false, "prepare"),
        (
            "post-resolve-hoisted-postinstall",
            Strategy::Hoisted,
            true,
            "postinstall",
        ),
        (
            "post-resolve-linked-prepare",
            Strategy::Linked,
            true,
            "prepare",
        ),
    ] {
        let expect_in_place = expect(strategy) == Expect::InPlace;
        let vanilla = h.dir_for(&format!("{label}-vanilla"), strategy);
        let hooked = h.dir_for(&format!("{label}-hooked"), strategy);

        let added = with_root_script(&new, event, "node edit.js");
        let removed = with_root_script(&old, event, "node edit.js");
        let add_input = if post_resolve_edit {
            manifest_only(&added)
        } else {
            added.clone()
        };
        let remove_input = if post_resolve_edit {
            manifest_only(&removed)
        } else {
            removed.clone()
        };

        for (dir, hook) in [(&vanilla, false), (&hooked, true)] {
            write_project(dir, &old);
            h.npm(dir, hook, &["ci"]);
            add_build_output(dir);
            write_project(dir, &add_input);
        }

        let plain = h.npm(&vanilla, false, &["install"]);
        let fast = h.npm(&hooked, true, &["install"]);
        let stderr = stderr_str(&fast);
        let did_in_place = stderr.contains("[npm-reflink] in-place update: added=")
            && stderr.contains("fast-path status=done");
        assert_eq!(did_in_place, expect_in_place, "{label} add:\n{stderr}");
        if post_resolve_edit {
            assert_eq!(
                post_resolved(&stderr),
                expect_in_place,
                "{label} add post-resolve:\n{stderr}"
            );
        }
        assert_eq!(npm_summary(&fast), npm_summary(&plain), "{label} add");
        assert_projects_match(&vanilla, &hooked);
        assert_build_output_like_npm(&format!("{label} add"), &vanilla, &hooked, expect_in_place);
        assert_root_script_ran(
            &vanilla,
            &format!("{event}\n"),
            &format!("{label} add vanilla"),
        );
        assert_root_script_ran(
            &hooked,
            &format!("{event}\n"),
            &format!("{label} add hooked"),
        );
        assert!(
            fs::read_to_string(hooked.join("node_modules/added/index.js"))
                .unwrap()
                .ends_with("edited\n"),
            "{label}: newly added package must be editable"
        );
        assert_eq!(
            shared_or_read_only(&hooked),
            Vec::<PathBuf>::new(),
            "{label} add private files"
        );
        assert_eq!(
            snapshot_tree(&other.join("node_modules")),
            others,
            "{label} add: another project's files changed"
        );

        for dir in [&vanilla, &hooked] {
            write_project(dir, &remove_input);
        }
        let plain = h.npm(&vanilla, false, &["install"]);
        let fast = h.npm(&hooked, true, &["install"]);
        let stderr = stderr_str(&fast);
        let did_in_place = stderr.contains("[npm-reflink] in-place update: added=")
            && stderr.contains("fast-path status=done");
        assert_eq!(did_in_place, expect_in_place, "{label} remove:\n{stderr}");
        if expect_in_place {
            let expected = if xattr_supported {
                "own files: recorded"
            } else {
                "own files: copied 0 files"
            };
            assert!(
                stderr.contains(expected),
                "{label} remove must keep tree private ({expected}):\n{stderr}"
            );
        }
        assert_eq!(npm_summary(&fast), npm_summary(&plain), "{label} remove");
        assert_projects_match(&vanilla, &hooked);
        assert_root_script_ran(
            &vanilla,
            &format!("{event}\n{event}\n"),
            &format!("{label} remove vanilla"),
        );
        assert_root_script_ran(
            &hooked,
            &format!("{event}\n{event}\n"),
            &format!("{label} remove hooked"),
        );
        assert_eq!(
            shared_or_read_only(&hooked),
            Vec::<PathBuf>::new(),
            "{label} remove private files"
        );
        assert_eq!(
            snapshot_tree(&other.join("node_modules")),
            others,
            "{label} remove: another project's files changed"
        );
    }
}

#[test]
fn root_scripts_in_place_defers_dependencies_workspaces_and_npm12_preinstall() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let old = h.project_files("rs-neg-old", OLD);
    let new = h.project_files("rs-neg-new", &[OLD, &[("added", "^1.0.0")]].concat());
    let ws_old = h.workspace_files("rs-neg-ws-old", &[]);
    let ws_new = h.workspace_files("rs-neg-ws-new", &[("added", "^1.0.0")]);
    let npm_12 = npm_major_version().is_some_and(|major| major >= 12);

    for (label, from, to, post_resolve_edit, expect_in_place) in [
        (
            "root-dependencies-direct",
            &old,
            with_root_script(&new, "dependencies", "node edit.js"),
            false,
            false,
        ),
        (
            "root-dependencies-post-resolve",
            &old,
            manifest_only(&with_root_script(&new, "dependencies", "node edit.js")),
            true,
            false,
        ),
        (
            "workspace-postinstall-direct",
            &ws_old,
            with_own_script_in("packages/ws/package.json", &ws_new),
            false,
            false,
        ),
        (
            "workspace-postinstall-post-resolve",
            &ws_old,
            manifest_only(&with_own_script_in("packages/ws/package.json", &ws_new)),
            true,
            false,
        ),
        (
            "root-preinstall-direct",
            &old,
            with_root_script(&new, "preinstall", "node edit.js"),
            false,
            !npm_12,
        ),
        (
            "root-preinstall-post-resolve",
            &old,
            manifest_only(&with_root_script(&new, "preinstall", "node edit.js")),
            true,
            !npm_12,
        ),
    ] {
        let vanilla = h.dir(&format!("{label}-vanilla"));
        let hooked = h.dir(&format!("{label}-hooked"));
        for (dir, hook) in [(&vanilla, false), (&hooked, true)] {
            write_project(dir, from);
            h.npm(dir, hook, &["ci"]);
            write_project(dir, &to);
        }
        let plain = h.npm(&vanilla, false, &["install"]);
        let fast = h.npm(&hooked, true, &["install"]);
        let stderr = stderr_str(&fast);
        let did_in_place = stderr.contains("[npm-reflink] in-place update: added=")
            && stderr.contains("fast-path status=done");
        assert_eq!(did_in_place, expect_in_place, "{label}:\n{stderr}");
        if post_resolve_edit && expect_in_place {
            assert!(post_resolved(&stderr), "{label} post-resolve:\n{stderr}");
        }
        assert_eq!(npm_summary(&fast), npm_summary(&plain), "{label}");
        assert_projects_match(&vanilla, &hooked);
        assert_eq!(
            fs::read_to_string(hooked.join("ran.log")).ok(),
            fs::read_to_string(vanilla.join("ran.log")).ok(),
            "{label}: ran.log"
        );
    }
}

#[test]
fn root_postinstall_isolates_workspace_files_without_root_node_modules() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let files = h.workspace_files_with("gen", &[("shared", "1")], &[("shared", "2")]);
    let target = "packages/ws/node_modules/shared/index.js";
    let script = format!("chmod u+w {target} && echo edited >> {target}");
    let scripted = with_root_script(&files, "postinstall", &script);
    let [vanilla, hooked] = ["vanilla", "hooked"].map(|name| h.dir(name));
    for dir in [&vanilla, &hooked] {
        write_project(dir, &files);
        h.npm(dir, false, &["ci"]);
        fs::remove_dir_all(dir.join("node_modules")).unwrap();
        write_project(dir, &scripted);
    }
    let shared = h.tmp.path().join("shared.js");
    fs::hard_link(hooked.join(target), &shared).unwrap();
    let original = fs::read_to_string(&shared).unwrap();

    let args = ["install", "--audit"];
    let plain = h.npm(&vanilla, false, &args);
    let out = h.npm(&hooked, true, &args);
    let stderr = stderr_str(&out);
    assert!(stderr.contains("status=fallback"), "{stderr}");
    assert_eq!(fs::read_to_string(&shared).unwrap(), original, "{stderr}");
    assert_eq!(
        fs::read_to_string(vanilla.join(target)).unwrap(),
        format!("{original}edited\n")
    );
    assert_eq!(npm_summary(&out), npm_summary(&plain), "{stderr}");
    assert_projects_match(&vanilla, &hooked);
}
