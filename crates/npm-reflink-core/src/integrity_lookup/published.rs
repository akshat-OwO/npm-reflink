use std::sync::{Mutex, PoisonError};

use rayon::prelude::*;

use super::{
    lookup::{LocalLookup, dist_integrity},
    packument::VersionsSeed,
    *,
};
use crate::iso_time::iso_time_ms;

const TOO_NEW: &str = "this version was published after the cutoff date";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReleaseAgeRequest<'a> {
    pub path: &'a str,
    pub packument_url: &'a str,
    pub version: &'a str,
    pub cutoff_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PublishedVersion {
    pub(super) published_ms: i64,
    pub(super) integrity: Option<FoundIntegrity>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PublishTimeMiss {
    UnknownCache,
    NotCached,
    Abbreviated,
    VersionMissing,
    NotListed,
}

impl fmt::Display for PublishTimeMiss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnknownCache => "npm's cache directory is unknown",
            Self::NotCached => "no cached packument says when this version was published",
            Self::Abbreviated => "the cached packument leaves out publish times",
            Self::VersionMissing => "the cached packument does not list this version",
            Self::NotListed => "the registry does not say when this version was published",
        })
    }
}

type PackumentVersion = (String, String);

type ReadVersion = Result<PublishedVersion, PublishTimeMiss>;

#[derive(Debug, Clone)]
struct DeferredCheck {
    path: String,
    version: PackumentVersion,
    cutoff_ms: i64,
}

#[derive(Debug, Clone, Default)]
pub(super) struct PublishTimes {
    read: BTreeMap<PackumentVersion, (IntegritySource, ReadVersion)>,
    defers: bool,
    deferred: Vec<DeferredCheck>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TooNew {
    pub(crate) path: String,
    pub(crate) detail: String,
}

impl PublishTimes {
    pub(super) fn integrity(
        &self,
        req: &IntegrityRequest<'_>,
    ) -> Option<(FoundIntegrity, IntegritySource)> {
        if req.tarball_url.is_some() || (self.read.is_empty() && self.deferred.is_empty()) {
            return None;
        }
        let url = req.packument_url.as_deref().ok()?;
        let version = req.version?;
        let names_it = |found: &PackumentVersion| found.0 == url && found.1 == version;
        if self
            .deferred
            .last()
            .is_some_and(|check| names_it(&check.version))
        {
            let unread = FoundIntegrity {
                sha512: Integrity::from_sha512_bytes([0; 64]),
                sha1: None,
            };
            return Some((unread, IntegritySource::Memo));
        }
        if req.sha1.is_some() {
            return None;
        }
        let (source, read) = self.read.get(&(url.to_owned(), version.to_owned()))?;
        Some((read.as_ref().ok()?.integrity?, *source))
    }
}

impl LocalLookup {
    pub(crate) fn defer_publish_times(&mut self) {
        self.publish_times.defers = true;
    }

    pub(crate) fn has_deferred(&self) -> bool {
        !self.publish_times.deferred.is_empty()
    }

    pub(crate) fn take_deferred(&mut self) -> bool {
        !std::mem::take(&mut self.publish_times.deferred).is_empty()
    }

    pub(super) fn is_old_enough(&mut self, req: &ReleaseAgeRequest<'_>) -> Result<(), String> {
        let version = (req.packument_url.to_owned(), req.version.to_owned());
        if !self.publish_times.read.contains_key(&version) {
            let remembered = self
                .memo
                .as_ref()
                .and_then(|memo| memo.published(req.packument_url, req.version));
            let read = match remembered {
                Some(published) => (IntegritySource::Memo, Ok(published)),
                None if self.publish_times.defers => {
                    self.publish_times.deferred.push(DeferredCheck {
                        path: req.path.to_owned(),
                        version,
                        cutoff_ms: req.cutoff_ms,
                    });
                    return Ok(());
                }
                None => (IntegritySource::Packument, self.read_published(&version)),
            };
            self.publish_times.read.insert(version.clone(), read);
        }
        match self.publish_times.read.get(&version).map(|(_, read)| read) {
            Some(Ok(published)) if published.published_ms <= req.cutoff_ms => Ok(()),
            Some(Ok(_)) => Err(TOO_NEW.to_owned()),
            Some(Err(miss)) => {
                self.fetchable_miss = miss.npm_would_fetch();
                Err(miss.to_string())
            }
            None => Err(PublishTimeMiss::NotCached.to_string()),
        }
    }

