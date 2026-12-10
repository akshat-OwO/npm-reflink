//! The progress display `npm-reflink fast-path` draws while `hook.cjs` waits for it.
//!
//! The hook runs `fast-path` synchronously, so its own display can't move until the run ends.
//! When the hook passes `--progress-fd`, the run draws on that descriptor (the hook's stderr, a
//! terminal) in the hook's style: a line for each step that ended (`✓ Read lockfile · …  40ms`)
//! and one live line for the running step, with a bar where the total is known. It never shows
//! anything before 200 ms into the install, as npm waits before its spinner. Before it exits, the
//! run clears its live line and hands the hook a [`Report`] of its steps, which the hook keeps on
//! screen until it prints the install summary in their place.
//!
//! Keep the look in step with `createInstallProgress` in `hook/hook.cjs`.

use std::{
    fs::File,
    io::Write as _,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use npm_reflink_core::progress::{Report, Reporter, Step, StepKind, count};

/// How long into the install nothing is drawn, so a fast install never flickers.
const SHOW_AFTER_MS: u64 = 200;
/// How often the spinner moves.
const FRAME: Duration = Duration::from_millis(80);
const FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const BAR_WIDTH: usize = 24;
/// Labels of steps with a bar are padded to this width, so the bars line up.
const LABEL_WIDTH: usize = 17;
// `UI_SGR` in `hook/hook.cjs`.
const SGR_MARK: &str = "38;5;132";
const SGR_GREEN: &str = "38;5;78";

/// The display of one `fast-path` run. [`Self::reporter`] goes to
/// [`npm_reflink_core::progress::set_reporter`]; [`Self::finish`] ends the display.
pub struct TtyProgress {
    inner: Arc<Inner>,
    ticker: Option<(mpsc::Sender<()>, JoinHandle<()>)>,
}

struct Inner {
    state: Mutex<State>,
    /// Units of the running step done so far.
    advanced: AtomicUsize,
    /// When the install started, in ms since the Unix epoch.
    since_ms: u64,
    columns: usize,
    /// An earlier run of this install already showed reading the lockfile and checking the
    /// store.
    resumed: bool,
}

struct State {
    out: File,
    show: bool,
    color: bool,
    visible: bool,
    steps: Vec<Step>,
    printed: usize,
    live: Option<Live>,
    live_drawn: bool,
    frame: usize,
    /// When the running step started: the previous step's end.
    mark: Instant,
}

struct Live {
    label: &'static str,
    total: usize,
}

impl TtyProgress {
    /// Opens descriptor `fd` for the display. `since_ms` is when the install started, in ms since
    /// the Unix epoch, and `columns` the terminal's width. With `resumed`, an earlier run of the
    /// install already showed reading the lockfile and checking the store, so this one leaves
    /// them out. Returns `None` when `fd` can't be opened (or on a platform without `/dev/fd`),
    /// so the run goes on without a display.
    pub fn open(
        fd: u32,
        since_ms: Option<u64>,
        columns: Option<usize>,
        resumed: bool,
    ) -> Option<Self> {
        let out = open_fd(fd)?;
        let inner = Arc::new(Inner {
            state: Mutex::new(State {
                out,
                show: false,
                color: false,
                visible: false,
                steps: Vec::new(),
                printed: 0,
                live: None,
                live_drawn: false,
                frame: 0,
                mark: Instant::now(),
            }),
            advanced: AtomicUsize::new(0),
            since_ms: since_ms.unwrap_or_else(now_ms),
            columns: columns.filter(|&c| c >= 20).unwrap_or(80),
            resumed,
        });
        let (stop, stopped) = mpsc::channel::<()>();
        let ticking = Arc::clone(&inner);
        let ticker = std::thread::Builder::new()
            .name("progress".to_owned())
            .spawn(move || {
                // Dropping the sender ends the wait at once.
                while let Err(mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(FRAME) {
                    ticking.tick();
                }
            })
            .ok()
            .map(|handle| (stop, handle));
        Some(Self { inner, ticker })
    }

    /// The handle library code reports to.
    pub fn reporter(&self) -> Box<dyn Reporter> {
        Box::new(Handle(Arc::clone(&self.inner)))
    }

    /// Stops the display, clears its live line, and returns what it showed.
    pub fn finish(mut self) -> Report {
        if let Some((stop, handle)) = self.ticker.take() {
            drop(stop);
            let _ = handle.join();
        }
        let mut state = self.inner.lock();
        if state.live_drawn {
            let _ = state.out.write_all(b"\r\x1b[2K");
            state.live_drawn = false;
        }
        Report {
            steps: state.steps.clone(),
            printed: state.printed,
        }
    }
}

struct Handle(Arc<Inner>);

impl Reporter for Handle {
    fn configure(&self, show: bool, color: bool) {
        let mut state = self.0.lock();
        state.show = show;
        state.color = color && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
    }

    fn start(&self, label: &'static str, total: usize) {
        let mut state = self.0.lock();
        self.0.advanced.store(0, Ordering::Relaxed);
        state.live = Some(Live { label, total });
    }

    fn advance(&self, n: usize) {
        self.0.advanced.fetch_add(n, Ordering::Relaxed);
    }

    fn done(&self, kind: StepKind, text: String) {
        let mut state = self.0.lock();
        state.live = None;
        if self.0.resumed && matches!(kind, StepKind::Plan | StepKind::StoreCheck) {
            // Counted in the next step's time instead.
            return;
        }
        let ms = u64::try_from(state.mark.elapsed().as_millis()).unwrap_or(u64::MAX);
        state.steps.push(Step { text, ms });
        state.mark = Instant::now();
        if self.0.shows(&mut state) {
            self.0.draw(&mut state);
        }
    }
}

impl Inner {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the display shows now: npm shows progress, and the install has run long enough.
    fn shows(&self, state: &mut State) -> bool {
        if state.show && !state.visible && now_ms().saturating_sub(self.since_ms) >= SHOW_AFTER_MS {
            state.visible = true;
        }
        state.show && state.visible
    }

    fn tick(&self) {
        let mut state = self.lock();
        if !self.shows(&mut state) {
            return;
        }
        state.frame = (state.frame + 1) % FRAMES.len();
        self.draw(&mut state);
    }

    /// Prints the steps not printed yet, then the live line, in one write.
    fn draw(&self, state: &mut State) {
        if !state.show {
            return;
        }
        let style = Style { color: state.color };
        let mut buf = String::from("\r\x1b[2K");
        for step in &state.steps[state.printed..] {
            buf.push_str(&fit(&done_line(style, step), self.columns));
            buf.push('\n');
        }
        state.printed = state.steps.len();
        state.live_drawn = false;
        if let Some(live) = &state.live {
            let done = self.advanced.load(Ordering::Relaxed);
            let line = live_line(style, FRAMES[state.frame], live.label, done, live.total);
            buf.push_str(&fit(&line, self.columns));
            state.live_drawn = true;
        }
        // The terminal may be gone; the install goes on.
        let _ = state.out.write_all(buf.as_bytes());
    }
}

#[derive(Clone, Copy)]
struct Style {
    color: bool,
}

impl Style {
    fn sgr(self, code: &str, text: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{text}\x1b[39m")
        } else {
            text.to_owned()
        }
    }

    fn bold(self, text: &str) -> String {
        if self.color {
            format!("\x1b[1m{text}\x1b[22m")
        } else {
            text.to_owned()
        }
    }

    fn dim(self, text: &str) -> String {
        if self.color {
            format!("\x1b[2m{text}\x1b[22m")
        } else {
            text.to_owned()
        }
    }
}

fn done_line(style: Style, step: &Step) -> String {
    format!(
        "{} {}  {}",
        style.sgr(SGR_GREEN, "✓"),
        step.text,
        style.dim(&step_duration(step.ms))
    )
}

fn live_line(style: Style, frame: char, label: &str, done: usize, total: usize) -> String {
    let spin = style.sgr(SGR_MARK, &frame.to_string());
    if total == 0 {
        return format!("{spin} {label}");
    }
    let done = done.min(total);
    format!(
        "{spin} {label:<LABEL_WIDTH$}{}  {}",
        bar(style, done, total),
        style.bold(&format!("{}/{}", count(done), count(total)))
    )
}

/// `━━━━━━╸─────`: `done` of `total` filled, with a half cell at the edge.
fn bar(style: Style, done: usize, total: usize) -> String {
    let halves = (done * BAR_WIDTH * 2).checked_div(total).unwrap_or(0);
    let full = halves / 2;
    let half = halves % 2 == 1 && full < BAR_WIDTH;
    let rest = BAR_WIDTH - full - usize::from(half);
    let mut filled = "━".repeat(full);
    if half {
        filled.push('╸');
    }
    format!(
        "{}{}",
        style.sgr(SGR_MARK, &filled),
        style.dim(&"─".repeat(rest))
    )
}

/// A step's time: `40ms`, `4.1s`, `12s`, `2m 5s`. Keep in step with `stepDuration` in the hook.
fn step_duration(ms: u64) -> String {
    match ms {
        0..1_000 => format!("{ms}ms"),
        1_000..10_000 => format!("{}.{}s", ms / 1_000, (ms % 1_000) / 100),
        10_000..60_000 => format!("{}s", ms / 1_000),
        _ => format!("{}m {}s", ms / 60_000, (ms % 60_000) / 1_000),
    }
}

/// Cuts `line` to fewer than `columns` visible characters, so it never wraps (a wrapped line
/// can't be cleared). Escape sequences don't count.
fn fit(line: &str, columns: usize) -> String {
    let max = columns.saturating_sub(1);
    let mut out = String::with_capacity(line.len());
    let mut visible = 0;
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            out.push(ch);
            for next in chars.by_ref() {
                out.push(next);
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        if visible == max {
            out.push_str("\x1b[0m");
            break;
        }
        out.push(ch);
        visible += 1;
    }
    out
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(unix)]
fn open_fd(fd: u32) -> Option<File> {
    // `/dev/fd/<n>` opens the descriptor the hook passed without taking ownership of it.
    std::fs::OpenOptions::new()
        .append(true)
        .open(format!("/dev/fd/{fd}"))
        .ok()
}

#[cfg(not(unix))]
fn open_fd(_fd: u32) -> Option<File> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAIN: Style = Style { color: false };

    #[test]
    fn bar_fills_with_half_cells() {
        assert_eq!(bar(PLAIN, 0, 10), "─".repeat(24));
        assert_eq!(bar(PLAIN, 10, 10), "━".repeat(24));
        assert_eq!(
            bar(PLAIN, 1, 2),
            format!("{}{}", "━".repeat(12), "─".repeat(12))
        );
        assert_eq!(
            bar(PLAIN, 1, 16),
            format!("━╸{}", "─".repeat(22)),
            "3 half cells"
        );
    }

    #[test]
    fn lines_match_the_hook() {
        assert_eq!(
            live_line(PLAIN, '⠋', "Linking", 1_010, 1_204),
            format!(
                "⠋ Linking          {}  1,010/1,204",
                bar(PLAIN, 1_010, 1_204)
            )
        );
        assert_eq!(
            live_line(PLAIN, '⠋', "Checking store", 0, 0),
            "⠋ Checking store"
        );
        let step = Step {
            text: "Read lockfile · 3 packages".to_owned(),
            ms: 42,
        };
        assert_eq!(
            done_line(PLAIN, &step),
            "✓ Read lockfile · 3 packages  42ms"
        );
    }

    #[test]
    fn durations() {
        assert_eq!(step_duration(42), "42ms");
        assert_eq!(step_duration(4_150), "4.1s");
        assert_eq!(step_duration(12_900), "12s");
        assert_eq!(step_duration(125_000), "2m 5s");
    }

    #[test]
    fn fit_keeps_escapes_and_cuts_visible_text() {
        assert_eq!(fit("abcdef", 4), "abc\x1b[0m");
        assert_eq!(fit("abc", 80), "abc");
        assert_eq!(fit("\x1b[1mabcdef\x1b[22m", 4), "\x1b[1mabc\x1b[0m");
    }
}
