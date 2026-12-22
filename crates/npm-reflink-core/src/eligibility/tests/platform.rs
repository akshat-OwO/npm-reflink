use super::*;

#[test]
fn top_bin_dir_probe_reads_the_loader_before_the_version() {
    let dir = npm_reflink_testing::TempDir::new().unwrap();
    let runtime = NpmRuntime {
        node_exec_path: PathBuf::new(),
        npm_dir: dir.path().to_path_buf(),
        node_version: None,
    };
    assert_eq!(runtime.top_bin_dir_step(), None);
    fs::write(
        dir.path().join("package.json"),
        r#"{"name":"npm","version":"11.6.0"}"#,
    )
    .unwrap();
    assert_eq!(runtime.top_bin_dir_step(), Some(BinDirStep::Walk));
    fs::write(
        dir.path().join("package.json"),
        r#"{"name":"npm","version":"11.6.1"}"#,
    )
    .unwrap();
    assert_eq!(runtime.top_bin_dir_step(), Some(BinDirStep::Glob));

    let npmcli = dir.path().join("node_modules/@npmcli");
    let load_virtual = npmcli.join("arborist/lib/arborist/load-virtual.js");
    fs::create_dir_all(load_virtual.parent().unwrap()).unwrap();
    fs::write(
        &load_virtual,
        "const rpj = require('read-package-json-fast')\n",
    )
    .unwrap();
    assert_eq!(runtime.top_bin_dir_step(), Some(BinDirStep::Walk));
    fs::write(&load_virtual, "await PackageJson.normalize(this.path)\n").unwrap();
    let index = npmcli.join("package-json/lib/index.js");
    fs::create_dir_all(index.parent().unwrap()).unwrap();
    fs::write(
        &index,
        "static normalizeSteps = Object.freeze([\n  'bin',\n])\nstatic prepareSteps = Object.freeze([\n  'binDir',\n])\n",
    )
    .unwrap();
    assert_eq!(runtime.top_bin_dir_step(), None);
    fs::write(
        &index,
        "static normalizeSteps = Object.freeze([\n  'bin',\n  'binDir',\n])\n",
    )
    .unwrap();
    assert_eq!(runtime.top_bin_dir_step(), Some(BinDirStep::Glob));
}

#[test]
fn platform_check_mirrors_npm_install_checks() {
    let pkg = LockfilePackage {
        os: Some(StringOrList::List(vec![Cow::Borrowed("!win32")])),
        cpu: Some(StringOrList::List(vec![
            Cow::Borrowed("x64"),
            Cow::Borrowed("arm64"),
        ])),
        libc: Some(StringOrList::Single(Cow::Borrowed("glibc"))),
        ..LockfilePackage::default()
    };

    assert!(check_platform_entry(&pkg, "linux", "arm64", Some("glibc")));
    assert!(!check_platform_entry(&pkg, "linux", "arm64", Some("musl")));
    assert!(!check_platform_entry(&pkg, "darwin", "arm64", None));
    assert!(!check_platform_entry(&pkg, "win32", "x64", Some("glibc")));

    let any_pkg = LockfilePackage {
        os: Some(StringOrList::List(vec![Cow::Borrowed("any")])),
        ..LockfilePackage::default()
    };
    assert!(check_platform_entry(&any_pkg, "win32", "ia32", None));
}
