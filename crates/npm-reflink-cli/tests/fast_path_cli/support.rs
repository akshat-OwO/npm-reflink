use super::*;

#[cfg(test)]
pub(super) trait Hooks: Send + Sync {
    fn inner(&self) -> &Materializer;

    fn materialize_package(
        &self,
        entry: &StoreEntry,
        dst: &Path,
        mutable: bool,
        npm_umask: Umask,
    ) -> io::Result<()> {
        self.inner()
            .materialize_package(entry, dst, mutable, npm_umask)
    }

    fn create_staging(&self, target: &Path) -> io::Result<PathBuf> {
        self.inner().create_staging(target)
    }

    fn acquire_project_lock(&self, root_target: &Path) -> io::Result<Box<dyn Send>> {
        self.inner().acquire_project_lock(root_target)
    }

    fn stage_swap(
        &self,
        staging: &Path,
        target: &Path,
        preserve_dot_entries: bool,
        touch_after_preserve: Option<&str>,
    ) -> io::Result<SwapHandle> {
        self.inner()
            .stage_swap(staging, target, preserve_dot_entries, touch_after_preserve)
    }

    fn stage_remove(
        &self,
        target: &Path,
        preserve_dot_entries: bool,
    ) -> io::Result<Option<SwapHandle>> {
        self.inner().stage_remove(target, preserve_dot_entries)
    }

    fn directory_entry_workers(&self, _dir: &Path) -> usize {
        1
    }
}

#[cfg(test)]
pub(super) struct Hooked<H>(pub(super) H);

#[cfg(test)]
impl<H> std::ops::Deref for Hooked<H> {
    type Target = H;

    fn deref(&self) -> &H {
        &self.0
    }
}

#[cfg(test)]
impl<H: Hooks> PackageMaterializer for Hooked<H> {
    fn materialize_package(
        &self,
        entry: &StoreEntry,
        dst: &Path,
        mutable: bool,
        npm_umask: Umask,
    ) -> io::Result<()> {
        self.0.materialize_package(entry, dst, mutable, npm_umask)
    }

    fn copy_for_ingestion(&self, src: &Path, dst: &Path) -> io::Result<()> {
        PackageMaterializer::copy_for_ingestion(self.0.inner(), src, dst)
    }

    fn create_staging(&self, target: &Path) -> io::Result<PathBuf> {
        self.0.create_staging(target)
    }

    fn acquire_project_lock(&self, root_target: &Path) -> io::Result<Box<dyn Send>> {
        self.0.acquire_project_lock(root_target)
    }

    fn stage_swap(
        &self,
        staging: &Path,
        target: &Path,
        preserve_dot_entries: bool,
        touch_after_preserve: Option<&str>,
    ) -> io::Result<SwapHandle> {
        self.0
            .stage_swap(staging, target, preserve_dot_entries, touch_after_preserve)
    }

    fn stage_remove(
        &self,
        target: &Path,
        preserve_dot_entries: bool,
    ) -> io::Result<Option<SwapHandle>> {
        self.0.stage_remove(target, preserve_dot_entries)
    }

    fn commit_swap(&self, handle: SwapHandle) -> io::Result<()> {
        self.0.inner().commit_swap(handle)
    }

    fn rollback_swap(&self, handle: SwapHandle) -> io::Result<()> {
        self.0.inner().rollback_swap(handle)
    }

    fn abort_staging(&self, staging: &Path) -> io::Result<()> {
        self.0.inner().abort_staging(staging)
    }

    fn sweep_stale_siblings(&self, target: &Path) -> io::Result<usize> {
        self.0.inner().sweep_stale_siblings(target)
    }

    fn umask(&self) -> Umask {
        self.0.inner().umask()
    }

    fn directory_entry_workers(&self, dir: &Path) -> usize {
        self.0.directory_entry_workers(dir)
    }
}

#[cfg(test)]
pub(super) fn test_fast_path_opts(
    cwd: &Path,
    home: &Path,
    install: &Path,
    store: &Path,
    cache: &Path,
    argv: &[&str],
) -> FastPathOptions {
    FastPathOptions {
        cwd: cwd.to_path_buf(),
        npm_major: Some(11),
        command: Some(argv[0].to_owned()),
        npm_argv: argv[1..].iter().map(|a| (*a).to_owned()).collect(),
        platform: Platform::detect_best_effort(),
        env: BTreeMap::new(),
        home: Some(home.to_path_buf()),
        runtime: Some(NpmRuntime {
            node_exec_path: install.join("bin/node"),
            npm_dir: install.join("lib/node_modules/npm"),
            node_version: Some("v22.0.0".to_owned()),
        }),
        store_dir: Some(store.to_path_buf()),
        cacache_dir: Some(cache.join("_cacache")),
        fallback_on_root_scripts: false,
        debug: false,
        git: None,
        defer_delete: false,
        prefetch: false,
        resolved_lockfile: None,
        confirmed_by_npm: false,
    }
}

#[cfg(test)]
pub(super) fn staged_siblings(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".npm-reflink-"))
        .collect()
}

#[cfg(test)]
pub(super) fn tree_paths(project: &Path, tree: &str) -> Vec<String> {
    snapshot_tree(&project.join(tree)).into_keys().collect()
}

#[cfg(test)]
pub(super) fn fake_npm(version: &str) -> TempDir {
    let install = TempDir::new().unwrap();
    let npm_dir = install.path().join("lib/node_modules/npm");
    fs::create_dir_all(&npm_dir).unwrap();
    write_json_file(
        &npm_dir.join("package.json"),
        &serde_json::json!({ "name": "npm", "version": version }),
    );
    install
}
