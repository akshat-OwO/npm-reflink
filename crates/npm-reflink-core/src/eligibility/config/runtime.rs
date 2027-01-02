use super::*;
use crate::{extraneous::UnlinkedFolders, ideal_tree::FlagWalk};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NpmRuntime {
    pub node_exec_path: PathBuf,
    pub npm_dir: PathBuf,
    pub node_version: Option<String>,
}

pub(crate) fn parse_npm_semver_str(version: &str) -> Option<(u32, u32, u32)> {
    let core = version.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok().filter(|&m| m > 0)?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next()?.parse::<u32>().ok()?;
    Some((major, minor, patch))
}

pub(crate) fn top_bin_dir_step_of(version: (u32, u32, u32)) -> BinDirStep {
    if version >= (11, 6, 1) {
        BinDirStep::Glob
    } else {
        BinDirStep::Walk
    }
}

pub(super) fn adds_missing_optional_since(version: (u32, u32, u32)) -> bool {
    version >= (11, 6, 2)
}

pub(super) fn installs_inside_omitted_in(version: (u32, u32, u32)) -> bool {
    version == (11, 6, 1)
}

pub(super) fn flag_walk_of(version: (u32, u32, u32)) -> FlagWalk {
    match version {
        (11, 6, 1 | 2) => FlagWalk::DepthMarkingPeers,
        older if older < (11, 6, 1) => FlagWalk::Depth,
        _ => FlagWalk::Queue,
    }
}

fn method_body<'a>(source: &'a str, signature: &str) -> Option<&'a str> {
    let tail = &source[source.find(signature)?..];
    Some(tail.find("\n  }").map_or(tail, |end| &tail[..end]))
}

impl NpmRuntime {
    pub(crate) fn npm_version(&self) -> Option<String> {
        let raw = fs::read_to_string(self.npm_dir.join("package.json")).ok()?;
        let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
        if val.get("name").and_then(serde_json::Value::as_str) != Some("npm") {
            return None;
        }
        val.get("version")
            .and_then(serde_json::Value::as_str)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    }

    pub(crate) fn npm_semver(&self) -> Option<(u32, u32, u32)> {
        parse_npm_semver_str(&self.npm_version()?)
    }

    pub fn supports_dev_engines(&self) -> bool {
        let base_cmd = self.npm_dir.join("lib/base-cmd.js");
        if let Ok(content) = fs::read_to_string(base_cmd) {
            return content.contains("checkDevEngines");
        }
        matches!(
            self.npm_semver(),
            Some((major, minor, _)) if major >= 11 || (major == 10 && minor >= 9)
        )
    }

    pub fn skips_omitted_engine_checks(&self) -> bool {
        let build_ideal = self
            .npm_dir
            .join("node_modules/@npmcli/arborist/lib/arborist/build-ideal-tree.js");
        let Ok(content) = fs::read_to_string(build_ideal) else {
            return false;
        };
        method_body(&content, "async #checkEngineAndPlatform")
            .is_some_and(|body| body.contains("shouldOmit"))
    }

    pub fn supports_modern_linked_layout(&self) -> bool {
        let arborist = self
            .npm_dir
            .join("node_modules/@npmcli/arborist/lib/arborist");
        let Ok(reify) = fs::read_to_string(arborist.join("reify.js")) else {
            return false;
        };
        if !reify.contains("#saveLinkedHiddenLockfile") {
            return false;
        }
        let Ok(isolated) = fs::read_to_string(arborist.join("isolated-reifier.js")) else {
            return false;
        };
        if !isolated.contains("isUndeclaredWorkspaceLink")
            || !isolated.contains("peerDependenciesMeta")
        {
            return false;
        }
        let Ok(rebuild) = fs::read_to_string(arborist.join("rebuild.js")) else {
            return false;
        };
        rebuild.contains("NODE_PATH")
    }

    pub fn supports_linked_in_place(&self) -> bool {
        let Ok(reify) = fs::read_to_string(
            self.npm_dir
                .join("node_modules/@npmcli/arborist/lib/arborist/reify.js"),
        ) else {
            return false;
        };
        let markers = [
            "#buildLinkedActualForDiff",
            "#linkTargetMismatch",
            "#cleanOrphanedStoreEntries",
            "#cleanOrphanedTopLevelLinks",
            "#cleanStaleBinLinks",
            "isStaleRealPkg",
            "child.resolved?.startsWith('file:.store/') && !existsSync(child.realpath)",
        ];
        if !markers.iter().all(|marker| reify.contains(marker)) {
            return false;
        }
        fs::read_to_string(self.npm_dir.join("lib/utils/reify-output.js"))
            .is_ok_and(|output| output.contains("d.ideal.isInStore && !d.ideal.isLink"))
    }

