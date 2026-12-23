use super::*;
use crate::pause;

const DIGEST_CHUNK: usize = 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum VerifiedContent {
    Found(Vec<u8>),
    Missing,
    Corrupt,
}

pub fn read_verified_content_status(
    cacache_dir: &Path,
    integrity: &Integrity,
) -> io::Result<VerifiedContent> {
    let path = content_path(cacache_dir, integrity);
    let mut file = match open_content_blob(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(VerifiedContent::Missing),
        Err(err) => return Err(err),
    };
    if !file.metadata()?.is_file() {
        return Ok(VerifiedContent::Corrupt);
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    if verify_digest_bytes(&bytes, *integrity, &path).is_err() {
        return Ok(VerifiedContent::Corrupt);
    }
    Ok(VerifiedContent::Found(bytes))
}

pub fn read_verified_content(
    cacache_dir: &Path,
    integrity: &Integrity,
) -> io::Result<Option<Vec<u8>>> {
    match read_verified_content_status(cacache_dir, integrity)? {
        VerifiedContent::Found(bytes) => Ok(Some(bytes)),
        VerifiedContent::Missing | VerifiedContent::Corrupt => Ok(None),
    }
}

pub(super) fn hex_lower(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

pub fn hash_blob(path: &Path) -> io::Result<Option<([u8; 64], [u8; 20])>> {
    let mut file = match open_content_blob(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if !file.metadata()?.is_file() {
        return Ok(None);
    }
    let mut sha512 = Sha512::new();
    let mut sha1 = Sha1::new();
    let mut buf = vec![0_u8; 64 * 1024];
    loop {
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        let chunk = buf.get(..n).unwrap_or_default();
        sha512.update(chunk);
        sha1.update(chunk);
    }
    Ok(Some((sha512.finalize().into(), sha1.finalize().into())))
}

pub(crate) fn open_content_blob(path: &Path) -> io::Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    opts.open(path)
}

pub(super) fn verify_digest_bytes(
    bytes: &[u8],
    expected: Integrity,
    blob_path: &Path,
) -> Result<(), CacacheError> {
    let mut hasher = Sha512::new();
    for chunk in bytes.chunks(DIGEST_CHUNK) {
        pause::point().map_err(|source| CacacheError::ReadContent {
            integrity: expected,
            path: blob_path.to_path_buf(),
            source,
        })?;
        hasher.update(chunk);
    }
    let digest: [u8; 64] = hasher.finalize().into();
    let actual = Integrity::from_sha512_bytes(digest);
    if actual != expected {
        return Err(CacacheError::IntegrityMismatch {
            expected: Box::new(expected),
            actual: Box::new(actual),
            path: blob_path.to_path_buf(),
        });
    }
    Ok(())
}

pub(super) fn verify_digest_stream(
    file: &mut fs::File,
    expected: Integrity,
    blob_path: &Path,
) -> Result<u64, CacacheError> {
    let mut hasher = Sha512::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = pause::point()
            .and_then(|()| file.read(&mut buf))
            .map_err(|source| CacacheError::ReadContent {
                integrity: expected,
                path: blob_path.to_path_buf(),
                source,
            })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }

    let digest: [u8; 64] = hasher.finalize().into();
    let actual = Integrity::from_sha512_bytes(digest);
    if actual != expected {
        return Err(CacacheError::IntegrityMismatch {
            expected: Box::new(expected),
            actual: Box::new(actual),
            path: blob_path.to_path_buf(),
        });
    }
    Ok(total)
}
