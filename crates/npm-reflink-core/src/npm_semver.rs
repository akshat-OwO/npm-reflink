//! The subset of node-semver that root `overrides`, `engines`, and `devEngines` verification
//! needs: `satisfies` (both `includePrerelease: false` and `includePrerelease: true`) and
//! `intersects` (`includePrerelease: false`).
//!
//! Ports `semver@7.8.5` (bundled with npm `v11.20.0`): `classes/range.js`, `classes/comparator.js`,
//! `classes/semver.js`, and `internal/identifiers.js`. node-semver's regexes accept more input
//! than this parser. Parsing accepts only a canonical subset where npm's strict and loose modes
//! agree (no leading zeros, `-` before prerelease tags, at most one `v` prefix, no wildcard after a
//! number, ASCII only) and returns `None` for anything else, so callers can fall back to npm.

use std::cmp::Ordering;

/// `MAX_SAFE_INTEGER` (`internal/constants.js`).
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
/// `MAX_LENGTH` (`internal/constants.js`): longest version string `SemVer` accepts.
const MAX_LENGTH: usize = 256;
/// `MAX_SAFE_BUILD_LENGTH` (`internal/re.js`): longest identifier the safe regexes match.
const MAX_IDENTIFIER_LENGTH: usize = MAX_LENGTH - 6;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Identifier {
    Numeric(u64),
    Alpha(String),
}

impl Identifier {
    /// Mirrors `compareIdentifiers` (`internal/identifiers.js`): numeric identifiers sort before
    /// alphanumeric ones.
    fn compare(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            (Self::Numeric(_), Self::Alpha(_)) => Ordering::Less,
            (Self::Alpha(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::Alpha(a), Self::Alpha(b)) => a.cmp(b),
        }
    }
}

/// A parsed semver version (`classes/semver.js`). Build metadata is dropped, as npm ignores it
/// when comparing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Version {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Vec<Identifier>,
}

impl Version {
    /// Parses a full `MAJOR.MINOR.PATCH[-PRERELEASE][+BUILD]` version (the `FULL` regex with an
    /// optional `v`). Returns `None` outside the supported subset.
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

    fn new(major: u64, minor: u64, patch: u64, pre: Vec<Identifier>) -> Self {
        Self {
            major,
            minor,
            patch,
            pre,
        }
    }

    /// `-0`, the lowest prerelease, used by desugared upper bounds such as `<2.0.0-0`.
    fn lowest_pre(major: u64, minor: u64, patch: u64) -> Self {
        Self::new(major, minor, patch, vec![Identifier::Numeric(0)])
    }

    /// Mirrors `SemVer#format`.
    fn format(&self) -> String {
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

    fn same_main(&self, other: &Self) -> bool {
        (self.major, self.minor, self.patch) == (other.major, other.minor, other.patch)
    }

    /// Mirrors `SemVer#compare` (`compareMain`, then `comparePre`).
    fn compare(&self, other: &Self) -> Ordering {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    /// `''` (and `=`): exact match.
    Eq,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Op {
    fn as_str(self) -> &'static str {
        match self {
            Self::Eq => "",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
        }
    }

    fn is_greater(self) -> bool {
        matches!(self, Self::Gt | Self::Ge)
    }

    fn is_less(self) -> bool {
        matches!(self, Self::Lt | Self::Le)
    }

    fn includes_eq(self) -> bool {
        matches!(self, Self::Le | Self::Ge)
    }
}

/// A single comparator (`classes/comparator.js`); `Any` is node-semver's `Comparator.ANY` (`''`).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Comparator {
    Any,
    Cmp { op: Op, version: Version },
}

impl Comparator {
    fn cmp(op: Op, version: Version) -> Self {
        Self::Cmp { op, version }
    }

    /// Mirrors `Comparator#value`.
    fn value(&self) -> String {
        match self {
            Self::Any => String::new(),
            Self::Cmp { op, version } => format!("{}{}", op.as_str(), version.format()),
        }
    }

    /// `<0.0.0-0` (`isNullSet` in `classes/range.js`).
    fn is_null_set(&self) -> bool {
        self.value() == "<0.0.0-0"
    }

