use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallCommand {
    Ci,
    Install,
}

impl InstallCommand {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw {
            "ci" | "clean-install" => Some(Self::Ci),
            "install" | "i" | "add" => Some(Self::Install),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OmitType {
    Dev,
    Optional,
    Peer,
}

impl OmitType {
    pub(super) fn parse(raw: &str) -> Option<Self> {
        match raw {
            "dev" => Some(Self::Dev),
            "optional" => Some(Self::Optional),
            "peer" => Some(Self::Peer),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncludeType {
    Prod,
    Dev,
    Optional,
    Peer,
}

impl IncludeType {
    pub(super) fn parse(raw: &str) -> Option<Self> {
        match raw {
            "prod" => Some(Self::Prod),
            "dev" => Some(Self::Dev),
            "optional" => Some(Self::Optional),
            "peer" => Some(Self::Peer),
            _ => None,
        }
    }

    fn as_omit_type(self) -> Option<OmitType> {
        match self {
            Self::Prod => None,
            Self::Dev => Some(OmitType::Dev),
            Self::Optional => Some(OmitType::Optional),
            Self::Peer => Some(OmitType::Peer),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Colors {
    #[serde(rename = "always")]
    Always,
    #[serde(untagged)]
    OnTerminal(bool),
}

impl Default for Colors {
    fn default() -> Self {
        Self::OnTerminal(true)
    }
}

impl Colors {
    pub fn paints_terminals(self) -> bool {
        self != Self::OnTerminal(false)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallStrategy {
    #[default]
    Hoisted,
    Nested,
    Shallow,
    Linked,
}

impl InstallStrategy {
    pub(super) fn parse(raw: &str) -> Option<Self> {
        match raw {
            "hoisted" => Some(Self::Hoisted),
            "nested" => Some(Self::Nested),
            "shallow" => Some(Self::Shallow),
            "linked" => Some(Self::Linked),
            _ => None,
        }
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Hoisted => "hoisted",
            Self::Nested => "nested",
            Self::Shallow => "shallow",
            Self::Linked => "linked",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OnlyMode {
    Prod,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AlsoMode {
    Dev,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LocationMode {
    Global,
    User,
    Project,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AllowSourceMode {
    All,
    None,
    Root,
}

impl AllowSourceMode {
    pub(super) fn parse(raw: &str) -> Option<Self> {
        match raw {
            "all" => Some(Self::All),
            "none" => Some(Self::None),
            "root" => Some(Self::Root),
            _ => None,
        }
    }

    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::None => "none",
            Self::Root => "root",
        }
    }
}

pub(crate) fn should_omit(entry: &LockfilePackage<'_>, omit: &BTreeSet<OmitType>) -> bool {
    if omit.is_empty() {
        return false;
    }
    (entry.peer && omit.contains(&OmitType::Peer))
        || (entry.dev && omit.contains(&OmitType::Dev))
        || (entry.optional && omit.contains(&OmitType::Optional))
        || (entry.dev_optional
            && omit.contains(&OmitType::Optional)
            && omit.contains(&OmitType::Dev))
}

pub(crate) fn should_omit_flags(
    flags: crate::ideal_tree::DepFlags,
    omit: &BTreeSet<OmitType>,
) -> bool {
    if omit.is_empty() {
        return false;
    }
    (flags.peer && omit.contains(&OmitType::Peer))
        || (flags.dev && omit.contains(&OmitType::Dev))
        || (flags.optional && omit.contains(&OmitType::Optional))
        || (flags.dev_optional
            && omit.contains(&OmitType::Optional)
            && omit.contains(&OmitType::Dev))
}

pub(super) fn resolve_omit(
    sink: &mut impl ReasonSink,
    config: &NpmConfig,
    layers: &[(ConfigSource, &ConfigLayer)],
) -> Result<BTreeSet<OmitType>, IneligibleReason> {
    let default_omit = if config.node_env_production {
        vec![OmitType::Dev]
    } else {
        Vec::new()
    };
    let mut omit_list = resolve_value_in(sink, layers, "omit", |l| l.omit.as_ref(), default_omit)?;
    let mut include_list =
        resolve_value_in(sink, layers, "include", |l| l.include.as_ref(), Vec::new())?;
    let production = resolve_value_in(sink, layers, "production", |l| l.production.as_ref(), None)?;
    let only = resolve_value_in(sink, layers, "only", |l| l.only.as_ref(), None)?;
    let also = resolve_value_in(sink, layers, "also", |l| l.also.as_ref(), None)?;
    let dev = resolve_bool_in(sink, layers, "dev", |l| l.dev.as_ref(), false)?;
    let optional = resolve_value_in(sink, layers, "optional", |l| l.optional.as_ref(), None)?;

    if only == Some(OnlyMode::Prod) || production == Some(true) {
        omit_list.push(OmitType::Dev);
    } else if production == Some(false) {
        include_list.push(IncludeType::Dev);
    }
    if also == Some(AlsoMode::Dev) || dev {
        include_list.push(IncludeType::Dev);
    }
    if optional == Some(false) {
        omit_list.push(OmitType::Optional);
    } else if optional == Some(true) {
        include_list.push(IncludeType::Optional);
    }

    let include_omit_set: BTreeSet<OmitType> = include_list
        .into_iter()
        .filter_map(IncludeType::as_omit_type)
        .collect();
    let omit: BTreeSet<OmitType> = omit_list
        .into_iter()
        .filter(|t| !include_omit_set.contains(t))
        .collect();

    Ok(omit)
}
