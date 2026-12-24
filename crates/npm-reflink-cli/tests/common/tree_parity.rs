use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeEntry {
    Dir {
        mode: u32,
    },
    File {
        contents: Vec<u8>,
        mode: u32,
        linked_outside: bool,
    },
    Symlink {
        target: String,
    },
}

pub fn snapshot_tree(root: &Path) -> BTreeMap<String, TreeEntry> {
    let mut out = BTreeMap::new();
    if !root.exists() {
        return out;
    }
    let mut links = BTreeMap::new();
    walk_snapshot(root, Path::new(""), &mut out, &mut links);
    let mut seen: BTreeMap<(u64, u64), u64> = BTreeMap::new();
    for (inode, _) in links.values() {
        *seen.entry(*inode).or_default() += 1;
    }
    for (rel, (inode, nlink)) in links {
        if let Some(TreeEntry::File { linked_outside, .. }) = out.get_mut(&rel) {
            *linked_outside = nlink > seen[&inode];
        }
    }
    out
}

fn walk_snapshot(
    root: &Path,
    rel: &Path,
    out: &mut BTreeMap<String, TreeEntry>,
    links: &mut BTreeMap<String, ((u64, u64), u64)>,
) {
    let cur = if rel.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    let mut entries: Vec<_> = fs::read_dir(&cur).unwrap().map(|e| e.unwrap()).collect();
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let child_rel = rel.join(entry.file_name());
        let rel_str = child_rel.to_string_lossy().replace('\\', "/");
        let meta = fs::symlink_metadata(&path).unwrap();
        let ft = meta.file_type();

        #[cfg(unix)]
        let (mode, inode, nlink) = {
            use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
            (
                meta.permissions().mode() & 0o777,
                (meta.dev(), meta.ino()),
                meta.nlink(),
            )
        };
        #[cfg(not(unix))]
        let (mode, inode, nlink) = (0u32, (0u64, 0u64), 1u64);

        if ft.is_symlink() {
            let target = fs::read_link(&path)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            out.insert(rel_str, TreeEntry::Symlink { target });
        } else if ft.is_dir() {
            out.insert(rel_str, TreeEntry::Dir { mode });
            walk_snapshot(root, &child_rel, out, links);
        } else if ft.is_file() {
            let contents = fs::read(&path).unwrap();
            links.insert(rel_str.clone(), (inode, nlink));
            out.insert(
                rel_str,
                TreeEntry::File {
                    contents,
                    mode,
                    linked_outside: false,
                },
            );
        }
    }
}

pub fn installed_hidden_packages(hidden_lockfile: &[u8]) -> BTreeMap<String, serde_json::Value> {
    let lockfile: serde_json::Value = serde_json::from_slice(hidden_lockfile).unwrap();
    lockfile["packages"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, entry)| entry["ideallyInert"] != true)
        .map(|(location, entry)| (location.clone(), entry.clone()))
        .collect()
}

pub fn lists_ideally_inert(hidden_lockfile: &[u8]) -> bool {
    String::from_utf8_lossy(hidden_lockfile).contains("\"ideallyInert\": true")
}

pub fn assert_hidden_lockfiles_match_npm(npm: &[u8], hooked: &[u8], label: &str) {
    if lists_ideally_inert(npm) && !lists_ideally_inert(hooked) {
        let mut expected: serde_json::Value = serde_json::from_slice(npm).unwrap();
        expected["packages"] = serde_json::json!(installed_hidden_packages(npm));
        let actual: serde_json::Value = serde_json::from_slice(hooked).unwrap();
        assert_eq!(
            actual, expected,
            "Hidden Lockfile, without the ideallyInert entries of issue #260\n{label}"
        );
    } else {
        assert_eq!(
            String::from_utf8_lossy(hooked),
            String::from_utf8_lossy(npm),
            "Hidden Lockfile\n{label}"
        );
    }
}

