mod report;

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

pub use self::report::{render, to_json};
use super::{
    AdminEnv,
    doctor::{Level, find_npm},
    interrupts::Interrupts,
    scratch::{Exit, Halt, HookPath, Mode, NpmRun, Purpose, ScratchProject},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timings {
    pub samples: Vec<Duration>,
}

impl Timings {
    fn sorted(&self) -> Vec<Duration> {
        let mut sorted = self.samples.clone();
        sorted.sort();
        sorted
    }

    pub fn median(&self) -> Duration {
        let sorted = self.sorted();
        match sorted.len() {
            0 => Duration::ZERO,
            n if n % 2 == 1 => sorted[n / 2],
            n => (sorted[n / 2 - 1] + sorted[n / 2]) / 2,
        }
    }

    fn min(&self) -> Duration {
        self.sorted().first().copied().unwrap_or(Duration::ZERO)
    }

    fn max(&self) -> Duration {
        self.sorted().last().copied().unwrap_or(Duration::ZERO)
    }

    fn to_json(&self) -> Value {
        let ms = |d: Duration| (d.as_secs_f64() * 1000.0 * 10.0).round() / 10.0;
        json!({
            "medianMs": ms(self.median()),
            "minMs": ms(self.min()),
            "maxMs": ms(self.max()),
            "samplesMs": self.samples.iter().map(|d| ms(*d)).collect::<Vec<_>>(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Benchmark {
    Done {
        project: PathBuf,
        packages: usize,
        npm: Timings,
        hooked: Timings,
        path: HookPath,
    },
    Skipped {
        reason: String,
        help: Option<String>,
    },
    Failed {
        detail: String,
    },
}

impl Benchmark {
    pub fn level(&self) -> Level {
        match self {
            Self::Done { .. } => Level::Ok,
            Self::Skipped { .. } => Level::Warn,
            Self::Failed { .. } => Level::Fail,
        }
    }
}

impl From<Halt> for Benchmark {
    fn from(halt: Halt) -> Self {
        match halt {
            Halt::Refused { reason, help } => Self::Skipped { reason, help },
            Halt::Failed(detail) => Self::Failed { detail },
            Halt::Interrupted => Self::Failed {
                detail: "interrupted".to_owned(),
            },
        }
    }
}

pub fn run(
    env: &AdminEnv,
    runs: u32,
    interrupts: &Interrupts,
    progress: &mut dyn FnMut(&str),
) -> Benchmark {
    measure(env, runs, interrupts, progress).unwrap_or_else(Benchmark::from)
}

fn measure(
    env: &AdminEnv,
    runs: u32,
    interrupts: &Interrupts,
    progress: &mut dyn FnMut(&str),
) -> Result<Benchmark, Halt> {
    let npm = find_npm(env);
    let scratch = ScratchProject::create(env, npm.as_ref(), Purpose::Benchmark, interrupts)?;
    let total = 2 + 2 * runs;
    let mut step = 0;
    let mut announce = |label: &str| {
        step += 1;
        progress(&format!("[{step}/{total}] {label}"));
    };

    announce("npm ci (warm-up)");
    install(&scratch, Mode::Npm, false)?;
    announce("npm ci + npm-reflink (warm-up)");
    scratch.reset()?;
    let path = install(&scratch, Mode::Hooked, true)?.hook_path();

    let mut npm_times = Vec::with_capacity(runs as usize);
    let mut hooked_times = Vec::with_capacity(runs as usize);
    for i in 0..runs {
        let order = if i % 2 == 0 {
            [Mode::Npm, Mode::Hooked]
        } else {
            [Mode::Hooked, Mode::Npm]
        };
        for mode in order {
            announce(mode.label());
            scratch.reset()?;
            let start = Instant::now();
            install(&scratch, mode, false)?;
            let elapsed = start.elapsed();
            match mode {
                Mode::Npm => npm_times.push(elapsed),
                Mode::Hooked => hooked_times.push(elapsed),
            }
        }
    }

    Ok(Benchmark::Done {
        project: env.cwd.clone(),
        packages: scratch.packages(),
        npm: Timings { samples: npm_times },
        hooked: Timings {
            samples: hooked_times,
        },
        path,
    })
}

fn install(scratch: &ScratchProject<'_>, mode: Mode, debug: bool) -> Result<NpmRun, Halt> {
    let run = scratch.install(mode, debug)?;
    if run.exit == Exit::Code(0) {
        Ok(run)
    } else {
        Err(Halt::Failed(format!(
            "{} ended with {}:\n{}",
            mode.label(),
            run.exit,
            run.error_lines()
        )))
    }
}
