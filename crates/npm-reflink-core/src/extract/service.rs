use super::*;

#[derive(Debug, Clone)]
pub struct ExtractService<M> {
    bridge: CacacheBridge,
    materializer: M,
}

impl<M: PackageMaterializer> ExtractService<M> {
    pub fn new(bridge: CacacheBridge, materializer: M) -> Self {
        Self {
            bridge,
            materializer,
        }
    }

    pub fn bridge(&self) -> &CacacheBridge {
        &self.bridge
    }

    pub fn materializer(&self) -> &M {
        &self.materializer
    }

    pub fn extract(
        &self,
        integrity: &Integrity,
        dest: &Path,
        private_files: PrivateFiles,
        manifest_bins: Option<&BTreeSet<String>>,
        staging_tag: &str,
        npm_umask: Umask,
    ) -> Result<ExtractOutcome, ExtractError> {
        let staging = staging_path(dest, staging_tag).ok_or_else(|| ExtractError::InvalidPath {
            path: dest.to_path_buf(),
        })?;
        if npm_umask.clears_execute() {
            return Ok(ExtractOutcome::Miss(MissReason::UmaskClearsExecute));
        }

        let _store_guard = self.bridge.store().read_guard().map_err(Box::new)?;
        let (entry, source) = match self.resolve_entry(integrity) {
            Ok(found) => found,
            Err(reason) => return Ok(ExtractOutcome::Miss(reason)),
        };
        let _ = self.bridge.store().touch(&entry);

        if !dest_accepts_package(dest)? {
            return Ok(ExtractOutcome::Miss(MissReason::DestOccupied));
        }

        let mutable = match private_files {
            PrivateFiles::Always => true,
            PrivateFiles::WhenEntryNeedsThem => needs_mutable(entry.path(), true),
            PrivateFiles::WhenScriptsIgnored => needs_mutable(entry.path(), false),
        } || (cfg!(not(unix)) && !bin_targets(entry.path()).is_empty());
        if let Some(parent) = staging.parent() {
            fs::create_dir_all(parent).map_err(|source| ExtractError::Io {
                action: "create",
                path: parent.to_path_buf(),
                source,
            })?;
        }

        let mut guard = StagingCleanup::new(staging.clone());
        self.materializer
            .materialize_package(&entry, &staging, mutable, npm_umask)
            .map_err(|source| ExtractError::Io {
                action: "materialize",
                path: staging.clone(),
                source,
            })?;
        #[cfg(unix)]
        if !mutable || manifest_bins.is_some_and(|bins| !bins.is_empty()) {
            prepare_bin_targets(
                &staging,
                self.materializer.umask().union(npm_umask),
                manifest_bins,
            )?;
        }
        #[cfg(not(unix))]
        let _ = manifest_bins;

        match place_staged(&staging, dest)? {
            Placement::Placed => {
                guard.disarm();
                self.bridge.store().note_used([&entry]);
                Ok(ExtractOutcome::Hit { source, mutable })
            }
            Placement::Occupied => Ok(ExtractOutcome::Miss(MissReason::DestOccupied)),
        }
    }

    pub fn ingest(
        &self,
        integrity: &Integrity,
        src: &Path,
        npm_umask: Umask,
    ) -> Result<IngestOutcome, ExtractError> {
        if !src.is_absolute() {
            return Err(ExtractError::InvalidPath {
                path: src.to_path_buf(),
            });
        }
        let _store_guard = self.bridge.store().read_guard().map_err(Box::new)?;
        if self.bridge.store().lookup(integrity).is_some() {
            return Ok(IngestOutcome::Present);
        }
        match self.bridge.ensure(integrity) {
            Ok(BridgeOutcome::Hit(_)) => return Ok(IngestOutcome::Present),
            Ok(BridgeOutcome::Bridged(_)) => return Ok(IngestOutcome::Bridged),
            Ok(BridgeOutcome::Missing) | Err(_) => {}
        }

        let nested = src.join("node_modules");
        if fs::symlink_metadata(&nested).is_ok() {
            return Ok(IngestOutcome::SkippedNestedNodeModules);
        }
        if self.materializer.umask().union(npm_umask).clears_execute() {
            return Ok(IngestOutcome::SkippedMaskedModes);
        }

        let mut saw_nested = false;
        let result = self.bridge.store().ingest_with(integrity, |dst| {
            self.materializer.copy_for_ingestion(src, dst)?;
            if fs::symlink_metadata(dst.join("node_modules")).is_ok() {
                saw_nested = true;
                return Err(io::Error::other(
                    "nested node_modules appeared during ingest",
                ));
            }
            Ok(())
        });
        match result {
            Ok(_) => Ok(IngestOutcome::Copied),
            Err(_) if saw_nested => Ok(IngestOutcome::SkippedNestedNodeModules),
            Err(err) => Err(ExtractError::Store(Box::new(err))),
        }
    }

