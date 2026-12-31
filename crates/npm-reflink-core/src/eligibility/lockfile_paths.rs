use super::*;

pub(super) fn validate_contained_relpath(
    raw: &str,
    context_loc: &str,
) -> Result<(), IneligibleReason> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(IneligibleReason::InvalidLocation {
            path: context_loc.to_owned(),
            detail: "path is empty or contains NUL".to_owned(),
        });
    }
    if raw.starts_with('/') || raw.starts_with('\\') || has_windows_drive_prefix(raw) {
        return Err(IneligibleReason::InvalidLocation {
            path: context_loc.to_owned(),
            detail: format!("`{raw}` must be a relative path"),
        });
    }

    let mut depth: usize = 0;
    for seg in raw.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| IneligibleReason::InvalidLocation {
                        path: context_loc.to_owned(),
                        detail: format!("`{raw}` escapes the project root"),
                    })?;
            }
            _ => depth = depth.saturating_add(1),
        }
    }

    if depth == 0 {
        return Err(IneligibleReason::InvalidLocation {
            path: context_loc.to_owned(),
            detail: format!("`{raw}` collapses to project root"),
        });
    }

    Ok(())
}

pub(super) fn validate_link_target(target: &str, loc: &str) -> Result<(), IneligibleReason> {
    if is_project_root(target) {
        return Ok(());
    }
    validate_contained_relpath(target, loc)
}

pub(crate) fn is_project_root(loc: &str) -> bool {
    loc.is_empty()
}

pub(crate) fn is_outside_the_project(loc: &str) -> bool {
    let mut inner = loc.split('/').skip_while(|seg| *seg == "..");
    (loc == ".." || loc.starts_with("../"))
        && !loc.contains(['\\', '\0'])
        && inner.all(|seg| !matches!(seg, "" | "." | ".." | "node_modules"))
}

fn has_windows_drive_prefix(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

pub(crate) fn normalize_relpath(raw: &str) -> String {
    let mut stack: Vec<&str> = Vec::new();
    for seg in raw.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." if stack.last().is_none_or(|last| *last == "..") => stack.push(".."),
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    stack.join("/")
}

pub(crate) fn is_inside_node_modules(loc: &str) -> bool {
    loc.starts_with("node_modules/") || loc.contains("/node_modules/")
}

pub(super) const NM_SEP: &[u8] = b"/node_modules/";

pub(crate) fn node_modules_depth(loc: &str) -> usize {
    let bytes = loc.as_bytes();
    let mut count = usize::from(bytes.starts_with(b"node_modules/"));
    let mut from = 0;
    while let Some(offset) = memchr::memchr(b'/', &bytes[from..]) {
        let at = from + offset;
        if bytes[at..].starts_with(NM_SEP) {
            count += 1;
            from = at + NM_SEP.len();
        } else {
            from = at + 1;
        }
    }
    count
}

pub(crate) fn rfind_nm_sep(loc: &str) -> Option<usize> {
    let bytes = loc.as_bytes();
    memchr::memrchr_iter(b'/', bytes).find(|&at| bytes[at..].starts_with(NM_SEP))
}
