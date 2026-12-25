use super::*;

const DIRECT: &str = "node_modules/fixture-direct/value.txt";
const TRANSITIVE: &str = "node_modules/fixture-transitive/value.txt";
const READER: &str = "node_modules/fixture-reader";

fn value_pkg(name: &'static str, value: &str, dependencies: Value) -> Pkg {
    pkg(
        name,
        "1.0.0",
        json!({ "dependencies": dependencies }),
        &[("value.txt", value.as_bytes(), 0o644)],
        json!({ "dependencies": dependencies }),
    )
}

fn reader_pkg() -> Pkg {
    let build = format!(
        "{LOG_JS}const fs = require('node:fs');\n\
const read = (name) => fs.readFileSync(require.resolve(`${{name}}/value.txt`), 'utf8');\n\
fs.writeFileSync('built.txt', read('fixture-direct') + read('fixture-transitive'));\n"
    );
    let dependencies = json!({ "fixture-direct": "^1.0.0" });
    pkg(
        "fixture-reader",
        "1.0.0",
        json!({ "dependencies": dependencies, "scripts": { "postinstall": "node build.js" } }),
        &[("build.js", build.as_bytes(), 0o644)],
        json!({ "dependencies": dependencies, "hasInstallScript": true }),
    )
}

fn install_reader_again(env: &Env, dir: &Path) -> (String, String) {
    fs::remove_dir_all(dir.join(READER)).unwrap();
    let cmd = hooked_npm_cmd(
        dir,
        env.scratch.path(),
        env.cache.path(),
        env.store.path(),
        &env.hook,
        true,
    );
    let out = env
        .fixture_env(cmd)
        .args(["install", "--no-audit", "--no-fund"])
        .output()
        .unwrap();
    assert_ok(&out, "npm install");
    let built = fs::read_to_string(dir.join(READER).join("built.txt")).unwrap();
    (built, stderr_str(&out))
}

fn replace(file: &Path, text: &str) {
    fs::remove_file(file).unwrap();
    fs::write(file, text).unwrap();
}

#[test]
fn a_build_is_restored_only_beside_unedited_dependencies() {
    if skip("a_build_is_restored_only_beside_unedited_dependencies") {
        return;
    }
    let transitive = value_pkg("fixture-transitive", "leaf", json!({}));
    let direct = value_pkg(
        "fixture-direct",
        "stem",
        json!({ "fixture-transitive": "^1.0.0" }),
    );
    let reader = reader_pkg();
    let env = Env::new(&[&reader, &direct, &transitive]);
    let project = TempDir::new().unwrap();
    let dir = project.path();
    env.write_project(dir, &[&reader], &[&reader, &direct, &transitive], json!({}));
    let out = env.hooked(dir);
    assert_ok(&out, "npm ci");
    let err = stderr_str(&out);
    assert!(err.contains("build cache: hits=0"), "{err}");
    assert!(err.contains("saved=1"), "{err}");

    let (built, err) = install_reader_again(&env, dir);
    assert_eq!(built, "stemleaf", "{err}");
    assert!(err.contains("build hit"), "{err}");

    for (file, published, edited, expected) in [
        (TRANSITIVE, "leaf", "LEAF", "stemLEAF"),
        (DIRECT, "stem", "STEM", "STEMleaf"),
    ] {
        replace(&dir.join(file), edited);
        let (built, err) = install_reader_again(&env, dir);
        assert_eq!(built, expected, "{file}: {err}");
        assert!(
            err.contains("build miss (dependency-changed)"),
            "{file}: {err}"
        );
        assert!(err.contains("build save skipped"), "{file}: {err}");
        replace(&dir.join(file), published);
    }
}
