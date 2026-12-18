use super::*;

fn active_npm_has_cacheable_get_key() -> bool {
    let Some(version) = npm_version() else {
        return false;
    };
    let parts: Vec<u32> = version
        .split(['.', '-'])
        .take(3)
        .map(|p| p.parse().unwrap_or(0))
        .collect();
    let (major, minor, patch) = (parts[0], parts[1], parts[2]);
    match major {
        10 => (minor, patch) >= (9, 5),
        11 => (minor, patch) >= (11, 1),
        m => m >= 12,
    }
}

fn store_names(project: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(project.join("node_modules/.store"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn active_npm_skips_linked_load_actual() -> bool {
    let Some(reify_js) = common::active_npm_reify_js_path() else {
        return false;
    };
    let accepted = common::hook_accepts_linked_reify(&reify_js);
    if let Some(versions) = common::verified_linked_reify(&fs::read_to_string(&reify_js).unwrap()) {
        assert!(
            accepted,
            "the hook rejects the audited reify.js of npm {versions}"
        );
    }
    accepted
}

#[test]
fn linked_npm_path_caches_get_key_with_parity() {
    if !assert_npm_available() {
        return;
    }
    let h = LinkedHarness::new();
    let template = h.path("getkey-tpl");
    fs::create_dir_all(&template).unwrap();
    h.write_npmrc(&template, "install-strategy=linked\n");
    fs::write(
        template.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "linked-getkey",
            "version": "1.0.0",
            "dependencies": {
                "@scope/lib": "^1.0.0",
                "diamond-top": "^1.0.0",
                "cyc-a": "^1.0.0",
                "opt-consumer": "^1.0.0",
                "opt-peer": "^1.0.0",
                "my-alias": "npm:real-pkg@^1.0.0"
            },
            "devDependencies": { "dev-tool": "^1.0.0" }
        }))
        .unwrap(),
    )
    .unwrap();

    let vanilla = h.path("getkey-vanilla");
    let hooked = h.path("getkey-hooked");
    copy_dir_recursive(&template, &vanilla);
    copy_dir_recursive(&template, &hooked);
    h.vanilla(&vanilla, &["install", "--no-audit", "--no-fund"]);
    let out = h.hooked_with_env(
        &hooked,
        &["install", "--no-audit", "--no-fund"],
        &[("NPM_REFLINK_POST_RESOLVE", "0")],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);

    if active_npm_has_cacheable_get_key() {
        assert!(
            stderr.contains("hook getKey cache applied"),
            "npm {:?} ships a getKey text the hook must cache; add the new text to the hook (ADR \
             0008) or confirm npm caches it itself:\n{stderr}",
            npm_version()
        );
    } else {
        assert!(!stderr.contains("hook getKey cache applied"), "{stderr}");
    }
    let expects_load_actual_skip = active_npm_skips_linked_load_actual();
    if expects_load_actual_skip {
        assert!(
            stderr.contains("hook linked loadActual skipped: unfiltered linked reify"),
            "npm {:?} passes the reify.js audit but the hook did not skip linked \
             loadActual:\n{stderr}",
            npm_version()
        );
    } else {
        assert!(
            !stderr.contains("hook linked loadActual skipped"),
            "{stderr}"
        );
    }
    assert!(!store_names(&vanilla).is_empty());
    assert_eq!(store_names(&vanilla), store_names(&hooked), "store names");
    assert_eq!(
        fs::read(vanilla.join("node_modules/.package-lock.json")).unwrap(),
        fs::read(hooked.join("node_modules/.package-lock.json")).unwrap(),
        "Hidden Lockfile"
    );
    assert_dir_parity(&vanilla, &hooked, "linked getKey cache");

    let updated_pkg = serde_json::to_string_pretty(&json!({
        "name": "linked-getkey",
        "version": "1.0.0",
        "dependencies": {
            "@scope/lib": "^1.0.0",
            "diamond-top": "^1.0.0",
            "cyc-a": "^1.0.0",
            "opt-consumer": "^1.0.0",
            "opt-peer": "^1.0.0",
            "my-alias": "npm:real-pkg@^1.0.0",
            "pw-core": "^1.0.0"
        }
    }))
    .unwrap();
    fs::write(vanilla.join("package.json"), &updated_pkg).unwrap();
    fs::write(hooked.join("package.json"), &updated_pkg).unwrap();
    h.vanilla(&vanilla, &["install", "--no-audit", "--no-fund"]);
    let update_out = h.hooked_with_env(
        &hooked,
        &["install", "--no-audit", "--no-fund"],
        &[("NPM_REFLINK_POST_RESOLVE", "0")],
    );
    let update_stderr = String::from_utf8_lossy(&update_out.stderr);
    assert_eq!(
        prefetch_tarball_counts(&update_stderr),
        Some((1, 0)),
        "linked update queued installed tarballs besides the new pw-core:\n{update_stderr}"
    );
    if expects_load_actual_skip {
        assert!(
            update_stderr.contains("hook linked loadActual skipped: unfiltered linked reify"),
            "linked update over existing tree did not skip loadActual:\n{update_stderr}"
        );
    } else {
        assert!(
            !update_stderr.contains("hook linked loadActual skipped"),
            "{update_stderr}"
        );
    }
    assert_eq!(
        store_names(&vanilla),
        store_names(&hooked),
        "updated store names"
    );
    assert_eq!(
        fs::read(vanilla.join("node_modules/.package-lock.json")).unwrap(),
        fs::read(hooked.join("node_modules/.package-lock.json")).unwrap(),
        "updated Hidden Lockfile"
    );
    assert_dir_parity(&vanilla, &hooked, "linked update with loadActual skip");
}

fn prefetch_tarball_counts(stderr: &str) -> Option<(usize, usize)> {
    let line = stderr
        .lines()
        .find(|line| line.contains("resolution prefetch:") && line.contains("tarballs: "))?;
    let rest = line.split("tarballs: ").nth(1)?;
    let (queued, rest) = rest.split_once(" queued, ")?;
    let (stored, _) = rest.split_once(" already stored")?;
    Some((queued.parse().ok()?, stored.parse().ok()?))
}
