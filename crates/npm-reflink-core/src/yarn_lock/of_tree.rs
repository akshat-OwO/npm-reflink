use super::*;
use crate::fast_path::{FsIdentity, fs_identity};

#[derive(Debug)]
pub(crate) struct YarnLockOfTree {
    pub(super) text: String,
    pub(super) hidden_lockfile: FsIdentity,
}

impl YarnLockOfTree {
    pub(crate) fn is_worth_making(cwd: &Path, plan: &Plan) -> bool {
        let modified = |file: &str| fs::metadata(cwd.join(file)).and_then(|meta| meta.modified());
        npm_updates_yarn_lock(cwd, plan.command, plan.install_strategy)
            && match (modified(HIDDEN_LOCKFILE_REL), modified("package-lock.json")) {
                (Ok(hidden), Ok(lockfile)) => hidden >= lockfile,
                _ => false,
            }
    }

    pub(crate) fn make(
        cwd: &Path,
        lockfile_raw: &str,
        plan: &Plan,
        manifests: &ProjectManifests<'_>,
    ) -> Option<Self> {
        let hidden_lockfile = fs_identity(&cwd.join(HIDDEN_LOCKFILE_REL))?;
        let text = updated_yarn_lock(cwd, lockfile_raw, None, None, plan, manifests)?;
        Some(Self {
            text,
            hidden_lockfile,
        })
    }

    pub(crate) fn if_current(self, cwd: &Path) -> Option<String> {
        let now = fs_identity(&cwd.join(HIDDEN_LOCKFILE_REL));
        (now == Some(self.hidden_lockfile)).then_some(self.text)
    }
}
