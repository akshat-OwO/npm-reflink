use std::{fs, os::unix::fs::symlink, path::Path};

use npm_reflink_testing::TempDir;

use crate::fast_path::unpackaged::holds_no_package;

type Addition = (&'static str, fn(&Path));

fn write_what_a_failed_script_leaves(nm: &Path) {
    for dir in [".bin", ".cache", "@scope", "made"] {
        fs::create_dir_all(nm.join(dir)).unwrap();
    }
    symlink("../gone/cli.js", nm.join(".bin/gone")).unwrap();
    symlink("../../packages/a", nm.join("@scope/a")).unwrap();
    symlink("../packages/b", nm.join("b")).unwrap();
}

#[test]
fn only_a_tree_without_packages_is_built_anew() {
    let scratch = TempDir::new().unwrap();
    let adds: [Addition; 7] = [
        ("nothing", |_| {}),
        ("a package", |nm| {
            fs::create_dir(nm.join("ms")).unwrap();
            fs::write(nm.join("ms/package.json"), "{}").unwrap();
        }),
        ("a scoped package", |nm| {
            fs::create_dir(nm.join("@scope/ms")).unwrap();
            fs::write(nm.join("@scope/ms/package.json"), "{}").unwrap();
        }),
        ("a nested tree", |nm| {
            fs::create_dir_all(nm.join("made/node_modules")).unwrap();
        }),
        ("a Hidden Lockfile", |nm| {
            fs::write(nm.join(".package-lock.json"), "{}").unwrap();
        }),
        ("a store", |nm| fs::create_dir(nm.join(".store")).unwrap()),
        ("an unfinished update", |nm| {
            fs::create_dir(nm.join(".npm-reflink-stage-tmp-1")).unwrap();
        }),
    ];
    for (index, (label, add)) in adds.into_iter().enumerate() {
        let nm = scratch.path().join(index.to_string());
        fs::create_dir(&nm).unwrap();
        write_what_a_failed_script_leaves(&nm);
        add(&nm);
        assert_eq!(holds_no_package(&nm), label == "nothing", "{label}");
    }
}
