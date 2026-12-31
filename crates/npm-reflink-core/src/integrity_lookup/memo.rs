use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoKey<'a> {
    Tarball(&'a str),
    Packument { url: &'a str, version: &'a str },
    Sha1(Sha1Digest),
}

impl MemoKey<'_> {
    pub fn render(&self) -> String {
        match self {
            Self::Tarball(url) => format!("tarball:{url}"),
            Self::Packument { url, version } => format!("packument:{url}#{version}"),
            Self::Sha1(sha1) => format!("sha1:{}", sha1.to_sri()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct IntegrityMemo {
    pub(super) dir: PathBuf,
}

impl IntegrityMemo {
    pub fn new(store_root: &Path) -> Self {
        Self {
            dir: store_root.join(STORE_VERSION_DIR).join(MEMO_DIR_NAME),
        }
    }

    pub fn get(&self, key: &MemoKey<'_>) -> Option<FoundIntegrity> {
        let value = read_record(&self.dir, &key.render())?;
        let found = FoundIntegrity::parse(&value)?;
        if let MemoKey::Sha1(sha1) = key
            && found.sha1 != Some(*sha1)
        {
            return None;
        }
        Some(found)
    }

    pub fn put(&self, key: &MemoKey<'_>, value: FoundIntegrity) -> io::Result<()> {
        write_record(&self.dir, &key.render(), &value.to_sri())
    }

    pub(super) fn published(&self, packument_url: &str, version: &str) -> Option<PublishedVersion> {
        let value = read_record(&self.dir, &Self::published_key(packument_url, version))?;
        let (time, integrity) = value.split_once(' ').unwrap_or((&value, ""));
        Some(PublishedVersion {
            published_ms: time.parse().ok()?,
            integrity: FoundIntegrity::parse(integrity),
        })
    }

    pub(super) fn put_published(
        &self,
        packument_url: &str,
        version: &str,
        published: &PublishedVersion,
    ) -> io::Result<()> {
        let value = match published.integrity {
            Some(integrity) => format!("{} {}", published.published_ms, integrity.to_sri()),
            None => published.published_ms.to_string(),
        };
        write_record(
            &self.dir,
            &Self::published_key(packument_url, version),
            &value,
        )
    }

    fn published_key(packument_url: &str, version: &str) -> String {
        format!("published:{packument_url}#{version}")
    }

    pub(crate) fn known_sha1s(&self) -> BTreeMap<Integrity, Sha1Digest> {
        let files_in = |dir: &Path| {
            fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|file| file.path())
        };
        files_in(&self.dir)
            .flat_map(|shard| files_in(&shard))
            .filter_map(|record| {
                let record = fs::read_to_string(record).ok()?;
                let (_, value) = record.split_once('\n')?;
                let found = FoundIntegrity::parse(value.strip_suffix('\n')?)?;
                Some((found.sha512, found.sha1?))
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
pub struct ManifestBinsMemo {
    dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestBins {
    pub targets: BTreeSet<String>,
    pub packument: Option<Integrity>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ManifestBinsRecord {
    bins: BTreeSet<String>,
    packument: Option<String>,
}

impl ManifestBinsMemo {
    pub fn new(store_root: &Path) -> Self {
        Self {
            dir: store_root
                .join(STORE_VERSION_DIR)
                .join(MANIFEST_BINS_DIR_NAME),
        }
    }

    pub fn get(&self, packument_url: &str, version: &str) -> Option<ManifestBins> {
        let value = read_record(&self.dir, &Self::key(packument_url, version))?;
        let record = serde_json::from_str::<ManifestBinsRecord>(&value).ok()?;
        let packument = match record.packument {
            None => None,
            Some(raw) => Some(Integrity::parse(&raw).ok()?),
        };
        Some(ManifestBins {
            targets: record.bins,
            packument,
        })
    }

    pub fn put(&self, packument_url: &str, version: &str, bins: &ManifestBins) -> io::Result<()> {
        let record = ManifestBinsRecord {
            bins: bins.targets.clone(),
            packument: bins.packument.map(|integrity| integrity.to_sri()),
        };
        let value = serde_json::to_string(&record).map_err(io::Error::other)?;
        write_record(&self.dir, &Self::key(packument_url, version), &value)
    }

    pub fn record_from_npm(
        &self,
        cacache_dir: Option<&Path>,
        packument_url: &str,
        version: &str,
        targets: &BTreeSet<String>,
    ) -> io::Result<()> {
        let index = cacache_dir.and_then(|dir| cached_packument_integrity(dir, packument_url));
        let current = self.get(packument_url, version);
        if let Some(current) = &current
            && current.targets == *targets
            && current.packument.is_some()
            && current.packument == index
        {
            return Ok(());
        }
        let packument = match (cacache_dir, index) {
            (Some(dir), Some(_)) => read_packument_bin_targets(dir, packument_url, version)
                .ok()
                .filter(|found| found.targets == *targets)
                .map(|found| found.packument),
            _ => None,
        };
        let record = ManifestBins {
            targets: targets.clone(),
            packument,
        };
        if current.as_ref() == Some(&record) {
            return Ok(());
        }
        self.put(packument_url, version, &record)
    }

    fn key(packument_url: &str, version: &str) -> String {
        MemoKey::Packument {
            url: packument_url,
            version,
        }
        .render()
    }
}

pub(super) fn record_path(dir: &Path, rendered: &str) -> PathBuf {
    let hex = hex_lower(&Sha256::digest(rendered.as_bytes()));
    dir.join(&hex[..2]).join(&hex[2..])
}

pub(crate) fn read_record(dir: &Path, rendered: &str) -> Option<String> {
    let mut content = String::new();
    fs::File::open(record_path(dir, rendered))
        .ok()?
        .read_to_string(&mut content)
        .ok()?;
    let (stored_key, value) = content.split_once('\n')?;
    if stored_key != rendered {
        return None;
    }
    value.strip_suffix('\n').map(str::to_owned)
}

pub(crate) fn write_record(dir: &Path, rendered: &str, value: &str) -> io::Result<()> {
    if rendered.contains('\n') || value.contains('\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "record key or value contains a newline",
        ));
    }
    let path = record_path(dir, rendered);
    let (Some(shard), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::other("record path has no parent"));
    };
    fs::create_dir_all(shard)?;
    let tmp = shard.join(format!(
        "{STAGING_PREFIX}{}-{}-{}",
        std::process::id(),
        MEMO_TMP_SEQ.fetch_add(1, Ordering::Relaxed),
        name.to_string_lossy()
    ));
    let write = (|| {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(format!("{rendered}\n{value}\n").as_bytes())?;
        fs::rename(&tmp, &path)
    })();
    if write.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write
}
