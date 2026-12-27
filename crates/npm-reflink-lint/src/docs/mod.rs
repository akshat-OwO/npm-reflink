use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
};

use npm_reflink_lint::LintError;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use regex::Regex;

#[cfg(test)]
mod tests;

struct Rules {
    phrases: Vec<(&'static str, &'static str, Regex)>,
    url: Regex,
}

fn config_error(error: impl std::fmt::Display) -> LintError {
    LintError::Usage(format!("invalid documentation rule: {error}"))
}

impl Rules {
    fn load() -> Result<Self, LintError> {
        let mut phrases = Vec::new();
        for line in include_str!("rules.txt").lines() {
            let (label, pattern) = line.split_once(" | ").ok_or_else(|| config_error(line))?;
            let (id, fix) = label.split_once(' ').ok_or_else(|| config_error(line))?;
            let pattern = pattern.replace('\'', "['’]").replace(' ', r"\s+");
            let regex = Regex::new(&format!(r"(?i)\b(?:{pattern})\b")).map_err(config_error)?;
            phrases.push((id, fix, regex));
        }
        phrases.push((
            "D011",
            "use one exclamation mark",
            Regex::new("!{2,}").map_err(config_error)?,
        ));
        Ok(Self {
            phrases,
            url: Regex::new(r"(?i)\b(?:https?://|www\.)\S+").map_err(config_error)?,
        })
    }
}

#[derive(Default)]
struct Block {
    text: String,
    offsets: Vec<usize>,
    emphasis: usize,
}

impl Block {
    fn push(&mut self, text: &str, start: usize) {
        self.offsets.extend(start..start + text.len());
        self.text.push_str(text);
    }
}

#[derive(Debug)]
struct Finding {
    id: &'static str,
    offset: usize,
    message: String,
}

fn check(src: &str, rules: &Rules, advice: bool) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut block = Block::default();
    let mut code = false;
    let mut section = 0;
    let mut exception = None;
    for (event, range) in Parser::new_ext(src, Options::ENABLE_TABLES).into_offset_iter() {
        let start = range.start;
        let boundary = match &event {
            Event::Start(tag) => is_boundary(tag.to_end()),
            Event::End(tag) => is_boundary(*tag),
            _ => false,
        };
        match &event {
            Event::Start(Tag::CodeBlock(_)) => code = true,
            Event::End(TagEnd::CodeBlock) => code = false,
            Event::Text(text) if !code => block.push(text, start),
            Event::SoftBreak | Event::HardBreak => block.push(" ", start),
            Event::Code(_) => block.push("◇", start),
            Event::Start(Tag::Strong | Tag::Emphasis) => block.emphasis += 1,
            Event::Html(html) if html.starts_with("<!-- doc-lint-allow ") => {
                exception = html
                    .trim()
                    .strip_prefix("<!-- doc-lint-allow ")
                    .and_then(|s| s.strip_suffix(" -->"))
                    .map(str::to_owned);
            }
            Event::Start(Tag::Heading { .. }) => section = 0,
            _ => {}
        }
        if !boundary {
            continue;
        }
        if let std::borrow::Cow::Owned(masked) = rules
            .url
            .replace_all(&block.text, |m: &regex::Captures<'_>| {
                " ".repeat(m[0].len())
            })
        {
            block.text = masked;
        }
        if block.text.trim().is_empty() {
            block = Block::default();
            continue;
        }
        let allowed = exception.take();
        let mut matches = Vec::new();
        for (id, fix, re) in &rules.phrases {
            if !advice && id.starts_with('W') {
                continue;
            }
            for m in re.find_iter(&block.text) {
                matches.push(Finding {
                    id,
                    offset: block.offsets[m.start()],
                    message: format!("{} — {fix}", m.as_str()),
                });
            }
        }
        if advice {
            advise(&block, &mut section, &mut matches);
        }
        findings.extend(
            matches
                .into_iter()
                .filter(|finding| allowed.as_deref() != Some(finding.id)),
        );
        block = Block::default();
    }
    findings.sort_by_key(|item| item.offset);
    findings
}

