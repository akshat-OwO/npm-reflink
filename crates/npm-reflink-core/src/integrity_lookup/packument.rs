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

pub(super) struct VersionsSeed<'v, T> {
    pub(super) version: &'v str,
    pub(super) manifest: PhantomData<T>,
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