    /// Mirrors `Comparator#test`.
    fn test(&self, v: &Version) -> bool {
        match self {
            Self::Any => true,
            Self::Cmp { op, version } => {
                let ord = v.compare(version);
                match op {
                    Op::Eq => ord == Ordering::Equal,
                    Op::Lt => ord == Ordering::Less,
                    Op::Le => ord != Ordering::Greater,
                    Op::Gt => ord == Ordering::Greater,
                    Op::Ge => ord != Ordering::Less,
                }
            }
        }
    }

    /// Mirrors `Comparator#intersects` with `includePrerelease: false`. Like node-semver, it is
    /// not symmetric: an exact prerelease does not intersect `*`, but `*` intersects it.
    fn intersects(&self, other: &Self) -> bool {
        // `this.operator === ''`: `ANY` intersects everything; an exact version intersects when
        // `new Range(comp.value).test(this.value)`.
        let (a_op, a_ver) = match self {
            Self::Any => return true,
            Self::Cmp {
                op: Op::Eq,
                version,
            } => return test_set(std::slice::from_ref(other), version, false),
            Self::Cmp { op, version } => (*op, version),
        };
        let (b_op, b_ver) = match other {
            Self::Any => return true,
            Self::Cmp {
                op: Op::Eq,
                version,
            } => return test_set(std::slice::from_ref(self), version, false),
            Self::Cmp { op, version } => (*op, version),
        };
        if self.value().starts_with("<0.0.0") || other.value().starts_with("<0.0.0") {
            return false;
        }
        if (a_op.is_greater() && b_op.is_greater()) || (a_op.is_less() && b_op.is_less()) {
            return true;
        }
        if a_ver.format() == b_ver.format() && a_op.includes_eq() && b_op.includes_eq() {
            return true;
        }
        let ord = a_ver.compare(b_ver);
        (ord == Ordering::Less && a_op.is_greater() && b_op.is_less())
            || (ord == Ordering::Greater && a_op.is_less() && b_op.is_greater())
    }
}

/// A parsed npm semver range (`classes/range.js`): a disjunction of comparator sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Range {
    set: Vec<Vec<Comparator>>,
    include_prerelease: bool,
}

impl Range {
    /// `*`: any version without a prerelease tag.
    pub(crate) fn any() -> Self {
        Self {
            set: vec![vec![Comparator::Any]],
            include_prerelease: false,
        }
    }

    /// Parses a range with `includePrerelease: false` (used by `overrides` and `devEngines`).
    /// Returns `None` for syntax outside the supported subset (or that npm itself rejects).
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        Self::parse_with_options(raw, false, false)
    }

    /// Parses a range with `includePrerelease: true` (used by `npm-install-checks` `checkEngine`).
    /// Returns `None` for syntax outside the supported subset (or that npm itself rejects).
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "used by unit tests and portable engine helper")
    )]
    pub(crate) fn parse_include_prerelease(raw: &str) -> Option<Self> {
        Self::parse_with_options(raw, true, true)
    }

    /// Evaluates `semver.satisfies(version, raw, { includePrerelease: true })` portably across
    /// npm's bundled semver versions (`semver@7.6.x` in npm 10 / early npm 11 vs `semver@7.7+` in
    /// newer npm 11 / 12).
    ///
    /// `semver@7.6.3` expanded partial tilde ranges (`~11`, `~11.0`) to `>=11.0.0`, while
    /// `semver@7.7+` added `-0` to the lower bound (`>=11.0.0-0`) under `includePrerelease: true`.
    /// When `version` is a prerelease and `raw` contains `~`, returns `None` if those two
    /// expansions disagree so callers fall back cleanly to the active npm.
    pub(crate) fn satisfies_include_prerelease_portable(
        version: &Version,
        raw: &str,
    ) -> Option<bool> {
        let modern = Self::parse_with_options(raw, true, true)?.test(version);
        if !version.pre.is_empty() && raw.contains('~') {
            let legacy = Self::parse_with_options(raw, true, false)?.test(version);
            if modern != legacy {
                return None;
            }
        }
        Some(modern)
    }

    fn parse_with_options(
        raw: &str,
        include_prerelease: bool,
        tilde_lower_pre: bool,
    ) -> Option<Self> {
        if !raw.is_ascii() {
            return None;
        }
        // `range.trim().replace(/\s+/g, ' ')`.
        let normalized = raw
            .split(is_js_whitespace)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let mut set = Vec::new();
        for part in normalized.split("||") {
            set.push(parse_comparator_set(
                part.trim_matches(' '),
                include_prerelease,
                tilde_lower_pre,
            )?);
        }
        if set.len() > 1 {
            let first = set[0].clone();
            set.retain(|c| !c[0].is_null_set());
            if set.is_empty() {
                set = vec![first];
            } else if set.len() > 1
                && let Some(any) = set
                    .iter()
                    .find(|c| c.len() == 1 && c[0] == Comparator::Any)
                    .cloned()
            {
                set = vec![any];
            }
        }
        Some(Self {
            set,
            include_prerelease,
        })
    }

    /// Mirrors `Range#test` (and `semver.satisfies`).
    pub(crate) fn test(&self, v: &Version) -> bool {
        self.set
            .iter()
            .any(|comparators| test_set(comparators, v, self.include_prerelease))
    }

    /// Mirrors `Range#intersects` (and `semver.intersects`).
    pub(crate) fn intersects(&self, other: &Self) -> bool {
        self.set.iter().any(|this| {
            is_satisfiable(this)
                && other.set.iter().any(|that| {
                    is_satisfiable(that)
                        && this.iter().all(|a| that.iter().all(|b| a.intersects(b)))
                })
        })
    }
}

