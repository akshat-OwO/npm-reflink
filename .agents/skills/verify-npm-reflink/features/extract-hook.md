# Extract Hook

When Fast-Path does not apply, for example `npm install <pkg>`, npm runs its full Arborist. The hook intercepts npm's package extraction so each package is materialized from the Package Store when present, or extracted by npm and ingested into the store when not. The resulting tree, `package.json`, and lockfile match vanilla npm.

## Sub-features

- `extract-hit` materializes packages from the store or `_cacache` (`"hit":true`).
- `extract-ingest` lets npm extract a package missing from the store, then ingests it so the next install hits.
- `extract-parity` writes the same tree, `package.json`, and `package-lock.json` as vanilla `npm install <pkg>`.

## How to get to it (user POV)

- `npm install <pkg>` or `npm install <pkg>@<version>` with the hook loaded.
- Any install Fast-Path rejects, such as `install-strategy=linked` (fixture `linked`).

## Driving it with verify.sh

Preconditions:

- Baseline from the [index](./README.md).
- The npm cache does not yet hold `is-even@1.0.0` (a fresh run directory satisfies this).

- **Vanilla reference.** Run `A="$($V fixture "$RUN" hoisted x-vanilla)"`, `$V drive "$RUN" x-vanilla --vanilla --cwd "$A" -- npm install --no-audit --no-fund is-odd@3.0.1`, and `$V tree "$RUN" "$A" x-vanilla`. `exit=0`; `$A/package.json` lists `is-odd`.
- **Hooked add.** Run `B="$($V fixture "$RUN" hoisted x-hook)"` and `$V drive "$RUN" x-hook --cwd "$B" -- npm install --no-audit --no-fund is-odd@3.0.1`. The line shows `fast_path=fallback`; `x-hook.stderr` has `extract hook installed` and `extract hook: hits=9 misses=0` with each hit's source (`cacache` on an empty store).
- **Parity.** Run `$V tree "$RUN" "$B" x-hook` and `$V compare "$RUN" x-vanilla x-hook`. `differences=0`, which covers `package.json` and `package-lock.json`.
- **Store hit.** Repeat the hooked add on a fresh copy. Run `C="$($V fixture "$RUN" hoisted x-hook2)"` and `$V drive "$RUN" x-hook2 --cwd "$C" -- npm install --no-audit --no-fund is-odd@3.0.1`. `x-hook2.stderr` shows hits with `"source":"store"`.
- **Ingestion of a network miss.** Add a package npm has not cached. Run `$V drive "$RUN" x-miss --cwd "$C" -- npm install --no-audit --no-fund is-even@1.0.0`. `x-miss.stderr` has `misses=` greater than zero. Then `D="$($V fixture "$RUN" hoisted x-hit)"` and `$V drive "$RUN" x-hit --cwd "$D" -- npm install --no-audit --no-fund is-even@1.0.0`, whose stderr has `misses=0` and a `"source":"store"` hit for `is-even`.
- **Proof.** Keep `x-*.stderr`, `x-hook.compare.txt`, and the metrics.

## Gotchas

- The first `npm install <pkg>` fetches packuments from the registry, so `ms` includes network time on both sides; compare hooked and vanilla timings only after both have warm packument caches.
- `fast_path=fallback` with reason `positional package arguments are not eligible` is the expected entry into this feature, not a failure.
- `extract hook: hits=0 misses=0` means npm extracted nothing (the tree was already complete), not that the hook was inactive; check for `extract hook installed`.
