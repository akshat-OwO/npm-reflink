use super::*;

#[cfg(unix)]
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "init.defaultBranch=main"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[cfg(unix)]
pub fn bare_git_dependency(root: &Path, name: &str, files: &[(&str, &str)]) -> String {
    let work = root.join(format!("{name}-src"));
    fs::create_dir_all(&work).unwrap();
    for (rel, content) in files {
        let path = work.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    git(&work, &["init", "-q"]);
    git(&work, &["add", "-A"]);
    git(&work, &["commit", "-qm", "init"]);
    let bare = root.join(format!("{name}.git"));
    git(
        root,
        &[
            "clone",
            "-q",
            "--bare",
            work.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    format!(
        "git+file://{}#{}",
        bare.display(),
        git(&work, &["rev-parse", "HEAD"])
    )
}

pub fn git_records(store: &Path) -> Vec<PathBuf> {
    let Ok(shards) = fs::read_dir(store.join("v2/git")) else {
        return Vec::new();
    };
    shards
        .map(|shard| shard.unwrap().path())
        .filter(|shard| shard.is_dir())
        .flat_map(|shard| fs::read_dir(shard).unwrap())
        .map(|entry| entry.unwrap().path())
        .filter(|path| !path.file_name().unwrap().to_string_lossy().starts_with('.'))
        .collect()
}

pub fn git_record_count(store: &Path) -> usize {
    git_records(store).len()
}

pub fn wait_for_git_records(store: &Path, expected: usize) {
    for _ in 0..100 {
        if git_record_count(store) >= expected {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[cfg(unix)]
pub fn path_without_git(dir: &Path) -> String {
    use std::os::unix::fs::PermissionsExt as _;

    fs::create_dir_all(dir).unwrap();
    fs::write(
        dir.join("git"),
        "#!/bin/sh\necho \"git disabled: $*\" >&2\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(dir.join("git"), fs::Permissions::from_mode(0o755)).unwrap();
    format!(
        "{}:{}",
        dir.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

pub fn git_available() -> bool {
    Command::new("git").arg("--version").output().is_ok()
}

pub const CODELOAD_STUB: &str = r#"'use strict';
const fs = require('node:fs');
const path = require('node:path');
let entry = '';
try {
  entry = fs.realpathSync(process.argv[1] || '');
} catch {}
if (entry.endsWith('/npm/bin/npm-cli.js') || entry.endsWith('/npm/lib/cli.js')) {
  try {
    const npmDir = path.dirname(path.dirname(entry));
    const pacoteMain = require.resolve('pacote', { paths: [npmDir] });
    const pacoteDir = path.dirname(pacoteMain);
    const { RemoteFetcher } = require(pacoteMain);
    const minipass = require(require.resolve('minipass', { paths: [pacoteDir] }));
    const Minipass = minipass.Minipass || minipass;
    const key = Symbol.for('pacote.Fetcher._tarballFromResolved');
    const original = RemoteFetcher.prototype[key];
    if (typeof original !== 'function') {
      throw new Error('RemoteFetcher has no tarballFromResolved');
    }
    RemoteFetcher.prototype[key] = function codeloadStub() {
      const url = String(this.resolved);
      if (!url.startsWith('https://codeload.github.com/')) {
        return original.call(this);
      }
      fs.appendFileSync(process.env.FAKE_CODELOAD_LOG, `${url}\n`);
      const stream = new Minipass();
      setImmediate(() => {
        const status = Number(process.env.FAKE_CODELOAD_STATUS || 0);
        if (status) {
          class HttpErrorGeneral extends Error {}
          const er = new HttpErrorGeneral(`${status} Not Found - GET ${url}`);
          er.statusCode = status;
          er.code = `E${status}`;
          stream.emit('error', er);
          return;
        }
        fs.createReadStream(process.env.FAKE_CODELOAD_TARBALL)
          .on('error', (er) => stream.emit('error', er))
          .pipe(stream);
      });
      return stream;
    };
  } catch (err) {
    process.stderr.write(`codeload stub failed: ${err && err.message}\n`);
    process.exit(97);
  }
}
"#;
