use super::*;

pub fn default_cacache_dir() -> Result<PathBuf, CacacheError> {
    let env_cache = std::env::var_os(NPM_CONFIG_CACHE_ENV)
        .or_else(|| std::env::var_os(NPM_CONFIG_CACHE_UPPER_ENV));
    let home = home_dir_from_env();
    let local_app_data = local_app_data_from_env();
    resolve_cacache_dir(
        env_cache.as_deref(),
        home.as_deref(),
        local_app_data.as_deref(),
    )
}

fn home_dir_from_env() -> Option<OsString> {
    #[cfg(windows)]
    {
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
    }
}

fn local_app_data_from_env() -> Option<OsString> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
    }
    #[cfg(not(windows))]
    {
        None
    }
}

fn resolve_cacache_dir(
    env_cache: Option<&OsStr>,
    home: Option<&OsStr>,
    local_app_data: Option<&OsStr>,
) -> Result<PathBuf, CacacheError> {
    if let Some(cache_root) = env_cache.filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(cache_root).join(CACACHE_DIR_NAME));
    }

    #[cfg(windows)]
    {
        if let Some(root) = local_app_data
            .filter(|v| !v.is_empty())
            .or_else(|| home.filter(|v| !v.is_empty()))
        {
            return Ok(PathBuf::from(root).join("npm-cache").join(CACACHE_DIR_NAME));
        }
        Err(CacacheError::CacheDirUnavailable)
    }

    #[cfg(not(windows))]
    {
        let _ = local_app_data;
        let home_dir = home
            .filter(|v| !v.is_empty())
            .ok_or(CacacheError::CacheDirUnavailable)?;
        Ok(PathBuf::from(home_dir)
            .join(DEFAULT_NPM_CACHE_DIR_NAME)
            .join(CACACHE_DIR_NAME))
    }
}

pub fn content_path(cacache_dir: &Path, integrity: &Integrity) -> PathBuf {
    let hex = integrity.hex();
    cacache_dir
        .join(CONTENT_VERSION_DIR)
        .join("sha512")
        .join(&hex[..2])
        .join(&hex[2..4])
        .join(&hex[4..])
}

pub fn sha1_content_path(cacache_dir: &Path, sha1: &[u8; 20]) -> PathBuf {
    let hex = hex_lower(sha1);
    cacache_dir
        .join(CONTENT_VERSION_DIR)
        .join("sha1")
        .join(&hex[..2])
        .join(&hex[2..4])
        .join(&hex[4..])
}
