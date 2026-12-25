#[cfg(debug_assertions)]
mod active {
    use std::{
        fs, io,
        path::{Component, Path, PathBuf},
    };

    use super::super::{DEFAULT_STORE_DIR_NAME, StoreError, sys};

    pub const TEST_SANDBOX_ENV: &str = "NPM_REFLINK_TEST_SANDBOX";

    pub fn test_sandbox_active() -> bool {
        std::env::var_os(TEST_SANDBOX_ENV).is_some_and(|v| v == "1")
    }

    pub fn real_user_home() -> Option<PathBuf> {
        sys::passwd_home_dir().or_else(standard_user_home)
    }

    #[cfg(unix)]
    fn standard_user_home() -> Option<PathBuf> {
        let user = std::env::var_os("USER").or_else(|| std::env::var_os("LOGNAME"))?;
        let user_str = user.to_str()?;
        if user_str.is_empty()
            || user_str.contains(['/', '\\', '\0'])
            || matches!(user_str, "." | "..")
        {
            return None;
        }
        #[cfg(target_os = "macos")]
        let base = Path::new("/Users");
        #[cfg(not(target_os = "macos"))]
        let base = Path::new("/home");
        Some(base.join(user_str))
    }

    #[cfg(not(unix))]
    fn standard_user_home() -> Option<PathBuf> {
        None
    }

    pub fn ensure_sandbox_store_allowed(path: &Path) -> Result<(), StoreError> {
        if !test_sandbox_active() {
            return Ok(());
        }
        let Some(real_home) = real_user_home() else {
            return Ok(());
        };
        check_store_path_against(path, &real_home)
    }

    pub fn ensure_sandbox_home_allowed(home: &Path) -> Result<(), StoreError> {
        if !test_sandbox_active() {
            return Ok(());
        }
        let Some(real_home) = real_user_home() else {
            return Ok(());
        };
        check_home_path_against(home, &real_home)
    }

    pub fn ensure_sandbox_profile_allowed(path: &Path) -> Result<(), StoreError> {
        if !test_sandbox_active() {
            return Ok(());
        }
        let Some(real_home) = real_user_home() else {
            return Ok(());
        };
        check_profile_path_against(path, &real_home)
    }

    pub fn ensure_sandbox_store_io(path: &Path) -> io::Result<()> {
        ensure_sandbox_store_allowed(path)
            .map_err(|err| io::Error::new(io::ErrorKind::PermissionDenied, err))
    }

    pub fn ensure_sandbox_home_io(home: &Path) -> io::Result<()> {
        ensure_sandbox_home_allowed(home)
            .map_err(|err| io::Error::new(io::ErrorKind::PermissionDenied, err))
    }

    pub(super) fn check_store_path_against(
        target: &Path,
        real_home: &Path,
    ) -> Result<(), StoreError> {
        let resolved_home = resolve_path(real_home);
        let real_store = resolved_home.join(DEFAULT_STORE_DIR_NAME);
        let resolved_real_store = resolve_path(&real_store);
        let has_home_parent = resolved_home.parent().is_some();
        for candidate in [resolve_parent_plus_leaf(target), resolve_path(target)] {
            let directly_under_home =
                has_home_parent && candidate.parent() == Some(resolved_home.as_path());
            if candidate == resolved_home
                || candidate.starts_with(&real_store)
                || candidate.starts_with(&resolved_real_store)
                || directly_under_home
            {
                return Err(StoreError::SandboxRefused {
                    path: target.to_path_buf(),
                    real_home: resolved_home,
                    env: TEST_SANDBOX_ENV,
                });
            }
        }
        Ok(())
    }

    pub(super) fn check_home_path_against(home: &Path, real_home: &Path) -> Result<(), StoreError> {
        let resolved_home = resolve_path(real_home);
        let real_store = resolved_home.join(DEFAULT_STORE_DIR_NAME);
        let resolved_real_store = resolve_path(&real_store);
        for candidate in [resolve_parent_plus_leaf(home), resolve_path(home)] {
            if candidate == resolved_home
                || candidate.starts_with(&real_store)
                || candidate.starts_with(&resolved_real_store)
            {
                return Err(StoreError::SandboxRefused {
                    path: home.to_path_buf(),
                    real_home: resolved_home,
                    env: TEST_SANDBOX_ENV,
                });
            }
        }
        Ok(())
    }

