use super::*;

pub(super) const SHRINKWRAP: &str = "npm-shrinkwrap.json";
pub(super) const PUBLISHED: &str = "published";
pub(super) const INDEX_JS: &str = "index.js";
pub(super) const TOOL_JS: &str = "tools/tool.js";
const TOOL_NPM_IGNORES: &str = "tools/__proto__";

pub(super) struct Published {
    pub(super) name: &'static str,
    pub(super) version: &'static str,
    pub(super) fields: Value,
    pub(super) bundled: &'static [(&'static str, &'static str)],
}

pub(super) type Routes = BTreeMap<String, Vec<u8>>;

pub(super) fn start_registry(published: &[Published]) -> LocalTarballRegistry {
    LocalTarballRegistry::start_with(|base| routes_of(base, published))
}

pub(super) fn routes_of(base: &str, published: &[Published]) -> Routes {
    let mut routes = BTreeMap::new();
    routes.insert(
        "/-/npm/v1/security/advisories/bulk".to_owned(),
        b"{}".to_vec(),
    );
    let mut packuments: BTreeMap<&str, Value> = BTreeMap::new();
    for package in published {
        let (name, version) = (package.name, package.version);
        let mut files = vec![("package.json".to_owned(), manifest_bytes(package))];
        for (inner, inner_version) in package.bundled {
            let inner = published
                .iter()
                .find(|p| p.name == *inner && p.version == *inner_version)
                .unwrap();
            files.push((
                format!("node_modules/{}/package.json", inner.name),
                manifest_bytes(inner),
            ));
            if let Some(tool) = inner.fields.get(TOOL_JS) {
                for path in [TOOL_JS, TOOL_NPM_IGNORES] {
                    files.push((
                        format!("node_modules/{}/{path}", inner.name),
                        tool.as_str().unwrap().as_bytes().to_vec(),
                    ));
                }
            }
        }
        if let Some(shrinkwrap) = package.fields.get(SHRINKWRAP) {
            let mut shrinkwrap = shrinkwrap.clone();
            for (location, entry) in shrinkwrap["packages"].as_object_mut().unwrap() {
                let inner = location.rsplit("node_modules/").next().unwrap();
                if entry["resolved"] == json!(PUBLISHED) {
                    *entry = locked(&packuments[inner], entry);
                }
            }
            let shrinkwrap = serde_json::to_vec_pretty(&shrinkwrap).unwrap();
            files.push(("npm-shrinkwrap.json".to_owned(), shrinkwrap));
        }
        if let Some(index) = package.fields.get(INDEX_JS) {
            let index = index.as_str().unwrap().as_bytes().to_vec();
            files.push((INDEX_JS.to_owned(), index));
        }
        let files: Vec<(&str, &[u8], u32)> = files
            .iter()
            .map(|(path, bytes)| (path.as_str(), bytes.as_slice(), 0o644))
            .collect();
        let (tgz, integrity) = build_tgz(&files);
        let tarball = format!("/{name}/-/{name}-{version}.tgz");
        let mut meta = manifest(package);
        meta["_hasShrinkwrap"] = json!(package.fields.get(SHRINKWRAP).is_some());
        meta["dist"] = json!({
            "tarball": format!("{base}{tarball}"),
            "integrity": integrity.to_sri(),
        });
        routes.insert(tarball, tgz);
        let packument = packuments
            .entry(name)
            .or_insert_with(|| json!({ "name": name, "versions": {} }));
        packument["dist-tags"] = json!({ "latest": version });
        packument["versions"][version] = meta;
        packument["time"][version] = json!("2024-01-01T00:00:00.000Z");
    }
    for (name, packument) in packuments {
        routes.insert(format!("/{name}"), serde_json::to_vec(&packument).unwrap());
    }
    routes
}

pub(super) fn locked(packument: &Value, listed: &Value) -> Value {
    let version = listed["version"].as_str().unwrap();
    let manifest = &packument["versions"][version];
    let mut entry = json!({
        "version": version,
        "resolved": manifest["dist"]["tarball"],
        "integrity": manifest["dist"]["integrity"],
    });
    let copied = [
        "license",
        "dependencies",
        "optionalDependencies",
        "bin",
        "os",
    ];
    for field in copied.map(|field| (field, manifest.get(field))) {
        if let (name, Some(value)) = field {
            entry[name] = value.clone();
        }
    }
    for (flag, set) in listed.as_object().unwrap() {
        if set.is_boolean() {
            entry[flag] = set.clone();
        }
    }
    entry
}

fn manifest(package: &Published) -> Value {
    let mut manifest = json!({
        "name": package.name,
        "version": package.version,
        "license": "MIT",
    });
    let fields = package.fields.as_object().unwrap();
    for (key, value) in fields
        .iter()
        .filter(|(key, _)| ![SHRINKWRAP, INDEX_JS, TOOL_JS].contains(&key.as_str()))
    {
        manifest[key] = value.clone();
    }
    manifest
}

fn manifest_bytes(package: &Published) -> Vec<u8> {
    serde_json::to_vec_pretty(&manifest(package)).unwrap()
}