    pub fn ingest_cached(&self, integrity: &Integrity) -> Result<IngestOutcome, ExtractError> {
        let _store_guard = self.bridge.store().read_guard().map_err(Box::new)?;
        if self.bridge.store().lookup(integrity).is_some() {
            return Ok(IngestOutcome::Present);
        }
        match self.bridge.ensure(integrity) {
            Ok(BridgeOutcome::Hit(_)) => Ok(IngestOutcome::Present),
            Ok(BridgeOutcome::Bridged(_)) => Ok(IngestOutcome::Bridged),
            Ok(BridgeOutcome::Missing) => Ok(IngestOutcome::NotCached),
            Err(err) => Err(ExtractError::Io {
                action: "bridge",
                path: self.bridge.content_path(integrity),
                source: io::Error::other(err.to_string()),
            }),
        }
    }

    pub fn ingest_stream<R: io::Read>(
        &self,
        integrity: &Integrity,
        reader: R,
        source: &Path,
    ) -> Result<IngestOutcome, ExtractError> {
        let _store_guard = self.bridge.store().read_guard().map_err(Box::new)?;
        match self.bridge.ensure_stream(integrity, reader, source) {
            Ok(BridgeOutcome::Hit(_)) => Ok(IngestOutcome::Present),
            Ok(BridgeOutcome::Bridged(_)) => Ok(IngestOutcome::Streamed),
            Ok(BridgeOutcome::Missing) => Ok(IngestOutcome::NotCached),
            Err(err) => Err(ExtractError::Io {
                action: "stream",
                path: source.to_path_buf(),
                source: io::Error::other(err.to_string()),
            }),
        }
    }

    pub fn ingest_cached_found(
        &self,
        sha512: Option<Integrity>,
        sha1: Option<Sha1Digest>,
        tarball_url: Option<&str>,
    ) -> Result<Option<(FoundIntegrity, IngestOutcome)>, ExtractError> {
        let _store_guard = self.bridge.store().read_guard().map_err(Box::new)?;
        let bridge_err = |path: PathBuf, err: CacacheError| ExtractError::Io {
            action: "bridge",
            path,
            source: io::Error::other(err.to_string()),
        };
        let (found, outcome) = match (sha512, sha1) {
            (Some(sha512), sha1) => {
                let cacache = self.bridge.cacache_dir();
                let found = FoundIntegrity {
                    sha512,
                    sha1: sha1.filter(|sha1| cached_tarball_matches_sha1(cacache, &sha512, *sha1)),
                };
                let alias = sha1.map(|sha1| sha1_content_path(cacache, &sha1.0));
                let outcome = self
                    .bridge
                    .ensure_with_alias(&sha512, alias.as_deref())
                    .map_err(|err| bridge_err(self.bridge.content_path(&sha512), err))?;
                (found, outcome)
            }
            (None, Some(sha1)) => {
                let Some((found, bytes)) =
                    read_sha1_tarball(self.bridge.cacache_dir(), sha1, tarball_url)
                else {
                    return Ok(None);
                };
                let outcome = self
                    .bridge
                    .ensure_hashed_bytes(&found.sha512, &bytes)
                    .map_err(|err| bridge_err(self.bridge.content_path(&found.sha512), err))?;
                (found, outcome)
            }
            (None, None) => return Ok(None),
        };
        let outcome = match outcome {
            BridgeOutcome::Hit(_) => IngestOutcome::Present,
            BridgeOutcome::Bridged(_) => IngestOutcome::Bridged,
            BridgeOutcome::Missing => IngestOutcome::NotCached,
        };
        Ok(Some((found, outcome)))
    }

    fn resolve_entry(
        &self,
        integrity: &Integrity,
    ) -> Result<(StoreEntry, EntrySource), MissReason> {
        if let Some(entry) = self.bridge.store().lookup(integrity) {
            let entry = if entry.kind() == EntryKind::ReadOnly {
                self.bridge.store().migrate(&entry).unwrap_or(entry)
            } else {
                entry
            };
            return Ok((entry, EntrySource::Store));
        }
        match self.bridge.ensure(integrity) {
            Ok(BridgeOutcome::Hit(entry)) => Ok((entry, EntrySource::Store)),
            Ok(BridgeOutcome::Bridged(entry)) => Ok((entry, EntrySource::Cacache)),
            Ok(BridgeOutcome::Missing) => Err(MissReason::NotCached),
            Err(err) => Err(MissReason::BridgeFailed(err.to_string())),
        }
    }
}
