use std::cmp::Ordering as Order;

use super::*;

const OWNER_READ: u32 = 0o400;
const EXECUTE: u32 = 0o111;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DamageKind {
    Missing,
    Unexpected,
    Retyped,
    Resized,
    Edited,
    Retargeted,
    Unverifiable,
    UnverifiableBuild,
    RecordUnreadable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Damage {
    pub path: PathBuf,
    pub kind: DamageKind,
}

impl Damage {
    pub(in crate::store) fn new(path: &Path, kind: DamageKind) -> Self {
        Self {
            path: path.to_path_buf(),
            kind,
        }
    }
}

impl fmt::Display for Damage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self.kind {
            DamageKind::Missing => "is missing",
            DamageKind::Unexpected => "does not belong to the package",
            DamageKind::Retyped => "is no longer the same type of file",
            DamageKind::Resized => "changed size",
            DamageKind::Edited => "changed contents",
            DamageKind::Retargeted => "links to a different path",
            DamageKind::Unverifiable => {
                "has a new modification time and npm's cache no longer has the tarball to verify it"
            }
            DamageKind::UnverifiableBuild => {
                "has a new modification time, so this saved build can't be verified"
            }
            DamageKind::RecordUnreadable => {
                return f.write_str("the record of its contents is unreadable");
            }
        };
        write!(f, "`{}` {what}", self.path.display())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::store) enum ContentCheck {
    WhenStatDiffers,
    WhenMtimeDiffers,
    Always,
}

#[derive(Debug)]
pub(in crate::store) enum Compared {
    Same,
    SameContents(EntryRecord),
    NeedsTarball(PathBuf),
    Damaged(Damage),
}

impl EntryRecord {
    pub(in crate::store) fn with_execute_bits_of(&self, other: &Self) -> Self {
        let execute_bits: BTreeMap<&Path, u32> = other
            .paths
            .iter()
            .filter_map(|recorded| match recorded.node {
                RecordedNode::File { mode, .. } => Some((recorded.path.as_path(), mode & EXECUTE)),
                RecordedNode::Dir { .. } | RecordedNode::Symlink { .. } => None,
            })
            .collect();
        let mut combined = self.clone();
        for recorded in &mut combined.paths {
            if let RecordedNode::File { mode, .. } = &mut recorded.node {
                *mode |= execute_bits
                    .get(recorded.path.as_path())
                    .copied()
                    .unwrap_or_default();
            }
        }
        combined
    }

    pub(in crate::store) fn has_every_hash(&self) -> bool {
        self.paths
            .iter()
            .all(|recorded| !matches!(recorded.node, RecordedNode::File { hash: None, .. }))
    }

    pub(in crate::store) fn has_the_mtimes_of(&self, found: &[Found]) -> bool {
        self.structural_damage(found).is_none()
            && self.paths.iter().zip(found).all(|(recorded, now)| {
                match (&recorded.node, &now.node) {
                    (
                        RecordedNode::File { mtime, .. },
                        FoundNode::File {
                            mtime: now_mtime, ..
                        },
                    ) => mtime.is_unchanged_at(*now_mtime),
                    _ => true,
                }
            })
    }

    pub(in crate::store) fn compare(
        &self,
        root: &Path,
        found: &[Found],
        contents: ContentCheck,
        restore_mode: &dyn Fn(&Path, u32) -> io::Result<()>,
    ) -> io::Result<Compared> {
        if let Some(damage) = self.structural_damage(found) {
            return Ok(Compared::Damaged(damage));
        }
        let mut refreshed: Option<EntryRecord> = None;
        for (at, (recorded, now)) in self.paths.iter().zip(found).enumerate() {
            let path = root.join(&recorded.path);
            match (&recorded.node, &now.node) {
                (RecordedNode::Dir { mode }, FoundNode::Dir { mode: now_mode })
                    if mode != now_mode =>
                {
                    restore_mode(&path, *mode)?;
                }
                (
                    RecordedNode::File {
                        mode, mtime, hash, ..
                    },
                    FoundNode::File {
                        mode: now_mode,
                        mtime: now_mtime,
                        ..
                    },
                ) => {
                    if now_mode & OWNER_READ == 0 {
                        restore_mode(&path, now_mode | OWNER_READ)?;
                    }
                    let unchanged = mtime.is_unchanged_at(*now_mtime);
                    let is_trusted = match contents {
                        ContentCheck::WhenStatDiffers => unchanged && mode == now_mode,
                        ContentCheck::WhenMtimeDiffers => unchanged,
                        ContentCheck::Always => false,
                    };
                    if !is_trusted {
                        let Some(hash) = hash else {
                            return Ok(Compared::NeedsTarball(recorded.path.clone()));
                        };
                        if tree::hash_file(&path)? != *hash {
                            return Ok(Compared::Damaged(Damage::new(
                                &recorded.path,
                                DamageKind::Edited,
                            )));
                        }
                    }
                    let with_added_execute_bits = mode | (now_mode & EXECUTE);
                    if with_added_execute_bits != *now_mode {
                        restore_mode(&path, with_added_execute_bits)?;
                    }
                    if !unchanged || with_added_execute_bits != *mode {
                        let refreshed = refreshed.get_or_insert_with(|| self.clone());
                        if let Some(RecordedPath {
                            node: RecordedNode::File { mode, mtime, .. },
                            ..
                        }) = refreshed.paths.get_mut(at)
                        {
                            *mode = with_added_execute_bits;
                            *mtime = *now_mtime;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(refreshed.map_or(Compared::Same, Compared::SameContents))
    }

    fn structural_damage(&self, found: &[Found]) -> Option<Damage> {
        let mut now = found.iter();
        for recorded in &self.paths {
            let Some(now) = now.next() else {
                return Some(Damage::new(&recorded.path, DamageKind::Missing));
            };
            if recorded.path.as_os_str() != now.path.as_os_str() {
                return Some(match recorded.path.cmp(&now.path) {
                    Order::Greater => Damage::new(&now.path, DamageKind::Unexpected),
                    Order::Less | Order::Equal => Damage::new(&recorded.path, DamageKind::Missing),
                });
            }
            let kind = match (&recorded.node, &now.node) {
                (RecordedNode::Dir { .. }, FoundNode::Dir { .. }) => None,
                (RecordedNode::File { size, .. }, FoundNode::File { size: now_size, .. }) => {
                    (size != now_size).then_some(DamageKind::Resized)
                }
                (RecordedNode::Symlink { target }, FoundNode::Symlink { target: now_target }) => {
                    (target != now_target).then_some(DamageKind::Retargeted)
                }
                _ => Some(DamageKind::Retyped),
            };
            if let Some(kind) = kind {
                return Some(Damage::new(&recorded.path, kind));
            }
        }
        now.next()
            .map(|extra| Damage::new(&extra.path, DamageKind::Unexpected))
    }
}
