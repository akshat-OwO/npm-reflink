use std::{borrow::Cow, fs, path::Path};

use serde_json::Value;

use super::{
    LifecycleError, ScriptManifest,
    manifest::{Field, Fields},
};
use crate::{
    extraneous::{BinDirStep, commands_in_bin_dir},
    js_text::js_number,
    lockfile::{BinField, normalize_bin_field},
};

const BYTE_ORDER_MARK: char = '\u{feff}';
const DEFAULT_INSTALL_SCRIPT: &str = "node-gyp rebuild";

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ScriptPackage {
    id: Option<String>,
    fields: Fields,
}

impl ScriptPackage {
    pub(super) fn installed(dir: &Path) -> Self {
        let fields: Fields = read_project_manifest(&dir.join("package.json")).unwrap_or_default();
        let id = match fields.truthy("_id") {
            Some(id) => id.text(),
            None => id_of(&fields),
        };
        Self { id, fields }
    }

    pub(super) fn with_manifest(mut self, manifest: &ScriptManifest) -> Self {
        self.fields
            .retain(|name, _| ["scripts", "gypfile"].contains(&name));
        for (name, field) in manifest.fields().iter() {
            self.fields.set(name, field.clone());
        }
        Self {
            id: id_of(&self.fields),
            ..self
        }
    }

    pub(super) fn of_project(
        dir: &Path,
        bin_dir: Option<BinDirStep>,
    ) -> Result<Self, LifecycleError> {
        let path = dir.join("package.json");
        let mut fields = read_project_manifest(&path)
            .map_err(|reason| LifecycleError::UnreadableManifest { path, reason })?;
        fields.retain(|name, _| !name.starts_with('_'));
        let scripts = match fields.get("scripts") {
            Some(Field::Object(scripts)) => {
                let mut scripts = scripts.clone();
                scripts.retain(|_, script| script.as_str().is_some());
                Some(Field::Object(scripts))
            }
            _ => None,
        };
        let declares_bin = fields.truthy("bin").is_some();
        let bin = normalized_bin(&fields).or_else(|| {
            let step = bin_dir.filter(|step| *step == BinDirStep::Walk || !declares_bin)?;
            bins_in_directory(dir, &fields, step)
        });
        for (name, field) in [("scripts", scripts), ("bin", bin)] {
            match field {
                Some(field) => fields.set(name, field),
                None => fields.remove(name),
            }
        }
        Ok(Self {
            id: id_of(&fields),
            fields,
        })
    }

    pub(super) fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    pub(super) fn name(&self) -> Option<String> {
        self.fields.truthy("name").and_then(Field::text)
    }

    pub(super) fn declares(&self, event: &str) -> bool {
        self.scripts()
            .is_some_and(|scripts| scripts.get(event).is_some())
    }

    pub(super) fn command(&self, event: &str, dir: &Path) -> Option<String> {
        let script = |name| self.scripts().and_then(|scripts| scripts.truthy(name));
        if let Some(command) = script(event) {
            return command.text();
        }
        let rebuilds = event == "install"
            && script("install").is_none()
            && script("preinstall").is_none()
            && self.fields.get("gypfile") != Some(&Field::Plain(Value::Bool(false)))
            && fs::metadata(dir.join("binding.gyp")).is_ok_and(|meta| meta.is_file());
        rebuilds.then(|| DEFAULT_INSTALL_SCRIPT.to_owned())
    }

    pub(super) fn variables(&self) -> Vec<(String, String)> {
        package_variables(&self.fields)
    }

    fn scripts(&self) -> Option<&Fields> {
        match self.fields.get("scripts") {
            Some(Field::Object(scripts)) => Some(scripts),
            _ => None,
        }
    }
}

pub(super) fn package_variables(fields: &Fields) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for name in ["name", "version", "config", "engines", "bin"] {
        if let Some(field) = fields.get(name) {
            add_variables(format!("npm_package_{name}"), field, &mut out);
        }
    }
    out
}

fn add_variables(name: String, field: &Field, out: &mut Vec<(String, String)>) {
    let value = match field {
        Field::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                add_variables(format!("{name}_{index}"), item, out);
            }
            return;
        }
        Field::Object(fields) => {
            for (key, field) in fields.iter() {
                add_variables(format!("{name}_{key}"), field, out);
            }
            return;
        }
        Field::Plain(Value::String(text)) => text.clone(),
        Field::Plain(Value::Number(number)) => js_number(number),
        Field::Plain(Value::Bool(true)) => "true".to_owned(),
        Field::Plain(_) => String::new(),
    };
    out.push((name, value));
}

fn read_project_manifest(path: &Path) -> Result<Fields, String> {
    let bytes = fs::read(path).map_err(|err| err.to_string())?;
    let text = String::from_utf8_lossy(&bytes);
    let text = text.strip_prefix(BYTE_ORDER_MARK).unwrap_or(&text);
    serde_json::from_str(text).map_err(|err| err.to_string())
}

fn bins_in_directory(dir: &Path, fields: &Fields, step: BinDirStep) -> Option<Field> {
    let Some(Field::Object(directories)) = fields.get("directories") else {
        return None;
    };
    let commands = commands_in_bin_dir(dir, directories.truthy("bin")?.as_str()?, step)?;
    let mut bins = Fields::default();
    for (name, target) in commands {
        bins.set(&name, Field::Plain(target));
    }
    bins.put_array_indexes_first();
    (!bins.is_empty()).then_some(Field::Object(bins))
}

fn normalized_bin(fields: &Fields) -> Option<Field> {
    let own_name;
    let declared: Vec<(&str, &str)> = match fields.truthy("bin")? {
        Field::Plain(Value::String(target)) => {
            own_name = fields.truthy("name")?.text()?;
            vec![(&own_name, target)]
        }
        Field::Array(targets) => targets
            .iter()
            .filter_map(Field::as_str)
            .map(|target| (target, target))
            .collect(),
        Field::Object(bins) => bins
            .iter()
            .filter_map(|(name, target)| Some((name, target.as_str()?)))
            .collect(),
        Field::Plain(_) => return None,
    };
    let mut bins = Fields::default();
    for (name, target) in &declared {
        bins.set(name, Field::Plain(Value::from(*target)));
    }
    for (name, target) in declared {
        let one = BinField::Map(vec![(Cow::Borrowed(name), Some(Cow::Borrowed(target)))]);
        let normalized = normalize_bin_field(&one, None).into_iter().next();
        if normalized.as_ref().is_none_or(|(kept, _)| kept != name) {
            bins.remove(name);
        }
        if let Some((kept, target)) = normalized {
            bins.set(&kept, Field::Plain(Value::String(target)));
        }
    }
    bins.put_array_indexes_first();
    (!bins.is_empty()).then_some(Field::Object(bins))
}

fn id_of(fields: &Fields) -> Option<String> {
    let name = fields.truthy("name")?.text()?;
    let version = fields.truthy("version")?.text()?;
    Some(format!("{name}@{version}"))
}
