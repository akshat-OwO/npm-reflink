use std::{
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::{Mutex, mpsc},
};

use npm_reflink_fs::StagingOwner;

use super::test_delay;
use crate::stdio::errln;

pub(crate) fn parse_staging_tag(raw: &str) -> Result<String, String> {
    if (16..=64).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(raw.to_owned())
    } else {
        Err("expected 16 to 64 lowercase hex digits".to_owned())
    }
}

#[derive(Debug)]
pub(super) struct SessionStagingOwner {
    pub(super) cwd: PathBuf,
    pub(super) tag: String,
    pub(super) debug: bool,
    pub(super) gate: Option<Mutex<PublicationGate>>,
}

#[derive(Debug)]
pub(super) struct PublicationGate {
    pub(super) grants: mpsc::Receiver<()>,
    pub(super) granted: Option<bool>,
}

impl SessionStagingOwner {
    fn notice(&self, notice: &serde_json::Value) -> io::Result<()> {
        let mut out = io::stdout().lock();
        writeln!(out, "{notice}")?;
        out.flush()
    }
}

impl StagingOwner for SessionStagingOwner {
    fn tag(&self) -> &str {
        &self.tag
    }

    fn announce_staging(&self, staging: &Path) -> io::Result<()> {
        let rel = staging
            .strip_prefix(&self.cwd)
            .ok()
            .and_then(|rel| {
                rel.components()
                    .map(|component| match component {
                        std::path::Component::Normal(part) => part.to_str(),
                        _ => None,
                    })
                    .collect::<Option<Vec<_>>>()
            })
            .filter(|parts| !parts.is_empty())
            .ok_or_else(|| {
                io::Error::other(format!(
                    "staging tree {} is not a plain path under the project",
                    staging.display()
                ))
            })?;
        self.notice(&serde_json::json!({ "notice": "staging", "path": rel.join("/") }))
    }

    fn begin_publication(&self) -> io::Result<()> {
        let Some(gate) = &self.gate else {
            return Ok(());
        };
        let mut gate = gate
            .lock()
            .map_err(|_| io::Error::other("publication gate poisoned"))?;
        let granted = match gate.granted {
            Some(granted) => granted,
            None => {
                let asked = std::time::Instant::now();
                let granted = self
                    .notice(&serde_json::json!({ "notice": "publishing" }))
                    .is_ok()
                    && gate.grants.recv().is_ok();
                gate.granted = Some(granted);
                if self.debug {
                    errln!(
                        "[npm-reflink] prefetch session: publication {} in {:.2}ms",
                        if granted { "granted" } else { "refused" },
                        asked.elapsed().as_secs_f64() * 1000.0
                    );
                }
                if granted {
                    test_delay("NPM_REFLINK_TEST_SESSION_PUBLISH_DELAY_MS");
                }
                granted
            }
        };
        if granted {
            Ok(())
        } else {
            Err(io::Error::other(
                "the hook ended the session before it published",
            ))
        }
    }
}
