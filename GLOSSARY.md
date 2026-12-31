# npm-reflink glossary

## Language

Use the terms in the first column in code reviews, issues and documentation.

| Term | Meaning | Avoid |
| --- | --- | --- |
| **Built Store Entry** | A dependency directory saved after successful install scripts. Reuse depends on package integrity, dependency graph, runtime, platform and config. | side-effects cache, build cache entry, prebuilt package |
| **Cacache Bridge** | The offline path from a compressed tarball in npm's `_cacache` to an unpacked Store Entry. | npm cache reader |
| **Confirmed Store Entry** | An entry listed in `v2/sync/confirmed` after a [disk sync](docs/adr/0014-distrust-unsynced-entries-after-a-reboot.md). It can be reused after a restart. | durable, flushed, committed entry |
| **Entry Check** | The background comparison of recently used entries with their records. `npm-reflink verify` reads every file in the store. | verification, scan, audit |
| **Entry Record** | The expected paths, types, sizes, modes, timestamps and any content hashes for one entry. [ADR 0012](docs/adr/0012-check-store-entries-against-a-record.md) describes the format. | manifest, checksum file, entry metadata |
| **Extract Hook** | The wrapper around `pacote.extract` that supplies stored packages to npm and saves new ones. | Tier 2, monkey-patch, pacote wrapper |
| **Fast-Path Install** | An install that builds the tree directly from a matching lockfile. It can also install a newly resolved tree. | bypass, direct install, Tier 1 |
| **Fast-Path Prefetch** | Fetching missing tarballs, recovering missing SHA-512 values and preparing Git dependencies before the Fast-Path builds the tree. | cold prefetch, tarball prewarm, Git prepare |
| **Git Memo** | A record of the package npm prepared from a pinned commit and any packing warning. Reuse depends on the source, runtime, platform and config. | git cache, prepared cache, git index |
| **Hidden Lockfile** | `node_modules/.package-lock.json` describes the installed tree so npm can avoid walking every directory. | dot-lockfile, internal lockfile |
| **In-Process Resolver** | The part of the Fast-Path that resolves simple projects from fresh cached metadata. Arborist handles unsupported cases. | stage 4, Rust resolver, Arborist replacement |
| **Ingestion** | Adding a package to the store for reuse. | capture, backfill, caching |
| **Integrity Memo** | A verified SHA-512 for a lockfile entry with missing or SHA-1 integrity, or a version's SHA-512 and publish time. Lookup uses the tarball URL, packument URL and version, or SHA-1. | integrity cache, sha cache |
| **Materialization** | Building `node_modules` from the store with clones, hardlinks or private copies. | hydration, unpacking, extraction, linking |
| **Package Store** | The shared directory of unpacked packages. A package's integrity hash identifies its contents. | global cache, cache dir, L2 store, unpacked cache |
| **Packument Index** | A summary of a cached registry document (packument), keyed by its integrity. It lets npm select versions without parsing the full response. | packument cache, metadata cache, packument digest |
| **Repair** | Setting aside a damaged entry so npm-reflink can rebuild it from cache, the registry or a script. | heal, restore, fix-up |
| **Resolution Prefetch** | Fetching registry metadata and likely tarballs while Arborist chooses versions. Arborist still makes the final decision. | metadata prewarm, graph pre-fetch, eager resolve |
| **Script Policy** | The rules that decide which dependency scripts may run, based on npm version, `allowScripts` and command flags. | allowlist, script config, trust rules |
| **Store Entry** | One unpacked package identified by its Subresource Integrity (SRI) hash. [ADR 0004](docs/adr/0004-writable-store-entries-on-cow-stores.md) covers writable APFS entries. [ADR 0007](docs/adr/0007-store-entries-keep-tarball-bin-modes.md) covers execute bits and migration. | cached package, store folder, package blob |
| **Store Lock** | A shared lock for readers and an exclusive lock for cleanup. `gc` reports a busy store if an install holds the lock. | gc lock, store mutex |
| **npm Answer** | A saved question and answer digest for a bundled dependency with an uncertain source. It lets npm [repeat just that request](docs/adr/0016-remember-npms-answers-for-packages-it-cannot-check.md). | resolution cache, answer cache, resolution memo |
