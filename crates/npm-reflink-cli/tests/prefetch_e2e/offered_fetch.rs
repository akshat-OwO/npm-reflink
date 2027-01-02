use super::*;

pub(super) fn runs_of_the_binary(log: &str) -> u64 {
    log.lines()
        .filter_map(|line| line.strip_prefix("[npm-reflink] counters "))
        .map(|counters| serde_json::from_str::<serde_json::Value>(counters).unwrap())
        .find(|counters| counters["source"] == "hook")
        .unwrap()["spawn_fast_path"]
        .as_u64()
        .unwrap()
}

#[test]
fn only_an_install_that_can_download_natively_runs_the_binary_again() {
    if !assert_npm_available() {
        return;
    }
    let f = Fixture::new(basic_packages(), &[]);
    let cache = f.dir("cache");
    let store = f.dir("store");
    let count = |case: &str, cache: &Path, store: &Path, env: &[(&str, &str)]| {
        let mut env = env.to_vec();
        env.push(("NPM_REFLINK_COUNTERS", "1"));
        let project = f.project(case);
        let out = f.hooked(&project, cache, store, CI, &env).output().unwrap();
        assert_ok(&out, case);
        let log = stderr_str(&out);
        assert!(log.contains("fast-path status=done"), "{case}: {log}");
        (runs_of_the_binary(&log), log)
    };
    let (first, log) = count("first-in-home", &cache, &store, NATIVE);
    assert_eq!(first, 1, "{log}");
    assert!(log.contains("native fetch: "), "{log}");
    let (cold, log) = count("cold", &f.dir("cold-cache"), &f.dir("cold-store"), NATIVE);
    assert_eq!(cold, 2, "{log}");
    assert!(log.contains("native fetch: "), "{log}");
    let (warm, log) = count("warm", &cache, &store, NATIVE);
    assert_eq!(warm, 1, "{log}");

    let unmodelled = ("npm_config_strict_ssl", "false");
    let [with_npm, declined] = [("off", PACOTE), ("declined", NATIVE)].map(|(case, env)| {
        let mut env = env.to_vec();
        env.push(unmodelled);
        let cache = f.dir(&format!("{case}-cache"));
        let store = f.dir(&format!("{case}-store"));
        count(case, &cache, &store, &env)
    });
    assert!(
        declined.1.contains("native fetch: npm downloads "),
        "{}",
        declined.1
    );
    assert_eq!(declined.0, with_npm.0, "{}", declined.1);
}

#[test]
fn a_run_that_offers_to_download_leaves_only_store_entries() {
    let Some((node, npm_dir)) = detect_active_npm_runtime() else {
        return;
    };
    let f = Fixture::new(basic_packages(), &[]);
    let project = f.project("offered");
    let cache = f.dir("cache");
    let store = f.dir("store");
    f.seed_cache(&cache, &["alpha-pkg"]);
    let before = snapshot_tree(&project);
    let scratch = f.dir("scratch");
    let version = Command::new(&node).arg("--version").output().unwrap();
    let version = String::from_utf8(version.stdout).unwrap().trim().to_owned();
    let run = |args: &[&str]| {
        let mut all = vec!["--command", "ci", "--node-version", &version];
        all.extend(args);
        let runtime = Some((node.as_path(), npm_dir.as_path()));
        let out = run_fast_path_cli(&project, &store, &cache, &scratch, runtime, &all, true);
        assert_ok(&out, "fast-path");
        let answer: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        (answer, stderr_str(&out))
    };
    let (answer, log) = run(&["--prefetch", "--offer-native-fetch"]);
    assert_eq!(answer["status"], "prefetch", "{answer}");
    assert_eq!(answer["fetchesNatively"], true, "{log}");
    assert_eq!(answer["prefetch"].as_array().unwrap().len(), 2);
    assert_eq!(snapshot_tree(&project), before);
    assert_eq!(f.take_requests(), Vec::<String>::new());
    let left: Vec<_> = snapshot_tree(&store)
        .into_keys()
        .filter(|path| path.contains(".tmp") || path.contains("trash/"))
        .collect();
    assert_eq!(left, Vec::<String>::new());

    let (plain, _) = run(&["--prefetch"]);
    assert!(plain.get("fetchesNatively").is_none(), "{plain}");
}
