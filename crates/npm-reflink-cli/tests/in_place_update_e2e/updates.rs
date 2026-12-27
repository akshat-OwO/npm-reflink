use super::*;

fn check_update(h: &Harness, label: &str, from: &Files, to: &Files) -> (PathBuf, PathBuf) {
    check_update_in(h, Strategy::Hoisted, label, from, to)
}

fn check_update_in(
    h: &Harness,
    strategy: Strategy,
    label: &str,
    from: &Files,
    to: &Files,
) -> (PathBuf, PathBuf) {
    let vanilla = h.dir_for(&format!("{label}-vanilla"), strategy);
    let hooked = h.dir_for(&format!("{label}-hooked"), strategy);
    for (dir, is_hooked) in [(&vanilla, false), (&hooked, true)] {
        write_project(dir, from);
        h.npm(dir, is_hooked, &["ci"]);
        add_build_output(dir);
    }
    check_next(h, strategy, label, &vanilla, &hooked, to);
    (vanilla, hooked)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Expect {
    InPlace,
    Npm,
}

pub(super) fn expect(strategy: Strategy) -> Expect {
    if strategy == Strategy::Hoisted || active_npm_supports_linked_in_place() {
        Expect::InPlace
    } else {
        Expect::Npm
    }
}

fn check_next(
    h: &Harness,
    strategy: Strategy,
    label: &str,
    vanilla: &Path,
    hooked: &Path,
    to: &Files,
) {
    check_next_expecting(h, expect(strategy), label, vanilla, hooked, to);
}

fn check_next_expecting(
    h: &Harness,
    expect: Expect,
    label: &str,
    vanilla: &Path,
    hooked: &Path,
    to: &Files,
) {
    for dir in [vanilla, hooked] {
        write_project(dir, to);
    }

    let plain = h.npm(vanilla, false, &["install"]);
    let fast = h.npm(hooked, true, &["install"]);
    let fast_stderr = String::from_utf8_lossy(&fast.stderr);
    let in_place = fast_stderr.contains("[npm-reflink] in-place update: added=")
        && fast_stderr.contains("fast-path status=done");
    assert_eq!(
        in_place,
        expect == Expect::InPlace,
        "{label}: in-place Fast-Path update ({expect:?}):\n{fast_stderr}"
    );
    assert_eq!(npm_summary(&fast), npm_summary(&plain), "{label}: summary");
    assert_eq!(
        scripts_to_review(&fast),
        scripts_to_review(&plain),
        "{label}: install scripts to review"
    );
    assert_projects_match(vanilla, hooked);
    assert_build_output_like_npm(label, vanilla, hooked, expect == Expect::InPlace);

    let plain = h.npm(vanilla, false, &["install"]);
    let fast = h.npm(hooked, true, &["install"]);
    let fast_stderr = String::from_utf8_lossy(&fast.stderr);
    if npm_summary(&plain) == "up to date" && expect == Expect::InPlace {
        assert!(
            fast_stderr.contains("fast-path status=noop"),
            "{label}: the next install must be a no-op:\n{fast_stderr}"
        );
    }
    assert_eq!(
        npm_summary(&fast),
        npm_summary(&plain),
        "{label}: second summary"
    );
    assert_projects_match(vanilla, hooked);
}

pub(super) fn scripts_to_review(out: &Output) -> Vec<String> {
    String::from_utf8_lossy(&out.stderr)
        .lines()
        .filter(|line| line.starts_with("npm warn install-scripts"))
        .map(str::to_owned)
        .collect()
}

#[test]
fn in_place_update_lists_the_install_scripts_of_kept_packages_as_npm_does() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let one = h.project_files("gen-kept", &[("keep", "^1.0.0"), (SCRIPTED, "^1.0.0")]);
    let two = h.project_files(
        "gen-kept-added",
        &[
            ("added", "^1.0.0"),
            ("keep", "^1.0.0"),
            (SCRIPTED, "^1.0.0"),
        ],
    );
    check_update(&h, "kept-script", &one, &two);
}

#[test]
fn in_place_update_matches_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let old = h.project_files("gen-old", OLD);
    let new = h.project_files("gen-new", NEW);
    for (strategy, tag) in [(Strategy::Hoisted, ""), (Strategy::Linked, "linked-")] {
        check_update_in(&h, strategy, &format!("{tag}old-to-new"), &old, &new);
        check_update_in(&h, strategy, &format!("{tag}new-to-old"), &new, &old);
    }
}

#[test]
fn in_place_update_links_a_shared_command_as_npm_does() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let one = h.project_files("gen-one", ONE_TOOL);
    let two = h.project_files("gen-two", TWO_TOOLS);
    let (vanilla, hooked) = check_update(&h, "add-tool", &one, &two);
    check_next(
        &h,
        Strategy::Hoisted,
        "remove-taken-tool",
        &vanilla,
        &hooked,
        &one,
    );
    check_update(&h, "remove-tool", &two, &one);
}

