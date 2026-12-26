# npm-reflink

A machine-wide package store that accelerates local `npm` installs and deduplicates `node_modules` disk usage across git worktrees and repositories without replacing `npm` or changing developer commands.

## Language

**Package Store**:
The machine-wide, content-addressable directory of unpacked npm packages indexed by package integrity hash.
_Avoid_: global cache, cache dir, L2 store, unpacked cache

**Materialization**:
Populating a project's `node_modules` tree from the Package Store using copy-on-write clones or hardlinks.
_Avoid_: hydration, unpacking, extraction, linking

**Fast-Path Install**:
Materializing `node_modules` directly from `package-lock.json` before npm's Arborist loads, when the lockfile and manifest are in sync.
_Avoid_: bypass, direct install, Tier 1

**Fast-Path Prefetch**:
Getting what an eligible lockfile needs but the Package Store lacks before running a Fast-Path Install: downloading and ingesting missing registry tarballs, in the binary or through npm, downloading into npm's cache the tarballs of entries whose SHA-512 no local source has, and preparing Git dependencies the Git Memo has no record for.
_Avoid_: cold prefetch, tarball prewarm, Git prepare

**Resolution Prefetch**:
Speculatively fetching registry packuments and candidate tarballs in parallel during an Arborist resolution so metadata and Store Entries are already local when npm resolves and extracts.
_Avoid_: metadata prewarm, graph pre-fetch, eager resolve

**Extract Hook**:
Intercepting npm's `pacote.extract` step inside a full Arborist run so packages are materialized from or ingested into the Package Store.
_Avoid_: Tier 2, monkey-patch, pacote wrapper

**Ingestion**:
Adding a newly unpacked package into the Package Store so future installs and worktrees reuse it.
_Avoid_: capture, backfill, caching

**Cacache Bridge**:
Populating the Package Store offline by unpacking compressed tarballs already present in npm's `_cacache`.
_Avoid_: npm cache reader

**Store Entry**:
An unpacked package directory inside the Package Store, uniquely identified by its Subresource Integrity (SRI) hash and never changed after Ingestion. Its Entry Record says what it must contain. Read-only entries live in `v2/packages`; on stores where Materialization clones whole directories (macOS APFS), writable entries live in `v2/writable-packages` with npm's modes under umask `022` ([ADR 0004](docs/adr/0004-writable-store-entries-on-cow-stores.md)). Every file keeps the tarball's execute bits. Entries in `v2/entries` and `v2/writable-entries`, left by builds that marked every declared bin executable, are adopted only when their modes match the tarball's ([ADR 0007](docs/adr/0007-store-entries-keep-tarball-bin-modes.md)).
_Avoid_: cached package, store folder, package blob

**Entry Record**:
What a Store Entry must contain, kept in `v2/records`: every path with its type, size, mode and mtime, and a content hash where npm's cache has no tarball to compare with. Ingestion appends it to `v2/new-records`, and the next Entry Check files it ([ADR 0012](docs/adr/0012-check-store-entries-against-a-record.md)).
_Avoid_: manifest, checksum file, entry metadata

**Entry Check**:
Comparing each Store Entry an install used with its Entry Record, by `stat`, and by contents where an mtime differs. It runs once npm has exited and no install uses the store. Until then it is owed, and listed in `v2/pending-checks`. `npm-reflink verify` makes the same comparison for the whole Package Store and reads every file.
_Avoid_: verification, scan, audit

**Confirmed Store Entry**:
A Store Entry that `v2/sync/confirmed` lists because the Entry Check's process synced it to the disk. After a reboot, an install uses only confirmed entries as they are ([ADR 0014](docs/adr/0014-distrust-unsynced-entries-after-a-reboot.md)).
_Avoid_: durable, flushed, committed entry

**Repair**:
Setting a damaged Store Entry aside, so that it is built again from npm's cache, the registry, or the dependency's own scripts.
_Avoid_: heal, restore, fix-up

**Integrity Memo**:
The record in the Package Store (`<store>/v2/integrity`) of SHA-512 integrities that npm verified for lockfile entries that have no `integrity` or only a `sha1-` one, keyed by the tarball URL npm fetches, the packument URL and version, or the SHA-1.
_Avoid_: integrity cache, sha cache

**Packument Index**:
The record in the Package Store of what version selection reads from a packument npm cached (its dist-tags, publish times, and each version's deprecation and engines), keyed by the integrity of the cached packument body, so a warm resolving install picks versions without parsing the whole packument.
_Avoid_: packument cache, metadata cache, packument digest

**In-Process Resolver**:
What resolves a missing or out-of-date lockfile inside the Fast-Path Install, from packuments that are fresh in npm's cache, for projects without overrides, workspaces, non-registry dependencies or peer conflicts that make npm stop. Everything else is left to npm's Arborist.
_Avoid_: stage 4, Rust resolver, Arborist replacement

**Git Memo**:
The record in the Package Store (`<store>/v2/git`) of which Store Entry holds what npm prepared and packed for a Git dependency, and of the `gitignore-fallback` warning npm printed while packing it, keyed by the dependency's pinned `resolved` URL, where npm got the files (the host's tarball or a clone), and the npm, Node, platform, and config inputs that can change that result.
_Avoid_: git cache, prepared cache, git index

**npm Answer**:
The record in the Package Store (`<store>/v2/npm-answers`) of what npm asked, and a digest of what it was told, about tag, Git and URL dependencies that only a bundled package satisfies, kept per project so that the next install repeats only those questions ([ADR 0016](docs/adr/0016-remember-npms-answers-for-packages-it-cannot-check.md)).
_Avoid_: resolution cache, answer cache, resolution memo

**Built Store Entry**:
A Store Entry holding a dependency's package folder after its install scripts ran, named by a key of the package's integrity, its resolved dependency graph, the npm, Node, and platform it was built with, and npm's resolved config, so a later install, on the Fast-Path or on npm's normal path, can skip those scripts.
_Avoid_: side-effects cache, build cache entry, prebuilt package

**Store Lock**:
The advisory lock on `<store>/store.lock` (and, on Unix, the Package Store root directory) that readers of Store Entries hold shared and `npm-reflink gc` takes exclusively without waiting, so garbage collection never deletes an entry an install is reading and reports the store as busy instead.
_Avoid_: gc lock, store mutex

**Hidden Lockfile**:
The `node_modules/.package-lock.json` manifest npm writes and reads to determine the installed tree state without walking every directory.
_Avoid_: dot-lockfile, internal lockfile

**Script Policy**:
The effective rule set—derived from the active npm major version, `package.json` `allowScripts`, and CLI flags—that determines which dependency lifecycle scripts are permitted to run.
_Avoid_: allowlist, script config, trust rules

