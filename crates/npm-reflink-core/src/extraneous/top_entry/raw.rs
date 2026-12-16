use super::DEP_FLAG_KEYS;

pub(crate) fn top_entry_unchanged(pkg_text: &str, lock_text: &str, folder: Option<&str>) -> bool {
    let (Some(pkg), Some(lock)) = (TopMembers::scan(pkg_text), TopMembers::scan(lock_text)) else {
        return false;
    };
    if pkg.repeated
        || lock.repeated
        || lock.other
        || lock.slots[TopMembers::PKG_ONLY..]
            .iter()
            .any(Option::is_some)
    {
        return false;
    }
    if TopMembers::FULL_CHECK
        .iter()
        .any(|&slot| pkg.slots[slot].is_some() || lock.slots[slot].is_some())
    {
        return false;
    }
    for (slot, key) in TopMembers::KEYS[..TopMembers::COPIED].iter().enumerate() {
        match (pkg.slots[slot], lock.slots[slot]) {
            (None, None) => {}
            (Some(disk), Some(locked)) => {
                let same = match (*key, disk.as_bytes().first()) {
                    ("funding", Some(b'"')) => raw_truthy(disk) && is_url_object(locked, disk),
                    ("license", Some(b'{')) => license_type(disk).is_some_and(|kind| {
                        kind.starts_with('"') && raw_truthy(kind) && json_tokens_eq(kind, locked)
                    }),
                    _ => raw_truthy(disk) && json_tokens_eq(disk, locked),
                };
                if !same {
                    return false;
                }
            }
            _ => return false,
        }
    }
    let name = match pkg.slots[TopMembers::NAME] {
        Some(raw) if raw.len() > 2 && raw.starts_with('"') && !raw.contains('\\') => Some(raw),
        Some(_) => return false,
        None => None,
    };
    let written = name.filter(|raw| folder != Some(&raw[1..raw.len() - 1]));
    match (written, lock.slots[TopMembers::NAME]) {
        (None, None) => {}
        (Some(disk), Some(locked)) if json_tokens_eq(disk, locked) => {}
        _ => return false,
    }
    match pkg.slots[TopMembers::SCRIPTS] {
        None => true,
        Some(raw) if raw.starts_with('{') => raw_members(raw, |key, cmd| {
            (!matches!(key, "install" | "preinstall" | "postinstall") || cmd == "\"\"")
                .then_some(())
        })
        .is_some(),
        Some(_) => false,
    }
}

pub(in crate::extraneous) struct TopMembers<'a> {
    slots: [Option<&'a str>; TopMembers::KEYS.len()],
    other: bool,
    repeated: bool,
}

impl TopMembers<'_> {
    pub(in crate::extraneous) const KEYS: [&'static str; 22] = [
        "version",
        "dependencies",
        "peerDependencies",
        "peerDependenciesMeta",
        "optionalDependencies",
        "bundleDependencies",
        "acceptDependencies",
        "funding",
        "engines",
        "os",
        "cpu",
        "libc",
        "license",
        "hasInstallScript",
        "bin",
        "deprecated",
        "workspaces",
        "devDependencies",
        "name",
        "scripts",
        "directories",
        "bundledDependencies",
    ];
    const COPIED: usize = 18;
    const NAME: usize = 18;
    const SCRIPTS: usize = 19;
    const PKG_ONLY: usize = 19;
    const FULL_CHECK: [usize; 6] = [14, 20, 5, 21, 4, 13];

    fn slot(key: &str) -> Option<usize> {
        Some(match key {
            "version" => 0,
            "dependencies" => 1,
            "peerDependencies" => 2,
            "peerDependenciesMeta" => 3,
            "optionalDependencies" => 4,
            "bundleDependencies" => 5,
            "acceptDependencies" => 6,
            "funding" => 7,
            "engines" => 8,
            "os" => 9,
            "cpu" => 10,
            "libc" => 11,
            "license" => 12,
            "hasInstallScript" => 13,
            "bin" => 14,
            "deprecated" => 15,
            "workspaces" => 16,
            "devDependencies" => 17,
            "name" => 18,
            "scripts" => 19,
            "directories" => 20,
            "bundledDependencies" => 21,
            _ => return None,
        })
    }
}

