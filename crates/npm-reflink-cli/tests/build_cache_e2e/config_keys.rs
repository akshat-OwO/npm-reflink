use super::*;

#[test]
fn build_cache_config_loaded_before_npm_matches_npm_load() {
    let Some((_, npm_dir)) = detect_active_npm_runtime() else {
        return;
    };
    let tmp = TempDir::new().unwrap();
    let hook = write_isolated_hook(&tmp.path().join("home"));
    let script = tmp.path().join("keys.cjs");
    fs::write(&script, CONFIG_KEYS_JS).unwrap();
    let scenarios: &[ConfigScenario] = &[
        ("defaults", &["ci"], &[], &[]),
        (
            "flags",
            &[
                "ci",
                "--foreground-scripts",
                "--loglevel=warn",
                "--omit=dev",
                "--fetch-retries=7",
                "--scope=fixture",
            ],
            &[],
            &[],
        ),
        (
            "env",
            &["install", "--include=dev", "--omit=optional"],
            &[
                ("npm_config_fetch_retries", "5"),
                ("NPM_CONFIG_PROGRESS", "false"),
                ("npm_config_empty", ""),
                ("npm_config_not_a_definition", "x"),
                ("NODE_ENV", "production"),
            ],
            &[],
        ),
        (
            "npmrc",
            &["ci"],
            &[("FIXTURE_TOKEN", "token-value")],
            &[
                (
                    "project/.npmrc",
                    "scope=fixture\n@fixture:registry=https://registry.example/\n\
                     //registry.example/:_authToken=${FIXTURE_TOKEN}\nsave-exact=true\n\
                     quoted=\"a value\"\nbefore=2020-01-01\n",
                ),
                ("user.npmrc", "scope=other\nprogress=false\nunicode=false\n"),
                ("global.npmrc", "audit=false\ncolor=false\n"),
            ],
        ),
    ];
    for (name, args, vars, files) in scenarios {
        let root = tmp.path().join(name);
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        fs::write(
            project.join("package.json"),
            r#"{"name":"p","version":"1.0.0"}"#,
        )
        .unwrap();
        for file in ["user.npmrc", "global.npmrc"] {
            fs::write(root.join(file), "").unwrap();
        }
        for (rel, content) in *files {
            fs::write(root.join(rel), content).unwrap();
        }
        let run = |mode: &str| {
            let mut cmd = isolated_npm_cmd(&project, &root, &root.join("cache"));
            cmd.env("HOME", &root)
                .env("npm_config_userconfig", root.join("user.npmrc"))
                .env("npm_config_globalconfig", root.join("global.npmrc"));
            for (key, value) in *vars {
                cmd.env(key, value);
            }
            let mut node = Command::new("node");
            node.arg(&script)
                .arg(&hook)
                .arg(&npm_dir)
                .arg(mode)
                .arg("--")
                .args(*args)
                .current_dir(&project);
            for (key, value) in cmd.get_envs() {
                match value {
                    Some(value) => node.env(key, value),
                    None => node.env_remove(key),
                };
            }
            let out = node.output().unwrap();
            assert_ok(&out, &format!("{name} ({mode})"));
            serde_json::from_slice::<Value>(&out.stdout).unwrap()
        };
        let npm = run("npm");
        let hook_first = run("both");
        let alone = run("hook");
        assert!(npm["npm"]["config"].is_object(), "{name}: {npm}");
        assert_eq!(
            alone["hook"], npm["npm"],
            "{name}: hook alone vs npm.load()"
        );
        assert_eq!(
            hook_first["hook"], npm["npm"],
            "{name}: hook before npm.load() vs npm.load()"
        );
        assert_eq!(
            hook_first["npm"], npm["npm"],
            "{name}: npm.load() after the hook vs npm.load()"
        );
    }
}

type ConfigScenario<'a> = (
    &'a str,
    &'a [&'a str],
    &'a [(&'a str, &'a str)],
    &'a [(&'a str, &'a str)],
);

const CONFIG_KEYS_JS: &str = r#"'use strict';
const path = require('node:path');
const [hookPath, npmDir, mode] = process.argv.slice(2, 5);
const npmArgs = process.argv.slice(process.argv.indexOf('--') + 1);
process.argv = [process.execPath, path.join(npmDir, 'bin/npm-cli.js'), ...npmArgs];
const hook = require(hookPath);
const npmVersion = require(path.join(npmDir, 'package.json')).version;
const configDir = path.dirname(require.resolve('@npmcli/config', { paths: [npmDir] }));
const parser = {
  parseField: require(path.join(configDir, 'parse-field.js')),
  envReplace: require(path.join(configDir, 'env-replace.js')),
};
const fetcher = {
  resolved: 'git+ssh://git@github.com/o/r.git#0123456789abcdef0123456789abcdef01234567',
  npmInstallCmd: ['install', '--force'],
  npmCliConfig: ['--cache=/fixture-cache', '--prefer-offline=false'],
};
const inputs = (config, flat, env, where) => ({
  config: hook.buildCacheConfig(config, env),
  toolchain: hook.keyToolchain(npmVersion, env),
  where,
  umask: flat.umask,
  cache: flat.cache,
  git: hook.gitChildConfig({ config, ...parser }, fetcher, env),
});
const viaHook = async () => {
  const loaded = await hook.loadNpmConfig({ path, npmDir, npmVersion, command: npmArgs[0] });
  const { config } = loaded.captured;
  return inputs(config, loaded.flat, loaded.env, config.localPrefix);
};
const viaNpm = async () => {
  const Npm = require(path.join(npmDir, 'lib/npm.js'));
  const npm = new Npm();
  await npm.load();
  return inputs(npm.config, npm.flatOptions, process.env, npm.prefix);
};
(async () => {
  const out = {};
  if (mode !== 'npm') {
    out.hook = JSON.parse(hook.canonicalJson(await viaHook()));
  }
  if (mode !== 'hook') {
    out.npm = JSON.parse(hook.canonicalJson(await viaNpm()));
  }
  process.stdout.write(JSON.stringify(out));
  process.exit(0);
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
"#;
