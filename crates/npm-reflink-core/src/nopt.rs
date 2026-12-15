//! How npm reads its command line, ported from `nopt` (`nopt-lib.js` `parse` and `resolveShort`,
//! nopt 8.1.0 in npm 10.9 and 9.0.0 in npm 11 and 12, which read arguments the same way) with the
//! config types and shorthands from `@npmcli/config` (`definitions/index.js`).
//!
//! Only `plan --all-reasons` uses this, after an unsupported flag: to find the command npm would
//! run, and to read the arguments after it. A real install stops at the first reason and never
//! gets here.

mod tables;

use std::collections::VecDeque;

/// A config key's type as `nopt` `parse` reads it.
#[derive(Debug, Clone, Copy)]
pub(crate) enum NoptType {
    /// `Boolean`: takes a following `true` or `false`.
    Bool,
    /// `String`: takes the next argument unless it looks like a flag (`-x`, `--x`) or is `--`.
    Str,
    /// Any other single type (`path`, `url`, `Number`, `Date`, `semver`, `Umask`): takes the next
    /// argument unless it is `--`.
    Value,
    /// A list of two or more types.
    List(&'static NoptList),
}

/// The parts of a type list that `nopt` `parse` looks at.
#[derive(Debug)]
pub(crate) struct NoptList {
    pub(crate) boolean: bool,
    pub(crate) string: bool,
    pub(crate) number: bool,
    pub(crate) null: bool,
    /// String literals, sorted.
    pub(crate) literals: &'static [&'static str],
}

/// The keys and shorthands of one npm release from [`tables`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct NoptTables {
    mask: u8,
}

impl NoptTables {
    /// The tables for npm `major`. A major older than the oldest table uses the oldest, and a newer
    /// or unknown one uses the newest.
    pub(crate) fn for_npm_major(major: Option<u32>) -> Self {
        let versions = tables::NPM_VERSIONS;
        let index = match major {
            Some(major) => versions.iter().position(|&(m, _)| m == major).unwrap_or(
                if versions.first().is_some_and(|&(m, _)| major < m) {
                    0
                } else {
                    versions.len().saturating_sub(1)
                },
            ),
            None => versions.len().saturating_sub(1),
        };
        Self { mask: 1 << index }
    }

    fn keys(self) -> impl Iterator<Item = (&'static str, NoptType)> {
        tables::KEYS
            .iter()
            .filter(move |&&(_, _, mask)| mask & self.mask != 0)
            .map(|&(key, ty, _)| (key, ty))
    }

    fn key_type(self, key: &str) -> Option<NoptType> {
        self.keys().find(|&(k, _)| k == key).map(|(_, ty)| ty)
    }

    /// Whether `key` is defined in the selected npm release table.
    pub(crate) fn contains_key(self, key: &str) -> bool {
        let start = tables::KEYS.partition_point(|&(k, _, _)| k < key);
        tables::KEYS[start..]
            .iter()
            .take_while(|&&(k, _, _)| k == key)
            .any(|&(_, _, mask)| mask & self.mask != 0)
    }

    /// Whether `key` is defined across every npm major in [`tables::NPM_VERSIONS`].
    pub(crate) fn is_common_key(key: &str) -> bool {
        let all_versions = (1u8 << tables::NPM_VERSIONS.len()) - 1;
        let start = tables::KEYS.partition_point(|&(k, _, _)| k < key);
        let combined = tables::KEYS[start..]
            .iter()
            .take_while(|&&(k, _, _)| k == key)
            .fold(0u8, |acc, &(_, _, mask)| acc | mask);
        combined == all_versions
    }

    fn shorthands(self) -> impl Iterator<Item = (&'static str, &'static [&'static str])> {
        tables::SHORTHANDS
            .iter()
            .filter(move |&&(_, _, mask)| mask & self.mask != 0)
            .map(|&(name, expansion, _)| (name, expansion))
    }

    fn shorthand(self, name: &str) -> Option<&'static [&'static str]> {
        self.shorthands()
            .find(|&(n, _)| n == name)
            .map(|(_, expansion)| expansion)
    }