    pub fn ci_prunes_extraneous(&self) -> Option<bool> {
        if let Ok(ci) = fs::read_to_string(self.npm_dir.join("lib/commands/ci.js")) {
            if ci.contains("virtualArb") {
                return Some(true);
            }
            if ci.contains("arb.virtualTree.inventory") {
                return Some(false);
            }
        }
        self.npm_semver().map(|version| version >= (11, 11, 1))
    }

    pub(crate) fn unlinked_folders(&self) -> Option<UnlinkedFolders> {
        self.npm_semver().map(UnlinkedFolders::of_npm)
    }

    pub(crate) fn explains_overridden_peers_as_known(&self) -> bool {
        let utils = self.npm_dir.join("lib/utils");
        let has = |file: &str, markers: [&str; 2]| {
            fs::read_to_string(utils.join(file))
                .is_ok_and(|source| markers.iter().all(|marker| source.contains(marker)))
        };
        has(
            "explain-eresolve.js",
            [
                "const explain = (expl, chalk, depth) =>",
                "module.exports = {\n  explain,",
            ],
        ) && has(
            "display.js",
            [
                "heading === 'ERESOLVE'",
                "this.#writeLog(level, meta, '', explain(expl, this.#stderrChalk, 2))",
            ],
        )
    }

    pub(crate) fn optional_set_rule(&self) -> Option<OptionalSetRule> {
        fs::read_to_string(
            self.npm_dir
                .join("node_modules/@npmcli/arborist/lib/optional-set.js"),
        )
        .ok()
        .and_then(|source| OptionalSetRule::of_source(&source))
        .or_else(|| self.npm_semver().map(OptionalSetRule::of_version))
    }

    pub(crate) fn unpacks_before_omitting(&self) -> Option<bool> {
        self.arborist_diff()
            .map(|diff| !diff.contains("shouldOmit"))
            .or_else(|| self.npm_semver().map(|version| version < (11, 6, 1)))
    }

    pub(crate) fn installs_inside_omitted(&self) -> Option<bool> {
        self.arborist_diff()
            .map(|diff| diff.contains("omitted.add("))
            .or_else(|| self.npm_semver().map(installs_inside_omitted_in))
    }

    fn arborist_diff(&self) -> Option<String> {
        fs::read_to_string(
            self.npm_dir
                .join("node_modules/@npmcli/arborist/lib/diff.js"),
        )
        .ok()
    }

    pub(crate) fn top_bin_dir_step(&self) -> Option<BinDirStep> {
        let npmcli = self.npm_dir.join("node_modules/@npmcli");
        if let Ok(src) = fs::read_to_string(npmcli.join("arborist/lib/arborist/load-virtual.js")) {
            if src.contains("read-package-json-fast") {
                return Some(BinDirStep::Walk);
            }
            if let Ok(index) = fs::read_to_string(npmcli.join("package-json/lib/index.js"))
                && let Some(start) = index.find("static normalizeSteps")
                && let Some(len) = index[start..].find(']')
            {
                return index[start..start + len]
                    .contains("'binDir'")
                    .then_some(BinDirStep::Glob);
            }
        }
        self.npm_semver().map(top_bin_dir_step_of)
    }

    pub fn ci_skips_invalid_peer_optional(&self) -> Option<bool> {
        let src = fs::read_to_string(
            self.npm_dir
                .join("node_modules/@npmcli/arborist/lib/arborist/build-ideal-tree.js"),
        )
        .ok()?;
        Some(src.contains("this.options.save !== false"))
    }

    pub(crate) fn adds_missing_optional(&self) -> Option<bool> {
        fs::read_to_string(
            self.npm_dir
                .join("node_modules/@npmcli/arborist/lib/arborist/build-ideal-tree.js"),
        )
        .ok()
        .and_then(|src| Some(method_body(&src, "async #initTree")?.contains("!edge.to")))
        .or_else(|| self.npm_semver().map(adds_missing_optional_since))
    }

