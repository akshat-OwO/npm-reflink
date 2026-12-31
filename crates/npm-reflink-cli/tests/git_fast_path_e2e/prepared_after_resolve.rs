use super::*;

const DONE: &str = "post-resolve fast-path: status=done";
const ONE_PREPARED: &str = ", 1 Git prepared, 0 probed in ";
const FAIL: (&str, &str) = ("GIT_PREP_FAIL", "1");

struct EnvTool {
    f: Fixture,
    spec: String,
}

impl EnvTool {
    fn new() -> Self {
        let f = Fixture::with_deprecated_package();
        let spec = bare_git_dependency(
            &f.tmp.path().join("env-repos"),
            "env-tool",
            &[
                (
                    "package.json",
                    r#"{"name":"env-tool","version":"1.0.0","scripts":{"prepare":"node build.js"}}"#,
                ),
                (
                    "build.js",
                    "const fs = require('fs');\n\
                     const { GIT_PREP_MARKER, GIT_PREP_FAIL, npm_config_save } = process.env;\n\
                     fs.appendFileSync(GIT_PREP_MARKER, 'prepare\\n');\n\
                     if (GIT_PREP_FAIL) process.exit(1);\n\
                     fs.writeFileSync('seen.txt', `save=${npm_config_save}\\n`);\n",
                ),
                (".gitignore", "node_modules\n"),
            ],
        );
        Self { f, spec }
    }

    fn manifest(&self, section: Option<&str>) -> String {
        let mut manifest = json!({
            "name": "prepared-after-resolve",
            "version": "1.0.0",
            "scripts": { "postinstall": "node -p 1" },
            "dependencies": { "reg-dep": "^1.0.0" },
        });
        if let Some(section) = section {
            manifest[section]["env-tool"] = json!(self.spec);
        }
        format!("{manifest:#}\n")
    }
}

fn seen_by_prepare(project: &Path) -> String {
    fs::read_to_string(project.join("node_modules/env-tool/seen.txt")).unwrap()
}

fn npm_error_code(out: &Output) -> Option<String> {
    stderr_str(out)
        .lines()
        .find(|line| line.starts_with("npm error code "))
        .map(str::to_owned)
}

#[test]
fn a_dependency_without_a_record_is_prepared_after_npm_resolves_and_no_save_has_its_own_record() {
    if skip() {
        return;
    }
    let tool = EnvTool::new();
    let (without, with) = (tool.manifest(None), tool.manifest(Some("dependencies")));
    let no_save = &["--no-save"];
    for (label, manifests, flags, prepared, seen) in [
        (
            "added",
            &[without.as_str(), &with][..],
            &[][..],
            true,
            "save=undefined\n",
        ),
        ("no-save", &[&with], no_save, true, "save=\n"),
        ("no-save-again", &[&with], no_save, false, "save=\n"),
    ] {
        let installed = install_both(&tool.f, label, manifests, PRIVATE, flags);
        let log = &installed.log;
        assert!(log.contains(DONE), "{label}: {log}");
        assert_eq!(log.contains(ONE_PREPARED), prepared, "{label}: {log}");
        assert_eq!(count(log, "hook git miss"), 0, "{label}: {log}");
        assert!(installed.npm_prepared > 0, "{label}: {log}");
        let expected = if prepared { installed.npm_prepared } else { 0 };
        assert_eq!(installed.prepared, expected, "{label}: {log}");
        assert_eq!(seen_by_prepare(&installed.vanilla), seen, "{label}");
        assert_eq!(seen_by_prepare(&installed.hooked), seen, "{label}: {log}");
        if let Some(packed) = log.find("npm warn gitignore-fallback") {
            let deprecated = log.rfind("npm warn deprecated");
            assert!(
                deprecated.is_none_or(|deprecated| deprecated < packed),
                "npm packs a clone after it unpacked the registry's packages: {label}: {log}"
            );
        }
    }
    assert_eq!(git_record_count(&tool.f.store), 2);
}

#[test]
fn a_preparation_that_fails_after_npm_resolves_fails_as_npm_does() {
    if skip() {
        return;
    }
    let tool = EnvTool::new();
    let f = &tool.f;
    for (label, section) in [
        ("required", "dependencies"),
        ("optional", "optionalDependencies"),
    ] {
        let install = |project: &Path, hooked: bool, env: &[(&str, &str)]| {
            let before = f.prepare_runs();
            let mut cmd = if hooked {
                f.hooked_args_cmd(project, PRIVATE, env, &["install"])
            } else {
                f.vanilla_cmd(project, &["install"])
            };
            let out = cmd.envs(env.iter().copied()).output().unwrap();
            (out, f.prepare_runs() - before)
        };
        let project = |side: &str| {
            let project = f.project(&format!("{label}-{side}"), true);
            fs::write(project.join("package.json"), tool.manifest(None)).unwrap();
            assert_ok(&install(&project, false, &[]).0, label);
            fs::write(project.join("package.json"), tool.manifest(Some(section))).unwrap();
            project
        };
        let (vanilla, hooked) = (project("vanilla"), project("hooked"));
        let (npm, npm_prepared) = install(&vanilla, false, &[FAIL]);
        let (out, prepared) = install(&hooked, true, &[FAIL]);
        let log = stderr_str(&out);
        assert_eq!(npm.status.success(), label == "optional", "{label}");
        assert_eq!(out.status.code(), npm.status.code(), "{label}: {log}");
        assert_eq!(npm_error_code(&out), npm_error_code(&npm), "{label}: {log}");
        assert!(
            log.contains("post-resolve fast-path: fallback: git prepare failed for "),
            "{label}: {log}"
        );
        assert!(
            log.contains("git prepare already failed, not repeated: "),
            "{label}: {log}"
        );
        assert!(npm_prepared > 0, "{label}");
        assert_eq!(prepared, npm_prepared, "{label}: {log}");
        assert_project_matches(&vanilla, &hooked);
        assert_eq!(git_record_count(&f.store), 0, "{label}: {log}");
    }
}

#[test]
fn a_preparation_that_cannot_be_recorded_is_installed_without_running_again() {
    use std::os::unix::fs::PermissionsExt as _;

    if skip() {
        return;
    }
    let tool = EnvTool::new();
    let records = tool.f.store.join("v2/git");
    fs::create_dir_all(&records).unwrap();
    fs::set_permissions(&records, fs::Permissions::from_mode(0o555)).unwrap();
    let manifest = tool.manifest(Some("dependencies"));
    let installed = install_both(&tool.f, "unrecorded", &[&manifest], PRIVATE, &[]);
    let log = &installed.log;
    assert!(
        log.contains("post-resolve fast-path: fallback: git ingest failed for "),
        "{log}"
    );
    assert!(
        log.contains("git prepare already ran, not repeated: "),
        "{log}"
    );
    assert_eq!(installed.prepared, installed.npm_prepared, "{log}");
}