/// Mirrors `testSet` in `classes/range.js`: with `include_prerelease: false`, a prerelease
/// version only matches a set that names a prerelease of the same `MAJOR.MINOR.PATCH`.
fn test_set(set: &[Comparator], v: &Version, include_prerelease: bool) -> bool {
    if !set.iter().all(|c| c.test(v)) {
        return false;
    }
    if v.pre.is_empty() || include_prerelease {
        return true;
    }
    set.iter().any(|c| match c {
        Comparator::Any => false,
        Comparator::Cmp { version, .. } => !version.pre.is_empty() && version.same_main(v),
    })
}

/// Mirrors `isSatisfiable` in `classes/range.js`.
fn is_satisfiable(comparators: &[Comparator]) -> bool {
    let mut remaining = comparators.to_vec();
    let mut test = remaining.pop();
    let mut result = true;
    while result && !remaining.is_empty() {
        if let Some(t) = &test {
            result = remaining.iter().all(|other| t.intersects(other));
        }
        test = remaining.pop();
    }
    result
}

/// Mirrors `Range#parseRange` for one `||`-separated part (already whitespace-collapsed).
fn parse_comparator_set(
    part: &str,
    include_prerelease: bool,
    tilde_lower_pre: bool,
) -> Option<Vec<Comparator>> {
    let mut comparators = Vec::new();
    let tokens: Vec<&str> = if part.is_empty() {
        Vec::new()
    } else {
        part.split(' ').collect()
    };
    if tokens.len() == 3 && tokens[1] == "-" {
        // `HYPHENRANGE` and `hyphenReplace`.
        let from = parse_partial(strip_v(tokens[0]))?;
        let to = parse_partial(strip_v(tokens[2]))?;
        hyphen(&from, &to, include_prerelease, &mut comparators)?;
    } else {
        let mut i = 0;
        while i < tokens.len() {
            let mut token = tokens[i].to_owned();
            // `COMPARATORTRIM`, `TILDETRIM`, and `CARETTRIM` join an operator to its version.
            if is_lone_operator(&token) {
                let next = tokens.get(i + 1)?;
                if !next.starts_with(|c: char| c.is_ascii_digit() || "vxX*".contains(c)) {
                    return None;
                }
                token.push_str(next);
                i += 1;
            }
            desugar(
                &token,
                include_prerelease,
                tilde_lower_pre,
                &mut comparators,
            )?;
            i += 1;
        }
    }
    if comparators.is_empty() {
        comparators.push(Comparator::Any);
    }

    // `replaceGTE0` (`GTE0PRE` when `includePrerelease: true`, `GTE0` otherwise), then the
    // null-set short circuit and de-duplication by value.
    let gte0 = if include_prerelease {
        Version::lowest_pre(0, 0, 0)
    } else {
        Version::new(0, 0, 0, Vec::new())
    };
    let mut out: Vec<Comparator> = Vec::new();
    for comp in comparators {
        let comp = match comp {
            Comparator::Cmp {
                op: Op::Ge,
                ref version,
            } if *version == gte0 => Comparator::Any,
            other => other,
        };
        if comp.is_null_set() {
            return Some(vec![comp]);
        }
        if !out.iter().any(|c| c.value() == comp.value()) {
            out.push(comp);
        }
    }
    if out.len() > 1 {
        out.retain(|c| *c != Comparator::Any);
    }
    Some(out)
}

