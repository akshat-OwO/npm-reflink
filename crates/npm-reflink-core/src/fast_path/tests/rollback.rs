use std::{collections::BTreeSet, fs, path::Path};

use npm_reflink_testing::TempDir;
use serde_json::{Map, Value, json};

use crate::fast_path::publish::{leftovers::MadeForPackages, rollback::PublishedTree};

const LINK: bool = true;

fn read(cwd: &Path, installed: &[(&str, bool)], skipped_parent_dirs: &[&str]) -> MadeForPackages {
    let packages: Map<String, Value> = installed
        .iter()
        .map(|(location, is_link)| {
            let is_optional = location.ends_with("foreign");
            let entry = json!({ "link": is_link, "optional": is_optional });
            ((*location).to_owned(), entry)
        })
        .collect();
    let tree = json!({
        "path": "node_modules",
        "existed": true,
        "skippedParentDirs": skipped_parent_dirs,
    });
    let tree: PublishedTree = serde_json::from_value(tree).unwrap();
    let text = json!({ "packages": packages }).to_string();
    MadeForPackages::read(cwd, &text, &tree).unwrap()
}

fn on_disk(installed: &[(&str, bool)]) -> TempDir {
    let project = TempDir::new().unwrap();
    for (location, _) in installed {
        fs::create_dir_all(project.path().join(location)).unwrap();
    }
    project
}

fn entries<'a>(made: &'a MadeForPackages, tree: &str) -> Vec<&'a str> {
    made.entries_of(tree, &BTreeSet::new())
        .into_iter()
        .collect()
}

#[test]
fn folders_that_hold_only_links_were_not_made_for_packages() {
    let installed = [
        ("node_modules/@s/linked", LINK),
        ("node_modules/@t/linked", LINK),
        ("node_modules/@t/real", !LINK),
        ("node_modules/a", !LINK),
        ("node_modules/a/node_modules/b", !LINK),
        ("packages/ws", !LINK),
        ("ws/node_modules/shared", LINK),
        ("ws/sub/node_modules/a", !LINK),
        ("fresh/links/node_modules/shared", LINK),
        ("made/deep/y/node_modules/a", !LINK),
        ("made/z/node_modules/shared", LINK),
        ("outer/node_modules/b", !LINK),
        ("outer/node_modules/b/node_modules/shared", LINK),
    ];
    let project = on_disk(&installed);
    let made = read(project.path(), &installed, &[]);

    assert_eq!(entries(&made, "node_modules"), ["@t", "a"]);
    assert_eq!(entries(&made, "ws/sub/node_modules"), ["a"]);
    for (path, holds_packages) in [
        ("node_modules", true),
        ("ws/node_modules", false),
        ("ws/sub/node_modules", true),
        ("fresh", false),
        ("made", true),
        ("made/z/node_modules", false),
        ("mad", false),
        ("outer/node_modules", false),
        ("packages/ws", false),
    ] {
        assert_eq!(made.is_in(path), holds_packages, "{path}");
    }
}

#[test]
fn a_scope_folder_that_was_there_stays() {
    let installed = [
        ("node_modules/@s/linked", LINK),
        ("node_modules/@s/real", !LINK),
        ("node_modules/@t/real/node_modules/b", !LINK),
    ];
    let project = on_disk(&installed);
    let made = read(project.path(), &installed, &["node_modules/@s"]);
    let old_scopes = BTreeSet::from(["@s".to_owned()]);
    let withdrawn = made.entries_of("node_modules", &old_scopes);
    assert_eq!(withdrawn, BTreeSet::from(["@s/-", "@s/real", "@t"]));
}

#[test]
fn npm_makes_folders_for_packages_it_skips_while_unpacking() {
    let installed = [
        ("node_modules/@s/linked", LINK),
        ("node_modules/@s/foreign", !LINK),
    ];
    let project = on_disk(&installed[..1]);

    let listed_only = read(project.path(), &installed, &[]);
    assert!(!listed_only.is_in("node_modules"));

    let scoped = read(project.path(), &installed, &["node_modules/@s"]);
    assert_eq!(entries(&scoped, "node_modules"), ["@s"]);

    let unscoped = read(project.path(), &installed, &["node_modules"]);
    assert!(unscoped.is_in("node_modules"));
}

#[test]
fn an_edited_hidden_lockfile_names_nothing_outside_the_tree() {
    let installed = [
        ("node_modules/../src", !LINK),
        ("node_modules/./src", !LINK),
        ("node_modules//src", !LINK),
        ("node_modules/", !LINK),
        ("src", !LINK),
    ];
    let project = on_disk(&[("node_modules", !LINK), ("src", !LINK)]);
    fs::create_dir(project.path().join("node_modules/src")).unwrap();
    let made = read(project.path(), &installed, &[]);
    assert_eq!(entries(&made, "node_modules"), Vec::<&str>::new());
}

#[test]
fn a_scope_folder_made_for_a_package_counts_after_a_script_deleted_the_package() {
    let installed = [("node_modules/@s/real", !LINK)];
    let project = on_disk(&[("node_modules/@s", !LINK)]);
    let made = read(project.path(), &installed, &[]);
    assert_eq!(entries(&made, "node_modules"), ["@s"]);
}
