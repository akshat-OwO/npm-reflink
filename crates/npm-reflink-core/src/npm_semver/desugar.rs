use super::*;

pub(super) fn parse_comparator_set(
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
        let from = parse_partial(strip_v(tokens[0]))?;
        let to = parse_partial(strip_v(tokens[2]))?;
        hyphen(&from, &to, include_prerelease, &mut comparators)?;
    } else {
        let mut i = 0;
        while i < tokens.len() {
            let mut token = tokens[i].to_owned();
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
