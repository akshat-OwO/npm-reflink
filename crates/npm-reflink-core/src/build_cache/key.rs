use super::*;
use crate::lifecycle::ScriptManifest;

const BUILD_KEY_VERSION: u32 = 4;

const ENTRY_DOMAIN: &[u8] = b"npm-reflink built store entry\0";

const LINKABLE_ENTRY_DOMAIN: &[u8] = b"npm-reflink built store entry with a link record\0";
const LOST_LINK_DOMAIN: &[u8] = b"npm-reflink built store entry that lost a link\0";

const BUILD_CONFIG_LAYERS: [&str; 7] = [
    "default", "builtin", "global", "user", "project", "env", "cli",
];

const EXPORTED_BY_NPM: [(&str, &str); 3] = [
    ("user-agent", "npm_config_user_agent"),
    ("global-prefix", "npm_config_global_prefix"),
    ("node-gyp", "npm_config_node_gyp"),
];

fn resolved_build_config(config: Option<&Value>) -> Option<Value> {
    let Value::Object(kept) = effective_config(config, &BUILD_CONFIG_LAYERS, CliLayer::Layer)?
    else {
        return None;
    };
    let layer = |name: &str| kept.get(name).and_then(Value::as_object);
    let raw_env = kept.get("rawEnv")?.as_object()?;
    let mut names: BTreeSet<&String> = BTreeSet::new();
    for name in BUILD_CONFIG_LAYERS {
        names.extend(layer(name)?.keys());
    }
    let mut resolved = serde_json::Map::new();
    for name in names {
        let held_raw = EXPORTED_BY_NPM
            .iter()
            .any(|&(setting, var)| name == setting && raw_env.contains_key(var));
        if held_raw {
            continue;
        }
        let value = BUILD_CONFIG_LAYERS
            .iter()
            .rev()
            .find_map(|&where_| layer(where_)?.get(name))?;
        resolved.insert(name.clone(), value.clone());
    }
    Some(json!({ "resolved": resolved, "rawEnv": raw_env }))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildPackageKey {
    pub integrity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lockfile_integrity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<String>,
    #[serde(default)]
    pub optional: bool,
    #[serde(default)]
    pub dev: bool,
    #[serde(default)]
    pub peer: bool,
    #[serde(default)]
    pub dev_optional: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unlinked_bins: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ignored_gypfile_false: bool,
    pub manifest: ScriptManifest,
    pub subtree: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildDependency {
    pub name: String,
    pub location: String,
    pub integrity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bins: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildCandidate {
    pub location: String,
    pub key: BuildPackageKey,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub node_modules: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bins: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<BuildDependency>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildKeyInputs {
    #[serde(flatten)]
    pub package: BuildPackageKey,
    #[serde(flatten)]
    pub toolchain: Toolchain,
    #[serde(default)]
    pub config: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedBuildKey {
    package: Integrity,
    fields: BTreeMap<&'static str, Value>,
    private: Value,
}

impl BuildKeyInputs {
    pub fn prepare(&self) -> Result<PreparedBuildKey, BuildKeyError> {
        let integrity = Integrity::parse(&self.package.integrity)
            .map_err(|_| BuildKeyError::MissingInput("integrity"))?;
        let subtree = &self.package.subtree;
        if subtree.len() != 64
            || !subtree
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(BuildKeyError::MissingInput("subtree"));
        }
        let mut fields: BTreeMap<&'static str, Value> = BTreeMap::new();
        self.toolchain.insert_key_fields(&mut fields)?;
        let config = resolved_build_config(self.config.as_ref())
            .ok_or(BuildKeyError::MissingInput("config"))?;

        fields.insert("v", BUILD_KEY_VERSION.into());
        fields.insert("integrity", integrity.to_sri().into());
        fields.insert("subtree", subtree.clone().into());
        fields.insert("nodeVersion", self.toolchain.node_version.clone().into());
        fields.insert("variables", json!(self.package.manifest.variables()));
        fields.insert("optional", self.package.optional.into());
        fields.insert("dev", self.package.dev.into());
        fields.insert("peer", self.package.peer.into());
        fields.insert(
            "devOptional",
            (self.package.dev_optional && !self.package.dev && !self.package.optional).into(),
        );
        if !self.package.unlinked_bins.is_empty() {
            fields.insert("unlinkedBins", self.package.unlinked_bins.clone().into());
        }
        if self.package.ignored_gypfile_false {
            fields.insert("ignoredGypfileFalse", true.into());
        }
        let private = json!({
            "config": config,
            "resolved": self.package.resolved,
            "lockfileIntegrity": self.package.lockfile_integrity,
        });
        Ok(PreparedBuildKey {
            package: integrity,
            fields,
            private,
        })
    }
}

impl PreparedBuildKey {
    pub(super) fn package(&self) -> &Integrity {
        &self.package
    }

    pub fn render(&self, secret: &KeySecret) -> String {
        let mut fields = self.fields.clone();
        fields.insert(
            "private",
            json_digest(secret, b"build", &self.private).into(),
        );
        serde_json::to_string(&fields).unwrap_or_default()
    }

    pub fn entry_integrity(&self, secret: &KeySecret) -> Integrity {
        self.integrity_in(ENTRY_DOMAIN, secret)
    }

    pub fn linkable_entry_integrity(&self, secret: &KeySecret) -> Integrity {
        self.integrity_in(LINKABLE_ENTRY_DOMAIN, secret)
    }

    pub fn lost_link_note_integrity(&self, secret: &KeySecret) -> Integrity {
        self.integrity_in(LOST_LINK_DOMAIN, secret)
    }

    fn integrity_in(&self, domain: &[u8], secret: &KeySecret) -> Integrity {
        let mut hasher = Sha512::new();
        hasher.update(domain);
        hasher.update(self.render(secret).as_bytes());
        Integrity::from_sha512_bytes(hasher.finalize().into())
    }
}
