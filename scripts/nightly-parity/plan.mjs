#!/usr/bin/env node
// Prints the job matrix of a nightly parity run as JSON: one job per shard, each with one npm.
//
// Usage: node scripts/nightly-parity/plan.mjs [--npm rotate|<version>] [--project <id|trait>]
//
// `rotate` gives neighbouring shards npm 10, 11 and latest and moves each shard to the next one
// every day, so three nights in a row install every project with all three.

import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { readCorpus, selectProjects } from './corpus.mjs';

export const ROTATION = ['10', '11', 'latest'];
const PROJECTS_PER_SHARD = 20;

/** `day` is a count of days, such as days since the epoch. */
export function planShards({ projects, npm, day }) {
  const shards = Math.ceil(projects / PROJECTS_PER_SHARD);
  return Array.from({ length: shards }, (_, index) => ({
    shard: index + 1,
    shards,
    npm_spec: npm === 'rotate' ? ROTATION[(index + day) % ROTATION.length] : npm,
  }));
}

/** The newest published version a spec matches. Every shard of a run then tests the same one. */
function resolveNpm(spec) {
  const found = JSON.parse(
    execFileSync('npm', ['view', `npm@${spec}`, 'version', '--json'], { encoding: 'utf8' }),
  );
  return Array.isArray(found) ? found.at(-1) : found;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const { values } = parseArgs({
    options: {
      npm: { type: 'string', default: 'rotate' },
      project: { type: 'string', default: '' },
    },
  });
  const jobs = planShards({
    projects: selectProjects(readCorpus(), values.project).length,
    npm: values.npm,
    day: Math.floor(Date.now() / 86_400_000),
  });
  const versions = new Map();
  for (const { npm_spec: spec } of jobs) {
    if (!versions.has(spec)) versions.set(spec, resolveNpm(spec));
  }
  console.log(JSON.stringify(jobs.map((job) => ({ ...job, npm: versions.get(job.npm_spec) }))));
}
