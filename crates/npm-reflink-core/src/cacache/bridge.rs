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
        let Some(blob) = VerifiedBlob::open(*integrity, blob_path)? else {
            return Ok(None);
        };
        self.ingest_unpacked(*integrity, |staging, hashes| {
            blob.unpack(staging, *integrity, hashes)
        })
        .map(Some)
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
                    .map(|outcome| (integrity, outcome));
                crate::progress::advance(1);
                outcome
            })
            .collect::<Result<Vec<_>, CacacheError>>()?;

        let mut report = Report::default();
        for (integrity, outcome) in outcomes {
            match outcome {
                BridgeOutcome::Hit(_) => report.hits.push(integrity),
                BridgeOutcome::Bridged(_) => report.bridged.push(integrity),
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
        self.ingest_unpacked(*integrity, |staging, hashes| {
            extract_archive_bytes(bytes, staging, *integrity, hashes)
        })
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
        self.ingest_unpacked(*integrity, |staging, hashes| {
            extract_archive_reader(reader, None, staging, *integrity, source, hashes)
        })
        .map(BridgeOutcome::Bridged)
    }

    fn ingest_unpacked(
        &self,
        integrity: Integrity,
        unpack: impl FnOnce(&Path, &mut ContentHashes) -> Result<(), CacacheError>,
    ) -> Result<StoreEntry, CacacheError> {
        let mut unpack_err: Option<CacacheError> = None;
        let res = self.store.ingest_tarball(&integrity, |staging, hashes| {
            unpack(staging, hashes).map_err(|err| {
                unpack_err = Some(err);
                io::Error::other("tarball extraction failed")
            })
        });
        if let Some(err) = unpack_err {
            return Err(err);
        }
        res.map_err(CacacheError::from)
    }
}
