#[cfg(test)]
#[path = "../common/mod.rs"]
mod common;

use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use common::*;
use npm_reflink_core::{cacache::content_path, integrity_lookup::Sha1Digest, store::Integrity};
use npm_reflink_testing::TempDir;
use support::*;

#[cfg(test)]
mod certificates;
#[cfg(test)]
mod installed_tree;
#[cfg(test)]
mod native_fetch;
#[cfg(test)]
mod offered_fetch;
#[cfg(test)]
mod other_registry;
#[cfg(test)]
mod release_age;
#[cfg(test)]
mod support;
#[cfg(test)]
mod tarball_sources;
#[cfg(test)]
mod without_sha512;

#[test]
fn partial_cache_prefetches_only_missing_packages() {
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(basic_packages(), &[]);
    let vanilla = f.project("vanilla");
    let vanilla_cache = f.dir("vanilla-cache");
    assert_ok(
        &f.npm(&vanilla, &vanilla_cache, CI).output().unwrap(),
        "vanilla npm ci",
    );
    let vanilla_tree = snapshot_tree(&vanilla.join("node_modules"));
    f.take_requests();

    let cache = f.dir("cache");
    let store = f.dir("store");
    f.seed_cache(&cache, &["alpha-pkg", "@demo/tool"]);
    let project = f.project("hooked");
    let out = f
        .hooked(&project, &cache, &store, CI, &[])
        .output()
        .unwrap();
    assert_ok(&out, "hooked npm ci");
    let log = stderr_str(&out);
    assert!(log.contains("fast-path status=prefetch"), "{log}");
    assert!(log.contains("native fetch: 1 packages in "), "{log}");
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("hook fallback"), "{log}");
    assert!(
        !log.contains("extract hook:"),
        "npm's install never ran: {log}"
    );
    assert_eq!(
        tarball_requests(&f.take_requests()),
        vec![f.pkg("beta-pkg").tarball_path()],
        "only the missing package is fetched, once"
    );
    assert_trees_match_npm(&vanilla_tree, &snapshot_tree(&project.join("node_modules")));
    assert_eq!(
        fs::read_to_string(project.join("package-lock.json")).unwrap(),
        fs::read_to_string(vanilla.join("package-lock.json")).unwrap()
    );

    #[cfg(all(unix, debug_assertions))]
    {
        assert_eq!(empty_stored_file(&store, "alpha-pkg", "index.js"), 1);
        assert_eq!(empty_stored_file(&store, "beta-pkg", "index.js"), 1);
        let beta_blob = content_path(&cache.join("_cacache"), &f.pkg("beta-pkg").integrity);
        fs::remove_file(beta_blob).unwrap();
    }
    let again = f.project("again");
    let out = f.hooked(&again, &cache, &store, CI, &[]).output().unwrap();
    assert_ok(&out, "second hooked npm ci");
    let log = stderr_str(&out);
    assert!(log.contains("fast-path status=done"), "{log}");
    assert!(!log.contains("status=prefetch"), "{log}");
    assert!(tarball_requests(&f.take_requests()).is_empty());

    #[cfg(all(unix, debug_assertions))]
    {
        let repaired = f.project("repaired");
        let out = f
            .hooked(&repaired, &cache, &store, CI, &[])
            .output()
            .unwrap();
        assert_ok(&out, "hooked npm ci after one that used damaged entries");
        let log = stderr_str(&out);
        assert!(log.contains("fast-path status=done"), "{log}");
        assert!(!log.contains("hook fallback"), "{log}");
        for package in ["alpha-pkg@1.0.0", "beta-pkg@1.0.0"] {
            let warning = format!(
                "npm warn npm-reflink discarded a damaged Package Store copy of {package}: \
                 `index.js` changed size. The last install in {} used it, so run `npm ci` there\n",
                fs::canonicalize(&again).unwrap().display()
            );
            assert_eq!(log.matches(&warning).count(), 1, "{log}");
        }
        assert_eq!(
            tarball_requests(&f.take_requests()),
            vec![f.pkg("beta-pkg").tarball_path()],
            "only the damaged package npm's cache lost is fetched"
        );
        assert_trees_match_npm(
            &vanilla_tree,
            &snapshot_tree(&repaired.join("node_modules")),
        );
    }
}

