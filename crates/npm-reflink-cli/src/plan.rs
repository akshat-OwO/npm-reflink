use std::{path::PathBuf, process::ExitCode};

use npm_reflink_core::{
    eligibility::{evaluate_dir, group_reasons},
    fast_path::{FastPathOptions, all_reasons},
};

use crate::{
    cli::PlanArgs,
    runtime_env::{ResolvedEnv, resolve_runtime_env},
    stdio::{errln, print_out},
};

pub(crate) fn run_plan(args: PlanArgs) -> ExitCode {
    let (cwd, resolved) = resolve_runtime_env(args.runtime);
    if args.all_reasons {
        return run_plan_all_reasons(cwd, resolved, args.npm_argv, args.json);
    }
    let decision = evaluate_dir(
        &cwd,
        &args.npm_argv,
        resolved.platform,
        &resolved.env,
        resolved.home.as_deref(),
        resolved.runtime.as_ref(),
    );

    match serde_json::to_string_pretty(&decision) {
        Ok(json) => print_out(&format!("{json}\n"), ExitCode::SUCCESS),
        Err(err) => {
            errln!("failed to serialize plan decision: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run_plan_all_reasons(
    cwd: PathBuf,
    resolved: ResolvedEnv,
    npm_argv: Vec<String>,
    json: bool,
) -> ExitCode {
    let opts = FastPathOptions {
        cwd,
        npm_major: None,
        command: None,
        npm_argv,
        platform: resolved.platform,
        env: resolved.env,
        home: resolved.home,
        runtime: resolved.runtime,
        store_dir: None,
        cacache_dir: None,
        fallback_on_root_scripts: false,
        git: None,
        debug: false,
        defer_delete: false,
        prefetch: false,
        resolved_lockfile: None,
        confirmed_by_npm: false,
    };
    let reasons = all_reasons(&opts);
    let status = if reasons.is_empty() {
        "eligible"
    } else {
        "ineligible"
    };

    if json {
        let out = serde_json::json!({ "status": status, "reasons": reasons });
        return match serde_json::to_string_pretty(&out) {
            Ok(json) => print_out(&format!("{json}\n"), ExitCode::SUCCESS),
            Err(err) => {
                errln!("failed to serialize plan reasons: {err}");
                ExitCode::FAILURE
            }
        };
    }

    if reasons.is_empty() {
        return print_out(
            "Eligible for the Fast-Path Install. The Package Store and the existing \
             `node_modules` are not checked.\n",
            ExitCode::SUCCESS,
        );
    }
    let count = reasons.len();
    let noun = if count == 1 { "reason" } else { "reasons" };
    let mut text = format!("Not eligible for the Fast-Path Install ({count} {noun}):\n");
    for group in group_reasons(&reasons) {
        text.push_str(&format!("  - {group}\n"));
    }
    print_out(&text, ExitCode::SUCCESS)
}
