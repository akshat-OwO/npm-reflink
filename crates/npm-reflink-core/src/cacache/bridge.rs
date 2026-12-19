use super::*;

#[derive(Debug, Clone)]
pub struct CacacheBridge {
    store: Store,
    cacache_dir: PathBuf,
}

impl CacacheBridge {
    pub fn new(store: Store, cacache_dir: impl Into<PathBuf>) -> Self {
        Self {
            store,
            cacache_dir: cacache_dir.into(),
        }
    }

    pub fn from_npm_cache(store: Store, npm_cache_dir: impl AsRef<Path>) -> Self {
        Self::new(store, npm_cache_dir.as_ref().join(CACACHE_DIR_NAME))
    }

    pub fn open_default(store: Store) -> Result<Self, CacacheError> {
        Ok(Self::new(store, default_cacache_dir()?))
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn cacache_dir(&self) -> &Path {
        &self.cacache_dir
    }

    pub fn content_path(&self, integrity: &Integrity) -> PathBuf {
        content_path(&self.cacache_dir, integrity)
    }

    pub fn ensure(&self, integrity: &Integrity) -> Result<BridgeOutcome, CacacheError> {
        self.ensure_with_alias(integrity, None)
    }

    pub fn ensure_with_alias(
        &self,
        integrity: &Integrity,
        alias: Option<&Path>,
    ) -> Result<BridgeOutcome, CacacheError> {
        if let Some(entry) = self.store.lookup(integrity) {
            return Ok(BridgeOutcome::Hit(entry));
        }

        let damaged = match self.bridge_blob(integrity, &self.content_path(integrity)) {
            Ok(Some(entry)) => return Ok(BridgeOutcome::Bridged(entry)),
            Ok(None) => None,
            Err(err @ CacacheError::IntegrityMismatch { .. }) if alias.is_some() => Some(err),
            Err(err) => return Err(err),
        };
        let Some(alias) = alias else {
            return Ok(BridgeOutcome::Missing);
        };
        match self.bridge_blob(integrity, alias) {
            Ok(Some(entry)) => Ok(BridgeOutcome::Bridged(entry)),
            Ok(None) | Err(CacacheError::IntegrityMismatch { .. }) => match damaged {
                Some(err) => Err(err),
                None => Ok(BridgeOutcome::Missing),
            },
            Err(err) => Err(err),
        }
    }

    fn bridge_blob(
        &self,
        integrity: &Integrity,
        blob_path: &Path,
    ) -> Result<Option<StoreEntry>, CacacheError> {
        let blob_path = blob_path.to_path_buf();
        let mut file = match open_content_blob(&blob_path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(source) => {
                return Err(CacacheError::ReadContent {
                    integrity: *integrity,
                    path: blob_path,
                    source,
                });
            }
        };

        let meta = file
            .metadata()
            .map_err(|source| CacacheError::ReadContent {
                integrity: *integrity,
                path: blob_path.clone(),
                source,
            })?;

        if !meta.is_file() {
            return Err(CacacheError::ReadContent {
                integrity: *integrity,
                path: blob_path,
                source: io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "cacache content path is not a regular file",
                ),
            });
        }

        let file_len = meta.len();
        if file_len <= IN_MEMORY_VERIFY_LIMIT {
            let mut bytes = Vec::with_capacity(file_len as usize);
            file.read_to_end(&mut bytes)
                .map_err(|source| CacacheError::ReadContent {
                    integrity: *integrity,
                    path: blob_path.clone(),
                    source,
                })?;

            verify_digest_bytes(&bytes, *integrity, &blob_path)?;

            self.ingest_verified_bytes(*integrity, &bytes).map(Some)
        } else {
            let compressed_len = verify_digest_stream(&mut file, *integrity, &blob_path)?;
            file.seek(SeekFrom::Start(0))
                .map_err(|source| CacacheError::ReadContent {
                    integrity: *integrity,
                    path: blob_path.clone(),
                    source,
                })?;

            self.ingest_verified_stream(*integrity, file, compressed_len, &blob_path)
                .map(Some)
        }
    }

