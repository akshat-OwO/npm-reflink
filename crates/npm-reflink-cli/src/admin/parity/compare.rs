use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use serde_json::Value;

use super::tree::{Entry, HIDDEN_LOCKFILE, PROJECT_LOCKFILES, Tree};
use crate::admin::scratch::Exit;

const SHOWN_JSON: usize = 160;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Exit,
    ProjectLockfile,
    HiddenLockfile,
    BinLinks,
    NodeModules,
    ProjectFiles,
}

impl Kind {
    fn of(path: &Path) -> Self {
        let parts: Vec<_> = path.iter().collect();
        if path.ends_with(HIDDEN_LOCKFILE) {
            Self::HiddenLockfile
        } else if PROJECT_LOCKFILES.iter().any(|name| path == Path::new(name)) {
            Self::ProjectLockfile
        } else if parts.windows(2).any(|w| w == ["node_modules", ".bin"]) {
            Self::BinLinks
        } else if parts.iter().any(|part| *part == "node_modules") {
            Self::NodeModules
        } else {
            Self::ProjectFiles
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Exit => "exit-code",
            Self::ProjectLockfile => "package-lock",
            Self::HiddenLockfile => "hidden-lockfile",
            Self::BinLinks => "bin-links",
            Self::NodeModules => "node_modules",
            Self::ProjectFiles => "project-files",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Subject {
    Exit,
    Presence(PathBuf),
    Contents(PathBuf),
    Mode(PathBuf),
    JsonKey(PathBuf, String),
    JsonValue(PathBuf, String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    subject: Subject,
    pub kind: Kind,
    pub path: Option<PathBuf>,
    pub detail: String,
}

impl Difference {
    fn at(path: &Path, subject: Subject, detail: String) -> Self {
        Self {
            subject,
            kind: Kind::of(path),
            path: Some(path.to_path_buf()),
            detail,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Comparison {
    pub(super) differences: Vec<Difference>,
    pub(super) read_only_hardlinks: usize,
    pub(super) paths: usize,
}

impl Comparison {
    pub(super) fn discard_shared_with(&mut self, npm_against_itself: &Self) -> usize {
        let unstable: BTreeSet<&Subject> = npm_against_itself
            .differences
            .iter()
            .map(|difference| &difference.subject)
            .collect();
        let before = self.differences.len();
        self.differences
            .retain(|difference| !unstable.contains(&difference.subject));
        before - self.differences.len()
    }
}

pub(super) struct Install {
    pub(super) exit: Exit,
    pub(super) tree: Tree,
}

pub(super) fn compare(expected: &Install, actual: &Install) -> Comparison {
    let mut out = Comparison::default();
    if expected.exit != actual.exit {
        out.differences.push(Difference {
            subject: Subject::Exit,
            kind: Kind::Exit,
            path: None,
            detail: format!("npm: {}, npm-reflink: {}", expected.exit, actual.exit),
        });
    }
    let (npm, reflink) = (&expected.tree, &actual.tree);
    let paths: BTreeSet<&PathBuf> = npm.entries.keys().chain(reflink.entries.keys()).collect();
    out.paths = paths.len();
    for path in paths {
        match (npm.entries.get(path), reflink.entries.get(path)) {
            (Some(a), Some(b)) => compare_entries(path, a, b, (npm, reflink), &mut out),
            (a, b) => {
                let detail = match (a, b) {
                    (Some(a), _) => format!("only npm has it ({})", describe(a)),
                    (_, Some(b)) => format!("only npm-reflink has it ({})", describe(b)),
                    (None, None) => continue,
                };
                out.differences.push(presence_difference(path, detail));
            }
        }
    }
    out
}

fn compare_entries(path: &Path, a: &Entry, b: &Entry, trees: (&Tree, &Tree), out: &mut Comparison) {
    let (a_mode, b_mode) = match (a, b) {
        (Entry::Symlink { target: a }, Entry::Symlink { target: b }) => {
            if a != b {
                let (a, b) = (a.display(), b.display());
                let detail = format!("symlink target: npm {a}, npm-reflink {b}");
                out.differences.push(contents_difference(path, detail));
            }
            return;
        }
        (Entry::Dir { mode: a }, Entry::Dir { mode: b })
        | (Entry::Other { mode: a }, Entry::Other { mode: b }) => (*a, *b),
        (
            Entry::File {
                mode: a_mode,
                size: a_size,
                hash: a_hash,
                ..
            },
            Entry::File {
                mode: b_mode,
                size: b_size,
                hash: b_hash,
                links,
            },
        ) => {
            if (a_size, a_hash) != (b_size, b_hash) {
                let lockfiles = (trees.0.lockfiles.get(path), trees.1.lockfiles.get(path));
                if let (Some(a), Some(b)) = lockfiles {
                    out.differences.extend(lockfile_differences(path, a, b));
                } else {
                    let detail = if a_size == b_size {
                        format!("contents differ, {a_size} bytes in both")
                    } else {
                        format!("contents: npm {a_size} bytes, npm-reflink {b_size} bytes")
                    };
                    out.differences.push(contents_difference(path, detail));
                }
            }
            if a_mode != b_mode && *links > 1 && *b_mode == a_mode & !0o222 {
                out.read_only_hardlinks += 1;
                return;
            }
            (*a_mode, *b_mode)
        }
        (a, b) => {
            let detail = format!("npm: {}, npm-reflink: {}", describe(a), describe(b));
            out.differences.push(presence_difference(path, detail));
            return;
        }
    };
    if a_mode != b_mode {
        out.differences.push(Difference::at(
            path,
            Subject::Mode(path.to_path_buf()),
            format!("mode: npm {a_mode:04o}, npm-reflink {b_mode:04o}"),
        ));
    }
}

fn presence_difference(path: &Path, detail: String) -> Difference {
    Difference::at(path, Subject::Presence(path.to_path_buf()), detail)
}

fn contents_difference(path: &Path, detail: String) -> Difference {
    Difference::at(path, Subject::Contents(path.to_path_buf()), detail)
}

fn describe(entry: &Entry) -> String {
    match entry {
        Entry::Dir { .. } => "a folder".to_owned(),
        Entry::File { size, .. } => format!("a file of {size} bytes"),
        Entry::Symlink { target } => format!("a symlink to {}", target.display()),
        Entry::Other { .. } => "a special file".to_owned(),
    }
}

fn lockfile_differences(path: &Path, a: &str, b: &str) -> Vec<Difference> {
    let (Ok(a), Ok(b)) = (serde_json::from_str(a), serde_json::from_str(b)) else {
        return vec![contents_difference(path, "contents differ".to_owned())];
    };
    let mut found = Vec::new();
    json_differences(Some(&a), Some(&b), String::new(), &mut found);
    if found.is_empty() {
        let detail = "same JSON, with other key order or formatting".to_owned();
        return vec![contents_difference(path, detail)];
    }
    found
        .into_iter()
        .map(|difference| {
            let JsonDifference {
                at,
                in_both,
                detail,
            } = difference;
            let detail = format!("{at}: {detail}");
            let subject = if in_both {
                Subject::JsonValue(path.to_path_buf(), at)
            } else {
                Subject::JsonKey(path.to_path_buf(), at)
            };
            Difference::at(path, subject, detail)
        })
        .collect()
}

struct JsonDifference {
    at: String,
    in_both: bool,
    detail: String,
}

fn json_differences(
    a: Option<&Value>,
    b: Option<&Value>,
    at: String,
    out: &mut Vec<JsonDifference>,
) {
    if let (Some(Value::Object(a)), Some(Value::Object(b))) = (a, b) {
        let keys: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
        for key in keys {
            let at = format!("{at}[{}]", Value::from(key.as_str()));
            json_differences(a.get(key), b.get(key), at, out);
        }
    } else if a != b {
        out.push(JsonDifference {
            at,
            in_both: a.is_some() && b.is_some(),
            detail: format!("npm {}, npm-reflink {}", shown(a), shown(b)),
        });
    }
}

fn shown(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return "has none".to_owned();
    };
    let text = value.to_string();
    if text.chars().count() <= SHOWN_JSON {
        return text;
    }
    let start: String = text.chars().take(SHOWN_JSON).collect();
    format!("{start}...")
}
