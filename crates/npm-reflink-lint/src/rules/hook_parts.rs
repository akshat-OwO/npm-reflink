use std::collections::{BTreeMap, BTreeSet};

use super::hook::{HookTree, fragment_path};
use crate::{
    Rule, Violation,
    lex::{Kind, Lang, Token, lex},
};

const ONLY_IN_FIRST_PART: [&str; 3] = ["exports", "__dirname", "__filename"];
const LOADER_CALL: [&str; 4] = ["laterPart", "(", ")", "."];

struct Fragment<'a> {
    name: &'a str,
    src: &'a str,
    tokens: Vec<Token>,
}

impl<'a> Fragment<'a> {
    fn new(tree: &'a HookTree, name: &'a str) -> Option<Self> {
        let src = tree.fragments.get(name)?;
        let mut tokens = lex(Lang::Js, src).ok()?;
        tokens.retain(|token| !token.kind.is_comment());
        Some(Fragment { name, src, tokens })
    }

    fn text(&self, at: usize) -> &'a str {
        self.tokens.get(at).map_or("", |token| token.text(self.src))
    }

    fn follows(&self, at: usize, before: &[&str]) -> bool {
        at.checked_sub(before.len())
            .is_some_and(|start| (start..at).map(|i| self.text(i)).eq(before.iter().copied()))
    }

    fn is_member(&self, at: usize) -> bool {
        self.follows(at, &["."]) && !self.follows(at, &[".", "."])
    }

    fn names(&self) -> impl Iterator<Item = (usize, &'a str)> {
        (0..self.tokens.len())
            .filter(|&at| self.tokens[at].kind == Kind::Ident)
            .map(|at| (at, self.text(at)))
    }

    fn violation(&self, at: usize, message: String) -> Violation {
        let line = self.tokens[at].line;
        Violation::new(Rule::HookParts, &fragment_path(self.name), line, message)
    }

    fn declared(&self, out: &mut Vec<Violation>) -> BTreeMap<&'a str, &'a str> {
        let mut declared = BTreeMap::new();
        let mut depth = 0_usize;
        for at in 0..self.tokens.len() {
            let text = self.text(at);
            match (self.tokens[at].kind, text) {
                (Kind::Punct, "(" | "[" | "{") => depth += 1,
                (Kind::Punct, ")" | "]" | "}") => depth = depth.saturating_sub(1),
                (Kind::Punct, ",") if depth == 0 => {
                    let message = "declare one top-level name per statement".to_owned();
                    out.push(self.violation(at, message));
                }
                (Kind::Ident, "function" | "class" | "const" | "let" | "var") if depth == 0 => {
                    let name = at + 1 + usize::from(self.text(at + 1) == "*");
                    if self.tokens.get(name).is_some_and(|t| t.kind == Kind::Ident) {
                        declared.insert(self.text(name), text);
                    } else {
                        let message =
                            "a top-level declaration must introduce one plain name".to_owned();
                        out.push(self.violation(at, message));
                    }
                }
                _ => {}
            }
        }
        declared
    }
}

pub(super) fn check(tree: &HookTree, out: &mut Vec<Violation>) {
    let Some((first, later)) = tree.order.as_deref().and_then(|o| o.split_once("\n\n")) else {
        return;
    };
    let [first, later] = [first, later].map(|part| -> Vec<Fragment<'_>> {
        part.lines()
            .filter_map(|name| Fragment::new(tree, name))
            .collect()
    });
    let mut declare = |part: &[Fragment<'_>]| -> Vec<(String, String)> {
        part.iter()
            .flat_map(|fragment| fragment.declared(out))
            .map(|(name, kind)| (name.to_owned(), kind.to_owned()))
            .collect()
    };
    let changing: BTreeSet<String> = declare(&first)
        .into_iter()
        .filter(|(_, kind)| kind == "let" || kind == "var")
        .map(|(name, _)| name)
        .collect();
    let declared_later = declare(&later);
    let offered: BTreeSet<&str> = declared_later
        .iter()
        .filter(|(_, kind)| kind != "let" && kind != "var")
        .map(|(name, _)| name.as_str())
        .collect();
    let in_later: BTreeSet<&str> = declared_later
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    for fragment in &first {
        for (at, name) in fragment.names() {
            if in_later.contains(name) && !fragment.is_member(at) {
                let message = format!("`{name}` is in the later part: use `laterPart().{name}`");
                out.push(fragment.violation(at, message));
            }
        }
    }
    for fragment in first.iter().chain(&later) {
        for (at, name) in fragment.names() {
            if fragment.follows(at, &LOADER_CALL) && !offered.contains(name) {
                let message = format!("the later part has no `{name}`");
                out.push(fragment.violation(at, message));
            }
        }
    }
    for fragment in &later {
        for (at, name) in fragment.names() {
            let unavailable = changing.contains(name) || ONLY_IN_FIRST_PART.contains(&name);
            if unavailable && !fragment.is_member(at) {
                let message = format!("`{name}` can't be used in the later part");
                out.push(fragment.violation(at, message));
            }
        }
    }
}
