use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

use super::LockfileError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspacePatterns {
    pub patterns: Vec<String>,
    pub negated: Vec<String>,
}

impl WorkspacePatterns {
    pub(crate) fn first_match(&self, rel_path: &str) -> usize {
        self.patterns
            .iter()
            .position(|pattern| glob_matches(pattern, rel_path))
            .unwrap_or(self.patterns.len())
    }
}

pub(crate) fn parse_workspace_patterns(raw_patterns: &[&str]) -> WorkspacePatterns {
    let mut patterns: Vec<String> = Vec::new();
    let mut negated: Vec<String> = Vec::new();

    for &raw in raw_patterns {
        let excl_count = raw.bytes().take_while(|&b| b == b'!').count();
        let mut pat = &raw[excl_count..];
        if let Some(rest) = pat.strip_prefix('.') {
            if rest.starts_with('/') {
                pat = rest.trim_start_matches('/');
            }
        } else {
            pat = pat.trim_start_matches('/');
        }
        let pat = pat.replace('\\', "/");
        let pat = pat.trim_end_matches('/').to_owned();

        if excl_count % 2 == 1 {
            negated.push(pat);
        } else {
            negated.retain(|neg| !glob_matches(neg, &pat));
            patterns.push(pat);
        }
    }

    for neg in &negated {
        patterns.retain(|pat| !glob_matches(neg, pat));
    }

    WorkspacePatterns { patterns, negated }
}

pub(crate) fn matches_workspace_patterns(ws: &WorkspacePatterns, rel_path: &str) -> bool {
    if rel_path.is_empty()
        || rel_path == "node_modules"
        || rel_path.starts_with("node_modules/")
        || rel_path.contains("/node_modules/")
        || rel_path.ends_with("/node_modules")
    {
        return false;
    }
    if ws.negated.iter().any(|neg| glob_matches(neg, rel_path)) {
        return false;
    }
    ws.patterns.iter().any(|pat| glob_matches(pat, rel_path))
}

pub(super) fn discover_workspace_dirs(
    cwd: &Path,
    raw_patterns: &[&str],
    owned: &BTreeSet<String>,
) -> Result<Vec<String>, LockfileError> {
    let ws = parse_workspace_patterns(raw_patterns);
    if ws.patterns.is_empty() {
        return Ok(Vec::new());
    }

    let mut matches = Vec::new();
    walk_dirs_for_workspaces(cwd, Path::new(""), &ws, owned, &mut matches)?;
    matches.sort();
    matches.dedup();
    Ok(matches)
}

fn walk_dirs_for_workspaces(
    base: &Path,
    rel: &Path,
    ws: &WorkspacePatterns,
    owned: &BTreeSet<String>,
    out: &mut Vec<String>,
) -> Result<(), LockfileError> {
    let current = if rel.as_os_str().is_empty() {
        base.to_path_buf()
    } else {
        base.join(rel)
    };

    let entries = match fs::read_dir(&current) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(LockfileError::Read {
                path: current,
                source,
            });
        }
    };

    let mut subdirs: Vec<(String, PathBuf)> = Vec::new();
    for entry_res in entries {
        let entry = entry_res.map_err(|source| LockfileError::Read {
            path: current.clone(),
            source,
        })?;
        let file_type = entry.file_type().map_err(|source| LockfileError::Read {
            path: entry.path(),
            source,
        })?;
        if !file_type.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name == "node_modules" || name == ".git" {
            continue;
        }
        let child_rel_path = if rel.as_os_str().is_empty() {
            name.clone()
        } else {
            format!("{}/{name}", rel.to_string_lossy().replace('\\', "/"))
        };
        subdirs.push((child_rel_path, rel.join(&name)));
    }
    subdirs.sort_by(|a, b| a.0.cmp(&b.0));

    for (child_posix, child_rel) in subdirs {
        if owned.contains(&child_posix) {
            continue;
        }
        if ws.negated.iter().any(|neg| glob_matches(neg, &child_posix)) {
            continue;
        }
        if ws
            .patterns
            .iter()
            .any(|pat| glob_matches(pat, &child_posix))
        {
            out.push(child_posix.clone());
        }
        if ws
            .patterns
            .iter()
            .any(|pat| glob_could_match_descendant(pat, &child_posix))
        {
            walk_dirs_for_workspaces(base, &child_rel, ws, owned, out)?;
        }
    }

    Ok(())
}

