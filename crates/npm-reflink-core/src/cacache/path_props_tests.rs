use std::path::{Path, PathBuf};

use proptest::prelude::*;

use super::extract::{StrippedPath, normalize_and_strip_path};
use crate::store::lexical_target_within_root;

proptest! {
    #[test]
    fn tarball_path_normalization_never_escapes_or_accepts_traversal(
        raw in prop::collection::vec(any::<u8>(), 0..96),
        strip in 0usize..=2,
    ) {
        let res = normalize_and_strip_path(&raw, strip);
        if raw.is_empty() || raw.contains(&0) {
            prop_assert!(res.is_err());
            return Ok(());
        }
        if let Ok(s) = std::str::from_utf8(&raw) {
            let trimmed = s.trim_end_matches(['/', '\\']);
            let has_parent = trimmed.split(['/', '\\']).any(|seg| seg == "..");
            let is_abs = s.starts_with('/') || s.starts_with('\\');
            let has_drive = trimmed
                .split(['/', '\\'])
                .any(|seg| seg.len() >= 2 && seg.as_bytes()[0].is_ascii_alphabetic() && seg.as_bytes()[1] == b':');
            if is_abs || has_parent || has_drive || trimmed.is_empty() {
                prop_assert!(res.is_err(), "unsafe tar path `{s:?}` was accepted: {res:?}");
            }
        }
        if let Ok(StrippedPath::Relative(components)) = res {
            prop_assert!(!components.is_empty());
            prop_assert!(components.len() <= super::MAX_PATH_DEPTH);
            for comp in &components {
                prop_assert!(!comp.is_empty());
                prop_assert!(comp != "." && comp != "..");
                prop_assert!(!comp.contains('/') && !comp.contains('\\') && !comp.contains('\0'));
            }
        }
    }

    #[test]
    fn tarball_safe_relative_paths_strip_prefix_and_stay_contained(
        top in "[a-z][a-z0-9_-]{0,8}",
        rest in prop::collection::vec("[a-z0-9_][a-z0-9_.-]{0,8}", 1..8),
    ) {
        let full = format!("{top}/{}", rest.join("/"));
        let stripped = normalize_and_strip_path(full.as_bytes(), 1)
            .expect("safe relative path should normalize");
        prop_assert_eq!(stripped, StrippedPath::Relative(rest));
    }

    #[test]
    fn lexical_symlink_target_validation_matches_depth_invariant(
        dir_parts in prop::collection::vec("[a-z]{1,6}", 0..5),
        target_parts in prop::collection::vec(
            prop_oneof![
                Just("..".to_owned()),
                Just(".".to_owned()),
                "[a-z]{1,6}",
            ],
            1..8,
        ),
    ) {
        let rel_dir: PathBuf = dir_parts.iter().collect();
        let target: PathBuf = target_parts.iter().collect();
        let mut depth: isize = dir_parts.len() as isize;
        let mut escaped = false;
        for seg in &target_parts {
            match seg.as_str() {
                "." => {}
                ".." => {
                    depth -= 1;
                    if depth < 0 {
                        escaped = true;
                        break;
                    }
                }
                _ => depth += 1,
            }
        }
        let res = lexical_target_within_root(&rel_dir, &target);
        prop_assert_eq!(res.is_err(), escaped);
    }

    #[test]
    fn lexical_symlink_target_always_rejects_absolute_paths(
        dir_parts in prop::collection::vec("[a-z]{1,5}", 0..4),
        suffix in "[a-z0-9/]{0,20}",
    ) {
        let rel_dir: PathBuf = dir_parts.iter().collect();
        let abs = format!("/{suffix}");
        prop_assert!(lexical_target_within_root(&rel_dir, Path::new(&abs)).is_err());
    }
}