fn is_lone_operator(token: &str) -> bool {
    matches!(token, "<" | "<=" | ">" | ">=" | "=" | "~" | "~>" | "^")
}

fn strip_v(s: &str) -> &str {
    s.strip_prefix('v').unwrap_or(s)
}

/// Desugars one comparator token (`replaceCarets`, `replaceTildes`, `replaceXRanges`,
/// `replaceStars`) into primitive comparators.
fn desugar(
    token: &str,
    include_prerelease: bool,
    tilde_lower_pre: bool,
    out: &mut Vec<Comparator>,
) -> Option<()> {
    let (op, rest) = ["<=", ">=", "~>", "<", ">", "=", "~", "^"]
        .iter()
        .find_map(|op| token.strip_prefix(op).map(|rest| (*op, rest)))
        .unwrap_or(("", token));
    let p = parse_partial(strip_v(rest))?;
    match op {
        "^" => caret(&p, include_prerelease, out),
        "~" | "~>" => tilde(&p, tilde_lower_pre, out),
        _ => xrange(op, &p, include_prerelease, out),
    }
}

fn inc(n: u64) -> Option<u64> {
    n.checked_add(1).filter(|n| *n <= MAX_SAFE_INTEGER)
}

fn lower_bound(major: u64, minor: u64, patch: u64, include_prerelease: bool) -> Version {
    if include_prerelease {
        Version::lowest_pre(major, minor, patch)
    } else {
        Version::new(major, minor, patch, Vec::new())
    }
}

/// Mirrors `replaceCaret`.
fn caret(p: &Partial, include_prerelease: bool, out: &mut Vec<Comparator>) -> Option<()> {
    let Some(major) = p.major else {
        return Some(());
    };
    let Some(minor) = p.minor else {
        out.push(Comparator::cmp(
            Op::Ge,
            lower_bound(major, 0, 0, include_prerelease),
        ));
        out.push(Comparator::cmp(
            Op::Lt,
            Version::lowest_pre(inc(major)?, 0, 0),
        ));
        return Some(());
    };
    let Some(patch) = p.patch else {
        out.push(Comparator::cmp(
            Op::Ge,
            lower_bound(major, minor, 0, include_prerelease),
        ));
        let upper = if major == 0 {
            Version::lowest_pre(0, inc(minor)?, 0)
        } else {
            Version::lowest_pre(inc(major)?, 0, 0)
        };
        out.push(Comparator::cmp(Op::Lt, upper));
        return Some(());
    };
    out.push(Comparator::cmp(
        Op::Ge,
        Version::new(major, minor, patch, p.pre.clone()),
    ));
    let upper = match (major, minor) {
        (0, 0) => Version::lowest_pre(0, 0, inc(patch)?),
        (0, _) => Version::lowest_pre(0, inc(minor)?, 0),
        _ => Version::lowest_pre(inc(major)?, 0, 0),
    };
    out.push(Comparator::cmp(Op::Lt, upper));
    Some(())
}

/// Mirrors `replaceTilde`.
fn tilde(p: &Partial, include_prerelease: bool, out: &mut Vec<Comparator>) -> Option<()> {
    let Some(major) = p.major else {
        return Some(());
    };
    let Some(minor) = p.minor else {
        out.push(Comparator::cmp(
            Op::Ge,
            lower_bound(major, 0, 0, include_prerelease),
        ));
        out.push(Comparator::cmp(
            Op::Lt,
            Version::lowest_pre(inc(major)?, 0, 0),
        ));
        return Some(());
    };
    let Some(patch) = p.patch else {
        out.push(Comparator::cmp(
            Op::Ge,
            lower_bound(major, minor, 0, include_prerelease),
        ));
        out.push(Comparator::cmp(
            Op::Lt,
            Version::lowest_pre(major, inc(minor)?, 0),
        ));
        return Some(());
    };
    out.push(Comparator::cmp(
        Op::Ge,
        Version::new(major, minor, patch, p.pre.clone()),
    ));
    out.push(Comparator::cmp(
        Op::Lt,
        Version::lowest_pre(major, inc(minor)?, 0),
    ));
    Some(())
}

