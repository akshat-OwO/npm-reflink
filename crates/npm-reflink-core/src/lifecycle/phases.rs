use std::{
    collections::BTreeSet,
    ops::Range,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

use super::{
    LifecycleError, LifecycleHost, LifecycleNotice, Runner, ScriptRun, package::ScriptPackage,
    resolve_path,
};
use crate::{
    bin_links::relink_replaced_bins,
    fast_path::{BinPhase, PlannedScript},
};

pub(super) fn run_plan<H: LifecycleHost>(runner: &Runner<'_, H>) -> Result<usize, LifecycleError> {
    let job = runner.job;
    let progress = PlanProgress::default();
    let mut bin_phases = job.bin_phases.iter().peekable();
    let mut saves_builds = job.saves_builds;
    for batch in script_batches(&job.scripts, &job.bin_phases) {
        while let Some(phase) = bin_phases.next_if(|phase| phase.before <= batch.start) {
            link_bins(runner, phase, &progress)?;
        }
        if saves_builds && job.scripts[batch.clone()].iter().any(|s| s.is_workspace) {
            saves_builds = false;
            let mut skip = progress.trashed();
            let pending = &job.scripts[batch.start..];
            skip.extend(
                pending
                    .iter()
                    .filter(|script| !script.is_workspace)
                    .map(|script| script.location.clone()),
            );
            runner.ask(&LifecycleNotice::SaveBuilds { skip })?;
        }
        run_batch(runner, batch, &progress)?;
    }
    for phase in bin_phases {
        link_bins(runner, phase, &progress)?;
    }
    Ok(progress.ran.into_inner())
}

#[derive(Default)]
struct PlanProgress {
    trashed: Mutex<BTreeSet<String>>,
    ran: AtomicUsize,
}

impl PlanProgress {
    fn trashed(&self) -> BTreeSet<String> {
        self.trashed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn is_trashed(&self, location: &str) -> bool {
        self.trashed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(location)
    }

    fn trash(&self, script: &PlannedScript) {
        let mut trashed = self.trashed.lock().unwrap_or_else(PoisonError::into_inner);
        if script.optional_remove_paths.is_empty() {
            trashed.insert(script.location.clone());
        } else {
            trashed.extend(script.optional_remove_paths.iter().cloned());
        }
    }
}

pub(super) fn script_batches(
    scripts: &[PlannedScript],
    bin_phases: &[BinPhase],
) -> Vec<Range<usize>> {
    let cuts: BTreeSet<usize> = bin_phases.iter().map(|phase| phase.before).collect();
    let mut batches: Vec<Range<usize>> = Vec::new();
    for (index, script) in scripts.iter().enumerate() {
        let continues = index > 0 && !cuts.contains(&index) && {
            let previous = &scripts[index - 1];
            previous.event == script.event && previous.links_pass == script.links_pass
        };
        match batches.last_mut() {
            Some(batch) if continues => batch.end = index + 1,
            _ => batches.push(index..index + 1),
        }
    }
    batches
}

fn link_bins<H: LifecycleHost>(
    runner: &Runner<'_, H>,
    phase: &BinPhase,
    progress: &PlanProgress,
) -> Result<(), LifecycleError> {
    let trashed = progress.trashed();
    let kept: Vec<_> = phase
        .links
        .iter()
        .filter(|link| {
            let in_store = link.store_target.as_ref();
            !trashed.contains(&link.node_path)
                && in_store.is_none_or(|location| !trashed.contains(location))
        })
        .cloned()
        .collect();
    let job = runner.job;
    let fixes_modes_of = job.published.then_some(job.npm_major);
    relink_replaced_bins(&job.project, kept, fixes_modes_of, runner.umask)?;
    Ok(())
}

fn run_batch<H: LifecycleHost>(
    runner: &Runner<'_, H>,
    batch: Range<usize>,
    progress: &PlanProgress,
) -> Result<(), LifecycleError> {
    let job = runner.job;
    let queue: Vec<usize> = batch
        .filter(|&index| {
            let script = &job.scripts[index];
            script.is_workspace || !job.built.contains(&script.location)
        })
        .collect();
    let next = Mutex::new((queue.iter(), None));
    let work = || {
        loop {
            let index = {
                let mut next = next.lock().unwrap_or_else(PoisonError::into_inner);
                match &mut *next {
                    (queue, None) => queue.next().copied(),
                    (_, Some(_)) => None,
                }
            };
            let Some(index) = index else {
                return;
            };
            if let Err(err) = run_planned_script(runner, index, progress) {
                let mut next = next.lock().unwrap_or_else(PoisonError::into_inner);
                next.1.get_or_insert(err);
            }
        }
    };
    thread::scope(|scope| {
        for _ in 1..job.concurrency.get().min(queue.len()) {
            scope.spawn(work);
        }
        work();
    });
    match next.into_inner().unwrap_or_else(PoisonError::into_inner).1 {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

fn run_planned_script<H: LifecycleHost>(
    runner: &Runner<'_, H>,
    index: usize,
    progress: &PlanProgress,
) -> Result<(), LifecycleError> {
    let script = &runner.job.scripts[index];
    if progress.is_trashed(&script.location) {
        return runner.tell(&LifecycleNotice::Skipped { script: index });
    }
    let project = &runner.job.project;
    let dir = resolve_path(project, &script.cwd_rel);
    let package = ScriptPackage::installed(&dir);
    crate::fault::point("run-scripts-before-started");
    runner.tell(&LifecycleNotice::Started {
        script: index,
        package: package.name(),
    })?;
    progress.ran.fetch_add(1, Ordering::Relaxed);
    let ended = runner.run(ScriptRun {
        package: &package,
        dir: &dir,
        event: script.event.name(),
        marks: runner.base.dependency_marks(script, project),
        stdio: runner.dependency_stdio(),
        capture_output: !script.optional,
    });
    runner.tell(&LifecycleNotice::Finished { script: index })?;
    match ended {
        Err(LifecycleError::Script(failure)) if script.optional => {
            progress.trash(script);
            runner.tell(&LifecycleNotice::OptionalFailed {
                script: index,
                message: failure.message(),
            })
        }
        ended => ended,
    }
}
