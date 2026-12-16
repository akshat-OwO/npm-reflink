use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[cfg(any(target_os = "macos", target_os = "linux"))]
use crate::backend::classify_fallback;
use crate::{Backend, Capabilities, DevicePair, FallbackReason, FsError, sys};

pub fn probe(dir_a: &Path, dir_b: &Path) -> Result<Capabilities, FsError> {
    let meta_a = fs::metadata(dir_a).map_err(|source| FsError::Probe {
        dir_a: dir_a.to_path_buf(),
        dir_b: dir_b.to_path_buf(),
        source,
    })?;
    if !meta_a.is_dir() {
        return Err(FsError::Probe {
            dir_a: dir_a.to_path_buf(),
            dir_b: dir_b.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("`{}` is not a directory", dir_a.display()),
            ),
        });
    }

    let meta_b = fs::metadata(dir_b).map_err(|source| FsError::Probe {
        dir_a: dir_a.to_path_buf(),
        dir_b: dir_b.to_path_buf(),
        source,
    })?;
    if !meta_b.is_dir() {
        return Err(FsError::Probe {
            dir_a: dir_a.to_path_buf(),
            dir_b: dir_b.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("`{}` is not a directory", dir_b.display()),
            ),
        });
    }

    let src_dev = sys::device_id(&meta_a);
    let dst_dev = sys::device_id(&meta_b);
    let pair = DevicePair { src_dev, dst_dev };
    let same_device = src_dev == dst_dev;

    let probe_err = |source: io::Error| FsError::Probe {
        dir_a: dir_a.to_path_buf(),
        dir_b: dir_b.to_path_buf(),
        source,
    };
    let (probe_src_path, _src_scratch) = prepare_probe_source(dir_a, dir_b)?;
    let dst_scratch = probe_scratch_dir(dir_b).map_err(probe_err)?;
    let probe_dst_path = dst_scratch.path().join("dst");

    let clone_result =
        probe_clone(&probe_src_path, &probe_dst_path, pair).map_err(|source| FsError::Probe {
            dir_a: dir_a.to_path_buf(),
            dir_b: dir_b.to_path_buf(),
            source,
        })?;

    let link_path = dst_scratch.path().join("link");
    let hardlink_supported = if same_device {
        match fs::hard_link(&probe_src_path, &link_path) {
            Ok(()) => true,
            Err(err) if sys::is_too_many_links_error(&err) => true,
            Err(err) if sys::is_hardlink_unsupported_error(&err) => false,
            Err(source) => {
                return Err(FsError::Probe {
                    dir_a: dir_a.to_path_buf(),
                    dir_b: dir_b.to_path_buf(),
                    source,
                });
            }
        }
    } else {
        false
    };

    match clone_result {
        Ok(clone_backend) => {
            let shared_backend = if clone_backend == Backend::Reflink && hardlink_supported {
                Backend::Hardlink
            } else {
                clone_backend
            };
            Ok(Capabilities {
                src_dev,
                dst_dev,
                same_device,
                clone_supported: true,
                hardlink_supported,
                shared_backend,
                mutable_backend: clone_backend,
                fallback_reason: None,
            })
        }
        Err(reason) => {
            let shared_backend = if hardlink_supported {
                Backend::Hardlink
            } else {
                Backend::Copy
            };

            Ok(Capabilities {
                src_dev,
                dst_dev,
                same_device,
                clone_supported: false,
                hardlink_supported,
                shared_backend,
                mutable_backend: Backend::Copy,
                fallback_reason: Some(reason),
            })
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn probe_dir_clone(dir: &Path) -> io::Result<bool> {
    let scratch = owner_only_tempdir_in(
        dir,
        &format!("{}probe-", npm_reflink_core::store::STAGING_PREFIX),
    )?;
    let src = scratch.path().join("src");
    fs::create_dir(&src)?;
    fs::write(src.join("file"), b"npm-reflink directory clone probe")?;
    match sys::macos::clone_path(&src, &scratch.path().join("dst")) {
        Ok(()) => Ok(true),
        Err(err) if sys::is_clone_fallback_error(&err) => Ok(false),
        Err(err) => Err(err),
    }
}

pub(crate) fn probe_scratch_dir(dir: &Path) -> io::Result<tempfile::TempDir> {
    owner_only_tempdir_in(dir, ".npm-reflink-probe-")
}

pub(crate) fn owner_only_tempdir_in(dir: &Path, prefix: &str) -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(dir)
}

fn prepare_probe_source(
    dir_a: &Path,
    dir_b: &Path,
) -> Result<(PathBuf, Option<tempfile::TempDir>), FsError> {
    use std::io::Write as _;

    let probe_err = |source: io::Error| FsError::Probe {
        dir_a: dir_a.to_path_buf(),
        dir_b: dir_b.to_path_buf(),
        source,
    };
    match probe_scratch_dir(dir_a) {
        Ok(scratch) => {
            let probe_src = scratch.path().join("src");
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&probe_src)
                .map_err(probe_err)?;
            file.write_all(&[0x5a; 4096]).map_err(probe_err)?;
            Ok((probe_src, Some(scratch)))
        }
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            if let Some(existing) = find_existing_regular_file(dir_a, 4) {
                Ok((existing, None))
            } else {
                Err(FsError::Probe {
                    dir_a: dir_a.to_path_buf(),
                    dir_b: dir_b.to_path_buf(),
                    source: err,
                })
            }
        }
        Err(source) => Err(FsError::Probe {
            dir_a: dir_a.to_path_buf(),
            dir_b: dir_b.to_path_buf(),
            source,
        }),
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn is_definitive_clone_unsupported_error(err: &io::Error) -> bool {
    matches!(
        rustix::io::Errno::from_io_error(err),
        Some(rustix::io::Errno::XDEV | rustix::io::Errno::OPNOTSUPP | rustix::io::Errno::NOSYS)
    )
}

#[cfg(target_os = "linux")]
pub(crate) fn find_probe_regular_file(dir: &Path) -> Option<PathBuf> {
    let pkg_json = dir.join("package.json");
    if fs::symlink_metadata(&pkg_json).is_ok_and(|meta| meta.is_file() && meta.len() > 0) {
        return Some(pkg_json);
    }
    find_existing_regular_file(dir, 4)
}

fn find_existing_regular_file(dir: &Path, max_depth: usize) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    let mut empty_fallback = None;

    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_file() {
            let path = entry.path();
            if entry.metadata().is_ok_and(|m| m.len() > 0) {
                return Some(path);
            }
            if empty_fallback.is_none() {
                empty_fallback = Some(path);
            }
        } else if ft.is_dir() && max_depth > 0 {
            subdirs.push(entry.path());
        }
    }

    for sub in subdirs {
        if let Some(found) = find_existing_regular_file(&sub, max_depth - 1) {
            return Some(found);
        }
    }

    empty_fallback
}

#[cfg(target_os = "macos")]
pub(crate) fn probe_clone(
    src: &Path,
    dst: &Path,
    pair: DevicePair,
) -> io::Result<Result<Backend, FallbackReason>> {
    match sys::macos::clone_path(src, dst) {
        Ok(()) => Ok(Ok(Backend::Clonefile)),
        Err(err) if sys::is_clone_fallback_error(&err) => Ok(Err(classify_fallback(pair, &err))),
        Err(err) => Err(err),
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn probe_clone(
    src: &Path,
    dst: &Path,
    pair: DevicePair,
) -> io::Result<Result<Backend, FallbackReason>> {
    let src_file = fs::File::open(src)?;
    let dst_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)?;
    match sys::linux::ficlone(&src_file, &dst_file) {
        Ok(()) => Ok(Ok(Backend::Reflink)),
        Err(err) if sys::is_clone_fallback_error(&err) => Ok(Err(classify_fallback(pair, &err))),
        Err(err) => Err(err),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn probe_clone(
    _src: &Path,
    _dst: &Path,
    _pair: DevicePair,
) -> io::Result<Result<Backend, FallbackReason>> {
    Ok(Err(FallbackReason::UnsupportedPlatform))
}
