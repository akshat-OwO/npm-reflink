use std::{
    io,
    path::PathBuf,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

use crate::{
    git_cache::{GitMemo, KeySecret},
    store::Store,
};

#[derive(Debug, Default)]
pub(crate) struct SecretCreation {
    started: AtomicBool,
    pub(super) running: Mutex<()>,
}

impl SecretCreation {
    fn create(&self, memo: &GitMemo) -> io::Result<KeySecret> {
        let _running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        memo.build_secret_or_create()
    }
}

pub(super) fn secret_or_create(store: &Store) -> io::Result<KeySecret> {
    let memo = GitMemo::new(store.root());
    match memo.build_secret() {
        Ok(Some(secret)) => Ok(secret),
        Ok(None) => store.secret_creation.create(&memo),
        Err(err) if err.kind() == io::ErrorKind::InvalidData => store.secret_creation.create(&memo),
        Err(err) => Err(err),
    }
}

pub(super) fn start_creating_secret(store: &Store) -> Option<JoinHandle<()>> {
    if store.secret_creation.started.swap(true, Ordering::Relaxed) {
        return None;
    }
    let creation = store.secret_creation.clone();
    let root: PathBuf = store.root().to_path_buf();
    thread::Builder::new()
        .spawn(move || {
            let _ = creation.create(&GitMemo::new(&root));
        })
        .ok()
}
