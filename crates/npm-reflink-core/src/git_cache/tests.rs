use std::{sync::Barrier, thread};

use npm_reflink_testing::TempDir;
use serde_json::json;

use super::*;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn secret() -> KeySecret {
    KeySecret([7; SECRET_LEN])
}

fn config() -> Value {
    json!({
        "default": {
            "registry": ["string", "https://registry.npmjs.org/"],
            "cache": ["string", "/home/u/.npm"],
            "progress": ["boolean", true],
        },
        "builtin": {},
        "global": {"save-exact": ["boolean", true]},
        "user": {
            "@fixture:registry": ["string", "https://one.example/"],
            "//one.example/:_authToken": ["string", "tok-secret-value"],
        },
        "env": {
            "legacy-peer-deps": ["boolean", true],
            "local-prefix": ["string", "/work/tree-a"],
        },
        "rawEnv": {
            "npm_config_legacy_peer_deps": "true",
            "npm_config_local_prefix": "/work/tree-a",
        },
        "cli": ["install", "--force", "--cache=/home/u/.npm", "--prefer-offline=false"],
    })
}

fn inputs() -> GitKeyInputs {
    GitKeyInputs {
        resolved: format!("git+ssh://git@github.com/o/r.git#{SHA}"),
        source: Some(GitSource::Clone),
        toolchain: Toolchain {
            npm_version: "11.6.2".to_owned(),
            node_version: "v22.11.0".to_owned(),
            node_abi: "127".to_owned(),
            platform: "darwin".to_owned(),
            arch: "arm64".to_owned(),
            libc: None,
            node_env: None,
        },
        ignore_scripts: false,
        config: Some(config()),
    }
}

fn key(inputs: &GitKeyInputs) -> String {
    GitKey::new(inputs, &secret()).unwrap().render().to_owned()
}

#[test]
fn every_input_changes_the_key() {
    let base = key(&inputs());
    let mut variants: Vec<(&str, String)> = Vec::new();
    let mut push = |name, edit: &dyn Fn(&mut GitKeyInputs)| {
        let mut changed = inputs();
        edit(&mut changed);
        variants.push((name, key(&changed)));
    };
    push("resolved", &|i| {
        i.resolved = format!("git+ssh://git@github.com/o/other.git#{SHA}")
    });
    push("subdir", &|i| i.resolved.push_str("::path:pkg"));
    push("source", &|i| i.source = Some(GitSource::Tarball));
    push("npm", &|i| i.toolchain.npm_version = "11.6.3".to_owned());
    push("node major", &|i| {
        i.toolchain.node_version = "v24.0.0".to_owned()
    });
    push("abi", &|i| i.toolchain.node_abi = "131".to_owned());
    push("platform", &|i| i.toolchain.platform = "linux".to_owned());
    push("arch", &|i| i.toolchain.arch = "x64".to_owned());
    push("libc", &|i| i.toolchain.libc = Some("musl".to_owned()));
    push("NODE_ENV", &|i| {
        i.toolchain.node_env = Some("production".to_owned())
    });
    push("ignore-scripts", &|i| i.ignore_scripts = true);
    for (name, edit) in [
        (
            "default",
            (|c: &mut Value| c["default"]["registry"] = json!(["string", "https://r.example/"]))
                as fn(&mut Value),
        ),
        ("default cache", |c| {
            c["default"]["cache"] = json!(["string", "/elsewhere"])
        }),
        ("default progress", |c| {
            c["default"]["progress"] = json!(["boolean", false])
        }),
        ("builtin", |c| {
            c["builtin"]["save-exact"] = json!(["boolean", true])
        }),
        ("global", |c| {
            c["global"]["save-exact"] = json!(["boolean", false])
        }),
        ("user scope registry", |c| {
            c["user"]["@fixture:registry"] = json!(["string", "https://two.example/"])
        }),
        ("user token", |c| {
            c["user"]["//one.example/:_authToken"] = json!(["string", "tok-other-value"])
        }),
        ("user undefined", |c| {
            c["user"]["@other:registry"] = json!(["undefined"])
        }),
        ("user null", |c| {
            c["user"]["@other:registry"] = json!(["null"])
        }),
        ("user string undefined", |c| {
            c["user"]["@other:registry"] = json!(["string", "undefined"])
        }),
        ("user string null", |c| {
            c["user"]["@other:registry"] = json!(["string", "null"])
        }),
        ("user agent", |c| {
            c["user"]["user-agent"] = json!(["string", "custom/1"])
        }),
        ("user nested undefined", |c| {
            c["user"]["section"] = json!(["object", {"key": ["undefined"]}])
        }),
        ("user nested empty", |c| {
            c["user"]["section"] = json!(["object", {}])
        }),
        ("env", |c| {
            c["env"]["legacy-peer-deps"] = json!(["boolean", false])
        }),
        ("env loglevel", |c| {
            c["env"]["loglevel"] = json!(["string", "silly"])
        }),
        ("raw env value", |c| {
            c["rawEnv"]["npm_config_legacy_peer_deps"] = json!("1")
        }),
        ("raw env empty", |c| {
            c["rawEnv"]["npm_config_progress"] = json!("")
        }),
        ("cli", |c| c["cli"][1] = json!("--no-force")),
        ("cli cache", |c| c["cli"][2] = json!("--cache=/elsewhere")),
        ("cli added", |c| {
            c["cli"].as_array_mut().unwrap().push(json!("--omit=dev"))
        }),
        ("layer swap", |c| {
            let user = c["user"].take();
            c["user"] = c["global"].take();
            c["global"] = user;
        }),
    ] {
        let mut changed = inputs();
        edit(changed.config.as_mut().unwrap());
        variants.push((name, key(&changed)));
    }
    let mut seen = BTreeMap::new();
    seen.insert(base, "base");
    for (name, key) in variants {
        if let Some(previous) = seen.insert(key, name) {
            panic!("{name} keys like {previous}");
        }
    }
}

