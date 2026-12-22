#[cfg(unix)]
use super::bin_targets::{DETACH_TMP_SEQ, detach_hardlinked_bin};
#[cfg(unix)]
use super::*;

#[cfg(unix)]
fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

#[cfg(unix)]
#[test]
fn prepare_bin_targets_marks_manifest_bins_executable_without_touching_the_store() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let dir = npm_reflink_testing::TempDir::new().unwrap();
    let store_file = dir.path().join("store-cli.js");
    write(&store_file, "#!/usr/bin/env node\n");
    fs::set_permissions(&store_file, fs::Permissions::from_mode(0o444)).unwrap();

    let pkg = dir.path().join("pkg");
    write(
        &pkg.join("package.json"),
        r#"{"name":"a","bin":{"a":"cli.js","b":"./bin/own.js"}}"#,
    );
    fs::hard_link(&store_file, pkg.join("cli.js")).unwrap();
    for file in ["bin/own.js", "lib.js", "dotted.js", "other.js"] {
        write(&pkg.join(file), "");
        fs::set_permissions(pkg.join(file), fs::Permissions::from_mode(0o644)).unwrap();
    }

    let manifest_bins: BTreeSet<String> = ["cli.js", "lib.js", "./dotted.js", "missing.js"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    prepare_bin_targets(&pkg, crate::umask::Umask::new(0o022), Some(&manifest_bins)).unwrap();

    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
    assert_eq!(fs::metadata(pkg.join("cli.js")).unwrap().nlink(), 1);
    assert_eq!(mode(&pkg.join("cli.js")), 0o755);
    assert_eq!(mode(&pkg.join("lib.js")), 0o755);
    assert_eq!(mode(&pkg.join("bin/own.js")), 0o644);
    assert_eq!(mode(&pkg.join("dotted.js")), 0o644);
    assert_eq!(mode(&pkg.join("other.js")), 0o644, "only bins change");
    assert_eq!(fs::metadata(&store_file).unwrap().nlink(), 1);
    assert_eq!(mode(&store_file), 0o444, "the Store file keeps its mode");
}

#[cfg(unix)]
#[test]
fn detach_hardlinked_bin_skips_colliding_sibling_without_overwriting() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let dir = npm_reflink_testing::TempDir::new().unwrap();
    let store_file = dir.path().join("store-cli.js");
    write(&store_file, "#!/usr/bin/env node\nconsole.log('bin');\n");
    fs::set_permissions(&store_file, fs::Permissions::from_mode(0o444)).unwrap();

    let pkg = dir.path().join("pkg");
    fs::create_dir_all(&pkg).unwrap();
    let bin_path = pkg.join("cli.js");
    fs::hard_link(&store_file, &bin_path).unwrap();

    let base_seq = DETACH_TMP_SEQ.load(std::sync::atomic::Ordering::Relaxed);
    let mut sentinels = Vec::new();
    for offset in 0..8 {
        let name = format!(
            ".npm-reflink-bin-{}-{}.tmp",
            std::process::id(),
            base_seq + offset
        );
        let sentinel = pkg.join(name);
        write(&sentinel, "do-not-overwrite");
        sentinels.push(sentinel);
    }

    detach_hardlinked_bin(&bin_path, 0o755).unwrap();

    assert_eq!(fs::metadata(&bin_path).unwrap().nlink(), 1);
    assert_eq!(
        fs::metadata(&bin_path).unwrap().permissions().mode() & 0o7777,
        0o755
    );
    assert_eq!(
        fs::read_to_string(&bin_path).unwrap(),
        "#!/usr/bin/env node\nconsole.log('bin');\n"
    );
    assert_eq!(fs::metadata(&store_file).unwrap().nlink(), 1);
    assert_eq!(
        fs::metadata(&store_file).unwrap().permissions().mode() & 0o7777,
        0o444
    );
    for sentinel in sentinels {
        assert_eq!(
            fs::read_to_string(&sentinel).unwrap(),
            "do-not-overwrite",
            "existing sibling {} must not be touched",
            sentinel.display()
        );
    }
}