fn glob_could_match_descendant(pattern: &str, dir_posix: &str) -> bool {
    let pat_segs: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let dir_segs: Vec<&str> = dir_posix.split('/').filter(|s| !s.is_empty()).collect();

    if pat_segs.contains(&"**") {
        let first_globstar = pat_segs
            .iter()
            .position(|s| *s == "**")
            .unwrap_or(pat_segs.len());
        let check_len = dir_segs.len().min(first_globstar);
        return (0..check_len).all(|i| segment_matches(pat_segs[i], dir_segs[i]));
    }

    if dir_segs.len() >= pat_segs.len() {
        return false;
    }

    dir_segs
        .iter()
        .zip(pat_segs.iter())
        .all(|(d, p)| segment_matches(p, d))
}

pub(crate) fn workspace_pattern_supported(pattern: &str) -> bool {
    let body = pattern.trim_start_matches('!');
    !(body.contains(['(', ')'])
        || body.contains("[:")
        || (body.contains('{') && body.contains(".."))
        || body.starts_with('#'))
}

pub(crate) fn glob_matches(pattern: &str, text: &str) -> bool {
    let expanded = expand_braces(pattern);
    expanded.iter().any(|pat| {
        let pat_segs: Vec<&str> = pat.split('/').filter(|s| !s.is_empty()).collect();
        let text_segs: Vec<&str> = text.split('/').filter(|s| !s.is_empty()).collect();
        match_segments(&pat_segs, &text_segs)
    })
}

fn expand_braces(pattern: &str) -> Vec<String> {
    let Some(open) = pattern.find('{') else {
        return vec![pattern.to_owned()];
    };
    let mut depth = 0usize;
    let mut close = None;
    let mut commas = Vec::new();
    for (idx, ch) in pattern[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    close = Some(open + idx);
                    break;
                }
            }
            ',' if depth == 1 => commas.push(open + idx),
            _ => {}
        }
    }
    let Some(close_idx) = close else {
        return vec![pattern.to_owned()];
    };
    if commas.is_empty() {
        return vec![pattern.to_owned()];
    }

    let prefix = &pattern[..open];
    let suffix = &pattern[close_idx + 1..];
    let mut parts = Vec::with_capacity(commas.len() + 1);
    let mut start = open + 1;
    for comma in commas {
        parts.push(&pattern[start..comma]);
        start = comma + 1;
    }
    parts.push(&pattern[start..close_idx]);

    let mut out = Vec::new();
    for part in parts {
        let combined = format!("{prefix}{part}{suffix}");
        out.extend(expand_braces(&combined));
    }
    out
}

fn match_segments(pat: &[&str], text: &[&str]) -> bool {
    match (pat.first(), text.first()) {
        (None, None) => true,
        (Some(&"**"), _) => {
            match_segments(&pat[1..], text)
                || text
                    .first()
                    .is_some_and(|t| !t.starts_with('.') && match_segments(pat, &text[1..]))
        }
        (Some(p), Some(t)) => segment_matches(p, t) && match_segments(&pat[1..], &text[1..]),
        _ => false,
    }
}

fn segment_matches(pat: &str, text: &str) -> bool {
    if text.starts_with('.') && !pat.starts_with('.') {
        return false;
    }
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    segment_match_chars(&p, &t)
}

fn segment_match_chars(pat: &[char], text: &[char]) -> bool {
    match (pat.first(), text.first()) {
        (None, None) => true,
        (Some('*'), _) => {
            segment_match_chars(&pat[1..], text)
                || (!text.is_empty() && segment_match_chars(pat, &text[1..]))
        }
        (Some('?'), Some(_)) => segment_match_chars(&pat[1..], &text[1..]),
        (Some('['), Some(&tc)) => {
            if let Some((matched, rest)) = match_char_class(&pat[1..], tc) {
                matched && segment_match_chars(rest, &text[1..])
            } else {
                tc == '[' && segment_match_chars(&pat[1..], &text[1..])
            }
        }
        (Some(&pc), Some(&tc)) if pc == tc => segment_match_chars(&pat[1..], &text[1..]),
        _ => false,
    }
}

fn match_char_class(pat: &[char], ch: char) -> Option<(bool, &[char])> {
    let close = pat.iter().position(|&c| c == ']')?;
    let class = &pat[..close];
    let rest = &pat[close + 1..];
    if class.is_empty() {
        return None;
    }
    let (negated, body) = match class[0] {
        '!' | '^' => (true, &class[1..]),
        _ => (false, class),
    };
    let mut matched = false;
    let mut i = 0;
    while i < body.len() {
        if i + 2 < body.len() && body[i + 1] == '-' {
            if ch >= body[i] && ch <= body[i + 2] {
                matched = true;
            }
            i += 3;
        } else {
            if ch == body[i] {
                matched = true;
            }
            i += 1;
        }
    }
    Some((if negated { !matched } else { matched }, rest))
}
