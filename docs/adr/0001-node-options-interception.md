# Intercept npm via `NODE_OPTIONS=--require`

We intercept `npm` invocations using a `NODE_OPTIONS=--require` preload hook rather than a standalone CLI wrapper, a `$PATH` shim, or a Git hook alone. Developers already manage `node`/`npm` shims through `nvm`, `vp`, `fnm`, or `volta`, and we want existing scripts and commands (`npm install`, `npm ci`) untouched; `NODE_OPTIONS` passes cleanly through shim managers with negligible (~0.3 ms) guard overhead on non-npm `node` processes, and intercepts both `npm install` and `npm ci` (which wipes `node_modules`, defeating Git `post-checkout` hooks alone).

## Considered Options

- **Standalone CLI (`npm-reflink ci`)**: Rejected because it requires changing developer commands and acts like another package manager.
- **`$PATH` shim for `npm`**: Rejected because it conflicts with version/shim managers (`nvm`, `vp`, `fnm`, `volta`).
- **Git `post-checkout` hook only**: Rejected as primary mechanism because `npm ci` deletes `node_modules` before reifying and repo-local `core.hooksPath` (e.g., Husky) overrides global git hooks.
- **`NODE_OPTIONS=--require` preload hook (chosen)**: Zero `$PATH` changes, inherits into automated worktree scripts and IDEs, and degrades safely to vanilla `npm` if unset or bypassed via `NPM_REFLINK=0`.
