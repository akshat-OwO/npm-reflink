use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, Visitor},
};

use super::*;

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ManifestKeyOrder {
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub optional_dependencies: Vec<String>,
    #[serde(default)]
    pub peer_dependencies: Vec<String>,
    #[serde(default)]
    pub peer_dependencies_meta: Vec<String>,
}

#[derive(Debug, Default)]
pub(super) struct DepKeyOrder {
    pub(super) dependencies: Vec<String>,
    pub(super) dev_dependencies: Vec<String>,
    pub(super) optional_dependencies: Vec<String>,
    pub(super) peer_dependencies: Vec<String>,
    pub(super) peer_dependencies_meta: Vec<String>,
    pub(super) has_patched: bool,
}

#[derive(Debug, Default)]
struct OrderedKeyList(Vec<String>);

impl<'de> Deserialize<'de> for OrderedKeyList {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct KeyVisitor;
        impl<'de> Visitor<'de> for KeyVisitor {
            type Value = OrderedKeyList;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a JSON object or ignored value")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut keys = Vec::new();
                while let Some(key) = map.next_key::<String>()? {
                    let _ = map.next_value::<IgnoredAny>()?;
                    keys.push(key);
                }
                Ok(OrderedKeyList(keys))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(OrderedKeyList::default())
            }
        }
        deserializer.deserialize_any(KeyVisitor)
    }
}

#[derive(Debug, Default, Deserialize)]
struct EntryOrderWire {
    #[serde(default)]
    dependencies: OrderedKeyList,
    #[serde(default, rename = "devDependencies")]
    dev_dependencies: OrderedKeyList,
    #[serde(default, rename = "optionalDependencies")]
    optional_dependencies: OrderedKeyList,
    #[serde(default, rename = "peerDependencies")]
    peer_dependencies: OrderedKeyList,
    #[serde(default, rename = "peerDependenciesMeta")]
    peer_dependencies_meta: OrderedKeyList,
    #[serde(default)]
    patched: Option<IgnoredAny>,
}

impl From<EntryOrderWire> for DepKeyOrder {
    fn from(wire: EntryOrderWire) -> Self {
        Self {
            dependencies: wire.dependencies.0,
            dev_dependencies: wire.dev_dependencies.0,
            optional_dependencies: wire.optional_dependencies.0,
            peer_dependencies: wire.peer_dependencies.0,
            peer_dependencies_meta: wire.peer_dependencies_meta.0,
            has_patched: wire.patched.is_some(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct LockfileOrdersWire {
    #[serde(default)]
    packages: BTreeMap<String, EntryOrderWire>,
}

fn parse_lockfile_dep_orders(lockfile_raw: Option<&str>) -> BTreeMap<String, DepKeyOrder> {
    let Some(raw) = lockfile_raw else {
        return BTreeMap::new();
    };
    let Ok(wire) = serde_json::from_str::<LockfileOrdersWire>(raw) else {
        return BTreeMap::new();
    };
    wire.packages
        .into_iter()
        .map(|(k, v)| (k, DepKeyOrder::from(v)))
        .collect()
}

fn parse_manifest_dep_order(path: &Path) -> Option<DepKeyOrder> {
    let raw = fs::read_to_string(path).ok()?;
    let wire: EntryOrderWire = serde_json::from_str(&raw).ok()?;
    Some(DepKeyOrder::from(wire))
}

pub(super) struct KeyOrders {
    pub(super) lock_orders: BTreeMap<String, DepKeyOrder>,
    pub(super) root_manifest_order: Option<DepKeyOrder>,
    pub(super) ws_manifest_orders: BTreeMap<String, DepKeyOrder>,
}

impl KeyOrders {
    pub(super) fn load(
        lockfile_raw: Option<&str>,
        key_orders: Option<&BTreeMap<String, ManifestKeyOrder>>,
        manifests: &ProjectManifests<'_>,
        cwd: Option<&Path>,
    ) -> Result<Self, IneligibleReason> {
        let mut lock_orders = parse_lockfile_dep_orders(lockfile_raw);
        for (loc, order) in key_orders.into_iter().flatten() {
            let entry = lock_orders.entry(loc.clone()).or_default();
            entry.dependencies.clone_from(&order.dependencies);
            entry
                .optional_dependencies
                .clone_from(&order.optional_dependencies);
            entry.peer_dependencies.clone_from(&order.peer_dependencies);
            entry
                .peer_dependencies_meta
                .clone_from(&order.peer_dependencies_meta);
        }
        for (loc, order) in &lock_orders {
            if order.has_patched {
                return Err(IneligibleReason::UnsupportedConfigOption {
                    key: "patched".to_owned(),
                    value: loc.clone(),
                    detail: "patched packages with `install-strategy=linked` fall back to npm"
                        .to_owned(),
                    path: None,
                });
            }
        }

        let root_manifest_order =
            cwd.and_then(|dir| parse_manifest_dep_order(&dir.join("package.json")));
        let mut ws_manifest_orders: BTreeMap<String, DepKeyOrder> = BTreeMap::new();
        if let Some(dir) = cwd {
            for ws_rel in manifests.workspaces.keys() {
                if let Some(order) =
                    parse_manifest_dep_order(&dir.join(ws_rel).join("package.json"))
                {
                    ws_manifest_orders.insert(ws_rel.clone(), order);
                }
            }
        }

        Ok(Self {
            lock_orders,
            root_manifest_order,
            ws_manifest_orders,
        })
    }
}
