use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use super::*;

const SHRUNK: &str = "node_modules/shrunk";
const TARBALL: &str = "/shrunk/-/shrunk-1.0.0.tgz";
const REPLACEMENT: &str = "/shrunk/-/replacement.tgz";

#[derive(Clone, Copy, Debug)]
enum Run {
    Ci(&'static [&'static str]),
    Install,
    InstallByNpm,
    Reinstall,
    InstallWithLeaf(&'static str),
    InstallReplacement,
    InstallWithoutBin,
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

fn only_leaf(version: &str) -> Value {
    json!({ "node_modules/leaf": { "version": version, "resolved": PUBLISHED } })
}

fn published(shipped: &Value) -> Vec<Published> {
    let package = |name, version, fields| Published {
        name,
        version,
        fields,
        bundled: &[],
    };
    let mut dependencies = json!({ "leaf": "^1.0.0" });
    if shipped.get("node_modules/branch").is_some() {
        dependencies["branch"] = json!("1.0.0");
    }
    let leaf = || json!({ "bin": { "leaf": INDEX_JS }, INDEX_JS: "#!/usr/bin/env node\n" });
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
        package("leaf", "1.0.0", leaf()),
        package("leaf", "1.1.0", leaf()),
        package("leaf", "2.0.0", leaf()),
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
            json!({
                "dependencies": dependencies,
                "bin": { "shrunk": INDEX_JS },
                INDEX_JS: "#!/usr/bin/env node\n",
                SHRINKWRAP: shrinkwrap,
            }),
        ),
    ]
}

fn replacement(base: &str) -> Routes {
    routes_of(base, &published(&only_leaf("1.1.0")))
}

fn assert_runs_match_npm(case: &str, listed: &Value, shipped: &Value, runs: &[(Run, &str)]) {
    let published = published(shipped);
    let requests = Arc::new(AtomicUsize::new(0));
    let registry = LocalTarballRegistry::serve(|base| {
        let mut routes = routes_of(base, &published);
        routes.insert(REPLACEMENT.to_owned(), replacement(base)[TARBALL].clone());
        let requests = Arc::clone(&requests);
        move |path: &str, _head: &str| {
            requests.fetch_add(1, Ordering::SeqCst);
            let (headers, body) = (Vec::new(), routes.get(path)?.clone());
            Some(RegistryReply { headers, body })
        }
    });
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
        if matches!(run, Run::InstallReplacement | Run::InstallWithoutBin) {
            for project in [&vanilla, &hooked] {
                fs::remove_file(project.join(SHRUNK).join("node_modules/.bin/leaf")).unwrap();
            }
        }
        if matches!(run, Run::InstallReplacement) {
            let replaced = &replacement(&registry.url(""))["/shrunk"];
            let replaced: Value = serde_json::from_slice(replaced).unwrap();
            let dist = &replaced["versions"]["1.0.0"]["dist"];
            lockfile["packages"][SHRUNK]["resolved"] = json!(registry.url(REPLACEMENT));
            lockfile["packages"][SHRUNK]["integrity"] = dist["integrity"].clone();
            save("package-lock.json", &lockfile);
        }
        if matches!(run, Run::InstallWithoutBin) {
            let location = "node_modules/leaf";
            let leaf = entry("leaf", &json!({ "version": "1.1.0" }));
            lockfile["packages"][format!("{SHRUNK}/{location}")] = leaf.clone();
            save("package-lock.json", &lockfile);
            for project in [&vanilla, &hooked] {
                fs::remove_file(project.join("node_modules/.bin/shrunk")).unwrap();
                let folder = project.join(SHRUNK);
                let changed_at = fs::metadata(&folder).unwrap().modified().unwrap();
                let installed = folder.join(SHRINKWRAP);
                let mut edited: Value =
                    serde_json::from_slice(&fs::read(&installed).unwrap()).unwrap();
                edited["packages"][location] = leaf.clone();
                fs::remove_file(&installed).unwrap();
                fs::write(&installed, serde_json::to_vec_pretty(&edited).unwrap()).unwrap();
                let folder = fs::File::open(&folder).unwrap();
                folder.set_modified(changed_at).unwrap();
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
        if matches!(run, Run::InstallByNpm) {
            let out = isolated_npm_cmd(&hooked, &dir("scratch"), &dir("vanilla-cache"))
                .args(&args)
                .output()
                .unwrap();
            assert_ok(&out, &case);
            continue;
        }
        let requests_before = requests.load(Ordering::SeqCst);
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
        if *expected == "noop" {
            let requested = requests.load(Ordering::SeqCst) - requests_before;
            assert_eq!(
                requested, 0,
                "{case} changes nothing, but asks the registry"
            );
        }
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

fn assert_replacement_matches_npm(case: &str, replaces: Run) {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let listed = only_leaf("1.0.0");
    let replaced = if npm_is_before([12, 0, 0]) {
        "fallback"
    } else {
        "done"
    };
    assert_runs_match_npm(
        case,
        &listed,
        &listed,
        &[(Run::Install, "done"), (replaces, replaced)],
    );
}

#[test]
fn a_new_tarball_of_the_same_version_is_read_for_its_shrinkwrap() {
    assert_replacement_matches_npm("the integrity changed", Run::InstallReplacement);
}

#[test]
fn a_package_replaced_for_a_missing_bin_is_read_from_its_tarball() {
    assert_replacement_matches_npm("a missing bin", Run::InstallWithoutBin);
}

#[test]
fn a_tree_npm_installed_is_up_to_date_without_its_shrinkwrap_in_the_store() {
    if !assert_npm_available() || !active_npm_has_lifecycle_api() {
        return;
    }
    let listed = only_leaf("1.0.0");
    assert_runs_match_npm(
        "npm installed the tree",
        &listed,
        &listed,
        &[(Run::InstallByNpm, ""), (Run::Install, "noop")],
    );
    let replaced = if npm_is_before([12, 0, 0]) {
        "fallback"
    } else {
        "done"
    };
    assert_runs_match_npm(
        "npm installed the tree, and its package is replaced",
        &listed,
        &listed,
        &[(Run::InstallByNpm, ""), (Run::InstallReplacement, replaced)],
    );
}