    /// `abbrev(Object.keys(types))[arg]`: the key itself, or the one key `arg` is a prefix of.
    fn key_abbrev(self, arg: &str) -> Option<&'static str> {
        unique_prefix(self.keys().map(|(k, _)| k), arg)
    }

    /// `abbrev(Object.keys(shorthands))[arg]`.
    fn shorthand_abbrev(self, arg: &str) -> Option<&'static str> {
        unique_prefix(self.shorthands().map(|(n, _)| n), arg)
    }

    /// `resolveShort`: what an option argument expands to, if it is a shorthand.
    fn resolve_short(self, arg: &str) -> Option<Vec<&'static str>> {
        let arg = arg.trim_start_matches('-');
        // An exact key is not a shorthand.
        if self.key_abbrev(arg) == Some(arg) {
            return None;
        }
        if let Some(expansion) = self.shorthand(arg) {
            return Some(expansion.to_vec());
        }
        // Single-character shorthands glommed together, such as `-gp`.
        let mut glommed = Vec::new();
        for c in arg.chars() {
            let mut buf = [0u8; 4];
            match self.shorthand(c.encode_utf8(&mut buf)) {
                Some(expansion) => glommed.extend_from_slice(expansion),
                None => {
                    glommed.clear();
                    break;
                }
            }
        }
        if !glommed.is_empty() || arg.is_empty() {
            return Some(glommed);
        }
        // An abbreviation of a key wins over an abbreviation of a shorthand.
        if self.key_abbrev(arg).is_some() {
            return None;
        }
        let name = self.shorthand_abbrev(arg)?;
        self.shorthand(name).map(<[&str]>::to_vec)
    }
}

/// `abbrev(words)[arg]`: `arg` when it is one of `words`, else the single word it is a prefix of.
/// `words` must be sorted, so a word comes before the words it is a prefix of.
fn unique_prefix(words: impl Iterator<Item = &'static str>, arg: &str) -> Option<&'static str> {
    if arg.is_empty() {
        return None;
    }
    let mut matches = words.filter(|w| w.starts_with(arg));
    let first = matches.next()?;
    (first == arg || matches.next().is_none()).then_some(first)
}

/// One argument as `nopt` sees it, with the index of the original argument it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Token {
    pub(crate) text: String,
    pub(crate) origin: usize,
}

/// What [`Scanner::next_item`] read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Item {
    /// An option from argument `origin`. `value` is the argument it took as its value, if any.
    Option { origin: usize, value: Option<Token> },
    /// `--` (or more dashes) from argument `origin`: every argument after it is positional.
    EndOfOptions { origin: usize },
    /// A positional argument.
    Positional(Token),
}

/// Reads arguments one item at a time the way `nopt` `parse` does.
pub(crate) struct Scanner {
    tables: NoptTables,
    queue: VecDeque<Token>,
}

impl Scanner {
    pub(crate) fn new(tables: NoptTables, args: &[String]) -> Self {
        let queue = args
            .iter()
            .enumerate()
            .map(|(origin, text)| Token {
                text: text.clone(),
                origin,
            })
            .collect();
        Self { tables, queue }
    }

    /// The arguments not read yet, including any left from an expanded shorthand.
    pub(crate) fn into_rest(self) -> Vec<String> {
        self.queue.into_iter().map(|t| t.text).collect()
    }

