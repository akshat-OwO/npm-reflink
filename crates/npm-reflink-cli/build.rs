use std::{
    collections::BTreeSet,
    env,
    error::Error,
    fmt::Write as _,
    fs,
    path::{Component, Path, PathBuf},
};

const HEADER: &str =
    "// npm-reflink-hook-version: __NPM_REFLINK_VERSION_COMMENT__\n'use strict';\n";
const ORDER: &str = "hook/main.order";
const FRAGMENTS: &str = "hook/main";
const OUT_NAME: &str = "hook.bundle.cjs";
const PLACEHOLDERS: [&str; 6] = [
    "'__NPM_REFLINK_VERSION__'",
    "'__NPM_REFLINK_BIN__'",
    "'__NPM_REFLINK_BIN_SIZE__'",
    "'__NPM_REFLINK_SUPPORTED_NPM_MAJORS__'",
    "'__NPM_REFLINK_MINIMUM_NPM_VERSION__'",
    "__NPM_REFLINK_VERSION_COMMENT__",
];

type BuildResult<T> = Result<T, Box<dyn Error>>;

fn main() -> BuildResult<()> {
    println!("cargo::rerun-if-changed={ORDER}");
    println!("cargo::rerun-if-changed={FRAGMENTS}");
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let out_dir = PathBuf::from(env::var("OUT_DIR")?);
    let bundle = bundle(&manifest_dir)?;
    let out = out_dir.join(OUT_NAME);
    let tmp = out_dir.join(format!("{OUT_NAME}.tmp"));
    println!(
        "cargo::rustc-env=HOOK_BUNDLE_DIGEST={}",
        blake3::hash(bundle.as_bytes())
    );
    fs::write(&tmp, bundle)?;
    fs::rename(&tmp, &out)?;
    Ok(())
}

fn bundle(manifest_dir: &Path) -> BuildResult<String> {
    let order = fs::read_to_string(manifest_dir.join(ORDER))?;
    check_text(ORDER, &order)?;
    let root = manifest_dir.join(FRAGMENTS);
    let mut listed = BTreeSet::new();
    let mut parts = [String::new(), String::new()];
    let mut part = 0;
    for entry in order.lines() {
        if entry.is_empty() && part == 0 {
            part = 1;
            continue;
        }
        check_entry(entry)?;
        if !listed.insert(entry.to_owned()) {
            return Err(format!("{ORDER}: duplicate entry {entry}").into());
        }
        let path = root.join(entry);
        let text = fs::read_to_string(&path)
            .map_err(|err| format!("{ORDER}: cannot read {}: {err}", path.display()))?;
        check_text(entry, &text)?;
        parts[part].push('\n');
        parts[part].push_str(&text);
    }
    check_functions(&parts.concat())?;
    let out = join_parts(&parts)?;
    let mut present = BTreeSet::new();
    collect_scripts(&root, &root, &mut present)?;
    if let Some(extra) = present.difference(&listed).next() {
        return Err(format!("{FRAGMENTS}/{extra} is not listed in {ORDER}").into());
    }
    for placeholder in PLACEHOLDERS {
        let count = out.matches(placeholder).count();
        if count != 1 {
            return Err(format!("{placeholder} appears {count} times in the hook bundle").into());
        }
    }
    one_byte_per_character(&without_indentation(&out))
}

fn without_indentation(script: &str) -> String {
    let mut out = String::with_capacity(script.len());
    for line in script.lines() {
        out.push_str(line.trim_start_matches(' '));
        out.push('\n');
    }
    out
}

fn join_parts([first, later]: &[String; 2]) -> BuildResult<String> {
    let shared = constant_names(first)?.join(", ");
    let defined = constant_names(later)?.join(", ");
    let mut out = format!("{HEADER}{first}");
    let line = out.matches('\n').count() + 6;
    write!(
        out,
        "\nfunction laterPartInputs() {{\n  return {{ line: {line}, shared: {{ {shared} }} }};\n}}\n\n\
         function npmReflinkLaterPart(require, module, shared) {{\n'use strict';\n\
         const {{ {shared} }} = shared;\n{later}\nreturn {{ {defined} }};\n}}\n"
    )?;
    Ok(out)
}

fn constant_names(part: &str) -> BuildResult<Vec<&str>> {
    let mut names = Vec::new();
    for line in part.lines() {
        let rest = line.strip_prefix("async ").unwrap_or(line);
        let Some(rest) = ["function", "const", "class"]
            .iter()
            .find_map(|kind| rest.strip_prefix(kind))
            .filter(|rest| rest.starts_with([' ', '*']))
        else {
            continue;
        };
        let name = rest
            .trim_start_matches(['*', ' '])
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
            .next()
            .unwrap_or_default();
        if name.is_empty() {
            return Err(format!("a top-level declaration has no plain name: {line}").into());
        }
        names.push(name);
    }
    Ok(names)
}

fn one_byte_per_character(script: &str) -> BuildResult<String> {
    if let Some(line) = script
        .lines()
        .find(|line| !line.is_ascii() && (line.contains("String.raw") || line.contains("//")))
    {
        return Err(format!("a non-ASCII character can't be escaped here: {line}").into());
    }
    let mut out = String::with_capacity(script.len());
    for character in script.chars() {
        if character.is_ascii() {
            out.push(character);
            continue;
        }
        for unit in character.encode_utf16(&mut [0; 2]) {
            write!(out, "\\u{unit:04x}")?;
        }
    }
    Ok(out)
}

fn check_entry(entry: &str) -> BuildResult<()> {
    let path = Path::new(entry);
    let bad = entry.trim().is_empty()
        || entry != entry.trim()
        || entry.contains('\\')
        || !entry.ends_with(".cjs")
        || path.is_absolute()
        || !path.components().all(|c| matches!(c, Component::Normal(_)));
    if bad {
        return Err(format!("{ORDER}: invalid entry {entry:?}").into());
    }
    Ok(())
}

fn check_text(name: &str, text: &str) -> BuildResult<()> {
    if text.starts_with('\u{feff}') {
        return Err(format!("{name}: starts with a byte order mark").into());
    }
    if text.contains('\r') {
        return Err(format!("{name}: contains a carriage return").into());
    }
    if !text.ends_with('\n') {
        return Err(format!("{name}: does not end with a newline").into());
    }
    Ok(())
}

fn collect_scripts(root: &Path, dir: &Path, found: &mut BTreeSet<String>) -> BuildResult<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_scripts(root, &path, found)?;
            continue;
        }
        let is_script = path
            .extension()
            .is_some_and(|ext| ext == "cjs" || ext == "js");
        if !is_script {
            continue;
        }
        let relative = path.strip_prefix(root)?;
        let parts: Vec<_> = relative
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        found.insert(parts.join("/"));
    }
    Ok(())
}

fn check_functions(bundle: &str) -> BuildResult<()> {
    let mut names = BTreeSet::new();
    for line in bundle.lines() {
        let rest = line.strip_prefix("async ").unwrap_or(line);
        let Some(rest) = rest.strip_prefix("function") else {
            continue;
        };
        if !rest.starts_with([' ', '*']) {
            continue;
        }
        let rest = rest.trim_start();
        let rest = rest.strip_prefix('*').unwrap_or(rest).trim_start();
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$')
            .collect();
        if name.is_empty() {
            continue;
        }
        if !names.insert(name.clone()) {
            return Err(format!("duplicate top-level function {name} in the hook bundle").into());
        }
    }
    Ok(())
}
