// The files of a generated case on disk: the project before its first install, and edits to it.

import fs from 'node:fs';
import path from 'node:path';
import { editManifest } from './generate.mjs';

function writeManifest(root, file, manifest) {
  const target = path.join(root, file);
  fs.mkdirSync(path.dirname(target), { recursive: true });
  fs.writeFileSync(target, `${JSON.stringify(manifest, null, 2)}\n`);
  const bins = typeof manifest.bin === 'string' ? [manifest.bin] : Object.values(manifest.bin ?? {});
  for (const bin of bins) {
    const script = path.join(path.dirname(target), bin);
    fs.mkdirSync(path.dirname(script), { recursive: true });
    // An install makes it executable, so an existing file stays as it is.
    if (!fs.existsSync(script)) fs.writeFileSync(script, '#!/usr/bin/env node\n');
  }
}

export function writeProject(root, { npmrc, files }) {
  fs.mkdirSync(root, { recursive: true });
  const config = Object.entries(npmrc).map(([key, value]) => `${key}=${value}\n`);
  if (config.length > 0) fs.writeFileSync(path.join(root, '.npmrc'), config.join(''));
  for (const [file, manifest] of Object.entries(files)) writeManifest(root, file, manifest);
}

/** Applies a step's edits. `remove` deletes a path, which must not follow or change a hardlink. */
export async function applyEdits(root, edits, remove) {
  for (const edit of edits) {
    if (edit.remove) {
      await remove(edit.remove);
      continue;
    }
    const file = path.join(root, edit.file);
    const manifest = fs.existsSync(file) ? JSON.parse(fs.readFileSync(file, 'utf8')) : undefined;
    // A shrunk case can edit a workspace it no longer has.
    if (!manifest && edit.key.length > 0) continue;
    writeManifest(root, edit.file, editManifest(manifest, edit));
  }
}

const list = (value) => JSON.stringify(value).replace(/^"|"$/g, '');

function describeEdit(edit) {
  if (edit.remove) return `delete ${edit.remove}`;
  if (edit.key.length === 0) return `create ${edit.file}: ${JSON.stringify(edit.value)}`;
  const at = `${edit.file} ${edit.key.join(' > ')}`;
  return edit.value === null ? `remove ${at}` : `set ${at} to ${list(edit.value)}`;
}

/** A case as text a person can read and rebuild. */
export function describeCase(testCase) {
  const out = ['registry:'];
  for (const [name, versions] of Object.entries(testCase.packages)) {
    for (const [version, { $bundled, $markBundled, $binMode, $omitBins, $files, ...fields }] of Object.entries(versions)) {
      const notes = [];
      if ($bundled) notes.push(`tarball bundles ${Object.entries($bundled).map((entry) => entry.join('@')).join(', ')}`);
      if ($markBundled) notes.push('bundled copies have a license and distinct index.js files');
      if ($binMode === 0o644) notes.push('bin files have mode 0644');
      if ($omitBins) notes.push('tarball omits declared bin files');
      if ($files) notes.push(`tarball also has ${$files.join(', ')}`);
      const suffix = notes.length > 0 ? `  (${notes.join('; ')})` : '';
      out.push(`  ${name}@${version} ${JSON.stringify(fields)}${suffix}`);
    }
  }
  for (const name of testCase.unpublished ?? []) out.push(`  ${name} is only available inside tarballs.`);
  if (testCase.publicTarballs) out.push('  Tarball URLs name registry.npmjs.org.');
  out.push('project:');
  for (const [key, value] of Object.entries(testCase.npmrc)) out.push(`  .npmrc ${key}=${value}`);
  for (const [file, manifest] of Object.entries(testCase.files)) out.push(`  ${file} ${JSON.stringify(manifest)}`);
  out.push('steps, with the package-lock.json that plain `npm install` writes and no node_modules:');
  for (const [index, { edits, run }] of testCase.steps.entries()) {
    const changes = edits.map((edit) => `${describeEdit(edit)}, then `).join('');
    out.push(`  ${index + 1}. ${changes}npm ${run.join(' ')}`);
  }
  return out.join('\n');
}
