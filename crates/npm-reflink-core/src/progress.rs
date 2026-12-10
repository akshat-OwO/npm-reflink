//! Progress of a Fast-Path run, reported to whatever the process installed with [`set_reporter`].
//!
//! `npm-reflink fast-path` installs a reporter that draws the install's progress on the terminal
//! while the hook waits for it. Library code reports through the free functions here, which do
//! nothing until a reporter is installed, so tests and other callers pay one atomic load per call.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// Receives a run's progress. Calls may come from any thread.
pub trait Reporter: Send + Sync {
    /// Says whether npm shows progress for this install (`progress` config on and `loglevel` not
    /// `silent`) and may color it. Nothing is shown before this call.
    fn configure(&self, show: bool, color: bool);
    /// Starts a step that is still running, with `total` units to go (`0` when unknown).
    fn start(&self, label: &'static str, total: usize);
    /// Counts `n` more units of the running step done.
    fn advance(&self, n: usize);
    /// Ends the running step (if any) with `text`, which stays on screen until the install ends.
    fn done(&self, kind: StepKind, text: String);
}

/// What a step did. A run after the hook fetched what the Package Store lacked reads the lockfile
/// and checks the store again, which its display leaves out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    /// Read the lockfile and planned the tree.
    Plan,
    /// Checked the Package Store for every package.
    StoreCheck,
    /// Built `node_modules`.
    Link,
}

/// What a run showed, for the hook to keep on screen after it: every step that ended, in order,
/// and how many of them the run already printed (the rest the hook prints).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub steps: Vec<Step>,
    pub printed: usize,
}

/// A step that ended: what it did and how long it took.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub text: String,
    pub ms: u64,
}

static REPORTER: OnceLock<Box<dyn Reporter>> = OnceLock::new();

/// Installs the process's reporter. Returns `false` when one is already installed.
pub fn set_reporter(reporter: Box<dyn Reporter>) -> bool {
    REPORTER.set(reporter).is_ok()
}

/// See [`Reporter::configure`].
pub fn configure(show: bool, color: bool) {
    if let Some(reporter) = REPORTER.get() {
        reporter.configure(show, color);
    }
}

/// See [`Reporter::start`].
pub fn start(label: &'static str, total: usize) {
    if let Some(reporter) = REPORTER.get() {
        reporter.start(label, total);
    }
}

/// See [`Reporter::advance`].
pub fn advance(n: usize) {
    if let Some(reporter) = REPORTER.get() {
        reporter.advance(n);
    }
}

/// See [`Reporter::done`]. `text` is built only when a reporter is installed.
pub fn done(kind: StepKind, text: impl FnOnce() -> String) {
    if let Some(reporter) = REPORTER.get() {
        reporter.done(kind, text());
    }
}

/// Formats `n` with thousands separators, as the install summary does: `1,204`.
pub fn count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// `n` and `noun`, plural unless `n` is 1: `1 package`, `1,204 packages`.
pub fn plural(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{} {noun}s", count(n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_have_thousands_separators() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(1_204), "1,204");
        assert_eq!(count(1_000_000), "1,000,000");
        assert_eq!(plural(1, "package"), "1 package");
        assert_eq!(plural(1_204, "package"), "1,204 packages");
    }
}
