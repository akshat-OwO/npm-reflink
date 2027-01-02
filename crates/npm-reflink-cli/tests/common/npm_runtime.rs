use super::*;

pub fn require_npm_parity() -> bool {
    std::env::var_os("NPM_REFLINK_REQUIRE_NPM_PATH_PARITY").is_some_and(|v| v == "1")
}

pub fn npm_version() -> Option<String> {
    static VERSION: OnceLock<Option<String>> = OnceLock::new();
    VERSION
        .get_or_init(|| {
            if let Ok(version) = std::env::var("NPM_REFLINK_TEST_NPM_VERSION") {
                return Some(version);
            }
            let out = Command::new("npm").arg("--version").output().ok()?;
            if !out.status.success() {
                return None;
            }
            Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
        })
        .clone()
}

pub fn assert_npm_available() -> bool {
    if npm_version().is_some() {
        return true;
    }
    assert!(
        !require_npm_parity(),
        "npm not found on PATH while NPM_REFLINK_REQUIRE_NPM_PATH_PARITY=1"
    );
    false
}

pub fn npm_major_version() -> Option<u32> {
    npm_version()?.split('.').next()?.parse().ok()
}

pub fn npm_is_before(first: [u32; 3]) -> bool {
    npm_version().is_some_and(|version| {
        let parts = version.split(['.', '-']).take(3);
        parts.map(|part| part.parse().unwrap_or(0)).lt(first)
    })
}

pub fn detect_active_npm_runtime() -> Option<(PathBuf, PathBuf)> {
    static RUNTIME: OnceLock<Option<(PathBuf, PathBuf)>> = OnceLock::new();
    RUNTIME.get_or_init(probe_npm_runtime).clone()
}

fn probe_npm_runtime() -> Option<(PathBuf, PathBuf)> {
    let node_out = Command::new("node")
        .args(["-p", "process.execPath"])
        .output()
        .ok()?;
    if !node_out.status.success() {
        return None;
    }
    let node_exec = PathBuf::from(String::from_utf8_lossy(&node_out.stdout).trim());

    let is_npm_dir = |dir: &Path| {
        fs::read_to_string(dir.join("package.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .is_some_and(|pkg| pkg["name"] == "npm")
    };

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("npm");
            if let Ok(real) = fs::canonicalize(&candidate)
                && let Some(found) = real.ancestors().skip(1).find(|anc| is_npm_dir(anc))
            {
                return Some((node_exec, found.to_path_buf()));
            }
        }
    }

    if let Ok(out) = Command::new("npm").args(["root", "-g"]).output()
        && out.status.success()
    {
        let root_g = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
        let npm_pkg = root_g.join("npm");
        if is_npm_dir(&npm_pkg) {
            return Some((node_exec, npm_pkg));
        }
    }

    let bundled = node_exec.parent()?.parent()?.join("lib/node_modules/npm");
    if is_npm_dir(&bundled) {
        return Some((node_exec, bundled));
    }
    None
}

pub fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let ty = entry.file_type().unwrap();
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &target);
        } else if ty.is_file() {
            fs::copy(entry.path(), target).unwrap();
        } else if ty.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(fs::read_link(entry.path()).unwrap(), target).unwrap();
        }
    }
}

pub const NPM_LIFECYCLE_API_FILES: [&str; 4] = [
    "lib/cli/exit-handler.js",
    "lib/npm.js",
    "lib/utils/error-message.js",
    "lib/utils/output-error.js",
];

pub fn active_npm_has_lifecycle_api() -> bool {
    detect_active_npm_runtime().is_some_and(|(_, npm_dir)| {
        NPM_LIFECYCLE_API_FILES
            .iter()
            .all(|rel| npm_dir.join(rel).is_file())
    })
}

pub fn active_npm_has_script_policy() -> bool {
    detect_active_npm_runtime()
        .is_some_and(|(_, npm_dir)| npm_dir.join("lib/utils/check-allow-scripts.js").is_file())
}

