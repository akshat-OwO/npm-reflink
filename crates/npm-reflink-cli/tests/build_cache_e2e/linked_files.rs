use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

use super::*;

const SOURCE: &str = "node_modules/fixture-platform/bin/tool";
const LINK: &str = "node_modules/fixture-linker/bin/linker";

fn platform_pkg() -> Pkg {
    pkg(
        "fixture-platform",
        "1.0.0",
        json!({}),
        &[(
            "bin/tool",
            b"#!/usr/bin/env node\nconsole.log('tool');\n",
            0o755,
        )],
        json!({}),
    )
}

fn linker_pkg() -> Pkg {
    let build = format!(
        "{LOG_JS}const fs = require('node:fs');\n\
fs.linkSync(require.resolve('fixture-platform/bin/tool'), 'bin/linker.tmp');\n\
fs.renameSync('bin/linker.tmp', 'bin/linker');\n"
    );
    pkg(
        "fixture-linker",
        "1.0.0",
        json!({
            "bin": { "linker": "bin/linker" },
            "dependencies": { "fixture-platform": "^1.0.0" },
            "scripts": { "postinstall": "node build.js" },
        }),
        &[
            (
                "bin/linker",
                b"#!/usr/bin/env node\nrequire('fixture-platform');\n",
                0o755,
            ),
            ("build.js", build.as_bytes(), 0o644),
        ],
        json!({
            "hasInstallScript": true,
            "bin": { "linker": "bin/linker" },
            "dependencies": { "fixture-platform": "^1.0.0" },
        }),
    )
}

fn is_linked(dir: &Path) -> bool {
    let id = |rel: &str| {
        let meta = fs::symlink_metadata(dir.join(rel)).unwrap();
        (meta.dev(), meta.ino())
    };
    id(SOURCE) == id(LINK)
}

fn stored_tool(env: &Env, platform: &Pkg) -> (Vec<u8>, u32) {
    let hex = platform.integrity.hex();
    let rel = format!("{}/{}/bin/tool", &hex[..2], &hex[2..]);
    let file = ["v2/packages", "v2/writable-packages"]
        .iter()
        .map(|kind| env.store.path().join(kind).join(&rel))
        .find(|file| file.exists())
        .unwrap();
    let mode = fs::symlink_metadata(&file).unwrap().permissions().mode();
    (fs::read(file).unwrap(), mode)
}

fn rebuild(env: &Env, dir: &Path) {
    let cmd = hooked_npm_cmd(
        dir,
        env.scratch.path(),
        env.cache.path(),
        env.store.path(),
        &env.hook,
        true,
    );
    let out = env.fixture_env(cmd).arg("rebuild").output().unwrap();
    assert_ok(&out, "npm rebuild");
}

#[test]
fn a_restored_build_keeps_its_hardlinks_to_a_dependency() {
    let test = "a_restored_build_keeps_its_hardlinks_to_a_dependency";
    if skip(test) {
        return;
    }
    let (platform, linker) = (platform_pkg(), linker_pkg());
    let env = Env::new(&[&platform, &linker]);
    let root_script = json!({ "scripts": { "postinstall": "node -e 0" } });
    let private = TempDir::new().unwrap();
    let default = TempDir::new().unwrap();
    for (dir, extra) in [(private.path(), root_script), (default.path(), json!({}))] {
        env.write_project(dir, &[&linker], &[&linker, &platform], extra);
    }
    let hits = |out: &Output, case: &str| {
        assert_ok(out, case);
        let err = stderr_str(out);
        assert!(
            err.contains("build hit node_modules/fixture-linker\n"),
            "{case}:\n{err}"
        );
    };

    assert_ok(&env.vanilla(private.path()), "vanilla npm ci");
    assert!(is_linked(private.path()), "npm keeps the link");
    let vanilla = snapshot_tree(&private.path().join("node_modules"));
    let out = env.hooked(private.path());
    assert_ok(&out, "cold Fast-Path");
    assert!(
        stderr_str(&out).contains("build save saved node_modules/fixture-linker\n"),
        "{}",
        stderr_str(&out)
    );
    let stored = stored_tool(&env, &platform);

    for (project, name) in [(private.path(), "private"), (default.path(), "default")] {
        let out = env.hooked(project);
        hits(&out, &format!("{name} Fast-Path"));
        assert_fast_path(&out, name);
        assert!(is_linked(project), "{name} Fast-Path lost the link");
        env.parity(&vanilla, project);
        let out = env.npm_path(project);
        hits(&out, &format!("{name} npm path"));
        assert_npm_path(&out, name);
        assert!(is_linked(project), "{name} npm path lost the link");
        env.parity(&vanilla, project);
        rebuild(&env, project);
        assert!(is_linked(project), "{name} rebuild lost the link");
        assert_eq!(stored_tool(&env, &platform), stored, "{name} rebuild");
    }

    env.hooked(private.path());
    let link = private.path().join(LINK);
    fs::write(&link, "changed").unwrap();
    fs::set_permissions(&link, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(stored_tool(&env, &platform), stored, "a write and a chmod");
}

#[test]
fn a_build_linked_to_a_store_file_is_saved() {
    let test = "a_build_linked_to_a_store_file_is_saved";
    if skip(test) {
        return;
    }
    let (platform, linker) = (platform_pkg(), linker_pkg());
    let env = Env::new(&[&platform, &linker]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&linker], &[&linker, &platform], json!({}));
    let out = env.hooked(dir);
    assert_ok(&out, "cold Fast-Path");
    assert!(is_linked(dir));
    let stored = stored_tool(&env, &platform);
    let out = env.hooked(dir);
    assert_ok(&out, "warm Fast-Path");
    assert_fast_path(&out, "warm Fast-Path");
    assert_eq!(
        env.log_lines(),
        ["fixture-linker"],
        "the script runs once:\n{}",
        stderr_str(&out)
    );
    assert!(is_linked(dir));
    assert_eq!(stored_tool(&env, &platform), stored);
}