#[test]
fn cold_install_prefetches_every_package() {
    if !assert_npm_available() {
        return;
    }
    let unavailable = Arc::new(AtomicUsize::new(0));
    let mut packages = basic_packages();
    packages.extend((0..24).map(|i| Pkg::plain(&format!("leaf-{i:02}"))));
    let f = Fixture::new(
        packages,
        &[("leaf-07", Serve::Unavailable(Arc::clone(&unavailable)))],
    );
    let vanilla = f.project("vanilla");
    let vanilla_cache = f.dir("vanilla-cache");
    assert_ok(
        &f.npm(&vanilla, &vanilla_cache, CI).output().unwrap(),
        "vanilla npm ci",
    );
    let vanilla_tree = snapshot_tree(&vanilla.join("node_modules"));
    let expected_requests = tarball_requests(&f.take_requests());
    assert_eq!(expected_requests.len(), f.packages.len());

    let all = f.packages.len();
    for (case, env, failures, by_native, by_pacote) in [
        ("native", NATIVE, 0, Some(all), None),
        ("pacote", PACOTE, 0, None, Some(all)),
        ("native then pacote", NATIVE, 1, None, None),
    ] {
        unavailable.store(failures, Ordering::SeqCst);
        let project = f.project(case);
        let cache = f.dir(&format!("{case}-cache"));
        let store = f.dir(&format!("{case}-store"));
        let out = f
            .hooked(&project, &cache, &store, CI, env)
            .output()
            .unwrap();
        assert_ok(&out, case);
        let log = stderr_str(&out);
        assert!(log.contains("fast-path status=done"), "{case}: {log}");
        assert!(!log.contains("hook fallback"), "{case}: {log}");
        assert_eq!(
            log.contains("native fetch: npm downloads "),
            failures > 0,
            "{case}: {log}"
        );
        for (line, count) in [("native fetch", by_native), ("hook prefetch", by_pacote)] {
            if let Some(count) = count {
                let line = format!("{line}: {count} packages in ");
                assert!(log.contains(&line), "{case}: {log}");
            }
        }
        if failures == 0 {
            assert!(
                log.contains(&format!(
                    "prefetch session: adopted {all} nodes staged early"
                )),
                "{case}: {log}"
            );
        }
        let mut requests = tarball_requests(&f.take_requests());
        assert_eq!(requests.len(), all + failures, "{case}: {requests:?}");
        requests.dedup();
        assert_eq!(requests, expected_requests, "{case}");
        assert_trees_match_npm(&vanilla_tree, &snapshot_tree(&project.join("node_modules")));
        assert_eq!(staging_trees(&project), Vec::<String>::new(), "{case}");
        assert_store_entries_published(&store);
        assert_eq!(store_entry_dirs(&store).len(), all, "{case}");
    }
}

