use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use crate::{LintError, classify::excluded_dir, lex::Lang};

pub fn lintable(paths: &[PathBuf]) -> Result<BTreeSet<PathBuf>, LintError> {
    let mut out = BTreeSet::new();
    for path in paths {
        visit(path, true, |p| Lang::of(p).is_some(), &mut out)?;
    }
    Ok(out)
}

pub fn files(dir: &Path) -> Result<BTreeSet<PathBuf>, LintError> {
    let mut out = BTreeSet::new();
    visit(dir, true, |_| true, &mut out)?;
    Ok(out)
}

fn visit(
    path: &Path,
    explicit: bool,
    keep: fn(&Path) -> bool,
    out: &mut BTreeSet<PathBuf>,
) -> Result<(), LintError> {
    let meta = fs::symlink_metadata(path).map_err(LintError::io(path))?;
    let hidden = !explicit
        && path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('.'));
    if meta.is_dir() {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if !explicit && excluded_dir(name) {
            return Ok(());
        }
        for entry in fs::read_dir(path).map_err(LintError::io(path))? {
            let entry = entry.map_err(LintError::io(path))?;
            visit(&entry.path(), false, keep, out)?;
        }
    } else if meta.is_file() && !hidden && keep(path) {
        out.insert(path.to_path_buf());
    }
    Ok(())
}
