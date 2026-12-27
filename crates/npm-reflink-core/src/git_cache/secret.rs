use super::*;

const SPLIT_KEYS: &[u8] = b"npm-reflink-keys-v1";

#[derive(Clone, Copy)]
enum Purpose {
    Git,
    Build,
}

impl GitMemo {
    pub fn secret(&self) -> io::Result<Option<KeySecret>> {
        self.read_key(Purpose::Git)
    }

    pub(crate) fn build_secret(&self) -> io::Result<Option<KeySecret>> {
        self.read_key(Purpose::Build)
    }

    fn read_key(&self, purpose: Purpose) -> io::Result<Option<KeySecret>> {
        let bytes = match fs::read(self.dir.join(SECRET_FILE_NAME)) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        };
        let key = match bytes.strip_prefix(SPLIT_KEYS) {
            Some(keys) if keys.len() == 2 * SECRET_LEN => match purpose {
                Purpose::Git => &keys[..SECRET_LEN],
                Purpose::Build => &keys[SECRET_LEN..],
            },
            _ => bytes.as_slice(),
        };
        KeySecret::from_bytes(key).map(Some).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid Package Store key file")
        })
    }

    pub(crate) fn invalidate_builds(&self) -> io::Result<()> {
        let Some(git) = self.secret()? else {
            return Ok(());
        };
        crate::store::ensure_sandbox_store_io(&self.dir)?;
        let mut build = [0u8; SECRET_LEN];
        getrandom::fill(&mut build).map_err(|err| io::Error::other(err.to_string()))?;
        let bytes = [SPLIT_KEYS, git.as_bytes(), &build].concat();
        let tmp = self.temporary_key_path();
        let result = write_private(&tmp, &bytes)
            .and_then(|()| fs::rename(&tmp, self.dir.join(SECRET_FILE_NAME)));
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result?;
        #[cfg(unix)]
        fs::File::open(&self.dir)?.sync_all()?;
        Ok(())
    }

    fn temporary_key_path(&self) -> PathBuf {
        self.dir.join(format!(
            "{STAGING_PREFIX}{}-{}-{SECRET_FILE_NAME}",
            std::process::id(),
            SECRET_TMP_SEQ.fetch_add(1, Ordering::Relaxed),
        ))
    }

    pub fn secret_or_create(&self) -> io::Result<KeySecret> {
        self.key_or_create(Purpose::Git)
    }

    pub(crate) fn build_secret_or_create(&self) -> io::Result<KeySecret> {
        self.key_or_create(Purpose::Build)
    }

    fn key_or_create(&self, purpose: Purpose) -> io::Result<KeySecret> {
        if let Some(secret) = self.read_key(purpose)? {
            return Ok(secret);
        }
        crate::store::ensure_sandbox_store_io(&self.dir)?;
        fs::create_dir_all(&self.dir)?;
        let mut bytes = [0u8; SECRET_LEN];
        getrandom::fill(&mut bytes).map_err(|err| io::Error::other(err.to_string()))?;
        let path = self.dir.join(SECRET_FILE_NAME);
        let tmp = self.temporary_key_path();
        let linked = write_private(&tmp, &bytes).and_then(|()| fs::hard_link(&tmp, &path));
        let _ = fs::remove_file(&tmp);
        match linked {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => match write_private(&path, &bytes) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err),
            },
        }
        self.read_key(purpose)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Git memo secret vanished"))
    }
}
