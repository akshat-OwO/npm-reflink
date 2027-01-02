use super::*;

const SHRUNK: &str = "node_modules/shrunk";

#[derive(Clone, Copy, Debug)]
enum Run {
    Ci(&'static [&'static str]),
    Install,
    Reinstall,
    InstallWithLeaf(&'static str),
}

fn contents(leaf: &str, rest: &Value) -> Value {
    let listed = |version: &str| json!({ "version": version, "resolved": PUBLISHED });
    let mut contents = json!({
        "node_modules/branch": listed("1.0.0"),
        "node_modules/branch/node_modules/leaf": listed("1.1.0"),
        "node_modules/leaf": listed(leaf),
    });
    for (location, flags) in rest.as_object().unwrap() {
        contents[location] = listed("1.0.0");
        for (flag, set) in flags.as_object().unwrap() {
            contents[location][flag] = set.clone();
        }
    }
    contents
}

fn published(shipped: &Value) -> Vec<Published> {
    let package = |name, version, fields| Published {
        name,
        version,
        fields,
        bundled: &[],
    };
    let dependencies = json!({ "branch": "1.0.0", "leaf": "^1.0.0" });
    let mut packages = shipped.clone();
    packages[""] = json!({
        "name": "shrunk",
        "version": "1.0.0",
        "dependencies": dependencies,
        "devDependencies": { "unneeded": "1.0.0" },
    });
    let shrinkwrap = json!({
        "name": "shrunk",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": packages,
    });
    vec![
        package("leaf", "1.0.0", json!({})),
        package("leaf", "1.1.0", json!({})),
        package("leaf", "2.0.0", json!({})),
        package(
            "branch",
            "1.0.0",
            json!({
                "dependencies": { "leaf": "1.1.0" },
                "optionalDependencies": { "fits": "1.0.0" },
            }),
        ),
        package("fits", "1.0.0", json!({})),
        package("unneeded", "1.0.0", json!({})),
        package("foreign", "1.0.0", json!({ "os": ["npm-reflink-nowhere"] })),
        package(
            "shrunk",
            "1.0.0",
            json!({ "dependencies": dependencies, SHRINKWRAP: shrinkwrap }),
        ),
    ]
}

