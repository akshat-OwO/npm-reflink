mod lookup;
mod memo;
mod packument;
mod published;
mod tarball;

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs, io,
    io::{Read as _, Write as _},
    marker::PhantomData,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
pub use lookup::{
    IntegrityLookup, IntegrityRequest, IntegritySource, LocalLookup, LookupStats, NoLookup,
    TarballRewrite,
};
pub use memo::{IntegrityMemo, ManifestBins, ManifestBinsMemo, MemoKey};
pub(crate) use memo::{read_record, write_record};
pub use packument::{
    PackumentBinTargets, PackumentDist, PackumentMiss, cached_packument_integrity,
    read_packument_bin_targets, read_packument_dist,
};
pub use published::ReleaseAgeRequest;
pub(crate) use published::TooNew;
use published::{PublishTimes, PublishedVersion};
use serde::{
    Deserialize as _,
    de::{self, DeserializeOwned, DeserializeSeed, IgnoredAny, MapAccess, Visitor},
};
use sha1::Sha1;
use sha2::{Digest as _, Sha256, Sha512};
use tarball::{MemoCheck, memo_against_cache};
pub use tarball::{
    TarballMiss, cached_tarball_matches_sha1, map_sha1, read_sha1_tarball, read_tarball_integrity,
    reusable_tarball_integrity,
};

use crate::{
    cacache::{
        REQUEST_CACHE_KEY_PREFIX, RequestCacheEntry, VerifiedContent, content_path, hash_blob,
        open_content_blob, read_index_entry, read_request_cache_entries, read_verified_content,
        read_verified_content_status, sha1_content_path,
    },
    lockfile::{BinField, normalize_bin_field},
    store::{Integrity, STAGING_PREFIX, STORE_VERSION_DIR, Store},
};

pub const MEMO_DIR_NAME: &str = "integrity";

pub const MANIFEST_BINS_DIR_NAME: &str = "manifest-bins";

static MEMO_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

const SHA1_MISS: &str = "no integrity memo, and no cached tarball matches the sha1";

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Sha1Digest(pub [u8; 20]);

impl Sha1Digest {
    pub fn parse_sri_only(raw: &str) -> Option<Self> {
        let mut found: Option<Self> = None;
        for token in raw.split_whitespace() {
            let token = token.split_once('?').map_or(token, |(hash, _)| hash);
            let digest = token.strip_prefix("sha1-")?;
            let bytes: [u8; 20] = BASE64_STANDARD.decode(digest).ok()?.try_into().ok()?;
            match found {
                Some(prev) if prev.0 != bytes => return None,
                _ => found = Some(Self(bytes)),
            }
        }
        found
    }

    pub fn from_hex(hex: &str) -> Option<Self> {
        if hex.len() != 40 {
            return None;
        }
        let mut out = [0u8; 20];
        for (i, pair) in hex.as_bytes().chunks(2).enumerate() {
            let hi = char::from(pair[0]).to_digit(16)?;
            let lo = char::from(pair[1]).to_digit(16)?;
            out[i] = u8::try_from(hi * 16 + lo).ok()?;
        }
        Some(Self(out))
    }

    pub fn to_sri(self) -> String {
        format!("sha1-{}", BASE64_STANDARD.encode(self.0))
    }
}

impl fmt::Debug for Sha1Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Sha1Digest").field(&self.to_sri()).finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoundIntegrity {
    pub sha512: Integrity,
    pub sha1: Option<Sha1Digest>,
}

impl FoundIntegrity {
    fn to_sri(self) -> String {
        match self.sha1 {
            Some(sha1) => format!("{} {}", self.sha512.to_sri(), sha1.to_sri()),
            None => self.sha512.to_sri(),
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        let sha512 = Integrity::parse(raw).ok()?;
        let sha1 = raw
            .split_whitespace()
            .filter(|t| t.starts_with("sha1-"))
            .find_map(Sha1Digest::parse_sri_only);
        Some(Self { sha512, sha1 })
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

#[cfg(test)]
mod tests;
