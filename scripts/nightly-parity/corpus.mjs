// The corpus: public projects pinned to commits, in corpus.json. An entry holds only the reference
// and why it is there: { repo: "owner/name", commit: "<sha>", path: "<folder or empty>", traits: [] }

import fs from 'node:fs';
import { fileURLToPath } from 'node:url';

export const CORPUS_FILE = fileURLToPath(new URL('./corpus.json', import.meta.url));

export function projectId({ repo, path }) {
  return path ? `${repo}:${path}` : repo;
}

/** Reads a corpus and rejects entries that aren't a pinned GitHub reference inside the repository. */
export function readCorpus(file = CORPUS_FILE) {
  const seen = new Set();
  return JSON.parse(fs.readFileSync(file, 'utf8')).map((entry) => {
    const { repo, commit, path, traits } = entry;
    const id = projectId(entry);
    const valid =
      /^[\w.-]+\/[\w.-]+$/.test(repo) &&
      /^[0-9a-f]{40}$/.test(commit) &&
      /^(?:[\w.@-]+(?:\/[\w.@-]+)*)?$/.test(path) &&
      !path.split('/').includes('..') &&
      Array.isArray(traits);
    if (!valid) throw new Error(`invalid corpus entry: ${JSON.stringify(entry)}`);
    if (seen.has(id)) throw new Error(`duplicate corpus entry: ${id}`);
    seen.add(id);
    return { id, repo, commit, path, traits };
  });
}

/** Entries whose id or one of whose traits equals the filter. An empty filter selects all. */
export function selectProjects(corpus, filter) {
  if (!filter) return corpus;
  const selected = corpus.filter(({ id, traits }) => id === filter || traits.includes(filter));
  if (selected.length === 0) throw new Error(`no corpus project or trait is named '${filter}'`);
  return selected;
}

/** The projects of one 1-based shard. Neighbours go to different shards. */
export function shardOf(projects, shard, shards) {
  return projects.filter((_, index) => index % shards === shard - 1);
}