    pub(crate) fn next_item(&mut self) -> Option<Item> {
        // npm's shorthands expand to exact keys, so they never expand again; the budget only keeps
        // a malformed table from looping.
        let mut expansions = 0u32;
        loop {
            let token = self.queue.pop_front()?;
            if is_all_dashes(&token.text) {
                return Some(Item::EndOfOptions {
                    origin: token.origin,
                });
            }
            if !token.text.starts_with('-') || token.text.len() < 2 {
                return Some(Item::Positional(token));
            }
            let origin = token.origin;
            let mut key = token.text;
            let mut had_eq = false;
            if let Some(at) = key.find('=') {
                let value = key.get(at + 1..).unwrap_or_default().to_owned();
                key.truncate(at);
                self.queue.push_front(Token {
                    text: value,
                    origin,
                });
                had_eq = true;
            }

            if expansions < 16
                && let Some(expansion) = self.tables.resolve_short(&key)
            {
                expansions += 1;
                let same = expansion.first() == Some(&key.as_str());
                let skip = usize::from(same);
                for text in expansion.iter().skip(skip).rev() {
                    self.queue.push_front(Token {
                        text: (*text).to_owned(),
                        origin,
                    });
                }
                if !same {
                    // Read the expansion as if it had been typed.
                    continue;
                }
            }

            return Some(self.read_option(&key, origin, had_eq));
        }
    }

    /// The rest of `parse` for one option, after shorthand expansion.
    fn read_option(&mut self, key: &str, origin: usize, had_eq: bool) -> Item {
        let mut name = key.trim_start_matches('-');
        let mut no: Option<bool> = None;
        while let Some(prefix) = name.get(..3)
            && prefix.eq_ignore_ascii_case("no-")
        {
            no = Some(!no.unwrap_or(false));
            name = name.get(3..).unwrap_or_default();
        }
        let name = match self.tables.key_abbrev(name) {
            Some(full) => full,
            None => name,
        };
        let ty = self.tables.key_type(name);
        let list = match ty {
            Some(NoptType::List(list)) => Some(list),
            _ => None,
        };

        let la = self.queue.front().map(|t| t.text.as_str());
        let is_bool = no.is_some()
            || matches!(ty, Some(NoptType::Bool))
            || list.is_some_and(|l| l.boolean)
            || (ty.is_none() && !had_eq)
            || (la == Some("false") && list.is_some_and(|l| l.null));

        let take = if is_bool {
            match la {
                Some("true" | "false") => true,
                Some(la) => list.is_some_and(|l| {
                    !la.is_empty()
                        && (l.literals.contains(&la)
                            || (la == "null" && l.null)
                            || (l.number && !dashes_then_other(la, 2) && js_is_numeric(la))
                            || (l.string && !dashes_then_other_exact(la, 1)))
                }),
                None => false,
            }
        } else {
            la.is_some_and(|la| {
                let flag_like = matches!(ty, Some(NoptType::Str))
                    && (dashes_then_other_exact(la, 1) || dashes_then_other_exact(la, 2));
                !flag_like && !is_all_dashes(la)
            })
        };
        let value = if take { self.queue.pop_front() } else { None };
        Item::Option { origin, value }
    }
}

/// `/^-{2,}$/`.
fn is_all_dashes(s: &str) -> bool {
    s.len() >= 2 && s.bytes().all(|b| b == b'-')
}

/// `/^-{n,}[^-]/`.
fn dashes_then_other(s: &str, n: usize) -> bool {
    let dashes = s.bytes().take_while(|&b| b == b'-').count();
    dashes >= n && dashes < s.len()
}

/// `/^-{n}[^-]/`: exactly `n` dashes, then something else.
fn dashes_then_other_exact(s: &str, n: usize) -> bool {
    s.bytes().take_while(|&b| b == b'-').count() == n && s.len() > n
}