pub fn active_npm_defines_allow_file() -> bool {
    detect_active_npm_runtime().is_some_and(|(_, npm_dir)| {
        fs::read_to_string(
            npm_dir.join("node_modules/@npmcli/config/lib/definitions/definitions.js"),
        )
        .is_ok_and(|source| source.contains("'allow-file'"))
    })
}

pub fn active_npm_defines_allow_remote() -> bool {
    detect_active_npm_runtime().is_some_and(|(_, npm_dir)| {
        fs::read_to_string(
            npm_dir.join("node_modules/@npmcli/config/lib/definitions/definitions.js"),
        )
        .is_ok_and(|source| source.contains("'allow-remote'"))
    })
}

pub fn active_npm_warns_gitignore_fallback() -> bool {
    detect_active_npm_runtime().is_some_and(|(_, npm_dir)| {
        fs::read_to_string(npm_dir.join("node_modules/npm-packlist/lib/index.js"))
            .is_ok_and(|source| source.contains("'gitignore-fallback'"))
    })
}

pub fn active_npm_saves_link_target_name() -> bool {
    detect_active_npm_runtime().is_some_and(|(_, npm_dir)| {
        fs::read_to_string(npm_dir.join("node_modules/@npmcli/arborist/lib/shrinkwrap.js"))
            .is_ok_and(|source| source.contains("nameFromFolder(node.realpath)"))
    })
}

pub fn active_npm_ci_prunes_extraneous() -> bool {
    with_npm_runtime(|r| r.ci_prunes_extraneous())
        .flatten()
        .unwrap_or(true)
}

pub fn active_npm_marks_unneeded_optional_peers_extraneous() -> bool {
    detect_active_npm_runtime().is_some_and(|(_, npm_dir)| {
        fs::read_to_string(npm_dir.join("node_modules/@npmcli/arborist/lib/calc-dep-flags.js"))
            .is_ok_and(|source| source.contains("!(peer && optional)"))
    })
}

pub fn active_npm_rebuilds_omitted_links() -> bool {
    detect_active_npm_runtime().is_some_and(|(_, npm_dir)| {
        fs::read_to_string(npm_dir.join("node_modules/@npmcli/arborist/lib/diff.js"))
            .is_ok_and(|source| !source.contains("shouldOmit") || source.contains("omitted.add("))
    })
}

pub fn active_npm_detaches_workspace_overrides() -> bool {
    detect_active_npm_runtime().is_some_and(|(_, npm_dir)| {
        fs::read_to_string(
            npm_dir.join("node_modules/@npmcli/arborist/lib/arborist/build-ideal-tree.js"),
        )
        .is_ok_and(|source| source.contains("#applyRootOverridesToWorkspaces"))
    })
}

pub fn linked_rerun_failure(stderr: &str, project: &Path, scripted: &[&str]) -> Vec<String> {
    let lines: Vec<&str> = stderr
        .lines()
        .filter(|line| line.starts_with("npm error") && !line.contains("complete log"))
        .collect();
    assert!(
        lines.contains(&"npm error Error: EEXIST: file already exists, mkdir 'out'"),
        "expected npm to fail a second run of a store package's script:\n{stderr}"
    );
    let failed: Vec<&str> = lines
        .iter()
        .filter_map(|line| line.strip_prefix("npm error path "))
        .collect();
    let [failed] = failed[..] else {
        panic!("expected one failed script folder:\n{stderr}");
    };
    let roots: Vec<String> = [project.to_path_buf(), fs::canonicalize(project).unwrap()]
        .iter()
        .map(|root| format!("{}/node_modules/.store/", root.display()))
        .collect();
    let store_dir = roots
        .iter()
        .find_map(|root| failed.strip_prefix(root.as_str()))
        .unwrap_or_else(|| panic!("{failed} is not a store folder in {project:?}:\n{stderr}"));
    assert!(
        scripted.iter().any(|name| {
            store_dir
                .strip_prefix(&format!("{name}@"))
                .and_then(|rest| rest.split_once('/'))
                .is_some_and(|(_, inner)| inner == format!("node_modules/{name}"))
        }),
        "{failed} is not the store folder of a package in {scripted:?}:\n{stderr}"
    );
    let mut project_paths: Vec<String> = roots
        .iter()
        .map(|root| root.trim_end_matches("/node_modules/.store/").to_owned())
        .collect();
    project_paths.sort_by_key(|path| std::cmp::Reverse(path.len()));
    lines
        .iter()
        .map(|line| {
            let line = line.replace(failed, "<failed store package>");
            project_paths
                .iter()
                .fold(line, |line, path| line.replace(path.as_str(), "<project>"))
        })
        .collect()
}

