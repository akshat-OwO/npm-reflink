use super::*;

struct GitSessionRun {
    pub(super) child: std::process::Child,
    input: Option<std::process::ChildStdin>,
    pub(super) output: std::io::BufReader<std::process::ChildStdout>,
}

impl GitSessionRun {
    fn start(mut cmd: Command) -> Self {
        let mut child = cmd
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let output = std::io::BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            input,
            output,
        }
    }

    fn answer(&mut self) -> serde_json::Value {
        use std::io::BufRead as _;
        let mut line = String::new();
        let read = self.output.read_line(&mut line).unwrap();
        assert!(read > 0, "the run ended without an answer");
        serde_json::from_str(&line).unwrap_or_else(|err| panic!("{err}: {line:?}"))
    }

    fn send(&mut self, line: &str) {
        use std::io::Write as _;
        let input = self.input.as_mut().unwrap();
        input.write_all(line.as_bytes()).unwrap();
        input.write_all(b"\n").unwrap();
        input.flush().unwrap();
    }

    fn end(mut self) {
        use std::io::Read as _;
        drop(self.input.take());
        let mut rest = String::new();
        self.output.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "", "nothing follows the last answer");
        assert!(self.child.wait().unwrap().success());
    }
}

#[test]
fn git_session_continues_one_run_through_keys_and_probe() {
    use npm_reflink_core::git_cache::{GitKey, GitKeyInputs, GitMemo, GitRecord};

    let Some((node, npm_dir)) = detect_active_npm_runtime() else {
        return;
    };
    let tmp = npm_reflink_testing::TempDir::new().unwrap();
    let project = tmp.path().join("project");
    copy_dir_recursive(&fixtures_dir().join("git-dep"), &project);
    if npm_major_version().unwrap_or(0) >= 12 {
        fs::write(project.join(".npmrc"), "allow-git=all\n").unwrap();
    }
    let store = tmp.path().join("store");
    let cache = tmp.path().join("cache");
    let location = "node_modules/my-git-pkg";
    let resolved =
        "git+ssh://git@github.com/example/my-git-pkg.git#0123456789abcdef0123456789abcdef01234567";

    let (tgz, integrity) = build_tgz(&[(
        "package.json",
        br#"{"name":"my-git-pkg","version":"1.0.0"}"#,
        0o644,
    )]);
    write_cacache_blob(&cache, &integrity, &tgz);
    let key = json!({
        "resolved": resolved,
        "npmVersion": "11.0.0",
        "nodeVersion": "v22.0.0",
        "nodeAbi": "127",
        "platform": "darwin",
        "arch": "arm64",
        "ignoreScripts": false,
        "config": {
            "default": {}, "builtin": {}, "global": {}, "user": {}, "env": {},
            "rawEnv": {}, "cli": ["install"],
        },
    });
    let mut recorded: GitKeyInputs = serde_json::from_value(key.clone()).unwrap();
    recorded.source = Some(npm_reflink_core::git_cache::GitSource::Tarball);
    let memo = GitMemo::new(&store);
    let secret = memo.secret_or_create().unwrap();
    let pack_warnings = json!([["gitignore-fallback", "No .npmignore file found"]]);
    let record = GitRecord {
        integrity,
        warnings: serde_json::from_value(pack_warnings.clone()).unwrap(),
    };
    memo.put(&GitKey::new(&recorded, &secret).unwrap(), &record)
        .unwrap();
    let keys = |source: Option<&str>| {
        let mut node = json!({ "key": key, "hosted": true });
        if let Some(source) = source {
            node["source"] = json!(source);
        }
        json!({ "nodes": { location: node } }).to_string()
    };
    let start = || {
        let mut cmd = fast_path_cli_cmd(
            &project,
            &store,
            &cache,
            tmp.path(),
            Some((&node, &npm_dir)),
            &["--git-session", "--", "ci"],
            false,
        );
        cmd.env_remove("NPM_REFLINK_GIT_CACHE");
        GitSessionRun::start(cmd)
    };
    let fallback_reason = |answer: &serde_json::Value| {
        assert_eq!(answer["status"], "fallback", "{answer}");
        answer["reason"].as_str().unwrap().to_owned()
    };

    let mut run = start();
    assert_eq!(run.answer()["status"], "git");
    drop(run.input.take());
    assert_eq!(
        fallback_reason(&run.answer()),
        "git-session: the hook closed the session"
    );
    run.end();

    let mut run = start();
    assert_eq!(run.answer()["status"], "git");
    run.send("not json");
    let reason = fallback_reason(&run.answer());
    assert!(
        reason.starts_with("git-session: invalid keys: "),
        "{reason}"
    );
    run.end();

    let mut run = start();
    assert_eq!(run.answer()["status"], "git");
    run.send(&keys(None));
    assert_eq!(run.answer()["status"], "git_probe");
    run.send(&keys(None));
    assert_eq!(
        fallback_reason(&run.answer()),
        format!("git-key: `{location}` has no probed source")
    );
    run.end();

    let mut run = start();
    assert_eq!(run.answer()["status"], "git");
    run.send(&keys(None));
    assert_eq!(run.answer()["status"], "git_probe");
    run.send(&keys(Some("clone")));
    assert_eq!(
        fallback_reason(&run.answer()),
        format!("git-miss: no Git Memo record for `{location}`")
    );
    run.end();
    assert!(!project.join("node_modules").exists());

    let mut run = start();
    let git = run.answer();
    assert_eq!(git["status"], "git", "{git}");
    assert_eq!(git["gitNodes"][0]["location"], location, "{git}");
    run.send(&keys(None));
    let probe = run.answer();
    assert_eq!(probe["status"], "git_probe", "{probe}");
    assert_eq!(
        probe["gitProbe"],
        json!([{ "location": location, "sources": ["tarball"] }])
    );
    run.send(&keys(Some("tarball")));
    let done = run.answer();
    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(done["added"], 1, "{done}");
    assert_eq!(done["packWarnings"], pack_warnings, "{done}");
    run.end();
    assert_eq!(
        fs::read_to_string(project.join("node_modules/my-git-pkg/package.json")).unwrap(),
        r#"{"name":"my-git-pkg","version":"1.0.0"}"#
    );

    fs::remove_dir_all(project.join("node_modules")).unwrap();
    let cold_store = tmp.path().join("cold-store");
    let start_prefetch = || {
        let mut cmd = fast_path_cli_cmd(
            &project,
            &cold_store,
            &cache,
            tmp.path(),
            Some((&node, &npm_dir)),
            &["--git-session", "--prefetch", "--", "ci"],
            false,
        );
        cmd.env_remove("NPM_REFLINK_GIT_CACHE");
        GitSessionRun::start(cmd)
    };
    let mut run = start_prefetch();
    assert_eq!(run.answer()["status"], "git");
    run.send(&keys(None));
    let prefetch = run.answer();
    assert_eq!(prefetch["status"], "prefetch", "{prefetch}");
    assert_eq!(prefetch["gitPrepare"], json!([{ "location": location }]));
    assert!(prefetch.get("gitProbe").is_none(), "{prefetch}");
    assert!(prefetch.get("prefetch").is_none(), "{prefetch}");
    run.send(&keys(Some("tarball")));
    assert_eq!(
        fallback_reason(&run.answer()),
        format!("git-miss: `{location}` is still missing after preparing it")
    );
    run.end();
    assert!(!project.join("node_modules").exists());

    let mut run = start_prefetch();
    assert_eq!(run.answer()["status"], "git");
    run.send(&keys(None));
    assert_eq!(run.answer()["status"], "prefetch");
    let cold_memo = GitMemo::new(&cold_store);
    let cold_secret = cold_memo.secret_or_create().unwrap();
    cold_memo
        .put(&GitKey::new(&recorded, &cold_secret).unwrap(), &record)
        .unwrap();
    run.send(&keys(Some("tarball")));
    let done = run.answer();
    assert_eq!(done["status"], "done", "{done}");
    run.end();
    assert_eq!(
        fs::read_to_string(project.join("node_modules/my-git-pkg/package.json")).unwrap(),
        r#"{"name":"my-git-pkg","version":"1.0.0"}"#
    );

    fs::remove_dir_all(project.join("node_modules")).unwrap();
    let empty_cache = tmp.path().join("empty-cache");
    let gone_store = tmp.path().join("gone-store");
    let gone_memo = GitMemo::new(&gone_store);
    let gone_secret = gone_memo.secret_or_create().unwrap();
    gone_memo
        .put(&GitKey::new(&recorded, &gone_secret).unwrap(), &record)
        .unwrap();
    let mut cmd = fast_path_cli_cmd(
        &project,
        &gone_store,
        &empty_cache,
        tmp.path(),
        Some((&node, &npm_dir)),
        &["--git-session", "--prefetch", "--", "ci"],
        false,
    );
    cmd.env_remove("NPM_REFLINK_GIT_CACHE");
    let mut run = GitSessionRun::start(cmd);
    assert_eq!(run.answer()["status"], "git");
    run.send(&keys(Some("tarball")));
    let prefetch = run.answer();
    assert_eq!(prefetch["status"], "prefetch", "{prefetch}");
    assert_eq!(prefetch["gitPrepare"], json!([{ "location": location }]));
    drop(run.input.take());
    assert_eq!(
        fallback_reason(&run.answer()),
        "git-session: the hook closed the session"
    );
    run.end();
}