fn is_boundary(tag: TagEnd) -> bool {
    matches!(
        tag,
        TagEnd::Paragraph
            | TagEnd::Heading(_)
            | TagEnd::Item
            | TagEnd::TableCell
            | TagEnd::List(_)
            | TagEnd::BlockQuote(_)
            | TagEnd::CodeBlock
    )
}

const SENTENCE_WORDS: usize = 30;
const PARAGRAPH_WORDS: usize = 100;
const SECTION_WORDS: usize = 300;

fn advise(block: &Block, section: &mut usize, out: &mut Vec<Finding>) {
    let mut warn = |id, message| {
        out.push(Finding {
            id,
            offset: block.offsets[0],
            message,
        })
    };
    let words = block.text.split_whitespace().count();
    if words > PARAGRAPH_WORDS {
        warn(
            "W002",
            format!("{words} words in paragraph, split by topic"),
        );
    }
    if *section <= SECTION_WORDS && *section + words > SECTION_WORDS {
        warn(
            "W003",
            format!("over {SECTION_WORDS} words, consider a subheading"),
        );
    }
    *section += words;
    if block.emphasis > 4 {
        warn("W004", "keep emphasis on the main point".into());
    }
    if block.text.matches('—').count() > 2 {
        warn("W005", "split the asides into sentences".into());
    }
    let mut previous = None;
    let mut sentence = Vec::new();
    for word in block.text.split_whitespace().chain(std::iter::once("")) {
        if !word.is_empty() {
            sentence.push(word);
        }
        if word.is_empty() || word.ends_with(['.', '!', '?']) {
            if sentence.len() > SENTENCE_WORDS {
                warn(
                    "W001",
                    format!(
                        "{} words in sentence, consider splitting it",
                        sentence.len()
                    ),
                );
            }
            if let [first, second, _, ..] = sentence.as_slice() {
                let opening = (*first, *second);
                if previous == Some(opening) {
                    warn("W006", format!("repeated opening: {first} {second}"));
                }
                previous = Some(opening);
            }
            sentence.clear();
        }
    }
}

fn collect(path: &Path, files: &mut BTreeSet<PathBuf>) -> Result<(), LintError> {
    if path.is_dir() {
        for entry in fs::read_dir(path).map_err(LintError::io(path))? {
            let entry = entry.map_err(LintError::io(path))?;
            let kind = entry.file_type().map_err(LintError::io(&entry.path()))?;
            if kind.is_dir()
                || (kind.is_file() && entry.path().extension().is_some_and(|e| e == "md"))
            {
                collect(&entry.path(), files)?;
            }
        }
    } else {
        files.insert(path.to_owned());
    }
    Ok(())
}

pub(super) fn run(root: &Path, args: &[String]) -> Result<ExitCode, LintError> {
    let mut advice = false;
    let mut files = BTreeSet::new();
    let mut paths = Vec::new();
    for arg in args {
        if arg == "--advice" {
            advice = true;
        } else {
            paths.push(PathBuf::from(arg));
        }
    }
    if paths.is_empty() {
        for name in ["README.md", "GLOSSARY.md", "docs"] {
            paths.push(root.join(name));
        }
    }
    for path in paths {
        collect(&path, &mut files)?;
    }
    let rules = Rules::load()?;
    let mut errors = 0;
    for file in &files {
        let src = fs::read_to_string(file).map_err(LintError::io(file))?;
        for finding in check(&src, &rules, advice) {
            let before = src.get(..finding.offset).unwrap_or_default();
            let line = before.matches('\n').count() + 1;
            let col = before
                .rsplit('\n')
                .next()
                .unwrap_or_default()
                .chars()
                .count()
                + 1;
            let path = file.strip_prefix(root).unwrap_or(file);
            super::stderr(&format!(
                "{}:{line}:{col} [{}] {}\n",
                path.display(),
                finding.id,
                finding.message
            ));
            errors += usize::from(finding.id.starts_with('D'));
        }
    }
    super::stdout(&format!(
        "Markdown files: {}, errors: {errors}\n",
        files.len()
    ));
    Ok(if errors == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