/// Mirrors `replaceXRange` and `replaceStars`.
fn xrange(
    op: &str,
    p: &Partial,
    include_prerelease: bool,
    out: &mut Vec<Comparator>,
) -> Option<()> {
    let any_x = p.patch.is_none();
    let op = if op == "=" && any_x { "" } else { op };
    let Some(major) = p.major else {
        if op == ">" || op == "<" {
            out.push(Comparator::cmp(Op::Lt, Version::lowest_pre(0, 0, 0)));
        }
        return Some(());
    };
    if !any_x {
        let op = match op {
            "" | "=" => Op::Eq,
            "<" => Op::Lt,
            "<=" => Op::Le,
            ">" => Op::Gt,
            ">=" => Op::Ge,
            _ => return None,
        };
        let version = Version::new(major, p.minor?, p.patch?, p.pre.clone());
        out.push(Comparator::cmp(op, version));
        return Some(());
    }
    if !op.is_empty() {
        let (mut maj, mut min) = (major, p.minor.unwrap_or(0));
        let xm = p.minor.is_none();
        let op = match op {
            ">" => {
                if xm {
                    maj = inc(maj)?;
                    min = 0;
                } else {
                    min = inc(min)?;
                }
                Op::Ge
            }
            "<=" => {
                if xm {
                    maj = inc(maj)?;
                } else {
                    min = inc(min)?;
                }
                Op::Lt
            }
            "<" => Op::Lt,
            ">=" => Op::Ge,
            _ => return None,
        };
        let version = if op == Op::Lt || include_prerelease {
            Version::lowest_pre(maj, min, 0)
        } else {
            Version::new(maj, min, 0, Vec::new())
        };
        out.push(Comparator::cmp(op, version));
        return Some(());
    }
    match p.minor {
        None => {
            out.push(Comparator::cmp(
                Op::Ge,
                lower_bound(major, 0, 0, include_prerelease),
            ));
            out.push(Comparator::cmp(
                Op::Lt,
                Version::lowest_pre(inc(major)?, 0, 0),
            ));
        }
        Some(minor) => {
            out.push(Comparator::cmp(
                Op::Ge,
                lower_bound(major, minor, 0, include_prerelease),
            ));
            out.push(Comparator::cmp(
                Op::Lt,
                Version::lowest_pre(major, inc(minor)?, 0),
            ));
        }
    }
    Some(())
}

/// Mirrors `hyphenReplace`.
fn hyphen(
    from: &Partial,
    to: &Partial,
    include_prerelease: bool,
    out: &mut Vec<Comparator>,
) -> Option<()> {
    match (from.major, from.minor, from.patch) {
        (None, _, _) => {}
        (Some(major), None, _) => {
            out.push(Comparator::cmp(
                Op::Ge,
                lower_bound(major, 0, 0, include_prerelease),
            ));
        }
        (Some(major), Some(minor), None) => {
            out.push(Comparator::cmp(
                Op::Ge,
                lower_bound(major, minor, 0, include_prerelease),
            ));
        }
        (Some(major), Some(minor), Some(patch)) => {
            let ver = if !from.pre.is_empty() {
                Version::new(major, minor, patch, from.pre.clone())
            } else {
                lower_bound(major, minor, patch, include_prerelease)
            };
            out.push(Comparator::cmp(Op::Ge, ver));
        }
    }
    match (to.major, to.minor, to.patch) {
        (None, _, _) => {}
        (Some(major), None, _) => {
            out.push(Comparator::cmp(
                Op::Lt,
                Version::lowest_pre(inc(major)?, 0, 0),
            ));
        }
        (Some(major), Some(minor), None) => {
            out.push(Comparator::cmp(
                Op::Lt,
                Version::lowest_pre(major, inc(minor)?, 0),
            ));
        }
        (Some(major), Some(minor), Some(patch)) => {
            if !to.pre.is_empty() {
                out.push(Comparator::cmp(
                    Op::Le,
                    Version::new(major, minor, patch, to.pre.clone()),
                ));
            } else if include_prerelease {
                out.push(Comparator::cmp(
                    Op::Lt,
                    Version::lowest_pre(major, minor, inc(patch)?),
                ));
            } else {
                out.push(Comparator::cmp(
                    Op::Le,
                    Version::new(major, minor, patch, Vec::new()),
                ));
            }
        }
    }
    Some(())
}

