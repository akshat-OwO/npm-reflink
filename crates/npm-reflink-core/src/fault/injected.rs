use std::{
    collections::BTreeMap,
    io::{self, Write as _},
    sync::{Mutex, OnceLock, PoisonError},
};

const FAULT_ENV: &str = "NPM_REFLINK_TEST_FAULT";

const TRACE: &str = "trace";

const KILLED_EXIT_CODE: i32 = 86;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Kill,
    KillParent,
    KillBoth,
    DiskFull,
}

#[derive(Debug, PartialEq, Eq)]
struct Fault {
    name: String,
    hit: Option<usize>,
    action: Action,
}

impl Fault {
    fn parse(raw: &str) -> Self {
        let (raw, action) = match raw.split_once('=') {
            Some((name, "ENOSPC")) => (name, Action::DiskFull),
            Some((name, "KILL_NPM")) => (name, Action::KillParent),
            Some((name, "KILL_BOTH")) => (name, Action::KillBoth),
            _ => (raw, Action::Kill),
        };
        let (name, hit) = match raw.split_once('@') {
            Some((name, hit)) => (name, hit.parse().ok()),
            None => (raw, None),
        };
        Self {
            name: name.to_owned(),
            hit,
            action,
        }
    }
}

fn faults() -> &'static [Fault] {
    static FAULTS: OnceLock<Vec<Fault>> = OnceLock::new();
    FAULTS.get_or_init(|| {
        std::env::var(FAULT_ENV)
            .map(|raw| raw.split(',').map(Fault::parse).collect())
            .unwrap_or_default()
    })
}

struct Hit {
    at: String,
    action: Option<Action>,
}

impl Hit {
    fn count(name: &str) -> Option<Self> {
        static HITS: Mutex<BTreeMap<String, usize>> = Mutex::new(BTreeMap::new());
        if faults().is_empty() {
            return None;
        }
        let mut hits = HITS.lock().unwrap_or_else(PoisonError::into_inner);
        let count = hits.entry(name.to_owned()).or_default();
        *count += 1;
        let action = faults()
            .iter()
            .find(|fault| fault.name == name && fault.hit.is_none_or(|hit| hit == *count))
            .map(|fault| fault.action);
        Some(Self {
            at: format!("{name}@{count}"),
            action,
        })
    }

    fn trace(&self, outcome: &str) {
        if armed(TRACE) {
            let line = format!("[npm-reflink] test fault: {outcome} {}\n", self.at);
            let _ = io::stderr().write_all(line.as_bytes());
        }
    }

    fn finish(&self) {
        match self.action {
            Some(Action::Kill) => std::process::exit(KILLED_EXIT_CODE),
            Some(Action::KillParent) => kill_parent(),
            Some(Action::KillBoth) => {
                kill_parent();
                std::process::exit(KILLED_EXIT_CODE);
            }
            Some(Action::DiskFull) | None => {}
        }
    }
}

#[cfg(unix)]
fn kill_parent() {
    let _ = std::process::Command::new("kill")
        .args(["-KILL", &std::os::unix::process::parent_id().to_string()])
        .status();
}

#[cfg(not(unix))]
fn kill_parent() {}

pub fn armed(name: &str) -> bool {
    faults().iter().any(|fault| fault.name == name)
}

pub fn point(name: &str) {
    if let Some(hit) = Hit::count(name) {
        hit.trace("passed");
        hit.finish();
    }
}

pub fn step<T>(name: &str, run: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    let Some(hit) = Hit::count(name) else {
        return run();
    };
    if hit.action == Some(Action::DiskFull) {
        hit.trace("injected");
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            format!("injected fault: no space left at `{name}`"),
        ));
    }
    let done = run();
    hit.trace(if done.is_ok() { "done" } else { "failed" });
    if done.is_ok() {
        hit.finish();
    }
    done
}
