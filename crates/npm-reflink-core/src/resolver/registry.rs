use std::{collections::BTreeMap, rc::Rc};

use serde_json::{Map, Value};

use super::{
    LeftToArborist, RegistryRules,
    dependencies::{DeclaredNames, Dependency, EdgeKind, PeerRules},
    package::Package,
    pick::pick,
    read_ahead::{ManifestText, ReadAhead},
};
use crate::packument_index::IndexedPackument;

const PACKUMENTS_BEFORE_READING_AHEAD: usize = 8;

pub(super) struct CachedRegistry<'a> {
    ahead: &'a ReadAhead<'a>,
    start_reading_ahead: &'a mut dyn FnMut(),
    rules: &'a mut dyn RegistryRules,
    peers: PeerRules,
    likely: BTreeMap<String, ManifestText>,
    packuments: BTreeMap<String, IndexedPackument>,
    packages: BTreeMap<(String, String), Rc<Package>>,
}

impl<'a> CachedRegistry<'a> {
    pub(super) fn new(
        ahead: &'a ReadAhead<'a>,
        start_reading_ahead: &'a mut dyn FnMut(),
        rules: &'a mut dyn RegistryRules,
        peers: PeerRules,
    ) -> Self {
        Self {
            ahead,
            start_reading_ahead,
            rules,
            peers,
            likely: BTreeMap::new(),
            packuments: BTreeMap::new(),
            packages: BTreeMap::new(),
        }
    }

    pub(super) fn package(
        &mut self,
        dependency: &Dependency,
    ) -> Result<Rc<Package>, LeftToArborist> {
        let name = &*dependency.package;
        if !self.packuments.contains_key(name) {
            self.read(name)?;
        }
        let not_indexed = || LeftToArborist::NotIndexed {
            name: name.to_owned(),
        };
        let packument = self.packuments.get(name).ok_or_else(not_indexed)?;
        let picked = pick(packument, &dependency.wanted, self.rules).ok_or_else(|| {
            LeftToArborist::NotPicked {
                name: name.to_owned(),
                spec: dependency.spec.to_string(),
            }
        })?;
        let key = (name.to_owned(), picked.version.clone());
        if let Some(package) = self.packages.get(&key) {
            return Ok(Rc::clone(package));
        }
        let likely = self.likely.remove(name);
        let text = match likely.filter(|likely| likely.version == picked.version) {
            Some(likely) => likely.text,
            None => packument.manifest_text(picked)?.ok_or_else(not_indexed)?,
        };
        let (Ok(manifest), Ok(names)) = (
            serde_json::from_slice::<Map<String, Value>>(&text),
            serde_json::from_slice::<DeclaredNames>(&text),
        ) else {
            return Err(not_indexed());
        };
        let left = |what| LeftToArborist::Package {
            name: name.to_owned(),
            what,
        };
        let package = Package::from_packument(name, &manifest, &names, self.peers)
            .map_err(|why| left(why.0))?;
        if !package
            .resolved()
            .is_some_and(|url| self.rules.owns_tarball(name, url))
        {
            return Err(left("a tarball outside its registry"));
        }
        let package = Rc::new(package);
        self.ahead.plan(
            package
                .dependencies
                .iter()
                .filter(|dependency| dependency.kind != EdgeKind::PeerOptional)
                .map(|dependency| (&*dependency.package, &dependency.wanted)),
        );
        self.packages.insert(key, Rc::clone(&package));
        Ok(package)
    }

    fn read(&mut self, name: &str) -> Result<(), LeftToArborist> {
        let packument = match self.ahead.take(name) {
            Some(read) => {
                if let Some(likely) = read.likely {
                    self.likely.insert(name.to_owned(), likely);
                }
                read.packument
            }
            None => self.ahead.open(name)?,
        };
        self.packuments.insert(name.to_owned(), packument);
        if self.packuments.len() == PACKUMENTS_BEFORE_READING_AHEAD {
            (self.start_reading_ahead)();
        }
        Ok(())
    }
}