    pub fn ensure_all(&self, integrities: &[Integrity]) -> Result<Report, CacacheError> {
        self.ensure_all_with_aliases(integrities, &BTreeMap::new())
    }

    pub fn ensure_all_with_aliases(
        &self,
        integrities: &[Integrity],
        aliases: &BTreeMap<Integrity, PathBuf>,
    ) -> Result<Report, CacacheError> {
        let unique: Vec<Integrity> = integrities
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let outcomes: Vec<(Integrity, BridgeOutcome)> = unique
            .into_par_iter()
            .map(|integrity| {
                let outcome = self
                    .ensure_with_alias(&integrity, aliases.get(&integrity).map(PathBuf::as_path))
                    .map(|outcome| match outcome {
                        BridgeOutcome::Bridged(entry) => {
                            BridgeOutcome::Bridged(entry.with_last_used_from_disk())
                        }
                        outcome => outcome,
                    })
                    .map(|outcome| (integrity, outcome));
                crate::progress::advance(1);
                outcome
            })
            .collect::<Result<Vec<_>, CacacheError>>()?;

        let mut report = Report::default();
        for (integrity, outcome) in outcomes {
            match outcome {
                BridgeOutcome::Hit(entry) => {
                    report.hits.push(integrity);
                    report.entries.insert(integrity, entry);
                }
                BridgeOutcome::Bridged(entry) => {
                    report.bridged.push(integrity);
                    report.entries.insert(integrity, entry);
                }
                BridgeOutcome::Missing => report.missing.push(integrity),
            }
        }
        Ok(report)
    }

    pub(crate) fn ensure_hashed_bytes(
        &self,
        integrity: &Integrity,
        bytes: &[u8],
    ) -> Result<BridgeOutcome, CacacheError> {
        if let Some(entry) = self.store.lookup(integrity) {
            return Ok(BridgeOutcome::Hit(entry));
        }
        self.ingest_verified_bytes(*integrity, bytes)
            .map(BridgeOutcome::Bridged)
    }

    pub fn ensure_stream<R: Read>(
        &self,
        integrity: &Integrity,
        reader: R,
        source: &Path,
    ) -> Result<BridgeOutcome, CacacheError> {
        if let Some(entry) = self.store.lookup(integrity) {
            return Ok(BridgeOutcome::Hit(entry));
        }
        let mut extract_err: Option<CacacheError> = None;
        let res = self.store.ingest_with(integrity, |staging| {
            match extract_archive_reader(reader, None, staging, *integrity, source) {
                Ok(()) => Ok(()),
                Err(err) => {
                    extract_err = Some(err);
                    Err(io::Error::other("tarball extraction failed"))
                }
            }
        });
        if let Some(err) = extract_err {
            return Err(err);
        }
        res.map(BridgeOutcome::Bridged).map_err(CacacheError::from)
    }

    fn ingest_verified_bytes(
        &self,
        integrity: Integrity,
        bytes: &[u8],
    ) -> Result<StoreEntry, CacacheError> {
        let mut extract_err: Option<CacacheError> = None;
        let res = self.store.ingest_with(&integrity, |staging| {
            match extract_archive_bytes(bytes, staging, integrity) {
                Ok(()) => Ok(()),
                Err(err) => {
                    extract_err = Some(err);
                    Err(io::Error::other("cacache extraction failed"))
                }
            }
        });
        if let Some(err) = extract_err {
            return Err(err);
        }
        res.map_err(CacacheError::from)
    }

    pub(super) fn ingest_verified_stream(
        &self,
        integrity: Integrity,
        file: fs::File,
        compressed_len: u64,
        blob_path: &Path,
    ) -> Result<StoreEntry, CacacheError> {
        let mut extract_err: Option<CacacheError> = None;
        let res = self.store.ingest_with(&integrity, |staging| {
            match extract_archive_stream(file, compressed_len, staging, integrity, blob_path) {
                Ok(()) => Ok(()),
                Err(err) => {
                    extract_err = Some(err);
                    Err(io::Error::other("cacache extraction failed"))
                }
            }
        });
        if let Some(err) = extract_err {
            return Err(err);
        }
        res.map_err(CacacheError::from)
    }
}
