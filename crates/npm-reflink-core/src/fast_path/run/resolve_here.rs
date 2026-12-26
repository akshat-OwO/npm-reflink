use std::{collections::BTreeSet, time::Instant};

use super::Resolution;
use crate::{
    counters::{self, Counter},
    eligibility::{EvaluatedDir, ProjectInputs, could_resolve_here, evaluate_resolving_here},
    fast_path::options::{FastPathOptions, debug_log, ms},
};

pub(super) fn resolve_here(
    opts: &FastPathOptions,
    evaluated: &EvaluatedDir,
    owned: &BTreeSet<String>,
    resolution: &mut Resolution,
) -> Option<EvaluatedDir> {
    if *resolution != Resolution::HereIfPossible
        || opts.post_resolve()
        || opts.confirmed_by_npm
        || !could_resolve_here(evaluated)
    {
        return None;
    }
    counters::inc(Counter::Stage4Resolve);
    let started = Instant::now();
    let resolved = evaluate_resolving_here(
        &ProjectInputs {
            cwd: &opts.cwd,
            command: opts.command.as_deref(),
            npm_argv: &opts.npm_argv,
            platform: &opts.platform,
            env: &opts.env,
            home: opts.home.as_deref(),
            runtime: opts.runtime.as_ref(),
            dirs: &opts.integrity_dirs(),
            owned,
        },
        evaluated.lockfile_raw.as_deref(),
    );
    if opts.debug {
        let outcome = match &resolved {
            Ok(_) => "resolved".to_owned(),
            Err(why) => format!("left to npm ({why})"),
        };
        debug_log(format_args!(
            "[npm-reflink] in-process resolver: {outcome} time={:.2}ms",
            ms(started.elapsed())
        ));
    }
    let resolved = resolved.ok()?;
    *resolution = Resolution::Here;
    Some(resolved)
}
