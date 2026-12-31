use super::*;

pub const GROUP_PATHS_SHOWN: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReasonGroup {
    pub summary: String,
    pub items: Vec<String>,
}

impl fmt::Display for ReasonGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.items.is_empty() {
            return f.write_str(&self.summary);
        }
        let count = self.items.len();
        let noun = if count == 1 { "entry" } else { "entries" };
        write!(f, "{}: {count} lockfile {noun}: ", self.summary)?;
        let shown = &self.items[..count.min(GROUP_PATHS_SHOWN)];
        f.write_str(&shown.join(", "))?;
        if count > shown.len() {
            write!(f, ", and {} more", count - shown.len())?;
        }
        Ok(())
    }
}

pub fn group_reasons(reasons: &[IneligibleReason]) -> Vec<ReasonGroup> {
    let mut groups: Vec<ReasonGroup> = Vec::new();
    let mut by_summary: BTreeMap<String, usize> = BTreeMap::new();
    for reason in reasons {
        match (reason.path_free_summary(), reason.group_item()) {
            (Some(summary), Some(item)) => match by_summary.get(&summary) {
                Some(&idx) => groups[idx].items.push(item),
                None => {
                    by_summary.insert(summary.clone(), groups.len());
                    groups.push(ReasonGroup {
                        summary,
                        items: vec![item],
                    });
                }
            },
            _ => groups.push(ReasonGroup {
                summary: reason.to_string(),
                items: Vec::new(),
            }),
        }
    }
    groups
}

pub(crate) trait ReasonSink {
    const STOPS_AT_FIRST: bool;

    fn report(&mut self, reason: IneligibleReason) -> Result<(), IneligibleReason>;

    #[inline]
    fn check<T>(
        &mut self,
        result: Result<T, IneligibleReason>,
        fallback: impl FnOnce() -> T,
    ) -> Result<T, IneligibleReason> {
        match result {
            Ok(value) => Ok(value),
            Err(reason) => {
                self.report(reason)?;
                Ok(fallback())
            }
        }
    }

    #[inline(always)]
    fn unplanned_script_entry(&mut self, _entry: impl FnOnce() -> UnplannedScriptEntry) {}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnplannedScriptEntry {
    pub(crate) path: String,
    pub(crate) name: String,
    pub(crate) version: Option<String>,
    pub(crate) resolved: Option<String>,
    pub(crate) in_bundle: bool,
}

pub(crate) struct FirstReason;

impl ReasonSink for FirstReason {
    const STOPS_AT_FIRST: bool = true;

    #[inline(always)]
    fn report(&mut self, reason: IneligibleReason) -> Result<(), IneligibleReason> {
        Err(reason)
    }
}

#[derive(Debug, Default)]
pub(crate) struct AllReasons {
    pub(crate) reasons: Vec<IneligibleReason>,
    pub(crate) unplanned_scripts: Vec<UnplannedScriptEntry>,
}

impl ReasonSink for AllReasons {
    const STOPS_AT_FIRST: bool = false;

    fn report(&mut self, reason: IneligibleReason) -> Result<(), IneligibleReason> {
        if !self.reasons.contains(&reason) {
            self.reasons.push(reason);
        }
        Ok(())
    }

    fn unplanned_script_entry(&mut self, entry: impl FnOnce() -> UnplannedScriptEntry) {
        self.unplanned_scripts.push(entry());
    }
}