    pub(crate) fn peer_optional_rule(&self) -> Option<crate::extraneous::PeerOptionalRule> {
        use crate::extraneous::PeerOptionalRule;

        let calc = self
            .npm_dir
            .join("node_modules/@npmcli/arborist/lib/calc-dep-flags.js");
        if let Ok(src) = fs::read_to_string(calc) {
            if src.contains("peer && optional") {
                return Some(PeerOptionalRule::Ignored);
            }
            if src.contains("treeverse") {
                return Some(PeerOptionalRule::Counts);
            }
        }
        self.npm_semver().map(|version| {
            if version >= (11, 6, 3) {
                PeerOptionalRule::Ignored
            } else {
                PeerOptionalRule::Counts
            }
        })
    }

    pub(crate) fn flag_walk(&self) -> Option<FlagWalk> {
        let calc = self
            .npm_dir
            .join("node_modules/@npmcli/arborist/lib/calc-dep-flags.js");
        let src = fs::read_to_string(calc).ok()?;
        if src.contains("peer && optional") {
            Some(FlagWalk::Queue)
        } else if src.contains("hasIncomingPeerEdge") {
            Some(FlagWalk::DepthMarkingPeers)
        } else {
            src.contains("treeverse").then_some(FlagWalk::Depth)
        }
    }

    pub(crate) fn records_libc(&self) -> Option<bool> {
        let shrinkwrap = self
            .npm_dir
            .join("node_modules/@npmcli/arborist/lib/shrinkwrap.js");
        let src = fs::read_to_string(shrinkwrap).ok()?;
        Some(src.contains("'libc'"))
    }

    pub fn node_constructor_normalizes_bin(&self) -> Option<bool> {
        let node_js = self
            .npm_dir
            .join("node_modules/@npmcli/arborist/lib/node.js");
        if let Ok(src) = fs::read_to_string(node_js) {
            if src.contains("read-package-json-fast") {
                return Some(true);
            }
            if src.contains("syncNormalize") {
                return Some(false);
            }
        }
        self.npm_semver().map(|(major, _, _)| major < 11)
    }

    pub fn bin_paths_normalizes_bin(&self, linked: bool) -> Option<bool> {
        let get_paths = self.npm_dir.join("node_modules/bin-links/lib/get-paths.js");
        let src = fs::read_to_string(get_paths).ok()?;
        if src.contains("npm-normalize-package-bin") {
            if !linked {
                return Some(true);
            }
            let iso = self
                .npm_dir
                .join("node_modules/@npmcli/arborist/lib/arborist/isolated-reifier.js");
            let iso_src = fs::read_to_string(iso).ok()?;
            if iso_src.contains("getBinPaths") {
                return Some(true);
            }
            if iso_src.contains("dep.package.bin") {
                return Some(false);
            }
            None
        } else if src.contains("Object.keys(pkg.bin)") {
            Some(false)
        } else {
            None
        }
    }

    pub fn npm_major(&self) -> Option<u32> {
        let raw = fs::read_to_string(self.npm_dir.join("package.json")).ok()?;
        let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
        if val.get("name").and_then(serde_json::Value::as_str) != Some("npm") {
            return None;
        }
        val.get("version")
            .and_then(serde_json::Value::as_str)?
            .split('.')
            .next()?
            .parse::<u32>()
            .ok()
            .filter(|&m| m > 0)
    }

    pub(crate) fn override_conflict_mode(&self) -> crate::overrides::OverrideConflictMode {
        use crate::overrides::OverrideConflictMode;

        let arborist_lib = self.npm_dir.join("node_modules/@npmcli/arborist/lib");
        if let Ok(edge_js) = fs::read_to_string(arborist_lib.join("edge.js")) {
            if !edge_js.contains("doOverrideSetsConflict") {
                return OverrideConflictMode::Unchecked;
            }
            let Ok(override_set_js) = fs::read_to_string(arborist_lib.join("override-set.js"))
            else {
                return OverrideConflictMode::UnsupportedRuntime;
            };
            if !override_set_js.contains("haveConflictingRules") {
                return OverrideConflictMode::Structural;
            }
            if !edge_guards_target_overrides(&edge_js) {
                return OverrideConflictMode::UnsupportedRuntime;
            }
            if !override_set_js.contains("findCommonAncestor") {
                return OverrideConflictMode::SemanticWithoutMerge;
            }
            return OverrideConflictMode::Semantic;
        }
        match self.npm_semver() {
            Some((major, _, _)) if major <= 10 => OverrideConflictMode::Unchecked,
            Some((11, minor, _)) if minor < 2 => OverrideConflictMode::Unchecked,
            Some((major, _, _)) if major >= 12 => OverrideConflictMode::Semantic,
            Some((11, 6, 3)) => OverrideConflictMode::UnsupportedRuntime,
            Some((11, minor, patch)) if (minor, patch) >= (6, 4) => OverrideConflictMode::Semantic,
            _ => OverrideConflictMode::Structural,
        }
    }

