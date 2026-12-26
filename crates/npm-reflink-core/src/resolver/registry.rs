use std::{collections::BTreeMap, rc::Rc};

use super::{
    Caches, LeftToArborist, RegistryRules,
    fresh::fresh_packument,
    package::{Dependency, Package},
    pick::pick,
};
use crate::packument_index::{IndexedPackument, PackumentIndexStore};

pub(super) struct CachedRegistry<'a> {
    caches: &'a Caches<'a>,
    rules: &'a mut dyn RegistryRules,
    index: PackumentIndexStore,
    packuments: BTreeMap<String, IndexedPackument>,
    packages: BTreeMap<(String, String), Rc<Package>>,
}

impl<'a> CachedRegistry<'a> {
    pub(super) fn new(caches: &'a Caches<'a>, rules: &'a mut dyn RegistryRules) -> Self {
        Self {
            caches,
            rules,
            index: PackumentIndexStore::new(caches.store_root),
            packuments: BTreeMap::new(),
            packages: BTreeMap::new(),
        }
    }

    pub(super) fn package(
        &mut self,
        name: &str,
        dependency: &Dependency,
    ) -> Result<Rc<Package>, LeftToArborist> {
        if !self.packuments.contains_key(name) {
            let packument = self.open(name)?;
            self.packuments.insert(name.to_owned(), packument);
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
        let manifest = packument.manifest(picked)?.ok_or_else(not_indexed)?;
        let left = |what| LeftToArborist::Package {
            name: name.to_owned(),
            what,
        };
        let package = Package::from_packument(name, &manifest).map_err(|why| left(why.0))?;
        if !package
            .resolved()
            .is_some_and(|url| self.rules.owns_tarball(name, url))
        {
            return Err(left("a tarball outside its registry"));
        }
        let package = Rc::new(package);
        self.packages.insert(key, Rc::clone(&package));
        Ok(package)
    }

    fn open(&self, name: &str) -> Result<IndexedPackument, LeftToArborist> {
        let not_fresh = || LeftToArborist::NotFresh {
            name: name.to_owned(),
        };
        let url = self.rules.packument_url(name).ok_or_else(not_fresh)?;
        let integrity = fresh_packument(self.caches.cacache_dir, &url, self.caches.now_ms)?
            .ok_or_else(not_fresh)?;
        IndexedPackument::open(&self.index, self.caches.cacache_dir, &integrity)?
            .filter(|packument| packument.name() == Some(name))
            .ok_or_else(|| LeftToArborist::NotIndexed {
                name: name.to_owned(),
            })
    }
}