impl<'a> TopMembers<'a> {
    fn scan(text: &'a str) -> Option<Self> {
        let mut out = TopMembers {
            slots: [None; TopMembers::KEYS.len()],
            other: false,
            repeated: false,
        };
        raw_members(text, |key, value| {
            match TopMembers::slot(key) {
                Some(slot) => out.repeated |= out.slots[slot].replace(value).is_some(),
                None => out.other |= !DEP_FLAG_KEYS.contains(&key),
            }
            Some(())
        })?;
        Some(out)
    }
}

fn license_type(raw: &str) -> Option<&str> {
    let mut kind = None;
    raw_members(raw, |key, value| {
        if key == "type" {
            kind = Some(value);
        }
        Some(())
    })?;
    kind
}

fn raw_members<'a>(
    text: &'a str,
    mut member: impl FnMut(&'a str, &'a str) -> Option<()>,
) -> Option<()> {
    let b = text.as_bytes();
    let ws = |mut i: usize| {
        while b.get(i).is_some_and(|c| is_json_ws(*c)) {
            i += 1;
        }
        i
    };
    let string_end = |mut i: usize| -> Option<(usize, bool)> {
        let mut escaped = false;
        i += 1;
        loop {
            i += memchr::memchr2(b'"', b'\\', b.get(i..)?)?;
            if b[i] == b'"' {
                return Some((i + 1, escaped));
            }
            escaped = true;
            i += 2;
        }
    };
    let mut i = ws(0);
    if b.get(i) != Some(&b'{') {
        return None;
    }
    i = ws(i + 1);
    if b.get(i) == Some(&b'}') {
        return Some(());
    }
    loop {
        if b.get(i) != Some(&b'"') {
            return None;
        }
        let (key_end, escaped) = string_end(i)?;
        if escaped {
            return None;
        }
        let key = &text[i + 1..key_end - 1];
        i = ws(key_end);
        if b.get(i) != Some(&b':') {
            return None;
        }
        let start = ws(i + 1);
        let mut end = start;
        let mut depth = 0usize;
        loop {
            match *b.get(end)? {
                b'"' => end = string_end(end)?.0,
                b'{' | b'[' => {
                    depth += 1;
                    end += 1;
                }
                b'}' | b']' if depth > 0 => {
                    depth -= 1;
                    end += 1;
                }
                b',' | b'}' | b']' if depth == 0 => break,
                _ => end += 1,
            }
        }
        member(key, trim_json_ws(&text[start..end]))?;
        match b[end] {
            b',' => i = ws(end + 1),
            b'}' => return Some(()),
            _ => return None,
        }
    }
}

fn raw_truthy(raw: &str) -> bool {
    match raw.as_bytes().first() {
        Some(b'"') => raw.len() > 2,
        Some(b'{' | b'[') => raw[1..].trim_start().len() > 1,
        _ => false,
    }
}

pub(crate) fn json_tokens_eq(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    let (mut in_string, mut escaped) = (false, false);
    loop {
        if !in_string {
            while a.get(i).is_some_and(|c| is_json_ws(*c)) {
                i += 1;
            }
            while b.get(j).is_some_and(|c| is_json_ws(*c)) {
                j += 1;
            }
        }
        match (a.get(i), b.get(j)) {
            (None, None) => return true,
            (Some(&x), Some(&y)) if x == y => {
                if escaped {
                    escaped = false;
                } else if x == b'"' {
                    in_string = !in_string;
                } else if in_string && x == b'\\' {
                    escaped = true;
                }
                i += 1;
                j += 1;
            }
            _ => return false,
        }
    }
}

fn is_url_object(locked: &str, url: &str) -> bool {
    let Some(inner) = trim_json_ws(locked)
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
    else {
        return false;
    };
    let Some(rest) = trim_json_ws(inner).strip_prefix("\"url\"") else {
        return false;
    };
    trim_json_ws(rest)
        .strip_prefix(':')
        .is_some_and(|value| json_tokens_eq(trim_json_ws(value), url))
}

fn is_json_ws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

fn trim_json_ws(text: &str) -> &str {
    text.trim_matches([' ', '\t', '\n', '\r'])
}
