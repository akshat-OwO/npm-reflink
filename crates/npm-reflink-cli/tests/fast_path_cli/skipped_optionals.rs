use std::{io::Write as _, process::Stdio};

use super::*;

#[test]
fn npm_10_keeps_the_parent_folders_of_skipped_packages_on_every_path() {
    let project = TempDir::new().unwrap();
    let scratch = TempDir::new().unwrap();
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let fake_install = TempDir::new().unwrap();
    let npm_dir = fake_install.path().join("lib/node_modules/npm");
    fs::create_dir_all(&npm_dir).unwrap();
    fs::write(
        npm_dir.join("package.json"),
        r#"{"name":"npm","version":"10.9.11"}"#,
    )
    .unwrap();

    let (tgz, integrity) = build_tgz(&[(
        "package.json",
        br#"{"name":"kept","version":"1.0.0","optionalDependencies":{"nested":"1.0.0"}}"#,
        0o644,
    )]);
    write_cacache_blob(cache_dir.path(), &integrity, &tgz);
    let entry = |name: &str, extra: serde_json::Value| {
        let base = name.rsplit('/').next().unwrap();
        let mut entry = serde_json::json!({
            "version": "1.0.0",
            "resolved": format!("https://registry.npmjs.org/{name}/-/{base}-1.0.0.tgz"),
            "integrity": integrity.to_sri(),
        });
        for (key, value) in extra.as_object().unwrap() {
            entry[key] = value.clone();
        }
        entry
    };
    let skipped = |name: &str| {
        entry(
            name,
            serde_json::json!({ "optional": true, "os": ["npm-reflink-nowhere"] }),
        )
    };
    let write_project = |mut root: serde_json::Value, mut packages: serde_json::Value| {
        root["name"] = "skipped-parents".into();
        root["version"] = "1.0.0".into();
        write_json_file(&project.path().join("package.json"), &root);
        packages[""] = root;
        write_json_file(
            &project.path().join("package-lock.json"),
            &serde_json::json!({
                "name": "skipped-parents",
                "version": "1.0.0",
                "lockfileVersion": 3,
                "requires": true,
                "packages": packages,
            }),
        );
    };
    let run_with = |args: &[&str]| {
        let opts = FastPathOptions {
            npm_major: Some(10),
            ..test_fast_path_opts(
                project.path(),
                scratch.path(),
                fake_install.path(),
                store_dir.path(),
                cache_dir.path(),
                args,
            )
        };
        run_fast_path(&opts, &Materializer::new()).unwrap()
    };
    let run = |command: &str| {
        let result = run_with(&[command, "--no-audit"]);
        (result.status, result.reason)
    };

    write_project(
        serde_json::json!({ "optionalDependencies": { "@win/tool": "1.0.0" } }),
        serde_json::json!({ "node_modules/@win/tool": skipped("@win/tool") }),
    );
    let nothing_installed = [".package-lock.json", "@win"];
    assert_eq!(run("ci"), (FastPathStatus::Done, None));
    assert_eq!(
        tree_paths(project.path(), "node_modules"),
        nothing_installed
    );
    assert_eq!(run("install"), (FastPathStatus::Noop, None));

    fs::remove_dir(project.path().join("node_modules/@win")).unwrap();
    fs::File::open(project.path().join("node_modules/.package-lock.json"))
        .unwrap()
        .set_modified(SystemTime::now())
        .unwrap();
    for repeat in ["a missing folder", "a restored folder"] {
        assert_eq!(run("install"), (FastPathStatus::Noop, None), "{repeat}");
        assert_eq!(
            tree_paths(project.path(), "node_modules"),
            nothing_installed,
            "{repeat}"
        );
    }

    let hidden_path = project.path().join("node_modules/.package-lock.json");
    let resolved = fs::read_to_string(project.path().join("package-lock.json")).unwrap();
    fs::remove_dir(project.path().join("node_modules/@win")).unwrap();
    fs::File::open(&hidden_path)
        .unwrap()
        .set_modified(SystemTime::now())
        .unwrap();
    let modified = || fs::metadata(&hidden_path).unwrap().modified().unwrap();
    let before = modified();
    let after_resolve = |grant: &str| {
        let mut child = fast_path_cli_cmd(
            project.path(),
            store_dir.path(),
            cache_dir.path(),
            scratch.path(),
            Some((Path::new("node"), &npm_dir)),
            &["--command", "install", "--resolved-lockfile-stdin"],
            false,
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
        let input = format!("{}\n{resolved}{grant}", resolved.len());
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        (
            output.status.success(),
            String::from_utf8(output.stdout).unwrap(),
        )
    };
    let asked = "{\"notice\":\"publishing\"}\n";
    assert_eq!(after_resolve(""), (false, asked.to_owned()));
    assert_eq!(
        (tree_paths(project.path(), "node_modules"), modified()),
        (vec![".package-lock.json".to_owned()], before),
        "a refused no-op changes nothing"
    );
    let (ok, answer) = after_resolve("{\"publish\":true}\n");
    let answer = answer.strip_prefix(asked).unwrap();
    let answer: serde_json::Value = serde_json::from_str(answer).unwrap();
    assert_eq!((ok, &answer["status"]), (true, &"noop".into()));
    assert_eq!(
        tree_paths(project.path(), "node_modules"),
        nothing_installed
    );

    let kept = entry(
        "kept",
        serde_json::json!({ "optionalDependencies": { "nested": "1.0.0" } }),
    );
    write_project(
        serde_json::json!({
            "dependencies": { "kept": "1.0.0" },
            "optionalDependencies": { "@win/tool": "1.0.0" },
        }),
        serde_json::json!({
            "node_modules/@win/tool": skipped("@win/tool"),
            "node_modules/kept": kept,
            "node_modules/kept/node_modules/nested": skipped("nested"),
        }),
    );
    assert_eq!(run("install"), (FastPathStatus::Done, None));
    let kept_paths = [
        ".package-lock.json",
        "@win",
        "kept",
        "kept/node_modules",
        "kept/package.json",
    ];
    assert_eq!(tree_paths(project.path(), "node_modules"), kept_paths);
    assert_eq!(run("ci"), (FastPathStatus::Done, None));
    assert_eq!(tree_paths(project.path(), "node_modules"), kept_paths);

    let mut dev_only = kept;
    dev_only["dev"] = true.into();
    let mut dev_nested = skipped("nested");
    dev_nested["dev"] = true.into();
    write_project(
        serde_json::json!({
            "devDependencies": { "kept": "1.0.0" },
            "optionalDependencies": { "@win/tool": "1.0.0" },
        }),
        serde_json::json!({
            "node_modules/@win/tool": skipped("@win/tool"),
            "node_modules/kept": dev_only,
            "node_modules/kept/node_modules/nested": dev_nested,
        }),
    );
    let omitted = run_with(&["install", "--omit=dev", "--no-audit"]);
    assert_eq!(
        (omitted.status, omitted.reason),
        (FastPathStatus::Done, None)
    );
    assert_eq!((omitted.changed, omitted.removed), (0, 0));
    assert_eq!(
        tree_paths(project.path(), "node_modules"),
        nothing_installed
    );

    let workspace = serde_json::json!({
        "name": "w",
        "version": "1.0.0",
        "optionalDependencies": { "nested": "1.0.0" },
    });
    fs::create_dir_all(project.path().join("packages/w")).unwrap();
    write_json_file(&project.path().join("packages/w/package.json"), &workspace);
    write_project(
        serde_json::json!({ "workspaces": ["packages/*"] }),
        serde_json::json!({
            "node_modules/w": { "resolved": "packages/w", "link": true },
            "packages/w": workspace,
            "packages/w/node_modules/nested": skipped("nested"),
        }),
    );
    assert_eq!(run("ci"), (FastPathStatus::Done, None));
    assert_eq!(
        tree_paths(project.path(), "node_modules"),
        [".package-lock.json", "w"]
    );
    assert_eq!(
        tree_paths(project.path(), "packages/w"),
        ["node_modules", "package.json"]
    );
}

#[test]
fn npm_10_skips_packages_after_reading_the_bundles() {
    let fake_install = TempDir::new().unwrap();
    let npm_dir = fake_install.path().join("lib/node_modules/npm");
    fs::create_dir_all(&npm_dir).unwrap();
    fs::write(
        npm_dir.join("package.json"),
        r#"{"name":"npm","version":"10.9.11"}"#,
    )
    .unwrap();
    let nowhere = serde_json::json!({ "os": ["npm-reflink-nowhere"] });
    let needs_leaf = serde_json::json!({ "dependencies": { "leaf": "1.0.0" } });
    let needs_bundler = serde_json::json!({
        "dependencies": { "bundler": "1.0.0" },
        "optionalDependencies": { "leaf": "1.0.0" },
    });
    let optional_bundler = serde_json::json!({
        "optionalDependencies": { "copy": "1.0.0" },
        "bundleDependencies": ["copy"],
    });
    let bundler = serde_json::json!({
        "dependencies": { "copy": "1.0.0" },
        "bundleDependencies": ["copy"],
    });
    let elsewhere = serde_json::json!({
        "os": ["npm-reflink-nowhere"],
        "dependencies": { "copy": "1.0.0" },
    });
    let bundled_nowhere = serde_json::json!({
        "version": "1.0.0",
        "inBundle": true,
        "optional": true,
        "os": ["npm-reflink-nowhere"],
    });
    let bundler_beside_nowhere = serde_json::json!({
        "dependencies": { "copy": "1.0.0" },
        "optionalDependencies": { "beside": "1.0.0" },
        "bundleDependencies": ["copy"],
    });
    let plain = serde_json::json!({});
    let needs_beside = serde_json::json!({ "optionalDependencies": { "beside": "1.0.0" } });
    let beside = serde_json::json!({
        "version": "1.0.0",
        "resolved": "https://registry.npmjs.org/beside/-/beside-1.0.0.tgz",
        "integrity": format!("sha512-{}==", "A".repeat(86)),
        "optional": true,
        "os": ["npm-reflink-nowhere"],
        "dependencies": { "below": "1.0.0" },
    });
    let nested_bundler = serde_json::json!({
        "dependencies": { "bud": "1.0.0" },
        "bundleDependencies": ["bud"],
    });
    let inside_beside = |fields: serde_json::Value| {
        let mut entry = beside.clone();
        entry.as_object_mut().unwrap().remove("os");
        entry
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        entry
    };
    let omitted_peer = inside_beside(serde_json::json!({ "peer": true }));
    let inside_peer = inside_beside(serde_json::json!({}));
    let unfit =
        inside_beside(serde_json::json!({ "optional": false, "os": ["npm-reflink-nowhere"] }));

    let needs_helper = serde_json::json!({ "dependencies": { "helper": "1.0.0" } });
    let needs_deep = serde_json::json!({ "dependencies": { "deep": "1.0.0" } });
    let listed_copy = serde_json::json!({
        "version": "1.0.0",
        "inBundle": true,
        "optional": true,
        "dependencies": { "helper": "1.0.0" },
    });
    let plain_copy = serde_json::json!({ "version": "1.0.0", "inBundle": true, "optional": true });
    let nowhere_needs_bundler = serde_json::json!({
        "os": ["npm-reflink-nowhere"],
        "dependencies": { "bundler": "1.0.0" },
    });
    let link_to_bundler = serde_json::json!({ "resolved": "node_modules/bundler", "link": true });

    let needs_fork = serde_json::json!({ "optionalDependencies": { "fork": "1.0.0" } });
    let mut listed_needs_fork = plain_copy.clone();
    listed_needs_fork["optionalDependencies"] = needs_fork["optionalDependencies"].clone();
    let listed_fork = serde_json::json!({
        "version": "1.0.0",
        "resolved": "https://registry.npmjs.org/fork/-/fork-1.0.0.tgz",
        "integrity": format!("sha512-{}==", "A".repeat(86)),
        "inBundle": true,
        "optional": true,
    });

    let cases = [
        (
            "the tarball has the copy",
            vec![
                ("bundler", &bundler, vec![("copy", &nowhere)]),
                ("copy", &nowhere, vec![]),
                ("elsewhere", &elsewhere, vec![]),
            ],
            vec![],
            Ok(vec![
                "bundler",
                "bundler/node_modules",
                "bundler/node_modules/copy",
                "bundler/node_modules/copy/package.json",
                "bundler/package.json",
            ]),
        ),
        (
            "the tarball lacks the copy",
            vec![
                ("bundler", &bundler, vec![]),
                ("copy", &nowhere, vec![]),
                ("elsewhere", &elsewhere, vec![]),
            ],
            vec![],
            Ok(vec![]),
        ),
        (
            "the copy needs a skipped package",
            vec![
                ("bundler", &optional_bundler, vec![("copy", &needs_leaf)]),
                ("leaf", &nowhere, vec![]),
            ],
            vec![],
            Ok(vec![
                "bundler",
                "bundler/node_modules",
                "bundler/package.json",
            ]),
        ),
        (
            "a required package's copy needs a skipped package",
            vec![
                ("bundler", &bundler, vec![("copy", &needs_leaf)]),
                ("leaf", &nowhere, vec![]),
            ],
            vec![],
            Err("dependencies"),
        ),
        (
            "a copy depends on its bundler",
            vec![(
                "bundler",
                &bundler,
                vec![("copy", &needs_bundler), ("leaf", &nowhere)],
            )],
            vec![],
            Err("dependencies"),
        ),
        (
            "the lockfile lists the copy",
            vec![("bundler", &bundler, vec![("copy", &nowhere)])],
            vec![("node_modules/bundler/node_modules/copy", &bundled_nowhere)],
            Ok(vec![
                "bundler",
                "bundler/node_modules",
                "bundler/node_modules/copy",
                "bundler/node_modules/copy/package.json",
                "bundler/package.json",
            ]),
        ),
        (
            "the copy needs a skipped package beside it",
            vec![
                (
                    "bundler",
                    &bundler_beside_nowhere,
                    vec![("copy", &needs_beside)],
                ),
                ("below", &plain, vec![]),
            ],
            vec![("node_modules/bundler/node_modules/beside", &beside)],
            Ok(vec![
                "below",
                "below/package.json",
                "bundler",
                "bundler/node_modules",
                "bundler/node_modules/beside",
                "bundler/node_modules/copy",
                "bundler/node_modules/copy/package.json",
                "bundler/package.json",
            ]),
        ),
        (
            "the copy does not need the skipped package beside it",
            vec![
                ("bundler", &bundler_beside_nowhere, vec![("copy", &plain)]),
                ("below", &plain, vec![]),
            ],
            vec![("node_modules/bundler/node_modules/beside", &beside)],
            Ok(vec![
                "bundler",
                "bundler/node_modules",
                "bundler/node_modules/copy",
                "bundler/node_modules/copy/package.json",
                "bundler/package.json",
            ]),
        ),
        (
            "a package inside the skipped one has a bundle",
            vec![
                (
                    "bundler",
                    &bundler_beside_nowhere,
                    vec![("copy", &needs_beside)],
                ),
                (
                    "bundler/node_modules/beside/node_modules/nested",
                    &nested_bundler,
                    vec![("bud", &plain)],
                ),
                ("below", &plain, vec![]),
            ],
            vec![("node_modules/bundler/node_modules/beside", &beside)],
            Ok(vec![
                "below",
                "below/package.json",
                "bundler",
                "bundler/node_modules",
                "bundler/node_modules/beside",
                "bundler/node_modules/beside/node_modules",
                "bundler/node_modules/beside/node_modules/nested",
                "bundler/node_modules/beside/node_modules/nested/node_modules",
                "bundler/node_modules/beside/node_modules/nested/node_modules/bud",
                "bundler/node_modules/beside/node_modules/nested/node_modules/bud/package.json",
                "bundler/node_modules/beside/node_modules/nested/package.json",
                "bundler/node_modules/copy",
                "bundler/node_modules/copy/package.json",
                "bundler/package.json",
            ]),
        ),
        (
            "a package inside the skipped one is an omitted peer",
            vec![
                (
                    "bundler",
                    &bundler_beside_nowhere,
                    vec![("copy", &needs_beside)],
                ),
                ("below", &plain, vec![]),
            ],
            vec![
                ("node_modules/bundler/node_modules/beside", &beside),
                (
                    "node_modules/bundler/node_modules/beside/node_modules/peer",
                    &omitted_peer,
                ),
                (
                    "node_modules/bundler/node_modules/beside/node_modules/peer/node_modules/unflagged",
                    &inside_peer,
                ),
            ],
            Ok(vec![
                "below",
                "below/package.json",
                "bundler",
                "bundler/node_modules",
                "bundler/node_modules/beside",
                "bundler/node_modules/copy",
                "bundler/node_modules/copy/package.json",
                "bundler/package.json",
            ]),
        ),
        (
            "npm rejects a package inside the skipped one",
            vec![
                (
                    "bundler",
                    &bundler_beside_nowhere,
                    vec![("copy", &needs_beside)],
                ),
                ("below", &plain, vec![]),
            ],
            vec![
                ("node_modules/bundler/node_modules/beside", &beside),
                (
                    "node_modules/bundler/node_modules/beside/node_modules/unfit",
                    &unfit,
                ),
            ],
            Err("dependencies"),
        ),
        (
            "the tarball replaces the package that needs a skipped one",
            vec![
                (
                    "bundler",
                    &bundler,
                    vec![("copy", &needs_helper), ("helper", &needs_deep)],
                ),
                ("bundler/node_modules/helper", &needs_deep, vec![]),
                (
                    "bundler/node_modules/helper/node_modules/deep",
                    &needs_leaf,
                    vec![],
                ),
                ("bundler/node_modules/leaf", &nowhere, vec![]),
            ],
            vec![("node_modules/bundler/node_modules/copy", &listed_copy)],
            Err("optionalDependencies"),
        ),
        (
            "the tarball replaces a listed copy from the registry",
            vec![
                (
                    "bundler",
                    &bundler,
                    vec![("copy", &needs_fork), ("fork", &needs_bundler)],
                ),
                ("elsewhere", &nowhere_needs_bundler, vec![]),
            ],
            vec![
                ("node_modules/bundler/node_modules/copy", &listed_needs_fork),
                ("node_modules/bundler/node_modules/fork", &listed_fork),
            ],
            Err("optionalDependencies"),
        ),
        (
            "a skipped package beside the copy links back to the bundler",
            vec![
                ("bundler", &bundler_beside_nowhere, vec![("copy", &plain)]),
                (
                    "bundler/node_modules/beside",
                    &nowhere_needs_bundler,
                    vec![],
                ),
                ("beside", &nowhere_needs_bundler, vec![]),
            ],
            vec![
                ("node_modules/bundler/node_modules/copy", &plain_copy),
                (
                    "node_modules/bundler/node_modules/beside/node_modules/bundler",
                    &link_to_bundler,
                ),
            ],
            Ok(vec![]),
        ),
    ];
    let runs = cases
        .iter()
        .flat_map(|case| [(case, "sha512"), (case, "sha1")]);
    for ((label, packages, listed, installed), algorithm) in runs {
        let project = TempDir::new().unwrap();
        let scratch = TempDir::new().unwrap();
        let store_dir = TempDir::new().unwrap();
        let cache_dir = TempDir::new().unwrap();
        let manifest = |name: &str, fields: &serde_json::Value| {
            let mut manifest = fields.clone();
            manifest["name"] = name.into();
            manifest["version"] = "1.0.0".into();
            serde_json::to_vec(&manifest).unwrap()
        };
        let mut root = serde_json::json!({ "name": "bundles", "version": "1.0.0" });
        let mut entries = serde_json::json!({});
        for (folder, fields, copies) in packages {
            let name = folder.rsplit('/').next().unwrap();
            let own = manifest(name, fields);
            let copies: Vec<_> = copies
                .iter()
                .map(|(name, fields)| {
                    let path = format!("node_modules/{name}/package.json");
                    (path, manifest(name, fields))
                })
                .collect();
            let mut files = vec![("package.json", own.as_slice(), 0o644)];
            files.extend(
                copies
                    .iter()
                    .map(|(path, content)| (path.as_str(), content.as_slice(), 0o644)),
            );
            let (tgz, integrity) = build_tgz(&files);
            write_cacache_blob(cache_dir.path(), &integrity, &tgz);
            let mut entry = (*fields).clone();
            entry["version"] = "1.0.0".into();
            entry["resolved"] =
                format!("https://registry.npmjs.org/{name}/-/{name}-1.0.0.tgz").into();
            entry["integrity"] = if algorithm == "sha1" {
                write_sha1_cacache_blob(cache_dir.path(), &tgz).into()
            } else {
                integrity.to_sri().into()
            };
            let is_required = name == "bundler" && *installed == Err("dependencies");
            if !is_required {
                entry["optional"] = true.into();
            }
            entries[format!("node_modules/{folder}")] = entry;
            let needed_by_listed = listed
                .iter()
                .any(|(_, entry)| entry["dependencies"].get(name).is_some());
            let is_bundler_of_another = name == "bundler"
                && packages
                    .iter()
                    .any(|(_, fields, _)| fields["dependencies"].get(name).is_some());
            if needed_by_listed || is_bundler_of_another || *folder != name {
                continue;
            }
            let field = if is_required {
                "dependencies"
            } else {
                "optionalDependencies"
            };
            root[field][name] = "1.0.0".into();
        }
        write_json_file(&project.path().join("package.json"), &root);
        entries[""] = root;
        let run = |entries: &serde_json::Value| {
            write_json_file(
                &project.path().join("package-lock.json"),
                &serde_json::json!({
                    "name": "bundles",
                    "version": "1.0.0",
                    "lockfileVersion": 3,
                    "requires": true,
                    "packages": entries,
                }),
            );
            let opts = FastPathOptions {
                npm_major: Some(10),
                ..test_fast_path_opts(
                    project.path(),
                    scratch.path(),
                    fake_install.path(),
                    store_dir.path(),
                    cache_dir.path(),
                    &["ci", "--no-audit", "--omit=peer"],
                )
            };
            run_fast_path(&opts, &Materializer::new()).unwrap()
        };
        for (location, entry) in listed {
            entries[*location] = (*entry).clone();
        }
        let mut accepted_entries = entries.clone();
        for entry in accepted_entries.as_object_mut().unwrap().values_mut() {
            if entry["optional"] == false {
                entry.as_object_mut().unwrap().remove("os");
            }
        }
        for store in ["an empty store", "a warm store"] {
            if installed.is_err() && store == "a warm store" {
                run(&accepted_entries);
                let _ = std::fs::remove_dir_all(project.path().join("node_modules"));
            }
            let result = run(&entries);
            let Ok(installed) = installed else {
                assert_eq!(
                    result.status,
                    FastPathStatus::Fallback,
                    "{label}, {algorithm}, {store}"
                );
                assert!(!project.path().join("node_modules").exists());
                continue;
            };
            assert_eq!(
                (result.status, result.reason),
                (FastPathStatus::Done, None),
                "{label}, {algorithm}, {store}"
            );
            let mut paths = tree_paths(project.path(), "node_modules");
            paths.retain(|path| path != ".package-lock.json");
            assert_eq!(&paths, installed, "{label}, {algorithm}, {store}");
        }
    }
}

#[test]
fn npm_10_keeps_an_unchanged_package_that_became_optional() {
    let store_dir = TempDir::new().unwrap();
    let cache_dir = TempDir::new().unwrap();
    let mut integrities = Vec::new();
    for version in ["1.0.0", "2.0.0"] {
        let manifest = format!(r#"{{"name":"tool","version":"{version}"}}"#);
        let (tgz, integrity) = build_tgz(&[("package.json", manifest.as_bytes(), 0o644)]);
        write_cacache_blob(cache_dir.path(), &integrity, &tgz);
        integrities.push((version, integrity.to_sri()));
    }

    let cases = [
        ("npm 10", 10, "install", "1.0.0", true),
        ("npm 10 with a new version", 10, "install", "2.0.0", false),
        ("npm 10 ci", 10, "ci", "1.0.0", false),
        ("npm 11", 11, "install", "1.0.0", false),
    ];
    for (label, npm_major, command, version, kept) in cases {
        let project = TempDir::new().unwrap();
        let scratch = TempDir::new().unwrap();
        let fake_install = TempDir::new().unwrap();
        let npm_dir = fake_install.path().join("lib/node_modules/npm");
        fs::create_dir_all(&npm_dir).unwrap();
        let npm_version = if npm_major == 10 {
            "10.9.11"
        } else {
            "11.21.3"
        };
        write_json_file(
            &npm_dir.join("package.json"),
            &serde_json::json!({ "name": "npm", "version": npm_version }),
        );
        let run = |field: &str, version: &str, command: &str| {
            let integrity = &integrities.iter().find(|(v, _)| *v == version).unwrap().1;
            let root = serde_json::json!({
                "name": "became-optional",
                "version": "1.0.0",
                field: { "tool": version },
            });
            let mut tool = serde_json::json!({
                "version": version,
                "resolved": format!("https://registry.npmjs.org/tool/-/tool-{version}.tgz"),
                "integrity": integrity,
                "engines": { "node": ">=99" },
            });
            if field == "optionalDependencies" {
                tool["optional"] = true.into();
            }
            write_json_file(&project.path().join("package.json"), &root);
            write_json_file(
                &project.path().join("package-lock.json"),
                &serde_json::json!({
                    "name": "became-optional",
                    "version": "1.0.0",
                    "lockfileVersion": 3,
                    "requires": true,
                    "packages": { "": root, "node_modules/tool": tool },
                }),
            );
            let opts = FastPathOptions {
                npm_major: Some(npm_major),
                ..test_fast_path_opts(
                    project.path(),
                    scratch.path(),
                    fake_install.path(),
                    store_dir.path(),
                    cache_dir.path(),
                    &[command, "--no-audit"],
                )
            };
            run_fast_path(&opts, &Materializer::new()).unwrap()
        };
        let nm = project.path().join("node_modules");
        assert_eq!(
            run("dependencies", "1.0.0", "install").status,
            FastPathStatus::Done
        );

        let result = run("optionalDependencies", version, command);
        assert_ne!(
            result.status,
            FastPathStatus::Fallback,
            "{label}: {result:?}"
        );
        assert_eq!(nm.join("tool").exists(), kept, "{label}");
        let hidden = fs::read_to_string(nm.join(".package-lock.json")).unwrap();
        assert_eq!(hidden.contains("node_modules/tool"), kept, "{label}");
        assert_eq!(
            run("optionalDependencies", version, "install").status,
            FastPathStatus::Noop,
            "{label}: the next install"
        );
        assert_eq!(nm.join("tool").exists(), kept, "{label}: the next install");
    }
}
