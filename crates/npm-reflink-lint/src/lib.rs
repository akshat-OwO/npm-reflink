pub mod classify;
pub mod lex;
mod report;
pub mod rules;
pub mod strip;
pub mod walk;

use std::{
    fs,
    path::{Path, PathBuf},
};

pub use report::{FileError, LintError, Report, Rule, Violation};

use crate::{classify::HOOK_DIR, rules::FileCtx};

pub fn lint(root: &Path, scope: &[PathBuf]) -> Result<Report, LintError> {
    let scope: Vec<PathBuf> = if scope.is_empty() {
        vec![root.join("crates")]
    } else {
        scope.iter().map(|p| root.join(p)).collect()
    };
    for path in &scope {
        if !path.starts_with(root) {
            return Err(LintError::Usage(format!(
                "{} is outside the workspace {}",
                path.display(),
                root.display()
            )));
        }
        if !path.exists() {
            return Err(LintError::Usage(format!(
                "{} does not exist",
                path.display()
            )));
        }
    }
    let mut report = Report::default();
    for path in walk::lintable(&scope)? {
        check_path(root, &path, &mut report)?;
    }
    let hook = root.join(HOOK_DIR);
    if hook.is_dir()
        && scope
            .iter()
            .any(|p| hook.starts_with(p) || p.starts_with(&hook))
    {
        let tree = rules::HookTree::load(&hook)?;
        report.violations.extend(rules::check_hook(&tree));
    }
    report.violations.sort();
    report.errors.sort();
    Ok(report)
}

fn check_path(root: &Path, path: &Path, report: &mut Report) -> Result<(), LintError> {
    let rel = classify::rel_path(Some(root), path);
    let Some(class) = classify::classify(&rel) else {
        return Ok(());
    };
    let bytes = fs::read(path).map_err(LintError::io(path))?;
    report.files += 1;
    let Ok(src) = String::from_utf8(bytes) else {
        report.errors.push(FileError {
            path: rel,
            line: 1,
            message: "file is not valid UTF-8".to_owned(),
        });
        return Ok(());
    };
    report
        .violations
        .extend(rules::check_size(&rel, &src, class));
    match lex::lex(class.lang, &src) {
        Ok(tokens) => report.violations.extend(rules::check_tokens(&FileCtx {
            rel: &rel,
            src: &src,
            tokens: &tokens,
            class,
        })),
        Err(error) => report.errors.push(FileError {
            path: rel.clone(),
            line: error.line,
            message: error.message,
        }),
    }
    if classify::is_src_test_pattern(&rel) {
        let read = |r: &str| fs::read_to_string(root.join(r)).ok();
        report
            .violations
            .extend(rules::check_test_file(&rel, &read));
    }
    Ok(())
}