#[test]
fn in_place_update_keeps_an_unchanged_bundler_as_npm_does() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let bundler =
        h.installed_project_files("gen-bundler", &[("keep", "^1.0.0"), (BUNDLER, "1.0.0")]);
    let added = h.installed_project_files(
        "gen-bundler-added",
        &[("keep", "^1.0.0"), (BUNDLER, "1.0.0"), ("added", "^1.0.0")],
    );
    let bumped = h.installed_project_files(
        "gen-bundler-bumped",
        &[("keep", "^1.0.0"), (BUNDLER, "2.0.0"), ("added", "^1.0.0")],
    );
    let (vanilla, hooked) = check_update(&h, "bundler-kept", &bundler, &added);
    check_next_expecting(
        &h,
        Expect::Npm,
        "bundler-changed",
        &vanilla,
        &hooked,
        &bumped,
    );
}

#[test]
fn linked_in_place_update_links_bins_as_npm_does() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let one = h.project_files("gen-one", ONE_TOOL);
    let two = h.project_files("gen-two", TWO_TOOLS);
    let uses = h.project_files(
        "gen-uses",
        &[
            ("keep", "^1.0.0"),
            ("tool-a", "^1.0.0"),
            ("uses-tool", "^1.0.0"),
        ],
    );
    let (vanilla, hooked) = check_update_in(&h, Strategy::Linked, "linked-add-tool", &one, &two);
    check_next(
        &h,
        Strategy::Linked,
        "linked-remove-tool",
        &vanilla,
        &hooked,
        &one,
    );
    check_next(
        &h,
        Strategy::Linked,
        "linked-uses-tool",
        &vanilla,
        &hooked,
        &uses,
    );
}

#[test]
fn linked_in_place_update_relinks_a_workspace_as_npm_does() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let one = h.workspace_files(
        "gen-ws-one",
        &[
            ("changer", "1.0.0"),
            ("gone", "^1.0.0"),
            ("@gone/pkg", "^1.0.0"),
        ],
    );
    let two = h.workspace_files("gen-ws-two", &[("changer", "2.0.0"), ("added", "^1.0.0")]);
    let (vanilla, hooked) =
        check_update_in(&h, Strategy::Linked, "linked-ws-one-to-two", &one, &two);
    if expect(Strategy::Linked) == Expect::InPlace {
        check_range_edit(&h, "linked-ws-range", &vanilla, &hooked);
    }
}

fn check_range_edit(h: &Harness, label: &str, vanilla: &Path, hooked: &Path) {
    for dir in [vanilla, hooked] {
        let manifest = dir.join("packages/ws/package.json");
        let text = fs::read_to_string(&manifest).unwrap();
        let edited = text.replace("\"added\": \"^1.0.0\"", "\"added\": \">=1.0.0 <2\"");
        assert_ne!(edited, text, "{label}: the workspace needs a range to edit");
        fs::write(manifest, edited).unwrap();
    }
    let plain = h.npm(vanilla, false, &["install"]);
    let fast = h.npm(hooked, true, &["install"]);
    let fast_stderr = String::from_utf8_lossy(&fast.stderr);
    assert!(
        fast_stderr.contains("post-resolve fast-path: status=noop"),
        "{label}: npm's resolved tree is already installed:\n{fast_stderr}"
    );
    assert_eq!(npm_summary(&fast), npm_summary(&plain), "{label}: summary");
    assert_projects_match(vanilla, hooked);
}

#[test]
fn workspace_edits_update_in_place_as_npm_does() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let one = h.workspace_files("gen-ws-one", &[("changer", "1.0.0"), ("gone", "^1.0.0")]);
    let two = h.workspace_files("gen-ws-two", &[("changer", "2.0.0"), ("added", "^1.0.0")]);
    let vanilla = h.dir("ws-vanilla");
    let hooked = h.dir("ws-hooked");
    let add_file = |name: &str| {
        for dir in [&vanilla, &hooked] {
            let hidden = fs::metadata(dir.join("node_modules/.package-lock.json")).unwrap();
            let newer = hidden.modified().unwrap() + Duration::from_millis(20);
            fs::write(dir.join("packages/ws").join(name), "new").unwrap();
            fs::File::open(dir.join("packages/ws"))
                .unwrap()
                .set_modified(newer)
                .unwrap();
        }
    };
    for (dir, is_hooked) in [(&vanilla, false), (&hooked, true)] {
        write_project(dir, &one);
        h.npm(dir, is_hooked, &["ci"]);
        add_build_output(dir);
    }
    add_file("before-update.txt");
    check_next(&h, Strategy::Hoisted, "ws-update", &vanilla, &hooked, &two);
    add_file("before-range-edit.txt");
    for dir in [&vanilla, &hooked] {
        let manifest = dir.join("package.json");
        let tabs = fs::read_to_string(&manifest).unwrap().replace("  ", "\t");
        fs::write(manifest, tabs).unwrap();
    }
    check_range_edit(&h, "ws-range", &vanilla, &hooked);
}
