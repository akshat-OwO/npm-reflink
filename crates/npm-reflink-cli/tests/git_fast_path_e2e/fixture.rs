use super::*;

pub(super) struct Fixture {
    pub(super) tmp: npm_reflink_testing::TempDir,
    pub(super) registry: LocalTarballRegistry,
    pub(super) hook: PathBuf,
    pub(super) store: PathBuf,
    pub(super) package_json: String,
    git_config: PathBuf,
    archive: PathBuf,
    codeload_log: PathBuf,
    prepare_marker: PathBuf,
    path_without_git: String,
    vanilla_options: String,
    pub(super) hooked_options: String,
    pub(super) hooked_cache: PathBuf,
}

#[derive(Clone, Copy)]
pub(super) struct Net {
    pub(super) tarball: bool,
    pub(super) git: bool,
}

pub(super) const PRIVATE: Net = Net {
    tarball: false,
    git: true,
};
pub(super) const OFFLINE: Net = Net {
    tarball: false,
    git: false,
};

const HOSTED_MANIFEST: &str = "{\"name\":\"hosted\",\"version\":\"1.0.0\"}\n";
const HOSTED_MANIFEST_WITH_SCRIPT: &str = r#"{
  "name": "hosted",
  "version": "1.0.0",
  "scripts": { "postinstall": "node post.js" }
}
"#;

impl Fixture {
    pub(super) fn new() -> Self {
        Self::start(None, HOSTED_MANIFEST)
    }

    pub(super) fn with_deprecated_package() -> Self {
        Self::start(Some("use another package"), HOSTED_MANIFEST)
    }

    pub(super) fn with_hosted_script() -> Self {
        Self::start(None, HOSTED_MANIFEST_WITH_SCRIPT)
    }

