use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

use super::strip_source;
use crate::{LintError, classify, lex::Lang, walk};

#[derive(Debug, Default)]
pub struct StripSummary {
    pub stripped: Vec<String>,
    pub unchanged: usize,
    pub failed: Vec<String>,
    pub node_checked: usize,
    pub node_missing: bool,
}

pub fn strip_paths(root: Option<&Path>, paths: &[PathBuf]) -> Result<StripSummary, LintError> {
    let mut summary = StripSummary::default();
    for path in walk::lintable(paths)? {
        let rel = classify::rel_path(root, &path);
        let Some(lang) = Lang::of(&path) else {
            continue;
        };
        let src = match fs::read_to_string(&path) {
            Ok(src) => src,
            Err(e) => {
                summary.failed.push(format!("{rel}: {e}"));
                continue;
            }
        };
        match strip_source(lang, &rel, &src) {
            Ok(None) => summary.unchanged += 1,
            Ok(Some(text)) => match commit(&path, lang, &text, &mut summary)? {
                None => summary.stripped.push(rel),
                Some(why) => summary.failed.push(format!("{rel}: {why}")),
            },
            Err(e) => summary.failed.push(format!("{rel}: {e}")),
        }
    }
    Ok(summary)
}

fn temp_sibling(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(".{name}.strip-tmp.{ext}"))
}

fn commit(
    path: &Path,
    lang: Lang,
    text: &str,
    summary: &mut StripSummary,
) -> Result<Option<String>, LintError> {
    let tmp = temp_sibling(path);
    fs::write(&tmp, text).map_err(LintError::io(&tmp))?;
    match verify(path, &tmp, lang, summary) {
        Ok(None) => fs::rename(&tmp, path)
            .map(|()| None)
            .map_err(LintError::io(path)),
        other => {
            if let Err(e) = fs::remove_file(&tmp)
                && e.kind() != io::ErrorKind::NotFound
            {
                return Err(LintError::io(&tmp)(e));
            }
            other
        }
    }
}

fn verify(
    path: &Path,
    tmp: &Path,
    lang: Lang,
    summary: &mut StripSummary,
) -> Result<Option<String>, LintError> {
    let permissions = fs::metadata(path)
        .map_err(LintError::io(path))?
        .permissions();
    fs::set_permissions(tmp, permissions).map_err(LintError::io(tmp))?;
    if lang != Lang::Js || summary.node_missing {
        return Ok(None);
    }
    match Command::new("node").arg("--check").arg(tmp).output() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            summary.node_missing = true;
            Ok(None)
        }
        Err(e) => Err(LintError::io(Path::new("node"))(e)),
        Ok(output) if output.status.success() => {
            summary.node_checked += 1;
            Ok(None)
        }
        Ok(output) => Ok(Some(format!(
            "node --check failed on the stripped text: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ))),
    }
}
