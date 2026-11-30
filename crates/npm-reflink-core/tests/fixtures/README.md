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
- `multi-blocker/`: Hand-written `lockfileVersion: 3` project with several independent blockers: `engine-strict = true` in `.npmrc`, a root `overrides` entry that conflicts with a direct dependency, a Git dependency, and seven entries without `resolved` or `integrity`. Expected: **Ineligible** (`unsupported_config_option` first; `plan --all-reasons` reports 18 reasons).
- `v1-lockfile/`: Hand-written `lockfileVersion: 1` project with legacy `dependencies` tree and no `packages` map. Expected: **Ineligible** (`unsupported_lockfile_version`).