fn assert_runs_match_npm(case: &str, listed: &Value, shipped: &Value, runs: &[(Run, &str)]) {
    let published = published(shipped);
    let registry = start_registry(&published);
    let routes = routes_of(&registry.url(""), &published);
    let entry = |name: &str, listed: &Value| {
        let packument = serde_json::from_slice(&routes[&format!("/{name}")]).unwrap();
        locked(&packument, listed)
    };
    let mut pkg = json!({
        "name": "shrinkwrap-demo",
        "version": "1.0.0",
        "dependencies": { "leaf": "2.0.0", "shrunk": "1.0.0" },
    });
    let mut packages = json!({
        "": pkg,
        "node_modules/leaf": entry("leaf", &json!({ "version": "2.0.0" })),
    });
    packages[SHRUNK] = entry(
        "shrunk",
        &json!({ "version": "1.0.0", "hasShrinkwrap": true }),
    );
    for (location, listed) in listed.as_object().unwrap() {
        let name = location.rsplit('/').next().unwrap();
        packages[format!("{SHRUNK}/{location}")] = entry(name, listed);
    }
    let mut lockfile = json!({
        "name": "shrinkwrap-demo",
        "version": "1.0.0",
        "lockfileVersion": 3,
        "requires": true,
        "packages": packages,
    });

    let work = TempDir::new().unwrap();
    let dir = |name: &str| work.path().join(name);
    for created in ["scratch", "home"] {
        fs::create_dir_all(dir(created)).unwrap();
    }
    let hook = write_isolated_hook(&dir("home"));
    let vanilla = make_project(&dir("vanilla"), &registry, &pkg);
    let hooked = make_project(&dir("hooked"), &registry, &pkg);
    let save = |name: &str, contents: &Value| {
        for project in [&vanilla, &hooked] {
            let contents = serde_json::to_string_pretty(contents).unwrap();
            fs::write(project.join(name), contents + "\n").unwrap();
        }
    };
    save("package-lock.json", &lockfile);
    for (index, (run, expected)) in runs.iter().enumerate() {
        let case = format!("{case}, step {index}: {run:?}");
        let args = match run {
            Run::Ci(flags) => [&["ci"], *flags].concat(),
            _ => vec!["install"],
        };
        if matches!(run, Run::Reinstall) {
            for project in [&vanilla, &hooked] {
                npm_reflink_testing::remove_tree(&project.join("node_modules")).unwrap();
            }
        }
        if let Run::InstallWithLeaf(version) = run {
            pkg["dependencies"]["leaf"] = json!(version);
            let leaf = entry("leaf", &json!({ "version": version }));
            lockfile["packages"][""] = pkg.clone();
            lockfile["packages"]["node_modules/leaf"] = leaf;
            save("package.json", &pkg);
            save("package-lock.json", &lockfile);
        }
        let v_out = isolated_npm_cmd(&vanilla, &dir("scratch"), &dir("vanilla-cache"))
            .args(&args)
            .output()
            .unwrap();
        assert_ok(&v_out, &case);
        let h_out = hooked_npm_cmd(
            &hooked,
            &dir("scratch"),
            &dir("hooked-cache"),
            &dir("store"),
            &hook,
            true,
        )
        .args(&args)
        .output()
        .unwrap();
        assert_ok(&h_out, &case);
        assert!(
            stderr_str(&h_out).contains(&format!("[npm-reflink] fast-path status={expected}")),
            "{case}: {}",
            stderr_str(&h_out)
        );
        assert_eq!(npm_warnings(&h_out), npm_warnings(&v_out), "{case}");
        assert_saves_match(&case, &vanilla, &hooked);
    }
}

#[test]
fn packages_that_repeat_the_lockfile_match_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let plain = contents(
        "1.0.0",
        &json!({ "node_modules/fits": { "optional": true } }),
    );
    let omitting = if npm_is_before([12, 0, 0]) {
        "fallback"
    } else {
        "done"
    };
    assert_runs_match_npm(
        "what the shrinkwrap lists fits this host",
        &plain,
        &plain,
        &[
            (Run::Ci(&[]), "done"),
            (Run::Ci(&[]), "done"),
            (Run::Install, "noop"),
            (Run::Reinstall, "done"),
            (Run::InstallWithLeaf("1.1.0"), "done"),
            (Run::Ci(&["--omit=optional"]), omitting),
        ],
    );
}

#[test]
fn packages_npm_brings_back_from_a_shrinkwrap_match_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let unneeded = contents(
        "1.0.0",
        &json!({
            "node_modules/fits": { "optional": true },
            "node_modules/foreign": { "extraneous": true },
            "node_modules/unneeded": { "extraneous": true },
        }),
    );
    let (built, repeated) = if npm_is_before([11, 6, 2]) {
        ("fallback", "fallback")
    } else {
        ("done", "noop")
    };
    assert_runs_match_npm(
        "nothing needs what the shrinkwrap lists",
        &unneeded,
        &unneeded,
        &[
            (Run::Install, built),
            (Run::Install, repeated),
            (Run::InstallWithLeaf("1.1.0"), built),
            (Run::Reinstall, built),
        ],
    );
}

#[test]
fn packages_whose_shrinkwrap_differs_are_left_to_npm() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let fits = json!({ "node_modules/fits": { "optional": true } });
    let expected = if npm_is_before([12, 0, 0]) {
        "fallback"
    } else {
        "done"
    };
    assert_runs_match_npm(
        "the shrinkwrap lists another version",
        &contents("1.0.0", &fits),
        &contents("1.1.0", &fits),
        &[(Run::Ci(&[]), expected), (Run::Ci(&[]), expected)],
    );
}
