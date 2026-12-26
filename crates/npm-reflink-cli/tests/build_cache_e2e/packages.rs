use super::*;

pub(super) const BINARY_PATH: &str = "/binary/tool";
pub(super) const BINARY_BODY: &[u8] = b"#!/bin/sh\necho fixture tool\n";

pub(super) const NATIVE_PACKAGE: &str = "fixture-native";

pub(super) struct Pkg {
    pub(super) name: &'static str,
    pub(super) version: &'static str,
    pub(super) tgz: Vec<u8>,
    pub(super) integrity: Integrity,
    pub(super) lock: Value,
}

pub(super) fn pkg(
    name: &'static str,
    version: &'static str,
    manifest: Value,
    files: &[(&str, &[u8], u32)],
    lock: Value,
) -> Pkg {
    let mut manifest = manifest;
    manifest["name"] = json!(name);
    manifest["version"] = json!(version);
    manifest["license"] = json!("MIT");
    let manifest = serde_json::to_vec_pretty(&manifest).unwrap();
    let mut all: Vec<(&str, &[u8], u32)> = vec![("package.json", &manifest, 0o644)];
    all.extend_from_slice(files);
    let (tgz, integrity) = build_tgz(&all);
    Pkg {
        name,
        version,
        tgz,
        integrity,
        lock,
    }
}

pub(super) const LOG_JS: &str = "require('node:fs').appendFileSync(process.env.FIXTURE_LOG, \
                      require('./package.json').name + '\\n');\n";

pub(super) fn header_pkg(version: &'static str, answer: u32) -> Pkg {
    let header = format!("#define FIXTURE_ANSWER {answer}\n");
    pkg(
        "fixture-header",
        version,
        json!({ "main": "index.js" }),
        &[
            (
                "index.js",
                b"module.exports = { include: require('node:path').join(__dirname, 'include') };\n",
                0o644,
            ),
            ("include/answer.h", header.as_bytes(), 0o644),
        ],
        json!({}),
    )
}

pub(super) fn native_pkg() -> Pkg {
    pkg(
        NATIVE_PACKAGE,
        "1.0.0",
        json!({
            "main": "index.js",
            "dependencies": { "fixture-header": "^1.0.0" },
            "scripts": { "postinstall": "node log.js" }
        }),
        &[
            (
                "binding.gyp",
                br#"{"targets":[{"target_name":"addon","sources":["addon.c"],"include_dirs":["<!(node -p \"require('fixture-header').include\")"]}]}"#,
                0o644,
            ),
            (
                "addon.c",
                b"#include <node_api.h>\n#include \"answer.h\"\n\
static napi_value Answer(napi_env env, napi_callback_info info) {\n\
  napi_value v; napi_create_int32(env, FIXTURE_ANSWER, &v); return v;\n}\n\
NAPI_MODULE_INIT() {\n  napi_value fn;\n\
  napi_create_function(env, \"answer\", NAPI_AUTO_LENGTH, Answer, NULL, &fn);\n  return fn;\n}\n",
                0o644,
            ),
            (
                "index.js",
                b"module.exports = require('./build/Release/addon.node');\n",
                0o644,
            ),
            ("log.js", LOG_JS.as_bytes(), 0o644),
        ],
        json!({ "hasInstallScript": true, "dependencies": { "fixture-header": "^1.0.0" } }),
    )
}

pub(super) fn download_pkg() -> Pkg {
    let fetch = format!(
        "{LOG_JS}const fs = require('node:fs');\n\
require('node:http').get(process.env.FIXTURE_BINARY_URL, (res) => {{\n\
  const chunks = [];\n\
  res.on('data', (c) => chunks.push(c));\n\
  res.on('end', () => {{\n\
    if (res.statusCode !== 200) {{ process.exitCode = 1; return; }}\n\
    fs.mkdirSync('bin', {{ recursive: true }});\n\
    fs.writeFileSync('bin/tool', Buffer.concat(chunks), {{ mode: 0o777 }});\n\
    fs.mkdirSync('vendor/data', {{ recursive: true }});\n\
    fs.writeFileSync('vendor/data/info.txt', 'downloaded\\n');\n\
  }});\n\
}}).on('error', (err) => {{ console.error(err); process.exitCode = 1; }});\n"
    );
    pkg(
        "fixture-download",
        "1.0.0",
        json!({ "scripts": { "postinstall": "node fetch.js" } }),
        &[("fetch.js", fetch.as_bytes(), 0o644)],
        json!({ "hasInstallScript": true }),
    )
}

pub(super) fn simple_pkg(name: &'static str, event: &str) -> Pkg {
    pkg(
        name,
        "1.0.0",
        json!({ "scripts": { event: "node build.js" } }),
        &[(
            "build.js",
            format!(
                "{LOG_JS}require('node:fs').mkdirSync('out');\n\
require('node:fs').writeFileSync('out/built.txt', 'built\\n');\n"
            )
            .as_bytes(),
            0o644,
        )],
        json!({ "hasInstallScript": true }),
    )
}

#[cfg(debug_assertions)]
pub(super) fn built_pkg(name: &'static str, version: &'static str, deps: Value) -> Pkg {
    let build = format!(
        "{LOG_JS}require('node:fs').mkdirSync('out');\n\
require('node:fs').writeFileSync('out/built.txt', 'built\\n');\n"
    );
    let mut lock = json!({ "hasInstallScript": true });
    if deps.as_object().is_some_and(|deps| !deps.is_empty()) {
        lock["dependencies"] = deps.clone();
    }
    pkg(
        name,
        version,
        json!({ "dependencies": deps, "scripts": { "postinstall": "node build.js" } }),
        &[("build.js", build.as_bytes(), 0o644)],
        lock,
    )
}

pub(super) fn bin_pkg(name: &'static str, bin: &str, in_tarball: bool) -> Pkg {
    let target = format!("bin/{bin}.js");
    let create = format!(
        "{LOG_JS}if (!require('node:fs').existsSync('{target}')) {{\n\
  require('node:fs').mkdirSync('bin', {{ recursive: true }});\n\
  require('node:fs').writeFileSync('{target}', '#!/usr/bin/env node\\n');\n\
}}\n"
    );
    let mut files: Vec<(&str, &[u8], u32)> = vec![
        ("noop.js", b"\n", 0o644),
        ("postinstall.js", create.as_bytes(), 0o644),
    ];
    let shebang = b"#!/usr/bin/env node\n";
    if in_tarball {
        files.push((&target, shebang, 0o644));
    }
    pkg(
        name,
        "1.0.0",
        json!({
            "bin": { bin: target },
            "scripts": { "preinstall": "node noop.js", "postinstall": "node postinstall.js" },
        }),
        &files,
        json!({ "hasInstallScript": true, "bin": { bin: target } }),
    )
}

pub(super) fn failing_pkg() -> Pkg {
    pkg(
        "fixture-fail",
        "1.0.0",
        json!({ "scripts": { "install": "node -e \"process.exit(3)\"" } }),
        &[],
        json!({ "hasInstallScript": true }),
    )
}
