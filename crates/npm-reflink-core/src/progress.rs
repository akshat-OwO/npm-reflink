use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

pub trait Reporter: Send + Sync {
    fn configure(&self, show: bool, color: bool);
    fn start(&self, label: &'static str, total: usize);
    fn advance(&self, n: usize);
    fn done(&self, kind: StepKind, text: String);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    Plan,
    StoreCheck,
    Download,
    Link,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub steps: Vec<Step>,
    pub printed: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub text: String,
    pub ms: u64,
}

static REPORTER: OnceLock<Box<dyn Reporter>> = OnceLock::new();

pub fn set_reporter(reporter: Box<dyn Reporter>) -> bool {
    REPORTER.set(reporter).is_ok()
}

pub fn configure(show: bool, color: bool) {
    if let Some(reporter) = REPORTER.get() {
        reporter.configure(show, color);
    }
}

pub fn start(label: &'static str, total: usize) {
    if let Some(reporter) = REPORTER.get() {
        reporter.start(label, total);
    }
}

pub fn advance(n: usize) {
    if let Some(reporter) = REPORTER.get() {
        reporter.advance(n);
    }
}

pub fn done(kind: StepKind, text: impl FnOnce() -> String) {
    if let Some(reporter) = REPORTER.get() {
        reporter.done(kind, text());
    }
}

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

pub fn plural(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{} {noun}s", count(n))
    }
}
