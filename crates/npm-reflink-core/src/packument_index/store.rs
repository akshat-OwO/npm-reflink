use super::*;

#[derive(Debug, Clone)]
pub struct PackumentIndexStore {
    dir: PathBuf,
}

impl PackumentIndexStore {
    pub fn new(store_root: &Path) -> Self {
        Self {
            dir: store_root.join(STORE_VERSION_DIR).join(PACKUMENT_INDEX_DIR),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn index_path(&self, integrity: &Integrity) -> PathBuf {
        let hex = integrity.hex();
        self.dir.join(&hex[..2]).join(&hex[2..])
    }

    pub fn build_from_cacache(
        &self,
        cacache_dir: &Path,
        integrity: &Integrity,
        force: bool,
    ) -> Result<BuildOutcome, PackumentIndexError> {
        let target = self.index_path(integrity);
        if !force && target.is_file() {
            return Ok(BuildOutcome::Present);
        }
        let Some(bytes) = read_verified_content(cacache_dir, integrity).map_err(|source| {
            PackumentIndexError::Io {
                path: cacache_dir.to_path_buf(),
                source,
            }
        })?
        else {
            return Ok(BuildOutcome::NotCached);
        };
        let index = build_from_bytes(*integrity, &bytes)?;
        let encoded =
            serde_json::to_vec(&index).map_err(|source| PackumentIndexError::Serialize {
                integrity: *integrity,
                source,
            })?;
        write_atomic(&target, &encoded)?;
        Ok(BuildOutcome::Built)
    }

    pub fn ingest_raw_packument(
        &self,
        src_path: &Path,
        encoding: Option<&str>,
        cacache_dir: &Path,
        delete_src: bool,
    ) -> Result<IngestRawOutcome, PackumentIndexError> {
        struct CleanupFile(Option<PathBuf>);
        impl Drop for CleanupFile {
            fn drop(&mut self) {
                if let Some(path) = self.0.take() {
                    let _ = fs::remove_file(path);
                }
            }
        }

        let meta = fs::symlink_metadata(src_path).map_err(|source| PackumentIndexError::Io {
            path: src_path.to_path_buf(),
            source,
        })?;
        if !meta.file_type().is_file() {
            return Err(PackumentIndexError::Io {
                path: src_path.to_path_buf(),
                source: io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "raw packument source must be a regular file",
                ),
            });
        }
        let _cleanup = CleanupFile(delete_src.then(|| src_path.to_path_buf()));

        let normalized_encoding = encoding.map(|enc| enc.trim().to_ascii_lowercase());
        let is_gzip = match normalized_encoding.as_deref() {
            None | Some("" | "identity") => false,
            Some("gzip" | "x-gzip") => true,
            Some(other) => {
                return Err(PackumentIndexError::UnsupportedEncoding {
                    encoding: other.to_owned(),
                });
            }
        };

        let raw = fs::read(src_path).map_err(|source| PackumentIndexError::Io {
            path: src_path.to_path_buf(),
            source,
        })?;

        let uncompressed = if is_gzip {
            let mut decoder = MultiGzDecoder::new(&raw[..]).take(MAX_PACKUMENT_BYTES + 1);
            let mut out = Vec::with_capacity(raw.len().saturating_mul(5).min(16 * 1024 * 1024));
            decoder
                .read_to_end(&mut out)
                .map_err(|source| PackumentIndexError::Decompress {
                    path: src_path.to_path_buf(),
                    source,
                })?;
            if out.len() as u64 > MAX_PACKUMENT_BYTES {
                return Err(PackumentIndexError::Decompress {
                    path: src_path.to_path_buf(),
                    source: io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("decompressed packument exceeds {MAX_PACKUMENT_BYTES} byte limit"),
                    ),
                });
            }
            out
        } else {
            if raw.len() as u64 > MAX_PACKUMENT_BYTES {
                return Err(PackumentIndexError::Decompress {
                    path: src_path.to_path_buf(),
                    source: io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("packument exceeds {MAX_PACKUMENT_BYTES} byte limit"),
                    ),
                });
            }
            raw
        };

        let digest: [u8; 64] = Sha512::digest(&uncompressed).into();
        let integrity = Integrity::from_sha512_bytes(digest);
        let body_path = content_path(cacache_dir, &integrity);
        if !body_path.is_file() {
            write_cacache_content_atomic(&body_path, &uncompressed)?;
        }

        let index_path = self.index_path(&integrity);
        let indexed = if index_path.is_file() {
            true
        } else if let Ok(index) = build_from_bytes(integrity, &uncompressed) {
            let encoded = serde_json::to_vec(&index)
                .map_err(|source| PackumentIndexError::Serialize { integrity, source })?;
            write_atomic(&index_path, &encoded)?;
            true
        } else {
            false
        };

        Ok(IngestRawOutcome {
            integrity,
            size: uncompressed.len() as u64,
            body_path,
            index_path,
            indexed,
        })
    }
}