    pub(crate) fn override_matches_raw_spec(&self) -> bool {
        let override_set_path = self
            .npm_dir
            .join("node_modules/@npmcli/arborist/lib/override-set.js");
        if let Ok(override_set_js) = fs::read_to_string(override_set_path) {
            return override_set_matches_raw_spec(&override_set_js);
        }
        matches!(
            self.npm_semver(),
            Some((major, minor, _)) if major >= 12 || (major == 11 && minor >= 2)
        )
    }

    pub(crate) fn workspace_override_mode(&self) -> crate::overrides::WorkspaceOverrideMode {
        use crate::overrides::WorkspaceOverrideMode;

        let arborist_lib = self.npm_dir.join("node_modules/@npmcli/arborist/lib");
        if let Ok(link_js) = fs::read_to_string(arborist_lib.join("link.js")) {
            if !link_js.contains("recalculateOutEdgesOverrides") {
                return WorkspaceOverrideMode::NotForwarded;
            }
            if link_js.contains("overrideMatchesSubtree") {
                let Ok(build_ideal_tree_js) =
                    fs::read_to_string(arborist_lib.join("arborist/build-ideal-tree.js"))
                else {
                    return WorkspaceOverrideMode::Conservative;
                };
                if build_ideal_tree_js.contains("link.target.updateOverridesEdgeInAdded") {
                    return WorkspaceOverrideMode::Forwarded;
                }
                return WorkspaceOverrideMode::Conservative;
            }
            if link_js.contains("edgesOut.has") {
                return WorkspaceOverrideMode::Conservative;
            }
            return WorkspaceOverrideMode::UnsupportedRuntime;
        }
        match self.npm_semver() {
            Some((major, _, _)) if major >= 12 => WorkspaceOverrideMode::Forwarded,
            Some((11, minor, _)) if minor >= 18 => WorkspaceOverrideMode::Forwarded,
            Some((11, 14, _)) => WorkspaceOverrideMode::UnsupportedRuntime,
            _ => WorkspaceOverrideMode::Conservative,
        }
    }

    pub fn forwards_workspace_overrides(&self) -> bool {
        self.workspace_override_mode() == crate::overrides::WorkspaceOverrideMode::Forwarded
    }

    pub(crate) fn reads_manifest_extensions(&self) -> bool {
        if self.npm_major().is_none_or(|major| major >= 12) {
            return true;
        }
        let arborist_lib = self.npm_dir.join("node_modules/@npmcli/arborist/lib");
        ["package-extensions.js", "npm-extension.js"]
            .iter()
            .any(|file| fs::symlink_metadata(arborist_lib.join(file)).is_ok())
    }

    pub(super) fn default_global_prefix(
        &self,
        env: &BTreeMap<String, String>,
        platform: &Platform,
    ) -> PathBuf {
        if let Some(prefix) = env.get("PREFIX").filter(|p| !p.is_empty()) {
            return PathBuf::from(prefix);
        }
        let exec_dir = self.node_exec_path.parent().unwrap_or(&self.node_exec_path);
        if platform.os == "win32" {
            return exec_dir.to_path_buf();
        }
        let prefix = exec_dir.parent().unwrap_or(exec_dir);
        match env.get("DESTDIR").filter(|d| !d.is_empty()) {
            Some(destdir) => Path::new(destdir).join(prefix.strip_prefix("/").unwrap_or(prefix)),
            None => prefix.to_path_buf(),
        }
    }
}

fn edge_guards_target_overrides(edge_js: &str) -> bool {
    edge_js.lines().any(|line| {
        let Some((before, _)) = line.split_once("doOverrideSetsConflict") else {
            return false;
        };
        before.contains("this.#to.overrides")
    })
}

fn override_set_matches_raw_spec(override_set_js: &str) -> bool {
    let Some(start) = override_set_js.find("getEdgeRule") else {
        return false;
    };
    let tail = &override_set_js[start..];
    let body = tail.find("getNodeRule").map_or(tail, |end| &tail[..end]);
    body.contains("edge.rawSpec")
}