#[test]
fn failed_prefetch_falls_back_to_npm_with_its_error() {
    if !assert_npm_available() {
        return;
    }
    let fast_retries: &[(&str, &str)] = &[
        ("npm_config_fetch_retry_mintimeout", "10"),
        ("npm_config_fetch_retry_maxtimeout", "100"),
    ];
    for (serve, code, prefetch_requests) in [
        (Serve::NotFound, "E404", Some(1)),
        (Serve::Corrupt, "EINTEGRITY", None),
    ] {
        let f = Fixture::new(basic_packages(), &[("beta-pkg", serve)]);
        let vanilla = f.project("vanilla");
        let vanilla_cache = f.dir("vanilla-cache");
        f.seed_cache(&vanilla_cache, &["alpha-pkg", "@demo/tool"]);
        let v = f
            .npm(&vanilla, &vanilla_cache, CI)
            .envs(fast_retries.iter().copied())
            .output()
            .unwrap();
        assert!(
            !v.status.success(),
            "vanilla npm ci should fail with {code}"
        );
        assert!(stderr_str(&v).contains(code), "{}", stderr_str(&v));
        let vanilla_requests = tarball_requests(&f.take_requests());

        for (downloads, env) in [("native", NATIVE), ("pacote", PACOTE)] {
            let case = format!("{code} from {downloads}");
            let project = f.project(downloads);
            let cache = f.dir(&format!("{downloads}-cache"));
            let store = f.dir(&format!("{downloads}-store"));
            f.seed_cache(&cache, &["alpha-pkg", "@demo/tool"]);
            let h = f
                .hooked(&project, &cache, &store, CI, env)
                .envs(fast_retries.iter().copied())
                .output()
                .unwrap();
            let log = stderr_str(&h);
            assert_eq!(h.status.code(), v.status.code(), "{case}: {log}");
            assert!(log.contains("fast-path status=prefetch"), "{case}: {log}");
            assert_eq!(
                log.contains("hook prefetch: "),
                downloads == "pacote",
                "{case}: {log}"
            );
            assert!(
                log.contains(&format!("prefetch failed ({code})")),
                "{case}: {log}"
            );
            assert!(log.contains(code), "{case}: {log}");
            let hooked_requests = tarball_requests(&f.take_requests());
            let beta = f.pkg("beta-pkg").tarball_path();
            assert!(
                hooked_requests.iter().all(|path| *path == beta),
                "{case}: {hooked_requests:?}"
            );
            assert!(
                vanilla_requests.iter().all(|path| *path == beta),
                "{vanilla_requests:?}"
            );
            match prefetch_requests {
                Some(n) => assert_eq!(
                    hooked_requests.len(),
                    vanilla_requests.len() + n,
                    "{case}: requests with the hook vs without"
                ),
                None => assert!(hooked_requests.len() > 1, "{case}: {hooked_requests:?}"),
            }
            assert_eq!(
                project.join("node_modules").exists(),
                vanilla.join("node_modules").exists()
            );
            assert!(
                log.contains("prefetch session: discarded 2 nodes staged early"),
                "{case}: {log}"
            );
            assert_eq!(staging_trees(&project), Vec::<String>::new(), "{case}");
        }
    }
}

#[cfg(unix)]
#[test]
fn an_interrupted_prefetch_removes_its_staging_tree() {
    use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};

    if !assert_npm_available() {
        return;
    }
    for (downloads, env) in [("native", NATIVE), ("pacote", PACOTE)] {
        let released = Arc::new(AtomicBool::new(false));
        let f = Fixture::new(
            basic_packages(),
            &[("beta-pkg", Serve::Held(Arc::clone(&released)))],
        );
        let project = f.project("hooked");
        let cache = f.dir("cache");
        let store = f.dir("store");
        f.seed_cache(&cache, &["alpha-pkg", "@demo/tool"]);
        let mut child = f
            .hooked(&project, &cache, &store, CI, env)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let beta = f.pkg("beta-pkg").tarball_path();
        let start = Instant::now();
        let staged = loop {
            let trees = staging_trees(&project);
            let requested = f.requests.lock().unwrap().contains(&beta);
            if requested
                && let Some(tree) = trees.first()
                && project.join(tree).join("alpha-pkg/package.json").is_file()
            {
                break tree.clone();
            }
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "no staging tree with alpha-pkg: {trees:?}, beta requested: {requested}"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        let status = Command::new("kill")
            .args(["-INT", "--", &format!("-{}", child.id())])
            .status()
            .unwrap();
        assert!(status.success());
        let exit = child.wait().unwrap();
        released.store(true, Ordering::Relaxed);
        assert_eq!(exit.signal(), Some(2), "{downloads}: {exit:?}");
        assert!(!project.join("node_modules").exists());
        let start = Instant::now();
        while project.join(&staged).exists() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "{downloads}: {staged} is still there"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
