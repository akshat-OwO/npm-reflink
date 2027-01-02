use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    rc::Rc,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
};

use super::{
    LifecycleError, LifecycleHost, LifecycleJob, LifecycleNotice, LoggedRun, Runner, RunningScript,
    ScriptFailure, ScriptRun, package::ScriptPackage, resolve_path,
};
use crate::{
    bin_links::relink_replaced_bins,
    eligibility::is_project_root,
    fast_path::{BinPhase, PlannedScript},
};

pub(super) fn run_plan<H: LifecycleHost>(
    runner: &Runner<'_, H>,
    progress: &PlanProgress,
) -> Result<usize, LifecycleError> {
    let job = runner.job;
    let packages = packages_before_scripts(job)?;
    let mut bin_phases = job.bin_phases.iter().peekable();
    let mut saves_builds = job.saves_builds;
    for batch in script_batches(&job.scripts, &job.bin_phases) {
        while let Some(phase) = bin_phases.next_if(|phase| phase.before <= batch.start) {
            link_bins(runner, phase, progress)?;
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
        run_batch(runner, &packages, batch, progress)?;
    }
    for phase in bin_phases {
        link_bins(runner, phase, progress)?;
    }
    Ok(progress.ran.load(Ordering::Relaxed))
}

#[derive(Default)]
pub(super) struct PlanProgress {
    trashed: Mutex<BTreeSet<String>>,
    ran: AtomicUsize,
    log: Mutex<Vec<LoggedRun>>,
    also_failed: Mutex<Vec<ScriptFailure>>,
}

impl PlanProgress {
    pub(super) fn into_log_and_other_failures(self) -> (Vec<LoggedRun>, Vec<ScriptFailure>) {
        let log = self.log.into_inner();
        let also_failed = self.also_failed.into_inner();
        (
            log.unwrap_or_else(PoisonError::into_inner),
            also_failed.unwrap_or_else(PoisonError::into_inner),
        )
    }

    fn log(&self, run: LoggedRun) {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(run);
    }

    fn log_start(&self, script: usize, run: &ScriptFailure) {
        self.log(LoggedRun::Started {
            script,
            package_id: run.package_id.clone(),
            command: run.command.clone(),
        });
    }

    fn log_end(&self, script: usize, outcome: &Result<(), LifecycleError>) {
        let (code, signal, spawn_errno) = match outcome {
            Ok(()) => (Some(0), None, None),
            Err(LifecycleError::Script(failure)) => {
                (failure.code, failure.signal, failure.spawn_errno)
            }
            Err(_) => return,
        };
        self.log(LoggedRun::Ended {
            script,
            code,
            signal,
            spawn_errno,
        });
    }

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

fn packages_before_scripts(
    job: &LifecycleJob,
) -> Result<BTreeMap<usize, Rc<ScriptPackage>>, LifecycleError> {
    let mut by_dir: BTreeMap<&str, Rc<ScriptPackage>> = BTreeMap::new();
    let mut by_script = BTreeMap::new();
    for (index, script) in job.scripts.iter().enumerate() {
        if !script.is_workspace && job.built.contains(&script.location) {
            continue;
        }
        let package = match by_dir.get(script.cwd_rel.as_str()) {
            Some(package) => Rc::clone(package),
            None => {
                let package = Rc::new(package_of(job, script)?);
                by_dir.insert(&script.cwd_rel, Rc::clone(&package));
                package
            }
        };
        by_script.insert(index, package);
    }
    Ok(by_script)
}

fn package_of(job: &LifecycleJob, script: &PlannedScript) -> Result<ScriptPackage, LifecycleError> {
    let bin_dir = Some(job.bin_dir_step());
    if let Some(source) = &script.bundled_manifest_dir {
        return ScriptPackage::of_project(source, bin_dir);
    }
    let dir = resolve_path(&job.project, &script.cwd_rel);
    if is_project_root(&script.cwd_rel) {
        return ScriptPackage::of_project(&dir, bin_dir);
    }
    Ok(match &script.manifest {
        Some(manifest) => ScriptPackage::installed(&dir).with_manifest(manifest),
        None => ScriptPackage::of_project(&dir, bin_dir)
            .unwrap_or_else(|_| ScriptPackage::installed(&dir)),
    })
}

fn run_batch<H: LifecycleHost>(
    runner: &Runner<'_, H>,
    packages: &BTreeMap<usize, Rc<ScriptPackage>>,
    batch: Range<usize>,
    progress: &PlanProgress,
) -> Result<(), LifecycleError> {
    let queue: Vec<(usize, &ScriptPackage)> = packages
        .range(batch)
        .map(|(&index, package)| (index, package.as_ref()))
        .collect();
    let limit = runner.job.concurrency.get();
    if limit <= 1 || queue.len() <= 1 {
        for (index, package) in queue {
            match start_planned_script(runner, package, index, progress)? {
                StartedScript::Done => {}
                StartedScript::Running(running) => {
                    let (ended, failure, inherits) = running.wait();
                    complete_planned_script(runner, index, progress, ended, failure, inherits)?;
                }
            }
        }
        return Ok(());
    }
    let mut failures = BatchFailures::default();
    thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        let mut pending = queue.into_iter();
        let mut in_flight = 0usize;
        let mut said_failing = false;
        loop {
            while failures.first.is_none() && in_flight < limit {
                let Some((index, package)) = pending.next() else {
                    break;
                };
                match start_planned_script(runner, package, index, progress) {
                    Ok(StartedScript::Done) => {}
                    Ok(StartedScript::Running(running)) => {
                        in_flight += 1;
                        let tx = tx.clone();
                        scope.spawn(move || {
                            let (ended, failure, inherits) = running.wait();
                            let _ = tx.send((index, ended, failure, inherits));
                        });
                    }
                    Err(err) => failures.add(index, err),
                }
            }
            if in_flight == 0 {
                break;
            }
            if failures.first.is_some() && !said_failing {
                said_failing = true;
                if runner.tell(&LifecycleNotice::Failing).is_err() {
                    break;
                }
            }
            let Ok((index, ended, failure, inherits)) = rx.recv() else {
                break;
            };
            in_flight -= 1;
            if let Err(err) =
                complete_planned_script(runner, index, progress, ended, failure, inherits)
            {
                failures.add(index, err);
            }
        }
    });
    let Some(first) = failures.first else {
        return Ok(());
    };
    progress
        .also_failed
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .extend(failures.others.into_values());
    Err(first)
}

