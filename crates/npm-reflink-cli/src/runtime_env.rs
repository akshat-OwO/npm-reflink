use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

use npm_reflink_core::eligibility::{NpmRuntime, Platform};

use crate::{cli::RuntimeArgs, home_dir_from_env};

pub(crate) struct ResolvedEnv {
    pub(crate) platform: Platform,
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) home: Option<PathBuf>,
    pub(crate) runtime: Option<NpmRuntime>,
}

pub(crate) fn resolve_runtime_env(args: RuntimeArgs) -> (PathBuf, ResolvedEnv) {
    let detected = Platform::detect_best_effort();
    let os = args.os.unwrap_or(detected.os);
    let cpu = args.cpu.unwrap_or(detected.cpu);
    let libc = match args.libc {
        Some(raw) if raw.is_empty() || raw.eq_ignore_ascii_case("none") => None,
        Some(raw) => Some(raw),
        None if os == "linux" => detected.libc,
        None => None,
    };
    let platform = Platform::new(os, cpu, libc);

    let env = npm_reflink_core::eligibility::collect_env(std::env::vars());
    let home = home_dir_from_env().map(PathBuf::from);
    let path_var = std::env::var_os("PATH");
    let runtime =
        args.node
            .or_else(|| find_on_path(path_var.as_ref(), "node"))
            .zip(args.npm_dir.or_else(|| {
                find_on_path(path_var.as_ref(), "npm").and_then(|bin| npm_dir_of(&bin))
            }))
            .map(|(node_exec_path, npm_dir)| NpmRuntime {
                node_exec_path,
                npm_dir,
                node_version: args.node_version,
            });

    (
        args.cwd,
        ResolvedEnv {
            platform,
            env,
            home,
            runtime,
        },
    )
}

pub(crate) fn find_on_path(path_var: Option<&OsString>, name: &str) -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ""]
    } else {
        &[""]
    };
    std::env::split_paths(path_var?)
        .flat_map(|dir| {
            names
                .iter()
                .map(move |ext| dir.join(format!("{name}{ext}")))
        })
        .find(|candidate| is_executable_file(candidate))
        .and_then(|found| fs::canonicalize(found).ok())
}

#[cfg(unix)]
pub(crate) fn is_executable_file(path: &Path) -> bool {
    use rustix::fs::{Access, AtFlags, CWD, accessat};
    fs::metadata(path).is_ok_and(|m| m.is_file())
        && accessat(CWD, path, Access::EXEC_OK, AtFlags::EACCESS).is_ok()
}

#[cfg(not(unix))]
pub(crate) fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

pub(crate) fn npm_dir_of(npm_bin: &Path) -> Option<PathBuf> {
    npm_bin
        .ancestors()
        .skip(1)
        .find(|dir| {
            fs::read_to_string(dir.join("package.json"))
                .ok()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                .is_some_and(|pkg| pkg["name"] == "npm")
        })
        .map(Path::to_path_buf)
}
