use super::*;
use crate::{
    extraneous::{
        BinDir, TopEntry, comes_back_with_its_bundler, name_from_folder, top_entry_from_disk,
    },
    lockfile::Manifest,
};

type RawEntry = serde_json::Map<String, serde_json::Value>;

#[derive(Default)]
pub(super) struct ShippedCopies<'a> {
    pub(super) kept: BTreeSet<&'a str>,
    pub(super) unread: BTreeSet<String>,
}

enum Unpacked {
    At(PathBuf),
    Unread,
    Unknown,
}

impl<'a> ShippedCopies<'a> {
    pub(super) fn among(
        pruned: &BTreeSet<&'a str>,
        packages: &Packages<'_>,
        effective: &EffectiveConfig,
        kept_tree: Option<&Path>,
        lockfile_raw: Option<&str>,
        lookup: &mut dyn IntegrityLookup,
    ) -> Self {
        let mut copies = Self::default();
        if !effective.omit.is_empty() || effective.install_strategy == InstallStrategy::Linked {
            return copies;
        }
        let mut shipped: BTreeMap<&str, PathBuf> = BTreeMap::new();
        for &loc in pruned {
            let bundler = parent_resolve_dir(loc);
            if pruned.contains(bundler) || !comes_back_with_its_bundler(packages, loc) {
                continue;
            }
            match unpacked(packages, effective, kept_tree, lookup, loc) {
                Unpacked::At(dir) if dir.join("package.json").is_file() => {
                    shipped.insert(loc, dir);
                }
                Unpacked::At(_) | Unpacked::Unknown => {}
                Unpacked::Unread => {
                    copies.unread.insert(loc.to_owned());
                }
            }
        }
        if shipped.is_empty() {
            return copies;
        }
        let wanted = shipped.keys().copied().collect();
        let listed = lockfile_raw
            .and_then(|raw| raw_lockfile_entries(raw, &wanted))
            .unwrap_or_default();
        copies.kept = shipped
            .iter()
            .filter(|(loc, dir)| {
                listed
                    .get(**loc)
                    .is_some_and(|entry| is_listed_as_unpacked(loc, dir, entry))
            })
            .map(|(loc, _)| *loc)
            .collect();
        copies
    }
}

fn unpacked(
    packages: &Packages<'_>,
    effective: &EffectiveConfig,
    kept_tree: Option<&Path>,
    lookup: &mut dyn IntegrityLookup,
    loc: &str,
) -> Unpacked {
    let bundler = parent_resolve_dir(loc);
    let entry = &packages[bundler];
    if let Some(cwd) = kept_tree
        && is_installed_as_listed(&cwd.join(bundler), entry)
    {
        return Unpacked::At(cwd.join(loc));
    }
    let is_tarball = entry
        .resolved
        .as_deref()
        .is_none_or(|url| url.starts_with("http"));
    if !is_tarball {
        return Unpacked::Unknown;
    }
    let inside = loc[bundler.len()..].trim_start_matches('/');
    tarball::tarball_integrity(entry, bundler, effective, lookup)
        .and_then(|integrity| lookup.store_entry(&integrity))
        .map_or(Unpacked::Unread, |dir| Unpacked::At(dir.join(inside)))
}

fn is_listed_as_unpacked(loc: &str, dir: &Path, entry: &RawEntry) -> bool {
    let Ok(text) = fs::read_to_string(dir.join("package.json")) else {
        return false;
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let (Ok(mut package), Ok(manifest)) = (
        serde_json::from_str::<RawEntry>(text),
        Manifest::parse(text),
    ) else {
        return false;
    };
    package.remove("devDependencies");
    let folder = name_from_folder(Path::new(loc));
    let bin_dir = BinDir {
        dir,
        step: &|| None,
    };
    let built_with_gyp = manifest.needs_gyp_build(dir);
    let saved = top_entry_from_disk(
        package,
        &manifest,
        folder.as_deref(),
        &bin_dir,
        built_with_gyp,
        entry,
    );
    saved == TopEntry::Same
}
