use std::{collections::BTreeSet, ops::ControlFlow};

use super::RunCtx;
use crate::{eligibility::IneligibleReason, fast_path::result::FastPathResult};

pub(super) fn take_unread(
    ctx: &mut RunCtx<'_>,
    unread_before: &BTreeSet<String>,
) -> ControlFlow<FastPathResult, BTreeSet<String>> {
    let skips = &mut ctx.plan.unpack_skips;
    let unread = std::mem::take(&mut skips.unread_bundlers);
    ctx.reads_bundles = !unread.is_empty() && unread != *unread_before;
    let still_unread = skips.unread_shrinkwrap.take();
    match still_unread.filter(|_| !ctx.reads_bundles) {
        Some(path) => leave_to_npm(ctx, path),
        None => ControlFlow::Continue(unread),
    }
}

pub(super) fn reads_only_bundlers(ctx: &RunCtx<'_>, required_nm_roots: &BTreeSet<String>) -> bool {
    ctx.reads_bundles
        && !ctx.plan_only
        && (ctx.plan.unpack_skips.reads_shrinkwraps_first || ctx.updates_tree(required_nm_roots))
}

pub(super) fn trust_installed_shrinkwrap_only_in_noops(
    ctx: &mut RunCtx<'_>,
) -> ControlFlow<FastPathResult> {
    match ctx.plan.unpack_skips.installed_shrinkwrap.take() {
        Some(path) => leave_to_npm(ctx, path),
        None => ControlFlow::Continue(()),
    }
}

fn leave_to_npm<T>(ctx: &RunCtx<'_>, path: String) -> ControlFlow<FastPathResult, T> {
    let reason = IneligibleReason::NestedShrinkwrap { path };
    ControlFlow::Break(ctx.emit_fallback(&reason.to_string()))
}