/// `!isNaN(s)` for a string: whether JavaScript's `Number(s)` is a number.
fn js_is_numeric(s: &str) -> bool {
    // `StrWhiteSpaceChar`: WhiteSpace and LineTerminator.
    let is_js_space = |c: char| {
        matches!(
            c,
            '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
                ..='\u{200a}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202f}'
                    | '\u{205f}'
                    | '\u{3000}'
                    | '\u{feff}'
        )
    };
    let s = s.trim_matches(is_js_space);
    if s.is_empty() {
        return true;
    }
    let radix = |prefix: [char; 2], digits: fn(&char) -> bool| {
        let mut chars = s.chars();
        let p0 = chars.next();
        let p1 = chars.next();
        p0 == Some(prefix[0]) && p1.is_some_and(|c| c.eq_ignore_ascii_case(&prefix[1])) && {
            let rest = chars.as_str();
            !rest.is_empty() && rest.chars().all(|c| digits(&c))
        }
    };
    if radix(['0', 'x'], char::is_ascii_hexdigit)
        || radix(['0', 'o'], |c| ('0'..='7').contains(c))
        || radix(['0', 'b'], |c| matches!(c, '0' | '1'))
    {
        return true;
    }
    let unsigned = s.strip_prefix(['+', '-']).unwrap_or(s);
    if unsigned == "Infinity" {
        return true;
    }
    // StrUnsignedDecimalLiteral: digits [. digits] [exponent], or . digits [exponent].
    let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
        Some(at) => (
            unsigned.get(..at).unwrap_or_default(),
            Some(unsigned.get(at + 1..).unwrap_or_default()),
        ),
        None => (unsigned, None),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all_digits = |p: &str| p.bytes().all(|b| b.is_ascii_digit());
    let mantissa_ok = all_digits(int) && all_digits(frac) && !(int.is_empty() && frac.is_empty());
    let exponent_ok = exponent.is_none_or(|e| {
        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
        !e.is_empty() && all_digits(e)
    });
    mantissa_ok && exponent_ok
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(major: u32, args: &[&str]) -> (Vec<Item>, Vec<String>) {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        let mut scanner = Scanner::new(NoptTables::for_npm_major(Some(major)), &args);
        let mut items = Vec::new();
        while let Some(item) = scanner.next_item() {
            let stop = matches!(item, Item::EndOfOptions { .. });
            items.push(item);
            if stop {
                break;
            }
        }
        (items, scanner.into_rest())
    }

    fn positionals(major: u32, args: &[&str]) -> Vec<String> {
        let (items, rest) = scan(major, args);
        let mut out: Vec<String> = items
            .into_iter()
            .filter_map(|i| match i {
                Item::Positional(t) => Some(t.text),
                _ => None,
            })
            .collect();
        out.extend(rest);
        out
    }

    #[test]
    fn tables_are_sorted_and_select_by_major() {
        assert!(tables::KEYS.windows(2).all(|w| w[0].0 <= w[1].0));
        assert!(tables::SHORTHANDS.windows(2).all(|w| w[0].0 <= w[1].0));
        let all_majors = (1u8 << tables::NPM_VERSIONS.len()) - 1;
        assert!(
            tables::KEYS
                .iter()
                .all(|k| k.2 != 0 && k.2 & !all_majors == 0)
        );
        // `strict-allow-scripts` arrived in npm 11.
        assert!(
            NoptTables::for_npm_major(Some(10))
                .key_type("strict-allow-scripts")
                .is_none()
        );
        assert!(
            NoptTables::for_npm_major(Some(11))
                .key_type("strict-allow-scripts")
                .is_some()
        );
        assert_eq!(NoptTables::for_npm_major(Some(9)).mask, 1);
        assert_eq!(
            NoptTables::for_npm_major(None).mask,
            NoptTables::for_npm_major(Some(99)).mask
        );
    }

    #[test]
    fn resolves_shorthands_globs_and_abbreviations_like_nopt() {
        let t = NoptTables::for_npm_major(Some(11));
        assert_eq!(t.resolve_short("--registry"), None);
        assert_eq!(t.resolve_short("--reg"), Some(vec!["--registry"]));
        assert_eq!(t.resolve_short("-g"), Some(vec!["--global"]));
        assert_eq!(t.resolve_short("-s"), Some(vec!["--loglevel", "silent"]));
        assert_eq!(t.resolve_short("-gC"), Some(vec!["--global", "--prefix"]));
        // `cach` is ambiguous between `cache`, `cache-max` and `cache-min`, and every letter is a
        // single-character shorthand, so nopt globs it.
        assert_eq!(
            t.resolve_short("--cach"),
            Some(vec!["--call", "--all", "--call", "--usage"])
        );
        // An abbreviation of a key is not a shorthand.
        assert_eq!(t.resolve_short("--regis"), None);
        assert_eq!(t.key_abbrev("regis"), Some("registry"));
        assert_eq!(t.key_abbrev("cache"), Some("cache"));
        assert_eq!(t.key_abbrev("cach"), None);
        // An abbreviation of a shorthand.
        assert_eq!(t.resolve_short("--porc"), Some(vec!["--parseable"]));
    }

    #[test]
    fn reads_values_the_way_nopt_does() {
        assert_eq!(
            positionals(11, &["--reg", "https://r.example", "ci"]),
            ["ci"]
        );
        assert_eq!(positionals(11, &["--cache", "install", "ci"]), ["ci"]);
        // A non-String value type takes even a flag-like argument.
        assert_eq!(positionals(11, &["--cache", "-g", "ci"]), ["ci"]);
        // A String type does not.
        assert_eq!(positionals(11, &["-m", "-g", "ci"]), ["ci"]);
        assert_eq!(positionals(11, &["-m", "install", "ci"]), ["ci"]);
        assert_eq!(positionals(11, &["--json", "ls"]), ["ls"]);
        assert_eq!(positionals(11, &["--json", "true", "ci"]), ["ci"]);
        assert_eq!(positionals(11, &["--global=ci"]), ["ci"]);
        assert_eq!(positionals(11, &["--color", "always", "ci"]), ["ci"]);
        assert_eq!(positionals(11, &["--cach", "/x", "ci"]), ["/x", "ci"]);
        // `--no-` makes any key boolean.
        assert_eq!(positionals(11, &["--no-cache", "/x", "ci"]), ["/x", "ci"]);
        assert_eq!(positionals(11, &["--no-registry", "true", "ci"]), ["ci"]);
        // ... but a list type still takes its literals, numbers or strings.
        assert_eq!(positionals(11, &["--no-loglevel", "warn", "ci"]), ["ci"]);
        assert_eq!(positionals(11, &["--no-depth", "3", "ci"]), ["ci"]);
        assert_eq!(positionals(11, &["--no-browser", "firefox", "ci"]), ["ci"]);
        // Unknown keys are boolean, unless given `=`.
        assert_eq!(positionals(11, &["--frobnicate", "x", "ci"]), ["x", "ci"]);
        assert_eq!(positionals(11, &["--frobnicate=x", "ci"]), ["ci"]);
        // `--` is not taken as a value.
        assert_eq!(positionals(11, &["--cache", "--", "ci"]), ["ci"]);
    }

    #[test]
    fn end_of_options_leaves_the_rest_unread() {
        let (items, rest) = scan(11, &["--json", "--", "ci", "--global"]);
        assert_eq!(
            items,
            [
                Item::Option {
                    origin: 0,
                    value: None
                },
                Item::EndOfOptions { origin: 1 }
            ]
        );
        assert_eq!(rest, ["ci", "--global"]);
    }

    #[test]
    fn js_number_coercion() {
        for yes in [
            "",
            " ",
            "3",
            "-3",
            "+3.5",
            ".5",
            "5.",
            "1e3",
            "1E-3",
            "0x1F",
            "0b10",
            "0o7",
            "Infinity",
            "-Infinity",
            " 4 ",
        ] {
            assert!(js_is_numeric(yes), "{yes:?}");
        }
        for no in [
            "x", ".", "e3", "1e", "0x", "-0x1", "inf", "NaN", "1_000", "--3",
        ] {
            assert!(!js_is_numeric(no), "{no:?}");
        }
    }
}
