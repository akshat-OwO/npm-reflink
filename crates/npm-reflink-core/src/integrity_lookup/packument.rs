use super::*;

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
pub struct PackumentDist {
    pub integrity: Option<String>,
    pub shasum: Option<String>,
    pub tarball: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackumentMiss {
    NotCached,
    ContentMissing(Integrity),
    ContentCorrupt,
    Unparseable,
    VersionMissing,
}

impl fmt::Display for PackumentMiss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotCached => "no cached packument",
            Self::ContentMissing(_) => "the cached packument's content is missing",
            Self::ContentCorrupt => "the cached packument's content is corrupt",
            Self::Unparseable => "the cached packument is not valid JSON",
            Self::VersionMissing => "the cached packument does not list this version",
        })
    }
}

pub fn read_packument_dist(
    cacache_dir: &Path,
    packument_url: &str,
    version: &str,
) -> Result<PackumentDist, PackumentMiss> {
    #[derive(serde::Deserialize)]
    struct Manifest {
        dist: Option<PackumentDist>,
    }
    read_packument_version::<Manifest>(cacache_dir, packument_url, version)?
        .0
        .dist
        .ok_or(PackumentMiss::VersionMissing)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackumentBinTargets {
    pub targets: BTreeSet<String>,
    pub packument: Integrity,
}

pub fn read_packument_bin_targets(
    cacache_dir: &Path,
    packument_url: &str,
    version: &str,
) -> Result<PackumentBinTargets, PackumentMiss> {
    #[derive(serde::Deserialize)]
    struct Manifest {
        name: Option<String>,
        bin: Option<serde_json::Value>,
    }
    let (manifest, packument) =
        read_packument_version::<Manifest>(cacache_dir, packument_url, version)?;
    let targets = match manifest.bin.as_ref() {
        None => BTreeSet::new(),
        Some(raw) => {
            let bin = BinField::deserialize(raw).map_err(|_| PackumentMiss::Unparseable)?;
            normalize_bin_field(&bin, manifest.name.as_deref())
                .into_values()
                .collect()
        }
    };
    Ok(PackumentBinTargets { targets, packument })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PublishedVersion {
    pub(super) published_ms: i64,
    pub(super) dist: PackumentDist,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PublishTimeMiss {
    NotCached,
    Abbreviated,
    VersionMissing,
    NotListed,
}

impl fmt::Display for PublishTimeMiss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotCached => "no cached packument says when this version was published",
            Self::Abbreviated => "the cached packument leaves out publish times",
            Self::VersionMissing => "the cached packument does not list this version",
            Self::NotListed => "the registry does not say when this version was published",
        })
    }
}

impl PublishTimeMiss {
    pub(super) fn npm_would_fetch(self) -> bool {
        self != Self::NotListed
    }
}

pub(super) fn read_published_version(
    cacache_dir: &Path,
    packument_url: &str,
    version: &str,
) -> Result<PublishedVersion, PublishTimeMiss> {
    let entries = read_request_cache_entries(cacache_dir, packument_url).unwrap_or_default();
    let mut miss = PublishTimeMiss::NotCached;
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
            Err(PublishTimeMiss::NotListed) => return Err(PublishTimeMiss::NotListed),
            Err(why) => miss = why,
        }
    }
    Err(miss)
}

fn published_version(bytes: &[u8], version: &str) -> Result<PublishedVersion, PublishTimeMiss> {
    #[derive(serde::Deserialize)]
    struct Manifest {
        #[serde(default)]
        dist: PackumentDist,
    }
    let mut packument = serde_json::Deserializer::from_slice(bytes);
    let read = DatedPackumentSeed::<Manifest> {
        version,
        manifest: PhantomData,
    }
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
        dist: manifest.dist,
    })
}

struct DatedPackument<T> {
    manifest: Option<T>,
    has_times: bool,
    is_abbreviated: bool,
    published: Option<String>,
}

struct DatedPackumentSeed<'v, T> {
    version: &'v str,
    manifest: PhantomData<T>,
}

impl<'de, T: DeserializeOwned> DeserializeSeed<'de> for DatedPackumentSeed<'_, T> {
    type Value = DatedPackument<T>;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de, T: DeserializeOwned> Visitor<'de> for DatedPackumentSeed<'_, T> {
    type Value = DatedPackument<T>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a packument object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut found = DatedPackument {
            manifest: None,
            has_times: false,
            is_abbreviated: false,
            published: None,
        };
        while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
            match key.as_ref() {
                "versions" => {
                    found.manifest = map.next_value_seed(VersionsSeed::<T> {
                        version: self.version,
                        manifest: PhantomData,
                    })?;
                }
                "time" => {
                    found.has_times = true;
                    found.published = map.next_value_seed(VersionsSeed::<String> {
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

pub fn cached_packument_integrity(cacache_dir: &Path, packument_url: &str) -> Option<Integrity> {
    let key = format!("{REQUEST_CACHE_KEY_PREFIX}{packument_url}");
    let entry = read_index_entry(cacache_dir, &key).ok().flatten()?;
    Integrity::parse(entry.integrity.as_deref()?).ok()
}

fn read_packument_version<T: DeserializeOwned>(
    cacache_dir: &Path,
    packument_url: &str,
    version: &str,
) -> Result<(T, Integrity), PackumentMiss> {
    let integrity =
        cached_packument_integrity(cacache_dir, packument_url).ok_or(PackumentMiss::NotCached)?;
    let bytes = match read_verified_content_status(cacache_dir, &integrity) {
        Ok(VerifiedContent::Found(bytes)) => bytes,
        Ok(VerifiedContent::Missing) => return Err(PackumentMiss::ContentMissing(integrity)),
        Ok(VerifiedContent::Corrupt) | Err(_) => return Err(PackumentMiss::ContentCorrupt),
    };
    let mut de = serde_json::Deserializer::from_slice(&bytes);
    let manifest = PackumentSeed::<T> {
        version,
        manifest: PhantomData,
    }
    .deserialize(&mut de)
    .map_err(|_| PackumentMiss::Unparseable)?;
    manifest
        .map(|manifest| (manifest, integrity))
        .ok_or(PackumentMiss::VersionMissing)
}

struct PackumentSeed<'v, T> {
    version: &'v str,
    manifest: PhantomData<T>,
}

impl<'de, T: DeserializeOwned> DeserializeSeed<'de> for PackumentSeed<'_, T> {
    type Value = Option<T>;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de, T: DeserializeOwned> Visitor<'de> for PackumentSeed<'_, T> {
    type Value = Option<T>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a packument object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut found = None;
        while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
            if key == "versions" {
                found = map.next_value_seed(VersionsSeed::<T> {
                    version: self.version,
                    manifest: PhantomData,
                })?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(found)
    }
}

struct VersionsSeed<'v, T> {
    version: &'v str,
    manifest: PhantomData<T>,
}

impl<'de, T: DeserializeOwned> DeserializeSeed<'de> for VersionsSeed<'_, T> {
    type Value = Option<T>;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de, T: DeserializeOwned> Visitor<'de> for VersionsSeed<'_, T> {
    type Value = Option<T>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a packument `versions` object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut found = None;
        while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
            if key == self.version {
                found = Some(map.next_value::<T>()?);
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(found)
    }
}
