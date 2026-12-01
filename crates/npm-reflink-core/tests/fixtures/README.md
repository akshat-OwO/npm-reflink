# Lockfile & Eligibility Test Fixtures

## Vendored Real-World Fixtures

- `typescript/`: [`microsoft/TypeScript`](https://github.com/microsoft/TypeScript) at commit `050880ce59e30b356b686bd3144efe24f875ebc8` (`v6.0.3`)
  - `package.json` and `package-lock.json` (`lockfileVersion: 2`, 395 packages including platform-specific optional dependencies, bins, and install scripts).
  - Expected Fast-Path decision: **Eligible**.
- `gutenberg/`: [`WordPress/gutenberg`](https://github.com/WordPress/gutenberg) at commit `b57a0d1f92ff5e7de75be1d371f0870da903b3a2`
  - `.npmrc`, `package.json`, and `package-lock.json` (`lockfileVersion: 3`, 3,413 packages).
  - `.npmrc` configures `install-strategy = "linked"`.
  - Expected Fast-Path decision: **Ineligible** (`install-strategy=linked`).

## Synthetic Fixtures

- `workspace-monorepo/`: Hand-written `lockfileVersion: 3` workspace monorepo (`packages/pkg-a`, `packages/pkg-b`) with hoisted and nested packages, workspace symlinks, `bin` entries, `hasInstallScript: true`, and optional platform-specific packages. Expected: **Eligible**.
- `out-of-sync/`: Hand-written `lockfileVersion: 3` project whose `package.json` adds/changes a dependency without updating `package-lock.json`. Expected: **Ineligible** (`manifest_out_of_sync`).
- `git-dep/`: Hand-written `lockfileVersion: 3` project containing a `git+ssh://` dependency. Expected: **Ineligible** (`non_registry_resolved`).
- `multi-blocker/`: Hand-written `lockfileVersion: 3` project with several independent blockers: `engine-strict = true` in `.npmrc`, a root `overrides` entry that conflicts with a direct dependency, a Git dependency, and seven entries without `resolved` or `integrity`. Expected: **Ineligible** (`unsupported_config_option` first; `plan --all-reasons` reports 11 reasons: with no cached packument or integrity memo, each of the seven entries reports `missing_integrity`).
- `missing-integrity/`: The e2e `hoisted` fixture with integrity data stripped the way old lockfiles and private registries leave it: `@sindresorhus/is` and `debug` without `resolved` or `integrity`, the nested `ms@2.1.3` without `resolved` and with only a `sha1-` integrity, `semver` with only a `sha1-` integrity (from the registry's `shasum`), and `ms@2.0.0` without `resolved`. Expected: **Eligible** once `npm ci` has filled npm's cache (packuments and tarballs); used by `real_npm_ci_vs_fast_path_missing_integrity_parity`.
- `v1-lockfile/`: Hand-written `lockfileVersion: 1` project with legacy `dependencies` tree and no `packages` map. Expected: **Ineligible** (`unsupported_lockfile_version`).
