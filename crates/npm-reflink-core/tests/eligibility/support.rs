use super::*;

pub(super) const ZERO_SRI: &str = "sha512-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==";
pub(super) const SRI_C: &str = "sha512-CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCA==";

pub(super) fn j(src: &str) -> Value {
    serde_json::from_str(src).unwrap()
}

pub(super) fn darwin() -> Platform {
    Platform::new("darwin", "arm64", None::<String>)
}

pub(super) fn linux_glibc() -> Platform {
    Platform::new("linux", "x64", Some("glibc"))
}

pub(super) fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

pub(super) fn load_fixture_lock_and_manifests(name: &str) -> (String, ProjectManifests<'static>) {
    let dir = fixtures_dir().join(name);
    let raw = fs::read_to_string(dir.join("package-lock.json")).unwrap();
    (raw, ProjectManifests::load_from_dir(&dir).unwrap())
}

pub(super) fn empty_env() -> BTreeMap<String, String> {
    BTreeMap::new()
}

pub(super) fn env_map(vars: &[(&str, &str)]) -> BTreeMap<String, String> {
    vars.iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

pub(super) fn owned_args(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_owned()).collect()
}

pub(super) fn cfg_rc(rc: &str) -> NpmConfig {
    NpmConfig::from_sources(None, None, Some(rc), &empty_env(), darwin())
}

pub(super) fn cfg_env(vars: &[(&str, &str)]) -> NpmConfig {
    NpmConfig::from_sources(None, None, None, &env_map(vars), darwin())
}

pub(super) fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let target = dst.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir_recursive(&entry.path(), &target);
        } else if entry.file_type().unwrap().is_file() {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

pub(super) fn write_json(path: &Path, value: &Value) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(
        path,
        format!("{}\n", serde_json::to_string_pretty(value).unwrap()),
    )
    .unwrap();
}

pub(super) fn set_manifest_field(path: &Path, key: &str, value: Value) {
    let mut val: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    val[key] = value;
    write_json(path, &val);
}

pub(super) fn set_lock_entry_field(lock_path: &Path, loc: &str, key: &str, value: Value) {
    let mut lock: Value = serde_json::from_str(&fs::read_to_string(lock_path).unwrap()).unwrap();
    lock["packages"][loc][key] = value;
    write_json(lock_path, &lock);
}

pub(super) fn typescript_copy() -> TempDir {
    let tmp = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("typescript"), tmp.path());
    tmp
}

pub(super) fn no_npm_runtime() -> NpmRuntime {
    NpmRuntime {
        node_exec_path: "/nonexistent-npm-reflink/bin/node".into(),
        npm_dir: "/nonexistent-npm-reflink/lib/node_modules/npm".into(),
        node_version: Some("v22.0.0".to_owned()),
    }
}

pub(super) fn npm_runtime_with_version(version: &str) -> (TempDir, NpmRuntime) {
    let install = TempDir::new().unwrap();
    let npm_dir = install.path().join("lib/node_modules/npm");
    fs::create_dir_all(&npm_dir).unwrap();
    fs::write(
        npm_dir.join("package.json"),
        json!({"name": "npm", "version": version}).to_string(),
    )
    .unwrap();
    let runtime = NpmRuntime {
        node_exec_path: install.path().join("bin/node"),
        npm_dir,
        node_version: Some("v22.0.0".to_owned()),
    };
    (install, runtime)
}

pub(super) fn modern_linked_npm_runtime(version: &str) -> (TempDir, NpmRuntime) {
    let (install, mut runtime) = npm_runtime_with_version(version);
    runtime.node_version = Some("v26.14.0".to_owned());
    let arb = runtime
        .npm_dir
        .join("node_modules/@npmcli/arborist/lib/arborist");
    fs::create_dir_all(&arb).unwrap();
    fs::write(arb.join("reify.js"), "#saveLinkedHiddenLockfile").unwrap();
    fs::write(
        arb.join("isolated-reifier.js"),
        "isUndeclaredWorkspaceLink peerDependenciesMeta",
    )
    .unwrap();
    fs::write(arb.join("rebuild.js"), "NODE_PATH").unwrap();
    (install, runtime)
}

pub(super) fn reg_entry(name: &str, version: &str) -> Value {
    json!({
        "version": version,
        "resolved": format!("https://registry.npmjs.org/{name}/-/{name}-{version}.tgz"),
        "integrity": ZERO_SRI,
    })
}

pub(super) fn reg_entry_extra(name: &str, version: &str, extra: Value) -> Value {
    let mut e = reg_entry(name, version);
    e.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    e
}

