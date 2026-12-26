use super::*;

fn write_manifest(project: &Path, sections: &Value) {
    let mut manifest = json!({ "name": "resolver-fixture", "version": "1.0.0" });
    for (section, dependencies) in sections.as_object().unwrap() {
        manifest[section] = dependencies.clone();
    }
    fs::write(
        project.join("package.json"),
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
}

fn npm_lines(output: &Output) -> Vec<String> {
    stderr_str(output)
        .lines()
        .filter(|line| line.starts_with("npm "))
        .map(str::to_owned)
        .collect()
}

#[test]
fn installs_and_updates_without_arborist_match_vanilla() {
    let f = Fixture::new();
    let caches = [f.cache("vanilla"), f.cache("hook")];
    let store = f.store("main");
    for (label, beta) in [("old", "1.0.0"), ("new", "1.1.0")] {
        let everything = json!({ "alpha": "^1.0.0", "beta": beta, "extra": "^1.0.0" });
        let plain = f.project(&format!("v-{label}"), everything.clone());
        let ours = f.project(&format!("h-{label}"), everything);
        assert_ok(&f.vanilla(&plain, &caches[0], INSTALL), label);
        assert_ok(&f.hooked(&ours, &caches[1], &store, INSTALL), label);
    }
    wait_for_packument_indexes(&store, 4);

    let vanilla = f.project("v-project", json!({}));
    let hooked = f.project("h-project", json!({}));
    let base = json!({ "dependencies": { "alpha": "^1.0.0" } });
    let steps: &[(&str, Value, &[&str])] = &[
        ("no lockfile", base.clone(), INSTALL),
        (
            "add",
            json!({
                "dependencies": { "alpha": "^1.0.0" },
                "devDependencies": { "extra": "^1.0.0" },
            }),
            INSTALL,
        ),
        (
            "downgrade",
            json!({ "dependencies": { "alpha": "^1.0.0", "beta": "1.0.0" } }),
            INSTALL,
        ),
        (
            "upgrade",
            json!({ "dependencies": { "alpha": "^1.0.0", "beta": "^1.1.0" } }),
            INSTALL,
        ),
        (
            "omit dev",
            json!({
                "dependencies": { "beta": "^1.1.0" },
                "devDependencies": { "extra": "^1.0.0" },
            }),
            &["install", "--omit=dev", "--no-audit", "--no-fund"],
        ),
        ("remove all", json!({}), INSTALL),
    ];
    let resolves_here = !npm_is_before([11, 11, 0]);
    for (step, sections, args) in steps {
        write_manifest(&vanilla, sections);
        write_manifest(&hooked, sections);
        let plain = f.vanilla(&vanilla, &caches[0], args);
        assert_ok(&plain, step);
        let mut install = f.hooked_cmd(&hooked, &caches[1], &store, args);
        install
            .env_remove("NPM_REFLINK_RESOLVER")
            .env("NPM_REFLINK_COUNTERS", "1");
        let ours = install.output().unwrap();
        assert_ok(&ours, step);

        let stderr = stderr_str(&ours);
        assert_eq!(
            stderr.contains("\"stage4_resolve\":1"),
            resolves_here,
            "{step}: whether the resolver was tried\n{stderr}"
        );
        assert_eq!(
            stderr.contains("\"stage4_hit\":1") && parse_packument_stats(&stderr).is_none(),
            resolves_here,
            "{step}: whether npm was left out\n{stderr}"
        );
        assert_install_parity(&vanilla, &hooked, step);
        assert_eq!(npm_lines(&ours), npm_lines(&plain), "{step}: warnings");
        assert_eq!(npm_summary(&ours), npm_summary(&plain), "{step}: summary");
    }
}
