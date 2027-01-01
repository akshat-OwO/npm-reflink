use super::*;

const LIST_DEPRECATED: &str = "const { definitions } = \
    require(process.argv[1] + '/node_modules/@npmcli/config/lib/definitions'); \
    console.log(Object.keys(definitions).filter((key) => definitions[key].deprecated).join('\\n'))";

const LAYOUTS_LEFT_TO_NPM: [&str; 2] = ["global-style", "legacy-bundling"];

fn deprecated_settings() -> Vec<String> {
    let (_, npm_dir) = detect_active_npm_runtime().unwrap();
    let out = Command::new("node")
        .args(["-e", LIST_DEPRECATED])
        .arg(npm_dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr_str(&out));
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|key| !LAYOUTS_LEFT_TO_NPM.contains(key))
        .map(|key| {
            let value = match key {
                "also" => "dev",
                "only" => "prod",
                "cache-max" | "cache-min" => "1",
                "init.author.url" => "https://example.com",
                "init.version" => "1.2.3",
                "cert" | "key" | "init.author.email" | "init.author.name" | "init.license"
                | "init.module" => "text",
                _ => "true",
            };
            format!("{key}={value}\n")
        })
        .collect()
}

fn lab_with(install: &str) -> Lab {
    Lab::new(
        &[(package("dep", json!({ "install": install })), false)],
        json!({}),
    )
}

impl Lab {
    fn add_settings(&self, project: &str, user: &str, global: &str) {
        let npmrc = self.project.path().join(".npmrc");
        let registry = fs::read_to_string(&npmrc).unwrap();
        fs::write(npmrc, registry + project).unwrap();
        fs::write(self.scratch.path().join("empty.npmrc"), user).unwrap();
        fs::write(self.scratch.path().join("empty-global.npmrc"), global).unwrap();
    }
}

fn config_warnings(ended: &Ended) -> usize {
    ended.stderr.matches("npm warn config ").count()
}

#[test]
fn deprecated_settings_of_every_source_warn_as_with_npm() {
    if skip("deprecated_settings_of_every_source_warn_as_with_npm") {
        return;
    }
    let lab = lab_with("true");
    let settings = deprecated_settings();
    assert!(settings.len() > 10, "{settings:?}");
    lab.add_settings(
        &format!("unknown-project=1\n{}", settings.concat()),
        "init.license=MIT\nunknown-user=1\n${NAME}=prod\n",
        "production=true\n",
    );
    let env = [
        ("NAME", "only"),
        ("npm_config_unknown_env", "1"),
        ("npm_config_production", "true"),
        ("npm_config_also", "dev"),
        ("npm_config_cache_max", ""),
    ];
    let args = ["--ignore-scripts"];
    let vanilla = lab.install(lab.vanilla(), &args, &env);
    assert!(
        config_warnings(&vanilla) >= settings.len() + 5,
        "{}",
        vanilla.stderr
    );
    let hooked = lab.install(lab.hooked(), &args, &env);
    assert!(
        hooked.debug.contains("fast-path status=done"),
        "{}",
        hooked.debug
    );
    assert_eq!(hooked.stderr, vanilla.stderr, "{}", hooked.debug);
    assert_eq!(hooked.stdout, vanilla.stdout, "{}", hooked.debug);

    let quiet = ["--ignore-scripts", "--loglevel=error"];
    let hooked = lab.install(lab.hooked(), &quiet, &env);
    assert_eq!(hooked.stderr, "", "{}", hooked.debug);
}

#[test]
fn a_deprecated_setting_keeps_native_scripts_and_warns_once() {
    if skip("a_deprecated_setting_keeps_native_scripts_and_warns_once") {
        return;
    }
    for (install, code) in [("true", 0), ("echo broken >&2; exit 3", 3)] {
        let lab = lab_with(install);
        lab.add_settings("production=true\n", "", "");
        let ended = lab.assert_native_parity(&[], &[]);
        assert_eq!(ended.code, Some(code), "{}", ended.debug);
        assert_eq!(config_warnings(&ended), 1, "{}", ended.debug);
    }
}
