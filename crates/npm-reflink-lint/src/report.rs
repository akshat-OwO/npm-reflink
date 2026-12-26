use std::{
    collections::BTreeMap,
    error::Error,
    fmt, io,
    path::{Path, PathBuf},
};

use crate::lex::LexError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rule {
    MaxLines,
    JsLineWidth,
    NoComments,
    SafetyComment,
    TestFileLegitimacy,
    UnsafeLocation,
    NoInlineTestModule,
    NoPathAttr,
    NoDocAttr,
    HookManifest,
    HookHeader,
    SilentErrorDrop,
    HookLiteral,
    HookParts,
}

impl Rule {
    pub const ALL: [Rule; 14] = [
        Rule::MaxLines,
        Rule::JsLineWidth,
        Rule::NoComments,
        Rule::SafetyComment,
        Rule::TestFileLegitimacy,
        Rule::UnsafeLocation,
        Rule::NoInlineTestModule,
        Rule::NoPathAttr,
        Rule::NoDocAttr,
        Rule::HookManifest,
        Rule::HookHeader,
        Rule::SilentErrorDrop,
        Rule::HookLiteral,
        Rule::HookParts,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Rule::MaxLines => "L1",
            Rule::JsLineWidth => "L2",
            Rule::NoComments => "L3",
            Rule::SafetyComment => "L4",
            Rule::TestFileLegitimacy => "L5",
            Rule::UnsafeLocation => "L6",
            Rule::NoInlineTestModule => "L7",
            Rule::NoPathAttr => "L8",
            Rule::NoDocAttr => "L9",
            Rule::HookManifest => "L10",
            Rule::HookHeader => "L11",
            Rule::SilentErrorDrop => "L12",
            Rule::HookLiteral => "L13",
            Rule::HookParts => "L14",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Rule::MaxLines => "max-lines",
            Rule::JsLineWidth => "js-line-width",
            Rule::NoComments => "no-comments",
            Rule::SafetyComment => "safety-comment",
            Rule::TestFileLegitimacy => "test-file-legitimacy",
            Rule::UnsafeLocation => "unsafe-location",
            Rule::NoInlineTestModule => "no-inline-test-module",
            Rule::NoPathAttr => "no-path-attr",
            Rule::NoDocAttr => "no-doc-attr",
            Rule::HookManifest => "hook-manifest",
            Rule::HookHeader => "hook-header",
            Rule::SilentErrorDrop => "silent-error-drop",
            Rule::HookLiteral => "hook-literal",
            Rule::HookParts => "hook-parts",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Violation {
    pub path: String,
    pub line: usize,
    pub rule: Rule,
    pub message: String,
}

impl Violation {
    pub fn new(rule: Rule, path: &str, line: usize, message: impl Into<String>) -> Self {
        Violation {
            path: path.to_owned(),
            line,
            rule,
            message: message.into(),
        }
    }
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (id, name) = (self.rule.id(), self.rule.name());
        write!(
            f,
            "{}:{}: [{id} {name}] {}",
            self.path, self.line, self.message
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct FileError {
    pub path: String,
    pub line: usize,
    pub message: String,
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}: lex error: {}",
            self.path, self.line, self.message
        )
    }
}

#[derive(Debug, Default)]
pub struct Report {
    pub files: usize,
    pub violations: Vec<Violation>,
    pub errors: Vec<FileError>,
}

impl Report {
    pub fn counts(&self) -> BTreeMap<Rule, usize> {
        let mut counts = BTreeMap::new();
        for v in &self.violations {
            *counts.entry(v.rule).or_insert(0) += 1;
        }
        counts
    }

    pub fn summary(&self) -> String {
        let mut text = format!(
            "repo-lint: {} violations and {} lex errors in {} files",
            self.violations.len(),
            self.errors.len(),
            self.files
        );
        let counts = self.counts();
        if !counts.is_empty() {
            let parts: Vec<String> = counts
                .iter()
                .map(|(rule, n)| format!("{} {}: {n}", rule.id(), rule.name()))
                .collect();
            text.push_str(&format!(" ({})", parts.join(", ")));
        }
        text
    }
}

#[derive(Debug)]
pub enum LintError {
    Io { path: PathBuf, source: io::Error },
    Lex { path: PathBuf, error: LexError },
    Usage(String),
}

impl LintError {
    pub fn io(path: &Path) -> impl FnOnce(io::Error) -> LintError + use<> {
        let path = path.to_path_buf();
        move |source| LintError::Io { path, source }
    }
}

impl fmt::Display for LintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LintError::Io { path, source } => write!(f, "{}: {source}", path.display()),
            LintError::Lex { path, error } => write!(f, "{}: {error}", path.display()),
            LintError::Usage(message) => f.write_str(message),
        }
    }
}

impl Error for LintError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            LintError::Io { source, .. } => Some(source),
            LintError::Lex { .. } | LintError::Usage(_) => None,
        }
    }
}