pub fn assert_trees_match_npm(
    npm_tree: &BTreeMap<String, TreeEntry>,
    fp_tree: &BTreeMap<String, TreeEntry>,
) {
    let npm_keys: Vec<&String> = npm_tree.keys().collect();
    let fp_keys: Vec<&String> = fp_tree.keys().collect();
    if npm_keys != fp_keys {
        let only_npm: Vec<&&String> = npm_keys
            .iter()
            .filter(|k| !fp_tree.contains_key(**k))
            .collect();
        let only_fp: Vec<&&String> = fp_keys
            .iter()
            .filter(|k| !npm_tree.contains_key(**k))
            .collect();
        panic!(
            "node_modules path set mismatch!\nonly in npm ci ({}): {:?}\nonly in fast-path ({}): {:?}",
            only_npm.len(),
            &only_npm[..only_npm.len().min(20)],
            only_fp.len(),
            &only_fp[..only_fp.len().min(20)],
        );
    }

    for (rel, npm_entry) in npm_tree {
        let fp_entry = &fp_tree[rel];
        if rel == ".package-lock.json" {
            let (
                TreeEntry::File {
                    contents: npm_bytes,
                    ..
                },
                TreeEntry::File {
                    contents: fp_bytes, ..
                },
            ) = (npm_entry, fp_entry)
            else {
                panic!(".package-lock.json must be a regular file in both trees");
            };
            assert!(
                fp_bytes.ends_with(b"\n"),
                "fast-path .package-lock.json must end with a trailing newline"
            );
            let npm_val: serde_json::Value = serde_json::from_slice(npm_bytes).unwrap();
            let fp_val: serde_json::Value = serde_json::from_slice(fp_bytes).unwrap();
            assert_eq!(fp_val["lockfileVersion"], 3);
            assert_eq!(fp_val["requires"], true);
            assert_eq!(
                fp_val["packages"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .collect::<Vec<_>>(),
                npm_val["packages"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .filter(|(_, entry)| {
                        lists_ideally_inert(fp_bytes) || entry["ideallyInert"] != true
                    })
                    .map(|(location, _)| location)
                    .collect::<Vec<_>>(),
                "Hidden Lockfile packages keys mismatch, without the ideallyInert entries of \
                 issue #260"
            );
            continue;
        }

        match (npm_entry, fp_entry) {
            (TreeEntry::Dir { mode: npm_mode }, TreeEntry::Dir { mode: fp_mode }) => {
                assert_eq!(
                    fp_mode, npm_mode,
                    "directory mode mismatch at `{rel}`: npm={npm_mode:#o}, fast-path={fp_mode:#o}"
                );
            }
            (TreeEntry::Symlink { target: nt }, TreeEntry::Symlink { target: ft }) => {
                assert_eq!(
                    ft, nt,
                    "symlink target mismatch at `{rel}`: npm=`{nt}`, fast-path=`{ft}`"
                );
            }
            (
                TreeEntry::File {
                    contents: nc,
                    mode: nm,
                    linked_outside: npm_linked,
                },
                TreeEntry::File {
                    contents: fc,
                    mode: fm,
                    linked_outside: fp_linked,
                },
            ) => {
                assert_eq!(fc, nc, "file content mismatch at `{rel}`");
                if *fp_linked || *npm_linked {
                    if *fp_linked {
                        assert_eq!(
                            fm & 0o222,
                            0,
                            "file `{rel}` hardlinked to the Package Store should stay read-only, \
                             got {fm:#o}"
                        );
                    }
                    if *fp_linked && *npm_linked {
                        assert_eq!(
                            fm, nm,
                            "hardlinked file mode changed at `{rel}`: before={nm:#o}, after={fm:#o}"
                        );
                    } else {
                        assert!(
                            fm & !0o111 == 0o444 && fm & nm & 0o111 == nm & 0o111,
                            "hardlinked file mode mismatch at `{rel}`: npm={nm:#o}, fast-path={fm:#o}"
                        );
                    }
                } else {
                    assert_eq!(
                        fm, nm,
                        "file mode mismatch at `{rel}`: npm={nm:#o}, fast-path={fm:#o}"
                    );
                }
            }
            (a, b) => panic!("entry kind mismatch at `{rel}`: npm={a:?}, fast-path={b:?}"),
        }
    }
}

pub fn assert_project_parity(vanilla: &Path, hooked: &Path, extra_subtrees: &[&str], label: &str) {
    assert_trees_match_npm(
        &snapshot_tree(&vanilla.join("node_modules")),
        &snapshot_tree(&hooked.join("node_modules")),
    );
    for sub in extra_subtrees {
        assert_trees_match_npm(
            &snapshot_tree(&vanilla.join(sub)),
            &snapshot_tree(&hooked.join(sub)),
        );
    }
    let v_lock = vanilla.join("package-lock.json");
    let h_lock = hooked.join("package-lock.json");
    if v_lock.is_file() || h_lock.is_file() {
        assert_eq!(
            fs::read_to_string(&h_lock).ok(),
            fs::read_to_string(&v_lock).ok(),
            "{label}: package-lock.json differs from vanilla npm"
        );
    }
}
