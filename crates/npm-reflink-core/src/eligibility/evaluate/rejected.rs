use super::*;

#[derive(Clone, Copy)]
pub(in crate::eligibility) struct HostChecks<'a> {
    pub(in crate::eligibility) platform: &'a Platform,
    pub(in crate::eligibility) libc: Option<&'a str>,
    pub(in crate::eligibility) engines: bool,
    pub(in crate::eligibility) unpacked: Option<&'a BTreeSet<String>>,
}

struct Requirements<'r, 'a> {
    os: Option<&'r StringOrList<'a>>,
    cpu: Option<&'r StringOrList<'a>>,
    libc: Option<&'r StringOrList<'a>>,
    engines: Option<&'r EnginesField<'a>>,
}

impl<'r, 'a> From<&'r LockfilePackage<'a>> for Requirements<'r, 'a> {
    fn from(entry: &'r LockfilePackage<'a>) -> Self {
        Self {
            os: entry.os.as_ref(),
            cpu: entry.cpu.as_ref(),
            libc: entry.libc.as_ref(),
            engines: entry.engines.as_ref(),
        }
    }
}

impl<'r, 'a> From<&'r Manifest<'a>> for Requirements<'r, 'a> {
    fn from(manifest: &'r Manifest<'a>) -> Self {
        Self {
            os: manifest.os.as_ref(),
            cpu: manifest.cpu.as_ref(),
            libc: manifest.libc.as_ref(),
            engines: manifest.engines.as_ref(),
        }
    }
}

impl HostChecks<'_> {
    #[inline]
    pub(super) fn rejections(
        &self,
        path: &str,
        entry: &LockfilePackage<'_>,
        engine_eval: &mut EngineEvaluator<'_>,
    ) -> Vec<IneligibleReason> {
        let names_platform = entry.os.is_some() || entry.cpu.is_some() || entry.libc.is_some();
        let names_engines = self.engines && entry.engines.is_some();
        if entry.optional || entry.link || !(names_platform || names_engines) {
            return Vec::new();
        }
        if self
            .unpacked
            .is_some_and(|unpacked| unpacked.contains(path))
        {
            return Vec::new();
        }
        self.unmet(path, &entry.into(), engine_eval)
    }

    pub(super) fn report_rejected_projects(
        &self,
        sink: &mut impl ReasonSink,
        packages: &Packages<'_>,
        manifests: &ProjectManifests<'_>,
        workspace_paths: &BTreeSet<String>,
        root_has_dev_engines: bool,
        engine_eval: &mut EngineEvaluator<'_>,
    ) -> Result<(), IneligibleReason> {
        let mut root = Requirements::from(&manifests.root);
        if root_has_dev_engines {
            root.engines = None;
        }
        for reason in self.unmet("", &root, engine_eval) {
            sink.report(reason)?;
        }
        for path in workspace_paths {
            let requirements = match manifests.workspaces.get(path) {
                Some(manifest) => manifest.into(),
                None => match packages.get(path.as_str()) {
                    Some(entry) => entry.into(),
                    None => continue,
                },
            };
            for reason in self.unmet(path, &requirements, engine_eval) {
                sink.report(reason)?;
            }
        }
        Ok(())
    }

    fn unmet(
        &self,
        path: &str,
        requirements: &Requirements<'_, '_>,
        engine_eval: &mut EngineEvaluator<'_>,
    ) -> Vec<IneligibleReason> {
        let Self {
            platform,
            libc: host_libc,
            engines: checks_engines,
            ..
        } = *self;
        let Requirements {
            os,
            cpu,
            libc,
            engines,
        } = *requirements;
        let mut unmet = Vec::new();
        if !check_platform_fields(os, cpu, libc, &platform.os, &platform.cpu, host_libc) {
            unmet.push(IneligibleReason::IncompatiblePlatform {
                path: path.to_owned(),
                detail: format!(
                    "host (os={}, cpu={}, libc={host_libc:?}) does not satisfy package \
                     constraints (os={os:?}, cpu={cpu:?}, libc={libc:?})",
                    platform.os, platform.cpu
                ),
            });
        }
        if checks_engines {
            match engine_eval.check(engines) {
                EngineCheck::Pass => {}
                EngineCheck::Mismatch(detail) | EngineCheck::Indeterminate(detail) => {
                    unmet.push(IneligibleReason::IncompatibleEngine {
                        path: path.to_owned(),
                        detail,
                    });
                }
            }
        }
        unmet
    }
}
