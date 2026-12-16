#!/usr/bin/env node
// Generates crates/npm-reflink-core/src/nopt/tables: the npm config keys and CLI shorthands
// that npm's `nopt` reads the command line with, from npm's own `@npmcli/config` definitions.
//
// Usage, with one npm package directory per supported major (the newest release of each):
//
//   node scripts/gen-nopt-tables.cjs <npm-10-dir> <npm-11-dir> <npm-12-dir> \
//     --out-dir crates/npm-reflink-core/src/nopt/tables
//   Add --check to verify the files without writing. Requires rustfmt +nightly-2026-11-20.
//
// An npm package directory is the one holding npm's `package.json`, for example
// `$(npm prefix -g)/lib/node_modules/npm`, or a `package/` directory unpacked from
// `npm pack npm@10.9.11`.
//
// Only what `nopt-lib.js` `parse` looks at is kept: whether a key's type is `Boolean`, `String`,
// another single type, or a list, and for a list whether it holds `Boolean`, `String`, `Number`,
// `null`, and which string literals. The script fails on a type shape the Rust port does not model.
'use strict'

const path = require('path')

const fs = require('node:fs')
const { execFileSync } = require('node:child_process')
const { parseArgs } = require('node:util')
const { values: { 'out-dir': outDir, check }, positionals } = parseArgs({
  options: { 'out-dir': { type: 'string' }, check: { type: 'boolean' } },
  allowPositionals: true,
})
const dirs = positionals.map(dir => path.resolve(dir))
if (!outDir || !dirs.length || dirs.length > 8) {
  console.error('usage: gen-nopt-tables.cjs --out-dir <dir> [--check] <npm-dir>...')
  process.exit(2)
}

const versions = []
// key -> Map(rustType -> mask)
const keys = new Map()
// shorthand -> Map(expansionJson -> mask)
const shorts = new Map()

const rustStr = (s) => JSON.stringify(s)

for (const [index, dir] of dirs.entries()) {
  const pkg = require(path.join(dir, 'package.json'))
  if (pkg.name !== 'npm') {
    throw new Error(`${dir} is not an npm package directory`)
  }
  const major = Number(pkg.version.split('.')[0])
  if (versions.some((v) => v.major === major)) {
    throw new Error(`two directories for npm ${major}`)
  }
  versions.push({ major, version: pkg.version })
  const bit = 1 << index

  const configDir = path.join(dir, 'node_modules/@npmcli/config/lib')
  const { definitions, shorthands } = require(path.join(configDir, 'definitions'))
  const nopt = require(path.join(dir, 'node_modules/nopt'))
  const { Boolean: B, String: S, Number: N } = {
    Boolean: nopt.typeDefs.Boolean.type,
    String: nopt.typeDefs.String.type,
    Number: nopt.typeDefs.Number.type,
  }
  const known = new Set(Object.values(require(path.join(configDir, 'type-defs'))).map((d) => d.type))

  const classify = (key, type) => {
    let t = type
    if (Array.isArray(t) && t.length === 1) {
      t = t[0]
    }
    if (!Array.isArray(t)) {
      if (t === B) {
        return 'Bool'
      }
      if (t === S) {
        return 'Str'
      }
      // A bare `null` would make `--key false` boolean; npm defines none.
      if (t === null || t === undefined || (typeof t === 'function' && !known.has(t))) {
        throw new Error(`${key}: unmodelled type ${String(t)}`)
      }
      return 'Value'
    }
    for (const entry of t) {
      const literal = entry === null || ['string', 'number', 'boolean'].includes(typeof entry)
      if (!literal && !known.has(entry)) {
        throw new Error(`${key}: unmodelled list entry ${String(entry)}`)
      }
    }
    // `parse` compares a list's literals with the next argument by `===`, so only string literals
    // can match. `local-address` lists the host's own IP addresses (`os.networkInterfaces()`),
    // which differ per machine, so they are left out.
    const literals = key === 'local-address'
      ? []
      : [...new Set(t.filter((e) => typeof e === 'string'))].sort()
    const flag = (v) => (t.includes(v) ? 'true' : 'false')
    return `NoptList { boolean: ${flag(B)}, string: ${flag(S)}, number: ${flag(N)}, ` +
      `null: ${flag(null)}, literals: &[${literals.map(rustStr).join(', ')}] }`
  }

  for (const [key, def] of Object.entries(definitions)) {
    const rust = classify(key, def.type)
    const byType = keys.get(key) ?? new Map()
    byType.set(rust, (byType.get(rust) ?? 0) | bit)
    keys.set(key, byType)
  }
  for (const [name, expansion] of Object.entries(shorthands)) {
    const list = Array.isArray(expansion) ? expansion : expansion.split(/\s+/)
    const json = JSON.stringify(list)
    const byExp = shorts.get(name) ?? new Map()
    byExp.set(json, (byExp.get(json) ?? 0) | bit)
    shorts.set(name, byExp)
  }
}

const shapes = new Map()
const names = new Set()
const lists = ['use super::super::NoptList;']
const rows = [
  'use super::super::NoptType::{self, Bool, List, Str, Value};',
  'use super::list_types::*;',
  '',
  'pub(in super::super) const KEYS: &[(&str, NoptType, u8)] = &[',
]
for (const key of [...keys.keys()].sort()) {
  for (const [rust, mask] of keys.get(key)) {
    let type = rust
    if (rust.startsWith('NoptList ')) {
      if (!shapes.has(rust)) {
        const base = key.toUpperCase().replaceAll('-', '_')
        let name = base
        for (let i = 2; names.has(name); i++) name = base + '_' + i
        names.add(name)
        shapes.set(rust, name)
        lists.push('', `pub(super) const ${name}: NoptList = ${rust};`)
      }
      type = `List(&${shapes.get(rust)})`
    }
    rows.push(`    (${rustStr(key)}, ${type}, ${mask}),`)
  }
}
rows.push('];')

const expansions = ['pub(in super::super) const SHORTHANDS: &[(&str, &[&str], u8)] = &[']
for (const name of [...shorts.keys()].sort()) {
  for (const [json, mask] of shorts.get(name)) {
    const args = JSON.parse(json).map(rustStr).join(', ')
    expansions.push(`    (${rustStr(name)}, &[${args}], ${mask}),`)
  }
}
expansions.push('];')

const root = [
  'mod keys;',
  'mod list_types;',
  'mod shorthands;',
  '',
  'pub(super) use keys::KEYS;',
  'pub(super) use shorthands::SHORTHANDS;',
  '',
  'pub(super) const NPM_VERSIONS: &[(u32, &str)] = &[',
  ...versions.map(v => `    (${v.major}, ${rustStr(v.version)}),`),
  '];',
]

const files = { mod: root, list_types: lists, keys: rows, shorthands: expansions }
const outputs = Object.entries(files).map(([name, lines]) => {
  const file = path.join(outDir, name + '.rs')
  const source = execFileSync('rustfmt', [
    '+nightly-2026-11-20', '--edition', '2024', '--config-path', path.resolve(__dirname, '..'),
  ], { input: lines.join('\n') + '\n', encoding: 'utf8' })
  if (source.trimEnd().split('\n').length > 480) throw new Error(file + ' exceeds 480 lines')
  return [file, source]
})

if (!check) fs.mkdirSync(outDir, { recursive: true })
for (const [file, source] of outputs) {
  if (!check) {
    fs.writeFileSync(file, source)
  } else if (!fs.existsSync(file) || fs.readFileSync(file, 'utf8') !== source) {
    console.error('missing or outdated: ' + file)
    process.exitCode = 1
  }
}
