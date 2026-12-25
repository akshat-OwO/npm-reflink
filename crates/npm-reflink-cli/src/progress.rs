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

const SHOW_AFTER_MS: u64 = 200;
const FRAME: Duration = Duration::from_millis(80);
const FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const BAR_WIDTH: usize = 24;
const LABEL_WIDTH: usize = 17;
const SGR_MARK: &str = "38;5;132";
const SGR_GREEN: &str = "38;5;78";

pub struct TtyProgress {
    inner: Arc<Inner>,
    ticker: Option<(mpsc::Sender<()>, JoinHandle<()>)>,
}

struct Inner {
    state: Mutex<State>,
    advanced: AtomicUsize,
    since_ms: u64,
    columns: usize,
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
    mark: Instant,
}

struct Live {
    label: &'static str,
    total: usize,
}

impl TtyProgress {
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
                while let Err(mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(FRAME) {
                    ticking.tick();
                }
            })
            .ok()
            .map(|handle| (stop, handle));
        Some(Self { inner, ticker })
    }

    pub fn reporter(&self) -> Box<dyn Reporter> {
        Box::new(Handle(Arc::clone(&self.inner)))
    }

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

fn step_duration(ms: u64) -> String {
    match ms {
        0..1_000 => format!("{ms}ms"),
        1_000..10_000 => format!("{}.{}s", ms / 1_000, (ms % 1_000) / 100),
        10_000..60_000 => format!("{}s", ms / 1_000),
        _ => format!("{}m {}s", ms / 60_000, (ms % 60_000) / 1_000),
    }
}

fn fit(line: &str, columns: usize) -> String {
    let max = columns.saturating_sub(1);
    let mut out = String::with_capacity(line.len());
    let mut visible = 0;
    let mut styled = false;
    let mut chars = line.chars();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            styled = true;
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
            if styled {
                out.push_str("\x1b[0m");
            }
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
    std::fs::OpenOptions::new()
        .append(true)
        .open(format!("/dev/fd/{fd}"))
        .ok()
}

#[cfg(not(unix))]
fn open_fd(_fd: u32) -> Option<File> {
    None
}
