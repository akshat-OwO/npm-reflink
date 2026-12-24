use std::process::ExitCode;

use npm_reflink_core::{
    bin_links::{PlannedBinLink, fix_replaced_bins, relink_bins},
    eligibility::InstallCommand,
    fast_path::{PublishedTree, rollback_publication},
};
use npm_reflink_fs::Materializer;

use crate::{
    cli::{RelinkBinsArgs, RollbackPublicationArgs},
    stdio::{errln, print_out},
};

pub(crate) fn run_rollback_publication_cmd(args: RollbackPublicationArgs) -> ExitCode {
    let command = match args.command.as_str() {
        "ci" | "clean-install" => InstallCommand::Ci,
        "install" | "i" | "add" => InstallCommand::Install,
        other => {
            errln!("npm-reflink rollback-publication: unsupported command `{other}`");
            return ExitCode::FAILURE;
        }
    };
    let trees: Vec<PublishedTree> = match serde_json::from_reader(std::io::stdin().lock()) {
        Ok(trees) => trees,
        Err(err) => {
            errln!("npm-reflink rollback-publication: invalid published trees JSON: {err}");
            return ExitCode::FAILURE;
        }
    };
    match rollback_publication(&args.cwd, command, &trees, &Materializer::new()) {
        Ok(outcome) => match serde_json::to_string(&outcome) {
            Ok(json) => print_out(&format!("{json}\n"), ExitCode::SUCCESS),
            Err(err) => {
                errln!("failed to serialize rollback outcome: {err}");
                ExitCode::FAILURE
            }
        },
        Err(err) => {
            errln!("npm-reflink rollback-publication internal error: {err}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn run_relink_bins_cmd(args: &RelinkBinsArgs) -> ExitCode {
    let links: Vec<PlannedBinLink> = match serde_json::from_reader(std::io::stdin().lock()) {
        Ok(links) => links,
        Err(err) => {
            errln!("npm-reflink relink-bins: invalid links JSON: {err}");
            return ExitCode::FAILURE;
        }
    };
    let umask = npm_reflink_fs::process_umask();
    match fix_replaced_bins(&args.cwd, &links, umask)
        .and_then(|()| relink_bins(&args.cwd, &links, umask))
    {
        Ok(relinked) => print_out(&format!("{relinked}\n"), ExitCode::SUCCESS),
        Err(err) => {
            errln!("npm-reflink relink-bins: {err}");
            ExitCode::FAILURE
        }
    }
}
