use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    path::Path,
};

use super::{LifecycleJob, ScriptRun, resolve_path};
use crate::fast_path::PlannedScript;

const UNKNOWN: &str = "null";

pub(super) struct BaseEnvironment {
    variables: Vec<(OsString, OsString)>,
    search_path: String,
}

impl BaseEnvironment {
    pub(super) fn inherited() -> Self {
        Self::from_variables(std::env::vars_os().collect())
    }

    pub(super) fn from_variables(variables: Vec<(OsString, OsString)>) -> Self {
        let mut folders: Vec<String> = Vec::new();
        for (name, value) in &variables {
            if !is_search_path(name) || value.is_empty() {
                continue;
            }
            let earlier: BTreeSet<String> = folders.iter().cloned().collect();
            folders.extend(
                value
                    .to_string_lossy()
                    .split(':')
                    .filter(|folder| !earlier.contains(*folder))
                    .map(str::to_owned),
            );
        }
        Self {
            variables,
            search_path: folders.join(":"),
        }
    }

    pub(super) fn for_script(
        &self,
        job: &LifecycleJob,
        run: &ScriptRun<'_>,
        command: &str,
    ) -> Vec<(OsString, OsString)> {
        let mut env = self.variables.clone();
        let mut set =
            |name: &str, value: &OsStr| match env.iter_mut().find(|(known, _)| known == name) {
                Some((_, current)) => *current = value.to_owned(),
                None => env.push((OsString::from(name), value.to_owned())),
            };
        for (name, value) in &run.marks {
            if let Some(value) = value {
                set(name, OsStr::new(value));
            }
        }
        for (name, value) in run.package.variables() {
            set(&name, OsStr::new(&value));
        }
        set("npm_package_json", run.dir.join("package.json").as_os_str());
        set("npm_lifecycle_event", OsStr::new(run.event));
        set("npm_lifecycle_script", OsStr::new(command));
        set("npm_config_node_gyp", OsStr::new(&job.node_gyp));
        let unset: Vec<&str> = run
            .marks
            .iter()
            .filter_map(|(name, value)| value.is_none().then_some(*name))
            .collect();
        env.retain(|(name, _)| !unset.iter().any(|unset| name == unset));
        let search_path = self.script_search_path(run.dir, &job.node_gyp_bin);
        for (name, value) in &mut env {
            if is_search_path(name) {
                value.clone_from(&search_path);
            }
        }
        env
    }

    pub(super) fn dependency_marks(
        &self,
        script: &PlannedScript,
        project: &Path,
    ) -> Vec<(&'static str, Option<String>)> {
        let flag = |set: bool| Some(if set { "1" } else { "" }.to_owned());
        let recorded = |value: &Option<String>| value.clone().or_else(|| Some(UNKNOWN.to_owned()));
        let dev_optional = script.dev_optional && !script.dev && !script.optional;
        let resolved = if script.resolved_unset {
            None
        } else {
            recorded(&script.resolved)
        };
        let manifest = resolve_path(project, &script.cwd_rel).join("package.json");
        let mut marks = vec![
            ("npm_package_resolved", resolved),
            ("npm_package_integrity", recorded(&script.integrity)),
            (
                "npm_package_json",
                Some(manifest.to_string_lossy().into_owned()),
            ),
            ("npm_package_optional", flag(script.optional)),
            ("npm_package_dev", flag(script.dev)),
            ("npm_package_peer", flag(script.peer)),
            ("npm_package_dev_optional", flag(dev_optional)),
        ];
        if let Some(node_path) = script.node_path.as_deref().filter(|path| !path.is_empty()) {
            let own = resolve_path(project, node_path)
                .to_string_lossy()
                .into_owned();
            let inherited = self
                .variables
                .iter()
                .find_map(|(name, path)| (name == "NODE_PATH").then_some(path))
                .filter(|path| !path.is_empty());
            marks.push((
                "NODE_PATH",
                Some(match inherited {
                    Some(path) => format!("{own}:{}", path.to_string_lossy()),
                    None => own,
                }),
            ));
        }
        marks
    }

    fn script_search_path(&self, dir: &Path, node_gyp_bin: &str) -> OsString {
        let mut out = OsString::new();
        for folder in dir.ancestors() {
            out.push(folder.join("node_modules/.bin"));
            out.push(":");
        }
        out.push(node_gyp_bin);
        out.push(":");
        out.push(&self.search_path);
        out
    }
}

fn is_search_path(name: &OsStr) -> bool {
    name.eq_ignore_ascii_case("path")
}