#[derive(Default)]
struct BatchFailures {
    first: Option<LifecycleError>,
    others: BTreeMap<usize, ScriptFailure>,
}

impl BatchFailures {
    fn add(&mut self, index: usize, err: LifecycleError) {
        if self.first.is_none() {
            self.first = Some(err);
        } else if let LifecycleError::Script(failure) = err {
            self.others.insert(index, *failure);
        }
    }
}

enum StartedScript {
    Done,
    Running(Box<RunningScript>),
}

fn start_planned_script<H: LifecycleHost>(
    runner: &Runner<'_, H>,
    package: &ScriptPackage,
    index: usize,
    progress: &PlanProgress,
) -> Result<StartedScript, LifecycleError> {
    let script = &runner.job.scripts[index];
    if progress.is_trashed(&script.location) {
        runner.tell(&LifecycleNotice::Skipped { script: index })?;
        return Ok(StartedScript::Done);
    }
    let project = &runner.job.project;
    let dir = resolve_path(project, &script.cwd_rel);
    crate::fault::point("run-scripts-before-started");
    runner.tell(&LifecycleNotice::Started {
        script: index,
        package: package.name(),
    })?;
    progress.ran.fetch_add(1, Ordering::Relaxed);
    match runner.start(ScriptRun {
        package,
        dir: &dir,
        event: script.event.name(),
        marks: runner.base.dependency_marks(script, project),
        stdio: runner.dependency_stdio(),
        capture_output: !script.optional,
    }) {
        Ok(Some(running)) => {
            progress.log_start(index, &running.failure);
            Ok(StartedScript::Running(Box::new(running)))
        }
        Ok(None) => {
            runner.tell(&LifecycleNotice::Finished { script: index })?;
            Ok(StartedScript::Done)
        }
        Err(err) => {
            if let LifecycleError::Script(failure) = &err {
                progress.log_start(index, failure);
            }
            let outcome = Err(err);
            progress.log_end(index, &outcome);
            runner.tell(&LifecycleNotice::Finished { script: index })?;
            handle_script_outcome(runner, index, progress, outcome)?;
            Ok(StartedScript::Done)
        }
    }
}

fn complete_planned_script<H: LifecycleHost>(
    runner: &Runner<'_, H>,
    index: usize,
    progress: &PlanProgress,
    ended: std::io::Result<super::process::Ended>,
    failure: ScriptFailure,
    inherits: bool,
) -> Result<(), LifecycleError> {
    let outcome = runner.finish(ended, failure, inherits);
    progress.log_end(index, &outcome);
    runner.tell(&LifecycleNotice::Finished { script: index })?;
    handle_script_outcome(runner, index, progress, outcome)
}

fn handle_script_outcome<H: LifecycleHost>(
    runner: &Runner<'_, H>,
    index: usize,
    progress: &PlanProgress,
    outcome: Result<(), LifecycleError>,
) -> Result<(), LifecycleError> {
    let script = &runner.job.scripts[index];
    match outcome {
        Err(LifecycleError::Script(failure)) if script.optional => {
            if script.omitted_link {
                return Ok(());
            }
            progress.trash(script);
            runner.tell(&LifecycleNotice::OptionalFailed {
                script: index,
                message: failure.message(),
            })
        }
        outcome => outcome,
    }
}
