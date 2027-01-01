use super::*;

const DEFINITIONS: &str = r"const definitions = {
  only: new Definition('only', {
    default: null,
    deprecated: `
      Use \`--omit=dev\` to omit dev
      dependencies.
        Twice.
    `,
    flatten,
  }),
  dev: new Definition('dev', {
    deprecated: 'Please use --include=dev instead.',
  }),
  key: new Definition('key', {
    deprecated: `Use ${other}.`,
  }),
  cert: new Definition('cert', {
    deprecated: reason,
  }),
  registry: new Definition('registry', {
    description: 'dev',
  }),
  fresh: new Definition('fresh', {
    deprecated: 'Gone soon.',
  }),
}
";

const LOADER: &str = r"
  this.deprecated[key] = def.deprecated.trim().replace(/\n +/, '\n')
  log.warn('config', key, this.deprecated[key])
";

const ONLY: &str = "Use `--omit=dev` to omit dev\ndependencies.\n        Twice.";

#[test]
fn a_warning_is_read_as_npm_logs_it_or_not_at_all() {
    let text = |text: &str| Some(DeprecationText::Text(text.to_owned()));
    for (key, expected) in [
        ("only", text(ONLY)),
        ("dev", text("Please use --include=dev instead.")),
        ("key", Some(DeprecationText::Unreadable)),
        ("cert", Some(DeprecationText::Unreadable)),
        ("registry", Some(DeprecationText::None)),
        ("unknown", None),
    ] {
        let as_npm_10_0 = DEFINITIONS.replace("new Definition(", "define(");
        for source in [DEFINITIONS, &as_npm_10_0] {
            let definitions = definitions_by_key(source);
            let read = definitions.get(key).map(|found| deprecation_text(found));
            assert_eq!(read, expected, "{key}");
        }
    }
}

struct Npm {
    dir: npm_reflink_testing::TempDir,
}

impl Npm {
    fn new(definitions: &str, loader: &str) -> Self {
        let dir = npm_reflink_testing::TempDir::new().unwrap();
        let config = dir.path().join("node_modules/@npmcli/config/lib");
        fs::create_dir_all(config.join("definitions")).unwrap();
        fs::write(config.join("definitions/definitions.js"), definitions).unwrap();
        fs::write(config.join("index.js"), loader).unwrap();
        Self { dir }
    }

    fn warnings(
        &self,
        version: &str,
        [global, user, project]: [&str; 3],
        env: &[(&str, &str)],
        flag: Option<&str>,
    ) -> Result<Vec<(String, String)>, IneligibleReason> {
        let env = env
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        let mut config = NpmConfig::from_sources(
            Some(global),
            Some(user),
            Some(project),
            &env,
            test_platform(),
        )
        .with_npm_version(version);
        config.npm_dir = Some(self.dir.path().to_path_buf());
        let mut cli = ConfigLayer::default();
        if let Some(flag) = flag {
            cli.note_raw_key(flag);
        }
        let warnings = deprecated_config_warnings(&config, &cli)?;
        assert!(warnings.iter().all(|warning| warning.deprecated));
        Ok(warnings
            .into_iter()
            .map(|warning| (warning.source, warning.key))
            .collect())
    }
}

#[test]
fn every_source_is_warned_about_in_the_order_npm_loads_it() {
    let npm = Npm::new(DEFINITIONS, LOADER);
    let files = ["only=prod\n", "dev=true\n${NAME}=prod\n", "only=prod\n"];
    let env = [("npm_config_ONLY", "prod"), ("NAME", "only")];
    let named = |source: &str, key: &str| (source.to_owned(), key.to_owned());
    for version in ["10.9.11", "11.21.3", "12.2.3"] {
        assert_eq!(
            npm.warnings(version, files, &env, Some("dev")).unwrap(),
            [
                named("cli", "dev"),
                named("env", "only"),
                named("project", "only"),
                named("user", "dev"),
                named("user", "only"),
                named("global", "only"),
            ],
            "npm {version}"
        );
    }
}

#[test]
fn a_newer_npm_is_asked_about_every_setting() {
    let npm = Npm::new(DEFINITIONS, LOADER);
    let files = ["", "", "fresh=1\n"];
    let fresh = ("project".to_owned(), "fresh".to_owned());
    for (version, warns) in [("12.2.3", false), ("12.2.4", true), ("13.0.0", true)] {
        let warnings = npm.warnings(version, files, &[], None).unwrap();
        assert_eq!(warnings.contains(&fresh), warns, "npm {version}");
    }
}

#[test]
fn definitions_written_another_way_keep_their_own_warnings() {
    let double_quoted = DEFINITIONS
        .replace("new Definition('only'", "new Definition(\"only\"")
        .replace("new Definition('fresh'", "new Definition(\"fresh\"");
    let npm = Npm::new(&double_quoted, LOADER);
    let only = ("project".to_owned(), "only".to_owned());
    let files = ["", "", "registry=https://registry.npmjs.org/\nonly=prod\n"];
    assert_eq!(npm.warnings("13.0.0", files, &[], None).unwrap(), [only]);

    let computed = DEFINITIONS.replace("new Definition('only'", "new Definition(name('only')");
    let npm = Npm::new(&computed, LOADER);
    for version in ["12.2.3", "13.0.0"] {
        let refused = npm.warnings(version, files, &[], None);
        assert!(refused.is_err(), "npm {version}: {refused:?}");
        let files = [
            "",
            "",
            "registry=https://registry.npmjs.org/\nshrinkwrap=true\n",
        ];
        let warnings = npm.warnings(version, files, &[], None);
        assert_eq!(warnings.unwrap(), [], "npm {version}");
    }
}

#[test]
fn a_warning_that_cannot_be_read_leaves_the_install_to_npm() {
    let moved = "module.exports = require('./moved.js')";
    let only = ["", "", "only=prod\n"];
    for (definitions, loader, version, files) in [
        (DEFINITIONS, "log.warn(key)", "12.2.3", only),
        (moved, LOADER, "12.2.3", only),
        (moved, LOADER, "13.0.0", only),
        (DEFINITIONS, LOADER, "13.0.0", ["", "", "key=text\n"]),
    ] {
        let refused = Npm::new(definitions, loader).warnings(version, files, &[], None);
        assert!(
            matches!(
                refused,
                Err(IneligibleReason::UnsupportedConfigOption { .. })
            ),
            "{version} {files:?}: {refused:?}"
        );
    }
    let plain = ["", "", "registry=https://registry.npmjs.org/\nfund=false\n"];
    for version in ["12.2.3", "13.0.0"] {
        let warnings = Npm::new(moved, LOADER).warnings(version, plain, &[], None);
        assert_eq!(warnings.unwrap(), [], "npm {version}");
    }
}
