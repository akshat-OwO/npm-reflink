use super::{
    LifecycleError, LifecycleHost, LifecycleNotice, Runner, ScriptRun, ScriptStdio,
    package::ScriptPackage,
};

const DEPENDENCIES_EVENTS: [&str; 3] = ["predependencies", "dependencies", "postdependencies"];

pub(super) fn run_dependencies_scripts<H: LifecycleHost>(
    runner: &Runner<'_, H>,
    package: &ScriptPackage,
) -> Result<(), LifecycleError> {
    let events: Vec<&str> = DEPENDENCIES_EVENTS
        .into_iter()
        .filter(|event| package.declares(event))
        .collect();
    runner.tell(&LifecycleNotice::DependenciesEvents {
        events: events.iter().map(|&event| event.to_owned()).collect(),
    })?;
    for event in events {
        runner.tell(&LifecycleNotice::DependenciesEvent {
            script_event: event.to_owned(),
        })?;
        runner.run(ScriptRun {
            package,
            dir: &runner.job.project,
            event,
            marks: Vec::new(),
            stdio: runner.dependency_stdio(),
            capture_output: true,
        })?;
    }
    Ok(())
}

pub(super) fn run_root_scripts<H: LifecycleHost>(
    runner: &Runner<'_, H>,
) -> Result<(), LifecycleError> {
    let project = &runner.job.project;
    let bin_dir = runner.job.root_bin_dir_step();
    for event in &runner.job.root_events {
        let package = ScriptPackage::of_project(project, bin_dir)?;
        runner.run(ScriptRun {
            package: &package,
            dir: project,
            event,
            marks: Vec::new(),
            stdio: ScriptStdio::Inherited,
            capture_output: true,
        })?;
    }
    Ok(())
}
