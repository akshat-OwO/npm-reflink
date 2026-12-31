use std::{collections::BTreeSet, fs};

use crate::{
    eligibility::{InstallCommand, written_workspaces},
    fast_path::{
        linked_folders::locked_nested_trees,
        materializer::PackageMaterializer,
        options::{FastPathOptions, debug_log},
    },
};

pub(super) fn recover_interrupted(
    opts: &FastPathOptions,
    materializer: &dyn PackageMaterializer,
    owned: &BTreeSet<String>,
) {
    let nested_trees = || {
        let workspaces = written_workspaces(
            &opts.cwd,
            opts.command.as_deref(),
            &opts.npm_argv,
            opts.platform.clone(),
            &opts.env,
            opts.home.as_deref(),
            opts.runtime.as_ref(),
            owned,
        )?;
        let mut trees: BTreeSet<String> = workspaces
            .iter()
            .map(|workspace| format!("{workspace}/node_modules"))
            .collect();
        let root = fs::canonicalize(&opts.cwd).ok()?;
        trees.extend(locked_nested_trees(&opts.cwd).into_iter().filter(|tree| {
            tree.strip_suffix("/node_modules")
                .map(|folder| root.join(folder))
                .is_some_and(|folder| fs::canonicalize(&folder).is_ok_and(|real| real == folder))
        }));
        Some(trees.iter().map(|tree| opts.cwd.join(tree)).collect())
    };
    let keep_user_entries =
        opts.command.as_deref().and_then(InstallCommand::parse) != Some(InstallCommand::Ci);
    let recovered = materializer.recover_interrupted(
        &opts.cwd.join("node_modules"),
        keep_user_entries,
        &nested_trees,
    );
    if !opts.debug {
        return;
    }
    match recovered {
        Ok(recovery) => {
            if recovery.cleaned {
                debug_log(format_args!(
                    "[npm-reflink] recovery: removed what an interrupted install left behind"
                ));
            }
            for kept in &recovery.kept {
                debug_log(format_args!(
                    "[npm-reflink] recovery: kept {}, whose dot entries exist in node_modules too",
                    kept.display()
                ));
            }
        }
        Err(err) => debug_log(format_args!("[npm-reflink] recovery failed: {err}")),
    }
}
