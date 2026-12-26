use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    num::NonZeroUsize,
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    thread::{self, Scope},
};

use serde_json::{Map, Value};

use super::{
    Caches, LeftToArborist, RegistryRules,
    dependencies::PeerRules,
    fresh::fresh_packument,
    pick::pick,
    wanted::{Asked, Wanted},
};
use crate::{
    extraneous::js_truthy,
    packument_index::{IndexedPackument, PackumentIndexStore},
};

const MOST_READERS: usize = 3;

pub(super) struct Read {
    pub(super) packument: IndexedPackument,
    pub(super) likely: Option<ManifestText>,
}

pub(super) struct ManifestText {
    pub(super) version: String,
    pub(super) text: Vec<u8>,
}

enum Slot {
    Planned,
    BeingRead,
    Read(Box<Read>),
    LeftToResolver,
}

#[derive(Default)]
struct State {
    slots: BTreeMap<String, Slot>,
    planned: VecDeque<(String, Wanted)>,
    is_over: bool,
}

pub(super) struct ReadAhead<'a> {
    caches: &'a Caches<'a>,
    index: PackumentIndexStore,
    peers: PeerRules,
    installed: BTreeSet<String>,
    state: Mutex<State>,
    changed: Condvar,
}

impl<'a> ReadAhead<'a> {
    pub(super) fn new(
        caches: &'a Caches<'a>,
        peers: PeerRules,
        installed: BTreeSet<String>,
    ) -> Self {
        Self {
            caches,
            index: PackumentIndexStore::new(caches.store_root),
            peers,
            installed,
            state: Mutex::default(),
            changed: Condvar::new(),
        }
    }

    pub(super) fn start<'scope>(&'scope self, scope: &'scope Scope<'scope, '_>) {
        let spare = thread::available_parallelism().map_or(1, NonZeroUsize::get) - 1;
        for _ in 0..spare.min(MOST_READERS) {
            let reader = thread::Builder::new().name("read-ahead".to_owned());
            if reader.spawn_scoped(scope, || self.read()).is_err() {
                return;
            }
        }
    }

    pub(super) fn stop(&self) {
        self.lock().is_over = true;
        self.changed.notify_all();
    }

    pub(super) fn plan<'n>(&self, wanted: impl Iterator<Item = (&'n str, &'n Wanted)>) {
        let mut state = self.lock();
        for (name, wanted) in wanted {
            if !self.installed.contains(name) && !state.slots.contains_key(name) {
                state.slots.insert(name.to_owned(), Slot::Planned);
                state.planned.push_back((name.to_owned(), wanted.clone()));
            }
        }
        drop(state);
        self.changed.notify_all();
    }

    pub(super) fn take(&self, name: &str) -> Option<Read> {
        let mut state = self.lock();
        while matches!(state.slots.get(name), Some(Slot::BeingRead)) {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        match state.slots.insert(name.to_owned(), Slot::LeftToResolver) {
            Some(Slot::Read(read)) => Some(*read),
            _ => None,
        }
    }

    pub(super) fn open(&self, name: &str) -> Result<IndexedPackument, LeftToArborist> {
        let not_fresh = || LeftToArborist::NotFresh {
            name: name.to_owned(),
        };
        let url = (self.caches.packument_url)(name).ok_or_else(not_fresh)?;
        let integrity = fresh_packument(self.caches.cacache_dir, &url, self.caches.now_ms)?
            .ok_or_else(not_fresh)?;
        IndexedPackument::open(&self.index, self.caches.cacache_dir, &integrity)?
            .filter(|packument| packument.name() == Some(name))
            .ok_or_else(|| LeftToArborist::NotIndexed {
                name: name.to_owned(),
            })
    }

    fn read(&self) {
        while let Some((name, wanted)) = self.next_planned() {
            let read = self.open(&name).ok().map(|packument| {
                let likely = likely_manifest(&packument, &wanted);
                Box::new(Read { packument, likely })
            });
            let manifest = read
                .as_ref()
                .and_then(|read| read.likely.as_ref())
                .and_then(|likely| serde_json::from_slice::<Map<String, Value>>(&likely.text).ok());
            self.lock()
                .slots
                .insert(name, read.map_or(Slot::LeftToResolver, Slot::Read));
            self.changed.notify_all();
            if let Some(manifest) = manifest {
                let asked = wanted_by(&manifest, self.peers);
                self.plan(asked.iter().map(|asked| (asked.package, &asked.wanted)));
            }
        }
    }

    fn next_planned(&self) -> Option<(String, Wanted)> {
        let mut state = self.lock();
        loop {
            if state.is_over {
                return None;
            }
            while let Some((name, wanted)) = state.planned.pop_front() {
                if let Some(slot @ Slot::Planned) = state.slots.get_mut(&name) {
                    *slot = Slot::BeingRead;
                    return Some((name, wanted));
                }
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct AnyEngines;

impl RegistryRules for AnyEngines {
    fn owns_tarball(&self, _name: &str, _url: &str) -> bool {
        false
    }

    fn engines_ok(&mut self, _engines: &Value) -> Option<bool> {
        Some(true)
    }
}

fn likely_manifest(packument: &IndexedPackument, wanted: &Wanted) -> Option<ManifestText> {
    let picked = pick(packument, wanted, &mut AnyEngines)?;
    let text = packument.manifest_text(picked).ok()??;
    Some(ManifestText {
        version: picked.version.clone(),
        text,
    })
}

fn wanted_by(manifest: &Map<String, Value>, peers: PeerRules) -> Vec<Asked<'_>> {
    let is_optional_peer = |name: &str| {
        manifest
            .get("peerDependenciesMeta")
            .and_then(|meta| meta.get(name)?.get("optional"))
            .is_some_and(js_truthy)
    };
    let mut wanted = Vec::new();
    for section in ["dependencies", "optionalDependencies", "peerDependencies"] {
        let is_peer = section == "peerDependencies";
        if is_peer && !peers.are_edges {
            continue;
        }
        let specs = manifest.get(section).and_then(Value::as_object);
        for (name, spec) in specs.into_iter().flatten() {
            if let Some(spec) = spec.as_str()
                && !(is_peer && is_optional_peer(name))
                && let Some(asked) = Asked::parse(name, spec)
            {
                wanted.push(asked);
            }
        }
    }
    wanted
}