    pub(crate) fn read_deferred(&mut self) -> Result<bool, TooNew> {
        let deferred = std::mem::take(&mut self.publish_times.deferred);
        if deferred.is_empty() {
            return Ok(false);
        }
        let start = Instant::now();
        let read = Mutex::new(BTreeMap::new());
        let rejected = deferred.par_iter().find_map_first(|check| {
            let found = self.read_published(&check.version);
            let detail = match &found {
                Ok(published) => {
                    (published.published_ms > check.cutoff_ms).then_some(TOO_NEW.to_owned())
                }
                Err(miss) => {
                    (!self.fetch_misses || !miss.npm_would_fetch()).then(|| miss.to_string())
                }
            };
            read.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(check.version.clone(), (IntegritySource::Packument, found));
            detail.map(|detail| TooNew {
                path: check.path.clone(),
                detail,
            })
        });
        let read = read.into_inner().unwrap_or_else(PoisonError::into_inner);
        self.stats = LookupStats {
            elapsed: self.stats.elapsed + start.elapsed(),
            ..LookupStats::default()
        };
        self.publish_times.read.extend(read);
        rejected.map_or(Ok(true), Err)
    }

    fn read_published(&self, (packument_url, version): &PackumentVersion) -> ReadVersion {
        let cacache_dir = self
            .cacache_dir
            .as_deref()
            .ok_or(PublishTimeMiss::UnknownCache)?;
        let published = read_published_version(cacache_dir, packument_url, version)?;
        if let Some(memo) = &self.memo {
            let _ = memo.put_published(packument_url, version, &published);
        }
        Ok(published)
    }
}

impl PublishTimeMiss {
    fn npm_would_fetch(self) -> bool {
        matches!(
            self,
            Self::NotCached | Self::Abbreviated | Self::VersionMissing
        )
    }
}

fn read_published_version(cacache_dir: &Path, packument_url: &str, version: &str) -> ReadVersion {
    let entries = read_request_cache_entries(cacache_dir, packument_url).unwrap_or_default();
    let mut newest_miss = None;
    let mut seen = BTreeSet::new();
    for entry in entries.iter().rev() {
        let Some(integrity) = entry
            .integrity
            .as_deref()
            .and_then(|raw| Integrity::parse(raw).ok())
            .filter(|integrity| seen.insert(*integrity))
        else {
            continue;
        };
        let Ok(VerifiedContent::Found(bytes)) =
            read_verified_content_status(cacache_dir, &integrity)
        else {
            continue;
        };
        match published_version(&bytes, version) {
            Ok(found) => return Ok(found),
            Err(miss) => {
                newest_miss.get_or_insert(miss);
            }
        }
    }
    Err(newest_miss.unwrap_or(PublishTimeMiss::NotCached))
}

fn published_version(bytes: &[u8], version: &str) -> ReadVersion {
    let mut packument = serde_json::Deserializer::from_slice(bytes);
    let read = DatedPackumentSeed { version }
        .deserialize(&mut packument)
        .map_err(|_| PublishTimeMiss::NotListed)?;
    let Some(manifest) = read.manifest else {
        return Err(PublishTimeMiss::VersionMissing);
    };
    if !read.has_times && read.is_abbreviated {
        return Err(PublishTimeMiss::Abbreviated);
    }
    let published_ms = read
        .published
        .as_deref()
        .and_then(iso_time_ms)
        .ok_or(PublishTimeMiss::NotListed)?;
    Ok(PublishedVersion {
        published_ms,
        integrity: manifest.dist.as_ref().and_then(dist_integrity),
    })
}

#[derive(serde::Deserialize)]
struct DatedManifest {
    dist: Option<PackumentDist>,
}

#[derive(Default)]
struct DatedPackument {
    manifest: Option<DatedManifest>,
    has_times: bool,
    is_abbreviated: bool,
    published: Option<String>,
}

struct DatedPackumentSeed<'v> {
    version: &'v str,
}

impl<'de> DeserializeSeed<'de> for DatedPackumentSeed<'_> {
    type Value = DatedPackument;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for DatedPackumentSeed<'_> {
    type Value = DatedPackument;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a packument object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut found = DatedPackument::default();
        while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
            match key.as_ref() {
                "versions" => {
                    found.manifest = map.next_value_seed(VersionsSeed {
                        version: self.version,
                        manifest: PhantomData,
                    })?;
                }
                "time" => {
                    found.has_times = true;
                    found.published = map.next_value_seed(VersionsSeed {
                        version: self.version,
                        manifest: PhantomData,
                    })?;
                }
                "modified" => {
                    found.is_abbreviated = true;
                    map.next_value::<IgnoredAny>()?;
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(found)
    }
}
