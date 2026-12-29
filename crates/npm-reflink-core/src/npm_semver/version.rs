use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Identifier {
    Numeric(u64),
    Alpha(String),
}

impl Identifier {
    fn compare(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::Alpha(_)) => Ordering::Less,
            (Self::Alpha(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::Alpha(a), Self::Alpha(b)) => a.cmp(b),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Version {
    major: u64,
    minor: u64,
    patch: u64,
    pub(super) pre: Vec<Identifier>,
}

impl Version {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        if raw.len() > MAX_LENGTH {
            return None;
        }
        let trimmed = trim_js_whitespace(raw);
        let body = trimmed.strip_prefix('v').unwrap_or(trimmed);
        match parse_partial(body)? {
            Partial {
                major: Some(major),
                minor: Some(minor),
                patch: Some(patch),
                pre,
            } => Some(Self {
                major,
                minor,
                patch,
                pre,
            }),
            _ => None,
        }
    }

    pub(crate) fn numbers(&self) -> (u64, u64, u64) {
        (self.major, self.minor, self.patch)
    }

    pub(super) fn new(major: u64, minor: u64, patch: u64, pre: Vec<Identifier>) -> Self {
        Self {
            major,
            minor,
            patch,
            pre,
        }
    }

    pub(super) fn lowest_pre(major: u64, minor: u64, patch: u64) -> Self {
        Self::new(major, minor, patch, vec![Identifier::Numeric(0)])
    }

    pub(super) fn is_lowest(&self) -> bool {
        (self.major, self.minor, self.patch) == (0, 0, 0)
            && matches!(self.pre.as_slice(), [Identifier::Numeric(0)])
    }

    pub(crate) fn is_prerelease(&self) -> bool {
        !self.pre.is_empty()
    }

    pub(crate) fn format(&self) -> String {
        let mut out = format!("{}.{}.{}", self.major, self.minor, self.patch);
        for (i, id) in self.pre.iter().enumerate() {
            out.push(if i == 0 { '-' } else { '.' });
            match id {
                Identifier::Numeric(n) => out.push_str(&n.to_string()),
                Identifier::Alpha(s) => out.push_str(s),
            }
        }
        out
    }

    pub(super) fn same_main(&self, other: &Self) -> bool {
        (self.major, self.minor, self.patch) == (other.major, other.minor, other.patch)
    }

    pub(crate) fn compare(&self, other: &Self) -> Ordering {
        let main =
            (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch));
        if main != Ordering::Equal {
            return main;
        }
        match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => return Ordering::Equal,
            (false, true) => return Ordering::Less,
            (true, false) => return Ordering::Greater,
            (false, false) => {}
        }
        for i in 0.. {
            match (self.pre.get(i), other.pre.get(i)) {
                (None, None) => return Ordering::Equal,
                (Some(_), None) => return Ordering::Greater,
                (None, Some(_)) => return Ordering::Less,
                (Some(a), Some(b)) => match a.compare(b) {
                    Ordering::Equal => {}
                    ord => return ord,
                },
            }
        }
        Ordering::Equal
    }
}

#[derive(Debug)]
pub(super) struct Partial {
    pub(super) major: Option<u64>,
    pub(super) minor: Option<u64>,
    pub(super) patch: Option<u64>,
    pub(super) pre: Vec<Identifier>,
}

pub(super) fn parse_partial(s: &str) -> Option<Partial> {
    if s.len() > MAX_LENGTH {
        return None;
    }
    let (main, build) = match s.split_once('+') {
        Some((main, build)) => (main, Some(build)),
        None => (s, None),
    };
    if let Some(build) = build
        && !build
            .split('.')
            .all(|id| is_identifier(id, |c| c.is_ascii_alphanumeric() || c == '-'))
    {
        return None;
    }
    let (nums, pre) = match main.split_once('-') {
        Some((nums, pre)) => (nums, Some(pre)),
        None => (main, None),
    };
    let parts: Vec<&str> = nums.split('.').collect();
    if parts.len() > 3 {
        return None;
    }
    let mut values = [None; 3];
    let mut seen_x = false;
    for (slot, part) in values.iter_mut().zip(&parts) {
        if matches!(*part, "x" | "X" | "*") {
            seen_x = true;
        } else if seen_x {
            return None;
        } else {
            *slot = Some(parse_numeric(part)?);
        }
    }
    if parts.len() < 3 && (pre.is_some() || build.is_some()) {
        return None;
    }
    let pre = match pre {
        None => Vec::new(),
        Some(_) if seen_x => return None,
        Some(pre) => pre
            .split('.')
            .map(parse_pre_identifier)
            .collect::<Option<Vec<_>>>()?,
    };
    if seen_x && build.is_some() {
        return None;
    }
    let [major, minor, patch] = values;
    Some(Partial {
        major,
        minor,
        patch,
        pre,
    })
}

fn parse_numeric(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0'))
    {
        return None;
    }
    s.parse::<u64>().ok().filter(|n| *n <= MAX_SAFE_INTEGER)
}

fn parse_pre_identifier(s: &str) -> Option<Identifier> {
    if !is_identifier(s, |c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    if s.bytes().all(|b| b.is_ascii_digit()) {
        return parse_numeric(s)
            .filter(|n| *n < MAX_SAFE_INTEGER)
            .map(Identifier::Numeric);
    }
    Some(Identifier::Alpha(s.to_owned()))
}

fn is_identifier(s: &str, allowed: impl Fn(char) -> bool) -> bool {
    !s.is_empty() && s.len() <= MAX_IDENTIFIER_LENGTH && s.chars().all(allowed)
}