/// A possibly partial version: `None` components are wildcards (`x`, `X`, `*`) or missing.
#[derive(Debug)]
struct Partial {
    major: Option<u64>,
    minor: Option<u64>,
    patch: Option<u64>,
    pre: Vec<Identifier>,
}

/// Parses `XR(.XR(.XR(-PRE)?(+BUILD)?)?)?` (`XRANGEPLAIN` without the `v`/`=` prefix). Rejects
/// a number after a wildcard (`invalidXRangeOrder`) and prerelease or build tags on a wildcard.
fn parse_partial(s: &str) -> Option<Partial> {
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

/// `NUMERICIDENTIFIER` (`0|[1-9]\d*`) up to `MAX_SAFE_INTEGER`.
fn parse_numeric(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0'))
    {
        return None;
    }
    s.parse::<u64>().ok().filter(|n| *n <= MAX_SAFE_INTEGER)
}

/// `PRERELEASEIDENTIFIER`: a numeric identifier without leading zeros, or an alphanumeric one.
fn parse_pre_identifier(s: &str) -> Option<Identifier> {
    if !is_identifier(s, |c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    if s.bytes().all(|b| b.is_ascii_digit()) {
        // `semver.js` keeps numbers at or above `MAX_SAFE_INTEGER` as strings but compares them
        // numerically anyway; stay out of that corner.
        return parse_numeric(s)
            .filter(|n| *n < MAX_SAFE_INTEGER)
            .map(Identifier::Numeric);
    }
    Some(Identifier::Alpha(s.to_owned()))
}

fn is_identifier(s: &str, allowed: impl Fn(char) -> bool) -> bool {
    !s.is_empty() && s.len() <= MAX_IDENTIFIER_LENGTH && s.chars().all(allowed)
}

/// JavaScript's `\s` restricted to ASCII (non-ASCII input is rejected before this is used).
fn is_js_whitespace(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\u{0b}' | '\u{0c}' | '\r')
}

fn trim_js_whitespace(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn satisfies(version: &str, range: &str) -> bool {
        let v = Version::parse(version).unwrap();
        Range::parse(range).unwrap().test(&v)
    }

    fn intersects(a: &str, b: &str) -> bool {
        Range::parse(a)
            .unwrap()
            .intersects(&Range::parse(b).unwrap())
    }

    /// Expected values from npm's bundled `semver@7.8.5`
    /// (`semver.satisfies(v, r, true)`), checked with `node -e`.
    #[test]
    fn satisfies_matches_node_semver() {
        let cases: &[(&str, &str, bool)] = &[
            ("1.2.3", "^1.2.3", true),
            ("2.0.0", "^1.2.3", false),
            ("0.2.5", "^0.2.3", true),
            ("0.3.0", "^0.2.3", false),
            ("0.0.4", "^0.0.3", false),
            ("1.9.9", "^1.x", true),
            ("0.9.0", "^0.x", true),
            ("1.2.9", "~1.2.3", true),
            ("1.3.0", "~1.2.3", false),
            ("1.9.0", "~1", true),
            ("1.2.5", "~>1.2", true),
            ("1.2.3", "1.2.3", true),
            ("1.2.3", "=1.2.3", true),
            ("1.2.3", "v1.2.3", true),
            ("1.2.4", "1.2.3", false),
            ("1.5.0", "1.x", true),
            ("2.0.0", "1", false),
            ("1.2.0", "1.2", true),
            ("5.0.4", ">=4.8.4 <6.0.0", true),
            ("6.0.0", ">=4.8.4 <6.0.0", false),
            ("5.0.4", ">= 4.8.4 < 6", true),
            ("2.0.0", ">1", true),
            ("1.9.9", ">1", false),
            ("1.3.0", ">1.2", true),
            ("1.2.9", "<=1.2", true),
            ("1.3.0", "<=1.2", false),
            ("0.9.0", "<1", true),
            ("1.0.0", "<1", false),
            ("2.3.4", "1.2.3 - 2.3.4", true),
            ("2.3.5", "1.2.3 - 2.3.4", false),
            ("2.9.0", "1.2 - 2", true),
            ("3.0.0", "1.2 - 2", false),
            ("1.0.0", "1 || 2", true),
            ("3.0.0", "1 || 2", false),
            ("3.0.0", "1||2||3", true),
            ("9.9.9", "*", true),
            ("9.9.9", "", true),
            ("9.9.9", "x", true),
            ("9.9.9", ">=0.0.0", true),
            ("1.0.0-beta", "*", false),
            ("1.0.0-beta", "", false),
            ("1.0.0-beta", ">=0.0.0", false),
            ("1.0.0-beta.2", "^1.0.0-beta.1", true),
            ("1.0.1-beta.2", "^1.0.0-beta.1", false),
            ("1.0.0", "^1.0.0-beta.1", true),
            ("1.0.0-beta.10", ">1.0.0-beta.9", true),
            ("1.0.0-alpha", ">1.0.0-beta", false),
            ("1.0.0-1", "1.0.0-alpha - 1.0.0", false),
            ("1.0.0-alpha.1", "1.0.0-alpha - 1.0.0", true),
            ("1.2.3", "1.2.3+build", true),
            ("1.2.3+build.5", "1.2.3", true),
            ("0.0.1", "^0.0.0", false),
            ("0.0.0", "^0.0.0", true),
            ("1.0.0", "<x", false),
            ("1.0.0", ">*", false),
            ("1.0.0", "<0.0.0-0 || 1", true),
        ];
        for &(version, range, expected) in cases {
            assert_eq!(
                satisfies(version, range),
                expected,
                "satisfies({version:?}, {range:?})"
            );
        }
    }

    /// Expected values from npm's bundled `semver@7.8.5`
    /// (`semver.satisfies(v, r, { includePrerelease: true })`), checked with `node -e`.
    #[test]
    fn satisfies_include_prerelease_matches_node_semver() {
        let cases: &[(&str, &str, bool)] = &[
            ("1.0.0-beta.1", "*", true),
            ("1.0.0-beta.1", "", true),
            ("1.0.0-beta.1", "x", true),
            ("1.0.0-beta.1", ">=0.0.0", true),
            ("0.0.0-alpha.1", ">=0.0.0", false),
            ("0.0.0-alpha.1", ">=0.0.0-0", true),
            ("0.0.0-alpha.1", "*", true),
            ("1.0.0-alpha.1", "^1", true),
            ("1.0.0-alpha.1", "^1.0", true),
            ("1.0.0-alpha.1", "^1.0.0", false),
            ("1.0.1-alpha.1", "^1.0.0", true),
            ("2.0.0-alpha.1", "^1.0.0", false),
            ("1.2.0-alpha.1", "~1.2", true),
            ("1.2.0-alpha.1", "~1.2.0", false),
            ("1.2.1-alpha.1", "~1.2.0", true),
            ("1.3.0-alpha.1", "~1.2.0", false),
            ("2.0.0-alpha.1", ">1", true),
            ("1.9.9-alpha.1", ">1", false),
            ("1.0.0-alpha.1", ">=1", true),
            ("1.0.0-alpha.1", ">=1.0.0", false),
            ("1.0.0-alpha.1", "1.x", true),
            ("2.0.0-alpha.1", "1.x", false),
            ("1.2.0-alpha.1", "1.2.x", true),
            ("1.3.0-alpha.1", "1.2.x", false),
            ("1.2.3-alpha.1", "1.2.3 - 2.3.4", true),
            ("2.3.4-alpha.1", "1.2.3 - 2.3.4", true),
            ("2.3.5-alpha.1", "1.2.3 - 2.3.4", false),
            ("2.3.4", "1.2.3 - 2.3.4", true),
            ("2.3.5", "1.2.3 - 2.3.4", false),
            ("1.2.3-alpha.1", "1.2.3-beta - 2.3.4", false),
            ("1.2.3-rc.1", "1.2.3-beta - 2.3.4", true),
            ("24.18.0-nightly20260101", ">=24.18.0", false),
            ("24.18.1-nightly20260101", ">=24.18.0", true),
            ("26.14.0-rc.1", ">=24.18.0", true),
            ("12.0.0-alpha.0", ">=11.18.0", true),
            ("12.0.0-alpha.0", ">=12.0.0", false),
            ("12.0.0-alpha.0", ">=12", true),
            ("22.0.0", ">=v12.22.7", true),
            ("12.22.6", ">=v12.22.7", false),
            ("1.2.8000", "1.2.8000 || >= 1.4.16", true),
        ];
        for &(version, range, expected) in cases {
            let v = Version::parse(version).unwrap();
            let actual = Range::parse_include_prerelease(range).unwrap().test(&v);
            assert_eq!(
                actual, expected,
                "satisfies({version:?}, {range:?}, includePrerelease=true)"
            );
        }

        // Portable check returns `None` when `semver@7.6.x` and `semver@7.7+` disagree on a
        // partial tilde lower bound for a prerelease version, and `Some` otherwise.
        assert_eq!(
            Range::satisfies_include_prerelease_portable(
                &Version::parse("11.0.0-pre.0").unwrap(),
                "~11.0",
            ),
            None
        );
        assert_eq!(
            Range::satisfies_include_prerelease_portable(
                &Version::parse("11.0.0-pre.0").unwrap(),
                "~11",
            ),
            None
        );
        assert_eq!(
            Range::satisfies_include_prerelease_portable(
                &Version::parse("11.0.0").unwrap(),
                "~11.0",
            ),
            Some(true)
        );
        assert_eq!(
            Range::satisfies_include_prerelease_portable(
                &Version::parse("11.0.1-pre.0").unwrap(),
                "~11.0",
            ),
            Some(true)
        );
        assert_eq!(
            Range::satisfies_include_prerelease_portable(
                &Version::parse("10.9.9-pre.0").unwrap(),
                "~11.0",
            ),
            Some(false)
        );
    }

    /// Expected values from npm's bundled `semver@7.8.5` (`semver.intersects(a, b)`).
    #[test]
    fn intersects_matches_node_semver() {
        let cases: &[(&str, &str, bool)] = &[
            ("*", "^1.0.0", true),
            ("^1.0.0", "*", true),
            ("^1.0.0", "^2.0.0", false),
            ("^1.0.0", ">=1.5.0", true),
            ("1.2.3", "^1.0.0", true),
            ("^1.0.0", "1.2.3", true),
            ("1.2.3", "^2.0.0", false),
            ("<2", ">=2", false),
            ("<=2.0.0", ">=2.0.0", true),
            ("<2.0.0", "<1.0.0", true),
            (">1.0.0", ">3.0.0", true),
            ("1.x", "1.5 - 2", true),
            ("^8.0.0", "8.23.0", true),
            ("^8.0.0", "9.0.0", false),
            ("1.0.0-beta", "*", false),
            ("*", "1.0.0-beta", true),
            ("1.0.0-beta", "^1.0.0-alpha", false),
            ("1.0.0-beta", ">=1.0.0-alpha", true),
            (">=1 <2", ">=3 || >=1.5 <1.6", true),
            (">=1 <2", ">=3 || 0.x", false),
            (">2 <1", "*", false),
            ("<0.0.0-0", "*", true),
            ("<0.0.0-0", "1.0.0", false),
            ("<0.0.0-0 || 1", "1.0.0", true),
        ];
        for &(a, b, expected) in cases {
            assert_eq!(intersects(a, b), expected, "intersects({a:?}, {b:?})");
        }
    }

    #[test]
    fn rejects_syntax_outside_the_supported_subset() {
        for range in [
            "latest",
            "01.2.3",
            "1.2.3beta",
            "1.x.3",
            "x.1",
            "1.2.x-beta",
            "1.2+build",
            "vv1",
            "=v=1",
            "~ >1",
            "> =1",
            "1 - 2 - 3",
            "1 -",
            ">=1 - 2",
            "1 | 2",
            "^1.2.3\u{a0}",
            "file:../foo",
            "npm:foo@1",
            "1.2.3-01",
            "9007199254740992",
        ] {
            assert_eq!(Range::parse(range), None, "{range:?}");
        }
        for version in ["1.2", "01.2.3", "1.2.3-", "1.x.3", "latest", "1.2.3-01"] {
            assert_eq!(Version::parse(version), None, "{version:?}");
        }
        // `SemVer` trims surrounding whitespace and ignores build metadata.
        assert_eq!(
            Version::parse(" v1.2.3+b ").map(|v| v.format()),
            Some("1.2.3".into())
        );
    }
}