#[test]
fn config_reaches_the_key_only_as_a_keyed_digest() {
    let rendered = key(&inputs());
    for leak in [
        "tok-secret-value",
        "one.example",
        "fixture",
        "legacy",
        "force",
    ] {
        assert!(!rendered.contains(leak), "{leak} in {rendered}");
    }
    let other = KeySecret([8; SECRET_LEN]);
    assert_ne!(
        GitKey::new(&inputs(), &other).unwrap().render(),
        rendered.as_str()
    );
}

#[test]
fn resolved_must_be_a_git_url_pinned_to_one_full_sha() {
    let sha256 = "c".repeat(64);
    for ok in [
        format!("git+ssh://git@github.com/o/r.git#{SHA}"),
        format!("git+https://github.com/o/r.git#{SHA}"),
        format!("git+file:///tmp/r.git#{SHA}"),
        format!("git://example.com/r.git#{SHA}::path:pkg"),
        format!("git+ssh://git@example.com:o/r.git#{sha256}"),
    ] {
        assert_eq!(normalize_git_resolved(&ok).as_deref(), Ok(ok.as_str()));
    }
    for (bad, why) in [
        (
            "git+ssh://git@github.com/o/r.git".to_owned(),
            GitKeyError::NotPinned,
        ),
        (
            "git+ssh://git@github.com/o/r.git#main".to_owned(),
            GitKeyError::NotPinned,
        ),
        (
            format!("git+ssh://h/r.git#{}", &SHA[..12]),
            GitKeyError::NotPinned,
        ),
        (
            format!("git+ssh://h/r.git#{}", SHA.to_uppercase()),
            GitKeyError::NotPinned,
        ),
        (
            "git+ssh://h/r.git#semver:^1.0.0".to_owned(),
            GitKeyError::NotPinned,
        ),
        (
            format!("git+ssh://h/r.git#{SHA}::{SHA}"),
            GitKeyError::NotPinned,
        ),
        (
            "git+ssh://h/r.git#path:pkg".to_owned(),
            GitKeyError::NotPinned,
        ),
        (
            format!("https://registry.npmjs.org/a/-/a-1.tgz#{SHA}"),
            GitKeyError::NotGitUrl,
        ),
        (format!("github:o/r#{SHA}"), GitKeyError::NotGitUrl),
        (format!("git+://h/r.git#{SHA}"), GitKeyError::NotGitUrl),
    ] {
        assert_eq!(normalize_git_resolved(&bad), Err(why), "{bad}");
    }
}

