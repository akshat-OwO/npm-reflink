use super::*;

pub(super) fn planned(dir: &Path, npm: &str, command: &str) -> Box<Plan> {
    planned_with(dir, npm, command, &IntegrityDirs::default())
}

pub(super) fn planned_with(
    dir: &Path,
    npm: &str,
    command: &str,
    dirs: &IntegrityDirs,
) -> Box<Plan> {
    planned_argv(dir, npm, &[command], dirs)
}

pub(super) fn planned_argv(
    dir: &Path,
    npm: &str,
    argv: &[&str],
    dirs: &IntegrityDirs,
) -> Box<Plan> {
    let npm_dir = dir.join("npm");
    write(
        &npm_dir,
        "package.json",
        &json!({"name": "npm", "version": npm}),
    );
    let argv: Vec<String> = argv.iter().map(|arg| (*arg).to_owned()).collect();
    let decision = evaluate_dir_with_integrity_dirs(
        dir,
        None,
        &argv,
        Platform::new("linux", "x64", Some("glibc")),
        &BTreeMap::new(),
        None,
        Some(&NpmRuntime {
            node_exec_path: dir.join("node"),
            npm_dir,
            node_version: Some("v22.0.0".to_owned()),
        }),
        dirs,
    )
    .decision;
    match decision {
        Eligibility::Eligible(plan) => plan,
        other => panic!("npm {npm} {argv:?}: {other:?}"),
    }
}

pub(super) fn saved_by_install(
    dir: &Path,
    npm: &str,
    trees: [Value; 2],
    updated_in_place: Option<&[&str]>,
) -> Vec<(&'static str, Value)> {
    saved_by_install_with(dir, npm, &["install"], trees, updated_in_place).1
}

pub(super) fn saved_by_install_with(
    dir: &Path,
    npm: &str,
    argv: &[&str],
    [packages, installed]: [Value; 2],
    updated_in_place: Option<&[&str]>,
) -> (Box<Plan>, Vec<(&'static str, Value)>) {
    let lock = |packages| json!({"name": "project", "lockfileVersion": 3, "requires": true, "packages": packages});
    let store = Store::new(dir.join("store"));
    for (loc, entry) in packages.as_object().unwrap() {
        if let Some((_, bundled)) = split_nm_dir_and_entry(loc)
            && entry["inBundle"] == json!(true)
            && installed[loc].is_null()
        {
            let bundler = &packages[parent_resolve_dir(loc)];
            let integrity: Integrity = bundler["integrity"].as_str().unwrap().parse().unwrap();
            write(
                &store.entry_path(&integrity),
                &format!("node_modules/{bundled}/package.json"),
                &json!({"name": bundled, "version": entry["version"]}),
            );
        }
    }
    write(dir, "package-lock.json", &lock(packages));
    write(dir, HIDDEN_LOCKFILE_REL, &lock(installed));

    let dirs = IntegrityDirs {
        store_dir: Some(store.root().to_owned()),
        ..IntegrityDirs::default()
    };
    let mut plan = planned_argv(dir, npm, argv, &dirs);
    let raw = fs::read_to_string(dir.join("package-lock.json")).unwrap();
    let manifests = ProjectManifests::load_from_dir(dir).unwrap();
    let installed = fs::read_to_string(dir.join(HIDDEN_LOCKFILE_REL)).unwrap();
    let hidden = Lockfile::parse(&installed).unwrap();
    let replaced = updated_in_place.map(|replaced| replaced.iter().copied().collect());
    if plan.installed_bundles_differ(hidden.packages.as_ref().unwrap())
        || replaced
            .as_ref()
            .is_some_and(|replaced| plan.keeps_bundles(replaced))
    {
        plan.use_installed_bundles(dir, &raw, &manifests, replaced.as_ref())
            .unwrap();
    }
    plan.write_lockfile_saves(&raw, &manifests.root_format);
    let hidden =
        format_hidden_lockfile_with_mode(&raw, &plan, &manifests, HiddenBinMode::PreserveRaw)
            .unwrap();
    let saved = plan
        .noop_lockfile_save
        .as_ref()
        .map_or(raw, |save| save.contents.clone());
    let mut hook: Value = serde_json::from_str(&installed).unwrap();
    for (loc, flags) in &plan.recomputed.installed_bundles {
        if let Some(entry) = hook["packages"][loc].as_object_mut() {
            flags.write_json(entry);
        }
    }
    let mut lockfiles = vec![
        ("package-lock.json", serde_json::from_str(&saved).unwrap()),
        (HIDDEN_LOCKFILE_REL, serde_json::from_str(&hidden).unwrap()),
    ];
    if plan.unpack_skips.skipped_after_unpacking.is_empty() {
        lockfiles.push(("what the hook puts on npm's tree", hook));
    }
    (plan, lockfiles)
}
