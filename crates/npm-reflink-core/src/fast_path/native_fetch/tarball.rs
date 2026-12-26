use std::io::{self, Cursor, Read, Write as _};

use sha2::{Digest as _, Sha512};

use super::{
    answers::{Failure, OriginSlots, Tarball, request_tarball},
    pool::{DiskWork, Job},
};
use crate::{
    cacache::{
        BridgeOutcome, CacacheBridge, CacacheError, CachedAnswer, ContentWriter, append_answer,
    },
    registry_client::RegistryClient,
    store::Integrity,
};

const SMALL_BYTES: u64 = 1024 * 1024;

pub(super) struct Small {
    pub(super) integrity: Integrity,
    answers: Answers,
    bytes: Vec<u8>,
}

struct Answers {
    url: String,
    redirects: Vec<CachedAnswer>,
    last: Option<CachedAnswer>,
}

pub(super) enum Downloaded {
    Small(Box<Small>),
    Stored,
}

pub(super) fn download(
    client: &dyn RegistryClient,
    bridge: &CacacheBridge,
    slots: &OriginSlots,
    disk: &DiskWork,
    job: Job,
) -> Result<Downloaded, Failure> {
    let Job { integrity, request } = job;
    let Tarball {
        redirects,
        url,
        answer,
        mut body,
    } = request_tarball(client, bridge.cacache_dir(), slots, request)?;
    let answers = Answers {
        url,
        redirects,
        last: answer,
    };
    let mut bytes = Vec::new();
    body.by_ref()
        .take(SMALL_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| format!("{}: {err}", safe_url(&answers.url)))?;
    if bytes.len() as u64 <= SMALL_BYTES {
        return Ok(Downloaded::Small(Box::new(Small {
            integrity,
            answers,
            bytes,
        })));
    }
    store_large(
        bridge,
        disk,
        integrity,
        &answers,
        Cursor::new(bytes).chain(body),
    )?;
    Ok(Downloaded::Stored)
}

pub(super) fn store_small(
    bridge: &CacacheBridge,
    disk: &DiskWork,
    small: Small,
    stored: impl FnOnce() -> Result<(), String>,
) -> Result<(), Failure> {
    let Small {
        integrity,
        answers,
        bytes,
    } = small;
    let failed = |why: String| format!("{}: {why}", safe_url(&answers.url));
    let digest: [u8; 64] = Sha512::digest(&bytes).into();
    if Integrity::from_sha512_bytes(digest) != integrity {
        return Err(Failure::wrong_content());
    }
    let _disk = disk
        .enter()
        .ok_or_else(|| "download cancelled".to_owned())?;
    let _guard = bridge
        .store()
        .read_guard()
        .map_err(|err| failed(err.to_string()))?;
    bridge
        .ensure_hashed_bytes(&integrity, &bytes)
        .map_err(|err| failed(err.to_string()))?;
    stored()?;
    let cache = || {
        if answers.last.is_some() {
            let mut content = ContentWriter::create(bridge.cacache_dir())?;
            content.write_all(&bytes)?;
            content.commit_verified(&integrity)?;
        }
        answers.record(bridge, &integrity, bytes.len() as u64)
    };
    cache().map_err(|err| failed(format!("npm's cache can't be written: {err}")).into())
}

fn store_large(
    bridge: &CacacheBridge,
    disk: &DiskWork,
    integrity: Integrity,
    answers: &Answers,
    body: impl Read,
) -> Result<(), Failure> {
    let _disk = disk
        .enter()
        .ok_or_else(|| "download cancelled".to_owned())?;
    let content = answers
        .last
        .is_some()
        .then(|| ContentWriter::create(bridge.cacache_dir()))
        .transpose()
        .map_err(|err| err.to_string())?;
    let mut tee = Tee {
        body,
        content,
        size: 0,
    };
    let _guard = bridge.store().read_guard().map_err(|err| err.to_string())?;
    let source = bridge.content_path(&integrity);
    match bridge.ensure_stream(&integrity, &mut tee, &source) {
        Err(CacacheError::IntegrityMismatch { .. }) => return Err(Failure::wrong_content()),
        Err(err) => return Err(err.to_string().into()),
        Ok(BridgeOutcome::Bridged(_)) if tee.size > 0 => {}
        Ok(_) => {
            let mut hasher = Sha512::new();
            io::copy(&mut tee, &mut hasher).map_err(|err| err.to_string())?;
            let digest: [u8; 64] = hasher.finalize().into();
            if Integrity::from_sha512_bytes(digest) != integrity {
                return Err(Failure::wrong_content());
            }
        }
    }
    let Tee {
        content,
        size,
        body,
    } = tee;
    drop(body);
    content
        .map_or(Ok(()), |content| content.commit_verified(&integrity))
        .and_then(|()| answers.record(bridge, &integrity, size))
        .map_err(|err| format!("npm's cache can't be written: {err}").into())
}

impl Answers {
    fn record(&self, bridge: &CacacheBridge, integrity: &Integrity, size: u64) -> io::Result<()> {
        for redirect in &self.redirects {
            append_answer(bridge.cacache_dir(), redirect, None)?;
        }
        match &self.last {
            Some(answer) => append_answer(bridge.cacache_dir(), answer, Some((integrity, size))),
            None => Ok(()),
        }
    }
}

fn safe_url(url: &str) -> &str {
    url.split_once('?').map_or(url, |(base, _)| base)
}

struct Tee<R> {
    body: R,
    content: Option<ContentWriter>,
    size: u64,
}

impl<R: Read> Read for Tee<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.body.read(buf)?;
        if let Some(content) = &mut self.content {
            content.write_all(buf.get(..read).unwrap_or_default())?;
        }
        self.size += read as u64;
        Ok(read)
    }
}
