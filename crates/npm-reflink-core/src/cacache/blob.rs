use super::*;

pub(super) enum VerifiedBlob {
    Bytes(Vec<u8>),
    Stream {
        file: fs::File,
        compressed_len: u64,
        path: PathBuf,
    },
}

impl VerifiedBlob {
    pub(super) fn open(integrity: Integrity, path: &Path) -> Result<Option<Self>, CacacheError> {
        let read_err = |source| CacacheError::ReadContent {
            integrity,
            path: path.to_path_buf(),
            source,
        };
        let mut file = match open_content_blob(path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(read_err(source)),
        };
        let meta = file.metadata().map_err(read_err)?;
        if !meta.is_file() {
            return Err(read_err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cacache content path is not a regular file",
            )));
        }
        let file_len = meta.len();
        if file_len <= IN_MEMORY_VERIFY_LIMIT {
            let mut bytes = Vec::with_capacity(file_len as usize);
            file.read_to_end(&mut bytes).map_err(read_err)?;
            verify_digest_bytes(&bytes, integrity, path)?;
            return Ok(Some(Self::Bytes(bytes)));
        }
        let compressed_len = verify_digest_stream(&mut file, integrity, path)?;
        file.seek(SeekFrom::Start(0)).map_err(read_err)?;
        Ok(Some(Self::Stream {
            file,
            compressed_len,
            path: path.to_path_buf(),
        }))
    }

    pub(super) fn unpack(
        self,
        staging: &Path,
        integrity: Integrity,
        hashes: &mut ContentHashes,
    ) -> Result<(), CacacheError> {
        match self {
            Self::Bytes(bytes) => extract_archive_bytes(&bytes, staging, integrity, hashes),
            Self::Stream {
                file,
                compressed_len,
                path,
            } => extract_archive_stream(file, compressed_len, staging, integrity, &path, hashes),
        }
    }
}
