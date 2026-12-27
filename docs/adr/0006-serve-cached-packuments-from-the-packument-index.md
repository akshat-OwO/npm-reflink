# Serve cached packuments from the Packument Index

Keep one index per cached registry response, keyed by body integrity. On a cache hit the hook answers `json()` from the index. npm still controls requests and freshness under [ADR 0002](0002-delegate-network-fetches-to-npm.md).

A warm TypeScript install without a lockfile selected about 386 of 76,091 versions. Reading all 354 packuments meant processing 237 MiB. Hashing in cacache took 130 ms and parsing in `minipass-fetch` took 364 ms of a 1.3 s install.

## Decisions

- **Hook point.** On cache hits (`x-local-cache-status` of `hit`, `stale` or `revalidated`), identified by `x-local-cache-hash`, the hook answers the response's `json()` from the index and never reads the full body.

  For a miss, npm retains HTTP handling, headers, retries, redirects, `CachePolicy` and cache index metadata. The worker accepts storable `200 GET` responses with default SHA-512 and either no compression, `gzip` or `x-gzip`.

  In one pass, `ingest-packument` decompresses the body, computes SHA-512, publishes the cache blob atomically and builds the index off Node's main thread. Other responses, consumers outside `json()` and invalid or missing indexes use npm.
- **Version selection.** npm's own `npm-pick-manifest` picks the version, running on stand-ins that carry only the fields it reads. A pick first runs on a stand-in whose `versions` answers only lookups of a single version, which is all a pick of a dist-tag, an exact version, or a range that `latest` satisfies needs.

  Any other access, such as listing the versions, stops that run, and the pick runs again on a stand-in with a stub for every version. The hook then returns the chosen version's real manifest, parsed from its bytes in the cached body. Any other reader of the packument gets the same manifests `JSON.parse` would produce, parsed on access.
- **Integrity.** Serving from the index skips cacache's SHA-512 check of the whole body on read. The index is built from a body that passed that check, and it stores a BLAKE3 of each version's byte range. The hook checks the ranges it reads, and any mismatch, missing body or unreadable index falls back to npm's full read for that packument.
- **When the index is built.** Eligible cold and updated packument misses build the index in-flight on the Rust worker pool as responses arrive (avoiding main-thread `minizlib` decompression, `ssri` SHA-512, and full `JSON.parse` during `cold-nolock`). For cached bodies that lack an index (for example, populated by plain npm before npm-reflink ran), the worker still builds the index from the cached body after npm reads it, finishing any queued work once stdin closes.
- **Where it lives.** In the Package Store, next to the Integrity Memo and the Git Memo. Because the key is the body's integrity, one index is correct for every npm cache holding that body. `npm-reflink gc` cleans up the records.

## Considered options

- **Reproduce make-fetch-happen's freshness check before pacote fetches.** Rejected: it would duplicate npm's HTTP cache rules, and any drift would change which requests npm makes. [ADR 0021](0021-resolve-simple-projects-without-arborist.md) reproduces a stricter subset of the check, and only to decide whether npm is needed.
- **Hook cacache's body read.** Rejected: npm would still parse the whole body, so it saves only the hash.
- **Build the index in the hook from the object npm parsed.** Rejected: it adds main-thread work to the install that builds it.
- **Store every version's manifest in the index, as pnpm does.** Rejected: it roughly doubles the disk packuments use. Once npm's cached body is gone, npm refetches it anyway.
- **Reimplement version selection on the index.** Rejected: the results would drift from npm whenever `npm-pick-manifest` changes.
- **Switch Arborist to abbreviated ("corgi") metadata (`fullMetadata: false`).** Rejected: breaks parity with npm. Arborist writes `license` and `funding` to `package-lock.json`, `before`/`min-release-age` needs top-level `time`, and `allowScripts` needs full `scripts`, none of which are present in corgi responses.

  Changing `Accept` also misses existing `_cacache` entries (`vary: accept`) and changes the network requests npm sends.
- **Parse full packuments in parallel in Rust without a persistent index.** Rejected: every warm install would still read and hash all 237 MiB from disk (hurting slower CPUs and filesystems like XFS) and still pay to serialize data back into V8.
- **Cache the resolved lockfile.** A Resolution Memo keyed by manifest, config and packument integrities could skip Arborist for exact repeats within the cache lifetime. It would miss on manifest edits, named installs, new projects and stale packuments.

  It also requires duplicating HTTP cache freshness checks and tracking every resolution-affecting input. It could be stacked later on top of the Packument Index if needed. [ADR 0016](0016-remember-npms-answers-for-packages-it-cannot-check.md) remembers only the answers for packages npm can't check in the lockfile, and asks npm for them again.
- **Fast-Path Materialization after Arborist resolves.** Deferred: handing Arborist's resolved `idealTree` to Rust for one-pass Materialization only addresses `reify` (~160 ms on `typescript`), not the 885 ms `buildIdealTree` bottleneck. It can be evaluated separately later, especially for very large trees like `vscode`.
- **Replace Arborist with a Rust dependency resolver.** Rejected: reproducing Arborist's hoisting, peer-dependency resolution, overrides, workspaces, and exact `package-lock.json` output across npm 10, 11, and 12 carries too much parity risk and maintenance cost. [ADR 0021](0021-resolve-simple-projects-without-arborist.md) later added a resolver for projects that use none of these.
- **Skip no-op writes in `cacache.index.compact()`.** Noted as a separate, stackable follow-up: `make-fetch-happen` calls `cacache.index.compact()` on every cache hit, which unconditionally creates a temp file and renames it over the index bucket even when nothing changed. Kept out of this change so the Packument Index stays isolated and measurable on its own.
