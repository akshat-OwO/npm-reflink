mod tar;
use tar::{extract_tar_stream, set_dir_mode};

use super::*;
use crate::pause;

struct HashingReader<R> {
    inner: R,
    hasher: Sha512,
    read: Rc<Cell<u64>>,
}

impl<R> HashingReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            hasher: Sha512::new(),
            read: Rc::new(Cell::new(0)),
        }
    }

    fn finish(self) -> Integrity {
        let digest: [u8; 64] = self.hasher.finalize().into();
        Integrity::from_sha512_bytes(digest)
    }
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.hasher.update(&buf[..n]);
            self.read.set(self.read.get().saturating_add(n as u64));
        }
        Ok(n)
    }
}

enum CompressedLen {
    Known(u64),
    SoFar(Rc<Cell<u64>>),
}

struct GuardedReader<R> {
    inner: R,
    bytes_read: u64,
    compressed: CompressedLen,
}

impl<R> GuardedReader<R> {
    fn new(inner: R, compressed_len: u64) -> Self {
        Self::with(inner, CompressedLen::Known(compressed_len))
    }

    const fn with(inner: R, compressed: CompressedLen) -> Self {
        Self {
            inner,
            bytes_read: 0,
            compressed,
        }
    }

    fn bytes_read(&self) -> u64 {
        self.bytes_read
    }

    fn into_inner(self) -> R {
        self.inner
    }
}

impl<R: Read> Read for GuardedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        pause::point()?;
        let n = self.inner.read(buf)?;
        self.bytes_read = self.bytes_read.saturating_add(n as u64);
        let compressed_len = match &self.compressed {
            CompressedLen::Known(len) => *len,
            CompressedLen::SoFar(read) => read.get(),
        };
        if compressed_len > 0
            && self.bytes_read > DECOMPRESSION_RATIO_FLOOR_BYTES
            && self.bytes_read > compressed_len.saturating_mul(MAX_DECOMPRESSION_RATIO)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "decompression ratio limit exceeded ({} bytes from {compressed_len} compressed bytes)",
                    self.bytes_read
                ),
            ));
        }
        Ok(n)
    }
}

pub(super) fn extract_archive_bytes(
    bytes: &[u8],
    staging: &Path,
    integrity: Integrity,
    hashes: &mut ContentHashes,
) -> Result<(), CacacheError> {
    if bytes.is_empty() {
        return Err(CacacheError::InvalidArchive {
            integrity,
            message: "archive is empty".to_owned(),
            source: None,
        });
    }

    fs::create_dir(staging).map_err(|source| CacacheError::ExtractIo {
        integrity,
        entry_path: String::new(),
        source,
    })?;
    set_dir_mode(staging).map_err(|source| CacacheError::ExtractIo {
        integrity,
        entry_path: String::new(),
        source,
    })?;

    let compressed_len = bytes.len() as u64;
    if bytes.starts_with(&GZIP_MAGIC) {
        let decoder = MultiGzDecoder::new(bytes);
        let guarded = GuardedReader::new(decoder, compressed_len);
        let remaining = extract_tar_stream(guarded, staging, integrity, hashes)?;
        drain_and_verify_non_empty(remaining, integrity)?;
    } else {
        let guarded = GuardedReader::new(bytes, compressed_len);
        let remaining = extract_tar_stream(guarded, staging, integrity, hashes)?;
        drain_and_verify_non_empty(remaining, integrity)?;
    }
    Ok(())
}

pub(super) fn extract_archive_stream(
    file: fs::File,
    compressed_len: u64,
    staging: &Path,
    integrity: Integrity,
    blob_path: &Path,
    hashes: &mut ContentHashes,
) -> Result<(), CacacheError> {
    extract_archive_reader(
        file,
        Some(compressed_len),
        staging,
        integrity,
        blob_path,
        hashes,
    )
}