pub(super) fn extraneous_entry(name: &str, version: &str) -> Value {
    reg_entry_extra(name, version, j(r#"{"extraneous":true}"#))
}

pub(super) fn eval_lock(
    cmd: &str,
    argv: &[&str],
    cfg: &NpmConfig,
    root_pkg: &Value,
    packages: Value,
) -> Eligibility {
    let pkg_s = root_pkg.to_string();
    let mut pkgs = packages.as_object().unwrap().clone();
    pkgs.entry(String::new()).or_insert_with(|| {
        let mut root_entry = root_pkg.clone();
        if let Some(obj) = root_entry.as_object_mut() {
            obj.remove("overrides");
        }
        root_entry
    });
    let lock_s = json!({
        "name": root_pkg.get("name").and_then(Value::as_str).unwrap_or("app"),
        "version": root_pkg.get("version").and_then(Value::as_str).unwrap_or("1.0.0"),
        "lockfileVersion": 3,
        "requires": true,
        "packages": pkgs,
    })
    .to_string();
    let lock = Lockfile::parse(&lock_s).unwrap();
    let manifests = ProjectManifests {
        raw_text: BTreeMap::new(),
        root_format: Default::default(),
        root: Manifest::parse(&pkg_s).unwrap(),
        workspaces: BTreeMap::new(),
    };
    Eligibility::evaluate(cmd, argv, cfg, &lock, &manifests)
}

pub(super) fn eval_dir_rt(
    dir: &Path,
    argv: &[&str],
    platform: Platform,
    env: &BTreeMap<String, String>,
    runtime: Option<&NpmRuntime>,
) -> Eligibility {
    evaluate_dir(dir, &owned_args(argv), platform, env, None, runtime)
}

pub(super) fn eval_ci(dir: &Path) -> Eligibility {
    eval_dir_rt(
        dir,
        &["ci"],
        darwin(),
        &empty_env(),
        Some(&no_npm_runtime()),
    )
}

pub(super) fn eval_with_npm(dir: &Path, npm_version: &str, argv: &[&str]) -> Eligibility {
    let (_d, rt) = npm_runtime_with_version(npm_version);
    eval_dir_rt(dir, argv, linux_glibc(), &empty_env(), Some(&rt))
}

pub(super) fn eval_all(
    dir: &Path,
    argv: &[&str],
    rt: Option<&NpmRuntime>,
) -> Vec<IneligibleReason> {
    evaluate_dir_all_reasons(
        dir,
        None,
        &owned_args(argv),
        darwin(),
        &empty_env(),
        None,
        rt,
    )
    .0
}

pub(super) fn planned_paths(decision: &Eligibility) -> BTreeSet<String> {
    let Eligibility::Eligible(plan) = decision else {
        panic!("expected eligible, got {decision:?}");
    };
    plan.nodes.iter().map(|n| n.path.clone()).collect()
}

pub(super) fn manifest_extension_detail(decision: &Eligibility) -> Option<String> {
    match decision {
        Eligibility::Ineligible(IneligibleReason::ManifestExtension { detail }) => {
            Some(detail.clone())
        }
        _ => None,
    }
}

pub(super) fn monorepo_plan_paths(
    dir: &Path,
    env: &BTreeMap<String, String>,
    runtime: &NpmRuntime,
) -> BTreeSet<String> {
    planned_paths(&eval_dir_rt(dir, &["ci"], darwin(), env, Some(runtime)))
}

pub(super) fn assert_unsupported_config(decision: &Eligibility, expected_key: &str) {
    assert!(
        matches!(decision, Eligibility::Ineligible(IneligibleReason::UnsupportedConfigOption { key, .. }) if key == expected_key),
        "expected UnsupportedConfigOption({expected_key}), got {decision:?}"
    );
}

pub(super) fn assert_invalid_config(decision: &Eligibility, expected_key: &str) {
    assert!(
        matches!(decision, Eligibility::Ineligible(IneligibleReason::InvalidConfig { key, .. }) if key == expected_key),
        "expected InvalidConfig({expected_key}), got {decision:?}"
    );
}

pub(super) fn assert_out_of_sync(decision: &Eligibility, expected_path: &str) {
    assert!(
        matches!(decision, Eligibility::Ineligible(IneligibleReason::ManifestOutOfSync { path, .. }) if path == expected_path),
        "expected ManifestOutOfSync({expected_path}), got {decision:?}"
    );
}

pub(super) fn assert_incompatible_engine(decision: &Eligibility, expected_path: &str) {
    assert!(
        matches!(decision, Eligibility::Ineligible(IneligibleReason::IncompatibleEngine { path, .. }) if path == expected_path),
        "expected IncompatibleEngine({expected_path}), got {decision:?}"
    );
}

pub(super) fn assert_unsupported_flag(decision: &Eligibility) {
    assert!(
        matches!(
            decision,
            Eligibility::Ineligible(IneligibleReason::UnsupportedFlag { .. })
        ),
        "expected UnsupportedFlag, got {decision:?}"
    );
}

pub(super) fn fast_path_opts(
    cwd: PathBuf,
    npm_major: Option<u32>,
    argv: &[&str],
    env: BTreeMap<String, String>,
    home: PathBuf,
    rt: NpmRuntime,
) -> FastPathOptions {
    FastPathOptions {
        cwd,
        npm_major,
        command: None,
        npm_argv: owned_args(argv),
        platform: darwin(),
        env,
        home: Some(home),
        runtime: Some(rt),
        store_dir: None,
        cacache_dir: None,
        fallback_on_root_scripts: false,
        debug: false,
        git: None,
        defer_delete: false,
        prefetch: false,
        resolved_lockfile: None,
        confirmed_by_npm: false,
    }
}