    fn start(deprecated: Option<&str>, hosted_manifest: &str) -> Self {
        let tmp = npm_reflink_testing::TempDir::new().unwrap();
        let registry = start_registry(deprecated);
        let hook = write_isolated_hook(&tmp.path().join("home"));
        let repos = tmp.path().join("repos");
        fs::create_dir_all(&repos).unwrap();
        let tool = bare_git_dependency(
            &repos,
            "git-tool",
            &[
                (
                    "package.json",
                    r#"{
  "name": "git-tool",
  "version": "1.0.0",
  "bin": { "git-tool": "dist/cli.js" },
  "files": ["dist", "post.js"],
  "dependencies": { "reg-dep": "^1.0.0" },
  "scripts": {
    "prepare": "node build.js",
    "postinstall": "node post.js"
  }
}
"#,
                ),
                (
                    "build.js",
                    "const fs = require('fs');\n\
                     fs.appendFileSync(process.env.GIT_PREP_MARKER, 'prepare\\n');\n\
                     if (process.env.GIT_PREP_FAIL) process.exit(1);\n\
                     if (process.env.GIT_PREP_FAIL_IF && fs.existsSync(process.env.GIT_PREP_FAIL_IF)) process.exit(1);\n\
                     if (process.env.GIT_PREP_HOLD) { fs.writeFileSync(process.env.GIT_PREP_HOLD, ''); const until = Date.now() + 60000; const release = process.env.GIT_PREP_RELEASE; while (Date.now() < until && !(release && fs.existsSync(release))) Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 50); }\n\
                     fs.mkdirSync('dist', { recursive: true });\n\
                     fs.writeFileSync('dist/cli.js', '#!/usr/bin/env node\\nconsole.log(1);\\n', { mode: 0o755 });\n",
                ),
                (
                    "post.js",
                    "const env = process.env;\n\
                     require('fs').writeFileSync('built.txt', \
                     `${env.npm_package_resolved} ${env.npm_package_integrity}\\n`);\n",
                ),
                (".gitignore", "dist\nnode_modules\n"),
            ],
        );
        let hosted = bare_git_dependency(
            &repos,
            "hosted",
            &[
                ("package.json", hosted_manifest),
                (
                    "post.js",
                    "if (process.cwd().includes('node_modules')) require('fs').writeFileSync('ran.txt', '');\n",
                ),
                ("index.js", "module.exports = 'hosted';\n"),
                ("extra.txt", "only in a clone\n"),
                (".gitignore", "node_modules\n"),
                (".gitattributes", "extra.txt export-ignore\n"),
            ],
        );
        let sha = hosted.rsplit('#').next().unwrap().to_owned();
        let bare = repos.join("hosted.git");
        git(&bare, &["tag", "v1.0", &sha]);
        let archive = tmp.path().join("codeload.tgz");
        git(
            &bare,
            &[
                "archive",
                "--format=tar.gz",
                &format!("--prefix=hosted-{sha}/"),
                "-o",
                archive.to_str().unwrap(),
                &sha,
            ],
        );
        let git_config = tmp.path().join("gitconfig");
        fs::write(
            &git_config,
            format!(
                "[url \"file://{}\"]\n\tinsteadOf = https://github.com/fixture/hosted.git\n\
                 \tinsteadOf = ssh://git@github.com/fixture/hosted.git\n\
                 \tinsteadOf = git@github.com:fixture/hosted.git\n",
                bare.display()
            ),
        )
        .unwrap();
        let stub = tmp.path().join("codeload-stub.cjs");
        fs::write(&stub, CODELOAD_STUB).unwrap();
        let vanilla_options = node_options_for_hook(&stub);
        let hooked_options = format!("{} {vanilla_options}", node_options_for_hook(&hook));
        let package_json = format!(
            "{{\n  \"name\": \"git-fast-path\",\n  \"version\": \"1.0.0\",\n  \
             \"dependencies\": {{\n    \"git-tool\": \"{tool}\",\n    \
             \"hosted\": \"github:fixture/hosted#{sha}\"\n  }}\n}}\n"
        );
        Self {
            path_without_git: path_without_git(&tmp.path().join("no-git")),
            store: tmp.path().join("store"),
            codeload_log: tmp.path().join("codeload.log"),
            prepare_marker: tmp.path().join("prepare-runs.log"),
            hooked_cache: tmp.path().join("hooked-npm-cache"),
            tmp,
            registry,
            hook,
            package_json,
            git_config,
            archive,
            vanilla_options,
            hooked_options,
        }
    }

    pub(super) fn project(&self, name: &str, allow_git: bool) -> PathBuf {
        let dir = self.tmp.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        let mut npmrc = format!("registry={}/\n", self.registry.url(""));
        if allow_git && npm_major_version().unwrap_or(0) >= 12 {
            npmrc.push_str("allow-git=all\n");
        }
        fs::write(dir.join(".npmrc"), npmrc).unwrap();
        fs::write(dir.join("package.json"), &self.package_json).unwrap();
        dir
    }

    pub(super) fn env(&self, cmd: &mut Command, net: Net) {
        cmd.env("GIT_CONFIG_GLOBAL", &self.git_config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_PREP_MARKER", &self.prepare_marker)
            .env("FAKE_CODELOAD_LOG", &self.codeload_log)
            .env("FAKE_CODELOAD_TARBALL", &self.archive);
        if !net.tarball {
            cmd.env("FAKE_CODELOAD_STATUS", "404");
        }
        if !net.git {
            cmd.env("PATH", &self.path_without_git);
        }
    }

    pub(super) fn vanilla_cmd(&self, project: &Path, args: &[&str]) -> Command {
        self.vanilla_net_cmd(project, args, PRIVATE)
    }

    pub(super) fn vanilla_net_cmd(&self, project: &Path, args: &[&str], net: Net) -> Command {
        let mut cmd = isolated_npm_cmd(project, self.tmp.path(), &project.with_extension("cache"));
        self.env(&mut cmd, net);
        cmd.env("NODE_OPTIONS", &self.vanilla_options).args(args);
        cmd
    }

    pub(super) fn vanilla(&self, project: &Path, args: &[&str]) -> Output {
        let out = self.vanilla_cmd(project, args).output().unwrap();
        assert_ok(&out, "vanilla npm");
        out
    }

    pub(super) fn hooked_cmd(&self, project: &Path, net: Net, env: &[(&str, &str)]) -> Command {
        self.hooked_args_cmd(project, net, env, &["ci"])
    }

    pub(super) fn hooked_args_cmd(
        &self,
        project: &Path,
        net: Net,
        env: &[(&str, &str)],
        args: &[&str],
    ) -> Command {
        let _ = fs::remove_dir_all(&self.hooked_cache);
        let mut cmd = hooked_npm_cmd(
            project,
            self.tmp.path(),
            &self.hooked_cache,
            &self.store,
            &self.hook,
            true,
        );
        self.env(&mut cmd, net);
        cmd.env("NODE_OPTIONS", &self.hooked_options);
        for (key, value) in env {
            cmd.env(key, value);
        }
        cmd.args(args);
        cmd
    }

    pub(super) fn hooked(&self, project: &Path, net: Net, env: &[(&str, &str)]) -> Output {
        let out = self.hooked_cmd(project, net, env).output().unwrap();
        assert_ok(&out, "hooked npm ci");
        out
    }

    pub(super) fn prepare_runs(&self) -> usize {
        fs::read_to_string(&self.prepare_marker)
            .unwrap_or_default()
            .lines()
            .count()
    }

    pub(super) fn codeload_requests(&self) -> usize {
        let n = fs::read_to_string(&self.codeload_log)
            .unwrap_or_default()
            .lines()
            .count();
        let _ = fs::remove_file(&self.codeload_log);
        n
    }

    pub(super) fn copy_lockfile(&self, from: &Path, to: &Path) {
        fs::copy(from.join("package-lock.json"), to.join("package-lock.json")).unwrap();
    }
}