fn with_npm_runtime<T>(
    f: impl FnOnce(&npm_reflink_core::eligibility::NpmRuntime) -> T,
) -> Option<T> {
    let (node_exec_path, npm_dir) = detect_active_npm_runtime()?;
    let runtime = npm_reflink_core::eligibility::NpmRuntime {
        node_exec_path,
        npm_dir,
        node_version: None,
    };
    Some(f(&runtime))
}

pub fn active_npm_supports_modern_linked_layout() -> bool {
    with_npm_runtime(|r| r.supports_modern_linked_layout()).unwrap_or(false)
}

pub fn active_npm_supports_linked_in_place() -> bool {
    with_npm_runtime(|r| r.supports_modern_linked_layout() && r.supports_linked_in_place())
        .unwrap_or(false)
}

pub const VERIFIED_LINKED_REIFY_SHA256: [(&str, &str); 3] = [
    (
        "10.9.11",
        "0844a72ed24a983e7da2424688c805b0b3bf5e65fb375bc1cab1d87805ca8cef",
    ),
    (
        "11.19.1, 11.21.3",
        "bcd9de86dc8bdb70797bf9ee2e5a73f1eab653dd7446e0c3ca09eab5e3d29dcd",
    ),
    (
        "12.2.3",
        "d43747975102489ed4f7579e779e68c099688f16192b4f8b9599eaf647112766",
    ),
];

pub fn active_npm_reify_js_path() -> Option<PathBuf> {
    let (_node, npm_dir) = detect_active_npm_runtime()?;
    let path = npm_dir.join("node_modules/@npmcli/arborist/lib/arborist/reify.js");
    path.is_file().then_some(path)
}

pub fn lf_sha256_hex(text: &str) -> String {
    use std::fmt::Write as _;
    let digest = sha2::Sha256::digest(text.replace("\r\n", "\n").as_bytes());
    digest.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

pub fn verified_linked_reify(text: &str) -> Option<&'static str> {
    let digest = lf_sha256_hex(text);
    VERIFIED_LINKED_REIFY_SHA256
        .iter()
        .find(|(_, sha)| *sha == digest)
        .map(|(versions, _)| *versions)
}

pub fn hook_accepts_linked_reify(path: &Path) -> bool {
    let hook = hook_bundle_path();
    let out = Command::new("node")
        .env_remove("NODE_OPTIONS")
        .args([
            "-e",
            "const fs = require('node:fs');\
             const { reifyIgnoresLinkedActualChildren } = require(process.argv[1]);\
             process.stdout.write(String(\
               reifyIgnoresLinkedActualChildren(fs.readFileSync(process.argv[2], 'utf8'))))",
        ])
        .arg(hook)
        .arg(path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "probe reify.js: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    match out.stdout.as_slice() {
        b"true" => true,
        b"false" => false,
        other => panic!("probe printed {:?}", String::from_utf8_lossy(other)),
    }
}

pub fn active_npm_supports_dev_engines() -> bool {
    with_npm_runtime(|r| r.supports_dev_engines()).unwrap_or(false)
}

pub fn typescript_copy() -> TempDir {
    let tmp = TempDir::new().unwrap();
    copy_dir_recursive(&fixtures_dir().join("typescript"), tmp.path());
    let pkg = tmp.path().join("package.json");
    let raw = fs::read_to_string(&pkg).unwrap();
    let mut val: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let obj = val.as_object_mut().unwrap();
    obj.remove("packageManager");
    obj.remove("volta");
    fs::write(&pkg, serde_json::to_string_pretty(&val).unwrap()).unwrap();
    tmp
}