pub(super) fn extract_archive_reader<R: Read>(
    mut reader: R,
    compressed_len: Option<u64>,
    staging: &Path,
    integrity: Integrity,
    source: &Path,
    hashes: &mut ContentHashes,
) -> Result<(), CacacheError> {
    let mut magic = [0u8; 2];
    let mut got = 0;
    while got < magic.len() {
        match reader.read(magic.get_mut(got..).unwrap_or_default()) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => {
                return Err(CacacheError::ReadContent {
                    integrity,
                    path: source.to_path_buf(),
                    source: err,
                });
            }
        }
    }
    if got == 0 {
        return Err(CacacheError::InvalidArchive {
            integrity,
            message: "archive is empty".to_owned(),
            source: None,
        });
    }
    let gzip = got == magic.len() && magic == GZIP_MAGIC;
    let head = magic.get(..got).unwrap_or_default().to_vec();
    let whole = BufReader::with_capacity(64 * 1024, io::Cursor::new(head).chain(reader));
    extract_archive_buffered(
        whole,
        gzip,
        compressed_len,
        staging,
        integrity,
        source,
        hashes,
    )
}

fn extract_archive_buffered<R: Read>(
    buffered: BufReader<R>,
    gzip: bool,
    compressed_len: Option<u64>,
    staging: &Path,
    integrity: Integrity,
    source: &Path,
    hashes: &mut ContentHashes,
) -> Result<(), CacacheError> {
    fs::create_dir(staging).map_err(|source| CacacheError::ExtractIo {
        integrity,
        entry_path: String::new(),
        source,
    })?;
    set_dir_mode(staging).map_err(|source| CacacheError::ExtractIo {
        integrity,
        entry_path: String::new(),
        source,
    })?;

    let hashing = HashingReader::new(buffered);
    let compressed = || match compressed_len {
        Some(len) => CompressedLen::Known(len),
        None => CompressedLen::SoFar(Rc::clone(&hashing.read)),
    };
    let guard = compressed();
    let hashing = if gzip {
        let decoder = MultiGzDecoder::new(hashing);
        let guarded = GuardedReader::with(decoder, guard);
        let mut remaining = extract_tar_stream(guarded, staging, integrity, hashes)?;
        drain_stream(&mut remaining, integrity)?;
        if remaining.bytes_read() == 0 {
            return Err(CacacheError::InvalidArchive {
                integrity,
                message: "tar stream contained no data".to_owned(),
                source: None,
            });
        }
        let decoder = remaining.into_inner();
        let mut hashing = decoder.into_inner();
        io::copy(&mut hashing, &mut io::sink()).map_err(|source_err| {
            CacacheError::ReadContent {
                integrity,
                path: source.to_path_buf(),
                source: source_err,
            }
        })?;
        hashing
    } else {
        let guarded = GuardedReader::with(hashing, guard);
        let mut remaining = extract_tar_stream(guarded, staging, integrity, hashes)?;
        drain_stream(&mut remaining, integrity)?;
        if remaining.bytes_read() == 0 {
            return Err(CacacheError::InvalidArchive {
                integrity,
                message: "tar stream contained no data".to_owned(),
                source: None,
            });
        }
        remaining.into_inner()
    };

    let actual = hashing.finish();
    if actual != integrity {
        return Err(CacacheError::IntegrityMismatch {
            expected: Box::new(integrity),
            actual: Box::new(actual),
            path: source.to_path_buf(),
        });
    }
    Ok(())
}

fn drain_and_verify_non_empty<R: Read>(
    mut reader: GuardedReader<R>,
    integrity: Integrity,
) -> Result<(), CacacheError> {
    drain_stream(&mut reader, integrity)?;
    if reader.bytes_read() == 0 {
        return Err(CacacheError::InvalidArchive {
            integrity,
            message: "tar stream contained no data".to_owned(),
            source: None,
        });
    }
    Ok(())
}

fn drain_stream<R: Read>(
    reader: &mut GuardedReader<R>,
    integrity: Integrity,
) -> Result<(), CacacheError> {
    io::copy(reader, &mut io::sink()).map_err(|source| CacacheError::InvalidArchive {
        integrity,
        message: format!("corrupt or truncated compressed stream: {source}"),
        source: Some(source),
    })?;
    Ok(())
}