    pub(super) fn check_profile_path_against(
        profile: &Path,
        real_home: &Path,
    ) -> Result<(), StoreError> {
        let resolved_home = resolve_path(real_home);
        let real_store = resolved_home.join(DEFAULT_STORE_DIR_NAME);
        let resolved_real_store = resolve_path(&real_store);
        let real_fish = resolved_home.join(".config").join("fish");
        let resolved_real_fish = resolve_path(&real_fish);
        let has_home_parent = resolved_home.parent().is_some();
        for candidate in [resolve_parent_plus_leaf(profile), resolve_path(profile)] {
            let directly_under_home =
                has_home_parent && candidate.parent() == Some(resolved_home.as_path());
            if candidate == resolved_home
                || candidate.starts_with(&real_store)
                || candidate.starts_with(&resolved_real_store)
                || candidate.starts_with(&real_fish)
                || candidate.starts_with(&resolved_real_fish)
                || directly_under_home
            {
                return Err(StoreError::SandboxRefused {
                    path: profile.to_path_buf(),
                    real_home: resolved_home,
                    env: TEST_SANDBOX_ENV,
                });
            }
        }
        Ok(())
    }

    fn resolve_parent_plus_leaf(path: &Path) -> PathBuf {
        let abs = make_absolute(path);
        match (abs.parent(), abs.file_name()) {
            (Some(parent), Some(leaf)) => resolve_path(parent).join(leaf),
            _ => resolve_path(&abs),
        }
    }

    fn make_absolute(path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        }
    }

    fn resolve_path(path: &Path) -> PathBuf {
        let abs = make_absolute(path);
        let mut cursor = abs.as_path();
        let mut tail: Vec<Component<'_>> = Vec::new();
        let base = loop {
            if let Ok(canon) = fs::canonicalize(cursor) {
                break canon;
            }
            let Some(parent) = cursor.parent() else {
                break PathBuf::new();
            };
            let Some(last) = cursor.components().next_back() else {
                break PathBuf::new();
            };
            tail.push(last);
            if parent == cursor {
                break PathBuf::new();
            }
            cursor = parent;
        };
        let mut resolved = base;
        for component in tail.into_iter().rev() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    resolved.pop();
                }
                Component::Normal(part) => resolved.push(part),
                Component::RootDir | Component::Prefix(_) => resolved.push(component.as_os_str()),
            }
        }
        resolved
    }
}

#[cfg(not(debug_assertions))]
mod inactive {
    use std::{
        io,
        path::{Path, PathBuf},
    };

    use super::super::StoreError;

    #[inline(always)]
    pub fn test_sandbox_active() -> bool {
        false
    }

    #[inline(always)]
    pub fn real_user_home() -> Option<PathBuf> {
        None
    }

    #[inline(always)]
    pub fn ensure_sandbox_store_allowed(_path: &Path) -> Result<(), StoreError> {
        Ok(())
    }

    #[inline(always)]
    pub fn ensure_sandbox_home_allowed(_home: &Path) -> Result<(), StoreError> {
        Ok(())
    }

    #[inline(always)]
    pub fn ensure_sandbox_profile_allowed(_path: &Path) -> Result<(), StoreError> {
        Ok(())
    }

    #[inline(always)]
    pub fn ensure_sandbox_store_io(_path: &Path) -> io::Result<()> {
        Ok(())
    }

    #[inline(always)]
    pub fn ensure_sandbox_home_io(_home: &Path) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(debug_assertions)]
pub use active::{
    TEST_SANDBOX_ENV, ensure_sandbox_home_allowed, ensure_sandbox_home_io,
    ensure_sandbox_profile_allowed, ensure_sandbox_store_allowed, ensure_sandbox_store_io,
    real_user_home, test_sandbox_active,
};
#[cfg(not(debug_assertions))]
pub use inactive::{
    ensure_sandbox_home_allowed, ensure_sandbox_home_io, ensure_sandbox_profile_allowed,
    ensure_sandbox_store_allowed, ensure_sandbox_store_io, real_user_home, test_sandbox_active,
};

#[cfg(test)]
#[cfg(debug_assertions)]
mod tests;