#[test]
fn credentials_are_dropped_from_resolved() {
    for (raw, normalized) in [
        (
            format!("git+https://ghp_token@github.com/o/r.git#{SHA}"),
            format!("git+https://github.com/o/r.git#{SHA}"),
        ),
        (
            format!("git+https://user:pass@example.com/o/r.git#{SHA}"),
            format!("git+https://example.com/o/r.git#{SHA}"),
        ),
        (
            format!("git+ssh://git:pass@example.com/o/r.git#{SHA}"),
            format!("git+ssh://git@example.com/o/r.git#{SHA}"),
        ),
        (
            format!("git+ssh://git@example.com:o/r@x.git#{SHA}"),
            format!("git+ssh://git@example.com:o/r@x.git#{SHA}"),
        ),
    ] {
        assert_eq!(normalize_git_resolved(&raw).unwrap(), normalized);
    }
    let mut with_token = inputs();
    with_token.resolved = format!("git+https://ghp_token@github.com/o/r.git#{SHA}");
    let mut without = inputs();
    without.resolved = format!("git+https://github.com/o/r.git#{SHA}");
    assert_eq!(key(&with_token), key(&without));
}

#[test]
fn secret_is_created_once_and_private() {
    let dir = npm_reflink_testing::TempDir::new().unwrap();
    let memo = GitMemo::new(dir.path());
    assert_eq!(memo.secret().unwrap(), None);
    let created = memo.secret_or_create().unwrap();
    assert_ne!(created, KeySecret([0; SECRET_LEN]));
    assert_eq!(memo.secret_or_create().unwrap(), created);
    assert_eq!(memo.secret().unwrap(), Some(created.clone()));
    assert_eq!(format!("{created:?}"), "KeySecret(..)");
    let path = dir.path().join("v2/git").join(SECRET_FILE_NAME);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let leftovers: Vec<_> = fs::read_dir(dir.path().join("v2/git"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(leftovers, [SECRET_FILE_NAME]);

    let other_dir = npm_reflink_testing::TempDir::new().unwrap();
    let other = GitMemo::new(other_dir.path());
    assert_ne!(other.secret_or_create().unwrap(), created);

    fs::write(&path, b"short").unwrap();
    assert_eq!(
        memo.secret().unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn records_from_0_6_0_are_reused_and_new_ones_stay_readable_there() {
    assert!(key(&inputs()).ends_with(r#""v":5}"#));
    let integrity = Integrity::from_sha512_bytes([9; 64]);
    let old = GitRecord {
        integrity,
        warnings: Vec::new(),
    };
    assert_eq!(GitRecord::parse(&integrity.to_sri()), Some(old));

    let warning = ["gitignore-fallback", "No .npmignore file found"].map(str::to_owned);
    let new = GitRecord {
        integrity,
        warnings: vec![warning.to_vec()],
    };
    let rendered = new.render().unwrap();
    assert_eq!(Integrity::parse(&rendered).unwrap(), integrity);
    assert_eq!(GitRecord::parse(&rendered), Some(new));
}

#[test]
fn secrets_created_at_the_same_time_are_one_secret() {
    for _ in 0..20 {
        let store = TempDir::new().unwrap();
        let start = Barrier::new(8);
        let created: Vec<KeySecret> = thread::scope(|scope| {
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        GitMemo::new(store.path()).secret_or_create().unwrap()
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect()
        });
        let kept = GitMemo::new(store.path()).secret().unwrap().unwrap();
        assert!(created.iter().all(|secret| *secret == kept));
    }
}
