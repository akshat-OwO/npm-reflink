use std::{fs, io, path::Path, time::SystemTime};

use serde_json::Value;

use crate::{
    eligibility::Plan,
    hidden_lockfile::{
        HIDDEN_LOCKFILE_REL, HiddenLockfileError, SW_KEY_ORDER, SkipEntries, SourceOrder,
        hidden_lockfile_format, hidden_lockfile_needs_format, is_tree_up_to_date,
        stringify_nice_like,
    },
    json_format::JsonFormat,
    lockfile::ProjectManifests,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HiddenLockfileRewrite {
    Rewritten,
    AlreadyCurrent,
    TreeChanged,
}

pub fn rewrite_hidden_lockfile_format(
    cwd: &Path,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
) -> Result<HiddenLockfileRewrite, HiddenLockfileError> {
    if !is_tree_up_to_date(cwd, plan, manifests) {
        return Ok(HiddenLockfileRewrite::TreeChanged);
    }
    if !hidden_lockfile_needs_format(cwd, plan, manifests)? {
        return Ok(HiddenLockfileRewrite::AlreadyCurrent);
    }
    let path = cwd.join(HIDDEN_LOCKFILE_REL);
    let io_err = |operation, source| HiddenLockfileError::Io {
        operation,
        path: path.clone(),
        source,
    };
    let text = fs::read_to_string(&path).map_err(|err| io_err("read", err))?;
    let value: Value =
        serde_json::from_str(&text).map_err(|source| HiddenLockfileError::ParseExisting {
            path: path.clone(),
            source,
        })?;
    let rendered = stringify_nice_like(
        SourceOrder::of(&text),
        &value,
        SW_KEY_ORDER,
        &hidden_lockfile_format(plan, manifests),
    )?;
    replace_file(&path, &rendered).map_err(|err| io_err("replace", err))?;
    Ok(HiddenLockfileRewrite::Rewritten)
}

pub(crate) fn keep_listed_skips(
    formatted: String,
    (current, lockfile_raw): (&str, &str),
    skip_entries: SkipEntries,
    plan: &Plan,
    manifests: &ProjectManifests<'_>,
) -> Result<String, HiddenLockfileError> {
    if skip_entries == SkipEntries::NotListed {
        return Ok(formatted);
    }
    let parse = |text: &str| {
        serde_json::from_str::<Value>(text)
            .map_err(|source| HiddenLockfileError::ParseSource { source })
    };
    let mut kept = parse(&formatted)?;
    let current = parse(current)?;
    let lockfile = if skip_entries == SkipEntries::AddsBundled {
        parse(lockfile_raw)?
    } else {
        Value::Null
    };
    if let Some(packages) = kept.get_mut("packages").and_then(Value::as_object_mut) {
        for loc in &plan.listed_skips {
            let listed = current["packages"].get(loc);
            let survives = plan.unpack_skips.never_marked.contains(loc)
                || listed.is_some_and(|entry| entry["ideallyInert"] == true);
            let entry = match skip_entries {
                SkipEntries::DropsBundled if !survives => None,
                SkipEntries::AddsBundled => listed.or_else(|| lockfile["packages"].get(loc)),
                _ => listed,
            };
            if let Some(entry) = entry {
                packages.insert(loc.clone(), entry.clone());
            }
        }
    }
    stringify_nice_like(
        SourceOrder::of(&formatted),
        &kept,
        SW_KEY_ORDER,
        &hidden_lockfile_format(plan, manifests),
    )
}

pub(super) static REPLACE_TMP_SEQ: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

fn replace_file(path: &Path, content: &str) -> io::Result<()> {
    use std::io::Write as _;

    let permissions = fs::metadata(path)?.permissions();
    let tmp = path.with_file_name(format!(
        ".npm-reflink-hidden-lockfile-{}-{}.tmp",
        std::process::id(),
        REPLACE_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    let published = (|| {
        file.write_all(content.as_bytes())?;
        file.set_permissions(permissions)?;
        fs::rename(&tmp, path)
    })();
    if let Err(err) = published {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    file.set_modified(SystemTime::now())
}

pub(super) fn starts_in_format(path: &Path, format: &JsonFormat) -> io::Result<bool> {
    use std::io::Read as _;

    let newline = format.newline();
    let expected = format!("{{{newline}{}\"", format.indent().replace('\n', newline));
    let mut head = vec![0; expected.len()];
    match fs::File::open(path)?.read_exact(&mut head) {
        Ok(()) => Ok(head == expected.as_bytes()),
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(err) => Err(err),
    }
}
