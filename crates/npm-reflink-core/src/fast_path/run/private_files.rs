use std::{collections::BTreeSet, time::Instant};

use super::RunCtx;
use crate::{
    cacache::UsedEntries,
    eligibility::Plan,
    fast_path::{
        materialize::collect_top_nm_roots,
        options::{debug_log, ms},
        own_files::{Checked, OwnFiles, ProjectLock, note_entries_in_use},
        store_access::{open_cacache_bridge, open_store},
    },
    umask::Umask,
};

pub(super) fn own_files<'a>(ctx: &RunCtx<'a>, planned: BTreeSet<String>) -> OwnFiles<'a> {
    OwnFiles::new(
        &ctx.opts.cwd,
        planned,
        ctx.materializer,
        Umask::new(ctx.plan.npm_umask),
    )
}

pub(super) fn trees_with_own_files(ctx: &RunCtx<'_>, plan: &Plan) -> Option<BTreeSet<String>> {
    let start = Instant::now();
    let checked = own_files(ctx, collect_top_nm_roots(plan)).check();
    if ctx.opts.debug {
        let found = match &checked {
            Ok(checked) if checked.recorded => "recorded".to_owned(),
            Ok(checked) if checked.is_done() => "every file is its own".to_owned(),
            Ok(checked) => format!("{} shared files", checked.shared),
            Err(why) => why.clone(),
        };
        debug_log(format_args!(
            "[npm-reflink] own files: {found}, checked in {:.2}ms",
            ms(start.elapsed())
        ));
    }
    checked
        .ok()
        .filter(Checked::is_done)
        .map(|checked| checked.trees)
}

pub(super) fn give_own_files_before_scripts(ctx: &RunCtx<'_>) -> Option<BTreeSet<String>> {
    give_own_files_before_scripts_for_plan(ctx, &ctx.plan, ProjectLock::Take)
}

pub(super) fn give_own_files_before_scripts_for_plan(
    ctx: &RunCtx<'_>,
    plan: &Plan,
    lock: ProjectLock,
) -> Option<BTreeSet<String>> {
    let start = Instant::now();
    let given = own_files(ctx, collect_top_nm_roots(plan)).give_what_can_be_read(lock);
    if ctx.opts.debug {
        let done = match &given {
            Ok(given) if given.recorded => "recorded".to_owned(),
            Ok(given) => format!("copied {} files", given.files),
            Err(why) => format!("some may still be shared: {why}"),
        };
        debug_log(format_args!(
            "[npm-reflink] own files: {done}, before scripts in {:.2}ms",
            ms(start.elapsed())
        ));
    }
    given.ok().map(|given| given.trees)
}

pub(super) fn entries_scripts_may_change(ctx: &RunCtx<'_>) -> Option<UsedEntries> {
    let store = open_store(ctx.opts, ctx.materializer.tree_copier()).ok()?;
    let bridge = open_cacache_bridge(store, ctx.opts, &ctx.config).ok()?;
    note_entries_in_use(&ctx.opts.cwd, bridge.store());
    bridge.take_used()
}
