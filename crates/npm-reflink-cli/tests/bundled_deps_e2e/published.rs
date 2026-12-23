use super::*;

pub(super) struct Published {
    pub(super) name: &'static str,
    pub(super) version: &'static str,
    pub(super) fields: Value,
    pub(super) bundled: &'static [(&'static str, &'static str)],
}

pub(super) const REGISTRY: &str = "{registry}";

pub(super) fn start_registry(published: &[Published]) -> LocalTarballRegistry {
    LocalTarballRegistry::start_with(|base| {
        let mut routes = BTreeMap::new();
        routes.insert(
            "/-/npm/v1/security/advisories/bulk".to_owned(),
            b"{}".to_vec(),
        );
        let mut packuments: BTreeMap<&str, Value> = BTreeMap::new();
        for package in published {
            let (name, version) = (package.name, package.version);
            let mut files = vec![("package.json".to_owned(), manifest_bytes(package, base))];
            for (inner, inner_version) in package.bundled {
                let inner = published
                    .iter()
                    .find(|p| p.name == *inner && p.version == *inner_version)
                    .unwrap();
                files.push((
                    format!("node_modules/{}/package.json", inner.name),
                    manifest_bytes(inner, base),
                ));
            }
            let files: Vec<(&str, &[u8], u32)> = files
                .iter()
                .map(|(path, bytes)| (path.as_str(), bytes.as_slice(), 0o644))
                .collect();
            let (tgz, integrity) = build_tgz(&files);
            let tarball = format!("/{name}/-/{name}-{version}.tgz");
            let mut meta: Value = serde_json::from_slice(&manifest_bytes(package, base)).unwrap();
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
        }
        for (name, packument) in packuments {
            routes.insert(format!("/{name}"), serde_json::to_vec(&packument).unwrap());
        }
        routes
    })
}

fn manifest(package: &Published) -> Value {
    let mut manifest = json!({
        "name": package.name,
        "version": package.version,
        "license": "MIT",
    });
    for (key, value) in package.fields.as_object().unwrap() {
        manifest[key] = value.clone();
    }
    manifest
}

fn manifest_bytes(package: &Published, base: &str) -> Vec<u8> {
    serde_json::to_string_pretty(&manifest(package))
        .unwrap()
        .replace(REGISTRY, base)
        .into_bytes()
}
