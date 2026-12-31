use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TarballRewrite<'a> {
    pub registry: &'a str,
    pub replace_registry_host: &'a str,
}

impl TarballRewrite<'_> {
    fn fetch_url(&self, dist_tarball: &str) -> Option<String> {
        crate::eligibility::dist_tarball_fetch_url(
            dist_tarball,
            self.registry,
            self.replace_registry_host,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrityRequest<'a> {
    pub path: &'a str,
    pub version: Option<&'a str>,
    pub tarball_url: Option<Result<String, &'static str>>,
    pub sha1: Option<Sha1Digest>,
    pub packument_url: Result<String, &'static str>,
    pub rewrite: TarballRewrite<'a>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegritySource {
    Memo,
    Packument,
    Tarball,
    Sha1Tarball,
}

pub trait IntegrityLookup {
    fn lookup(&mut self, req: &IntegrityRequest<'_>) -> Result<FoundIntegrity, String>;

    fn publish_time_ms(&mut self, _packument_url: &str, _version: &str) -> Result<i64, String> {
        Err("npm's cache directory is unknown".to_owned())
    }

    fn fetches_miss(&self) -> bool {
        false
    }

    fn store_entry(&self, _integrity: &Integrity) -> Option<PathBuf> {
        None
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NoLookup;

impl IntegrityLookup for NoLookup {
    fn lookup(&mut self, req: &IntegrityRequest<'_>) -> Result<FoundIntegrity, String> {
        Err(if req.sha1.is_some() {
            SHA1_MISS.to_owned()
        } else {
            "no integrity memo, and npm's cache directory is unknown".to_owned()
        })
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LookupStats {
    pub memo: usize,
    pub packument: usize,
    pub tarball: usize,
    pub sha1: usize,
    pub miss: usize,
    pub elapsed: Duration,
}

impl LookupStats {
    pub fn total(&self) -> usize {
        self.memo + self.packument + self.tarball + self.sha1 + self.miss
    }
}

#[derive(Debug, Clone)]
pub struct LocalLookup {
    store: Option<Store>,
    memo: Option<IntegrityMemo>,
    cacache_dir: Option<PathBuf>,
    fetch_misses: bool,
    fetchable_miss: bool,
    pub stats: LookupStats,
}

impl LocalLookup {
    pub fn new(store_root: Option<&Path>, cacache_dir: Option<PathBuf>) -> Self {
        Self {
            store: store_root.map(Store::new),
            memo: store_root.map(IntegrityMemo::new),
            cacache_dir,
            fetch_misses: false,
            fetchable_miss: false,
            stats: LookupStats::default(),
        }
    }

    pub fn fetching_misses(mut self, fetch_misses: bool) -> Self {
        self.fetch_misses = fetch_misses;
        self
    }

    fn remember(&self, key: &MemoKey<'_>, found: FoundIntegrity) {
        if let Some(memo) = &self.memo {
            let _ = memo.put(key, found);
        }
    }

    fn lookup_inner(
        &mut self,
        req: &IntegrityRequest<'_>,
    ) -> Result<(FoundIntegrity, IntegritySource), String> {
        if let Some(sha1) = req.sha1 {
            let key = MemoKey::Sha1(sha1);
            if let Some(found) = self.memo.as_ref().and_then(|m| m.get(&key)) {
                return Ok((found, IntegritySource::Memo));
            }
            let tarball_url = req.tarball_url.as_ref().and_then(|url| url.as_deref().ok());
            let found = self
                .cacache_dir
                .as_deref()
                .and_then(|dir| {
                    map_sha1(dir, sha1, tarball_url).or_else(|| {
                        if req.tarball_url.is_some() {
                            return None;
                        }
                        let url = req.packument_url.as_deref().ok()?;
                        let dist = read_packument_dist(dir, url, req.version?).ok()?;
                        let fetched = req.rewrite.fetch_url(dist.tarball.as_deref()?)?;
                        map_sha1(dir, sha1, Some(&fetched))
                    })
                })
                .ok_or_else(|| {
                    self.fetchable_miss = true;
                    SHA1_MISS.to_owned()
                })?;
            self.remember(&key, found);
            return Ok((found, IntegritySource::Sha1Tarball));
        }

        let miss = |why: &dyn fmt::Display| format!("no integrity memo, and {why}");
        let version = req.version.unwrap_or_default();
        let tarball_url = match &req.tarball_url {
            Some(Ok(url)) => Some(url.as_str()),
            Some(Err(why)) => return Err((*why).to_owned()),
            None => None,
        };
        if let Some(url) = tarball_url {
            return self.resolved_integrity(url);
        }

        let key = match &req.packument_url {
            Ok(url) if !version.is_empty() => Some(MemoKey::Packument { url, version }),
            _ => None,
        };
        if let Some(found) = key.and_then(|k| self.memo.as_ref().and_then(|m| m.get(&k))) {
            return Ok((found, IntegritySource::Memo));
        }
        let cacache_dir = self
            .cacache_dir
            .as_deref()
            .ok_or_else(|| miss(&"npm's cache directory is unknown"))?;
        let found = match packument_integrity(cacache_dir, req, version) {
            Ok(found) => found,
            Err((why, npm_would_fetch)) => {
                self.fetchable_miss = npm_would_fetch;
                return Err(miss(&why));
            }
        };
        if let Some(key) = key {
            self.remember(&key, found);
        }
        Ok((found, IntegritySource::Packument))
    }

    fn read_publish_time(&mut self, packument_url: &str, version: &str) -> Result<i64, String> {
        let remembered = self
            .memo
            .as_ref()
            .and_then(|memo| memo.publish_time(packument_url, version));
        if let Some(published_ms) = remembered {
            return Ok(published_ms);
        }
        let cacache_dir = self
            .cacache_dir
            .as_deref()
            .ok_or("npm's cache directory is unknown")?;
        let found =
            read_published_version(cacache_dir, packument_url, version).map_err(|miss| {
                self.fetchable_miss = miss.npm_would_fetch();
                miss.to_string()
            })?;
        if let Some(memo) = &self.memo {
            let _ = memo.put_publish_time(packument_url, version, found.published_ms);
        }
        if let Some(integrity) = dist_integrity(&found.dist) {
            let key = MemoKey::Packument {
                url: packument_url,
                version,
            };
            self.remember(&key, integrity);
        }
        Ok(found.published_ms)
    }

    fn resolved_integrity(
        &mut self,
        url: &str,
    ) -> Result<(FoundIntegrity, IntegritySource), String> {
        let key = MemoKey::Tarball(url);
        let memo = self.memo.as_ref().and_then(|m| m.get(&key));
        let Some(cacache_dir) = self.cacache_dir.as_deref() else {
            return memo
                .map(|found| (found, IntegritySource::Memo))
                .ok_or_else(|| {
                    "no integrity memo, and npm's cache directory is unknown".to_owned()
                });
        };
        let mut superseded = false;
        if let Some(found) = memo {
            match memo_against_cache(cacache_dir, url, found) {
                MemoCheck::Agrees => return Ok((found, IntegritySource::Memo)),
                MemoCheck::RequestDependent => {
                    return Err(TarballMiss::RequestDependent.to_string());
                }
                MemoCheck::Superseded => superseded = true,
            }
        }
        match read_tarball_integrity(cacache_dir, url) {
            Ok(found) => {
                self.remember(&key, found);
                Ok((found, IntegritySource::Tarball))
            }
            Err(TarballMiss::RequestDependent) => Err(TarballMiss::RequestDependent.to_string()),
            Err(why) if superseded => Err(format!(
                "npm's newer cached tarball replaces the integrity memo, and {why}"
            )),
            Err(why) => {
                self.fetchable_miss =
                    matches!(why, TarballMiss::NotCached | TarballMiss::ContentMissing);
                Err(format!("no integrity memo, and {why}"))
            }
        }
    }
}

fn dist_sha1(dist: &PackumentDist) -> Option<Sha1Digest> {
    dist.shasum.as_deref().and_then(Sha1Digest::from_hex)
}

fn dist_integrity(dist: &PackumentDist) -> Option<FoundIntegrity> {
    Some(FoundIntegrity {
        sha512: Integrity::parse(dist.integrity.as_deref()?).ok()?,
        sha1: dist_sha1(dist),
    })
}

fn packument_integrity(
    cacache_dir: &Path,
    req: &IntegrityRequest<'_>,
    version: &str,
) -> Result<FoundIntegrity, (String, bool)> {
    let url = req
        .packument_url
        .as_deref()
        .map_err(|why| ((*why).to_owned(), false))?;
    if version.is_empty() {
        return Err(("the lockfile entry has no version".to_owned(), false));
    }
    let dist = read_packument_dist(cacache_dir, url, version)
        .map_err(|why| (why.to_string(), why != PackumentMiss::Unparseable))?;
    if let Some(found) = dist_integrity(&dist) {
        return Ok(found);
    }
    let sha1 = dist_sha1(&dist).ok_or_else(|| {
        let why = "the cached packument has no dist integrity";
        (why.to_owned(), false)
    })?;
    let fetched = dist
        .tarball
        .as_deref()
        .and_then(|t| req.rewrite.fetch_url(t));
    map_sha1(cacache_dir, sha1, fetched.as_deref()).ok_or_else(|| {
        let why = "no cached tarball matches the packument's shasum";
        (why.to_owned(), true)
    })
}

impl IntegrityLookup for LocalLookup {
    fn lookup(&mut self, req: &IntegrityRequest<'_>) -> Result<FoundIntegrity, String> {
        let start = Instant::now();
        self.fetchable_miss = false;
        let result = self.lookup_inner(req);
        self.stats.elapsed += start.elapsed();
        match &result {
            Ok((_, IntegritySource::Memo)) => self.stats.memo += 1,
            Ok((_, IntegritySource::Packument)) => self.stats.packument += 1,
            Ok((_, IntegritySource::Tarball)) => self.stats.tarball += 1,
            Ok((_, IntegritySource::Sha1Tarball)) => self.stats.sha1 += 1,
            Err(_) => self.stats.miss += 1,
        }
        result.map(|(found, _)| found)
    }

    fn publish_time_ms(&mut self, packument_url: &str, version: &str) -> Result<i64, String> {
        let start = Instant::now();
        self.fetchable_miss = false;
        let published = self.read_publish_time(packument_url, version);
        self.stats.elapsed += start.elapsed();
        published
    }

    fn fetches_miss(&self) -> bool {
        self.fetch_misses && self.fetchable_miss
    }

    fn store_entry(&self, integrity: &Integrity) -> Option<PathBuf> {
        let entry = self.store.as_ref()?.lookup(integrity)?;
        Some(entry.path().to_owned())
    }
}
