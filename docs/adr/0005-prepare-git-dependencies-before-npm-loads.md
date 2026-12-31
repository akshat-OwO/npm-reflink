# Prepare unrecorded Git dependencies before npm loads

On a Git Memo miss, prepare the package during Fast-Path Prefetch. **Dependency code can run before npm's main module loads.**

1. Call the same `GitFetcher` as Arborist's `#extractOrLink` with the same options. npm controls `allow-git`, `ignore-scripts`, `foreground-scripts`, Script Policy and errors.
2. pacote downloads or clones the source, runs `npm install` and `prepare`, then packs it into `_cacache`.
3. The worker saves the package and Git Memo record. The Fast-Path continues.

When npm resolves the tree first, the same steps run once it has, before the Fast-Path installs the result.

If preparation fails, the Extract Hook passes the original error to npm. If the memo can't answer afterwards, it installs the package npm packed. Scripts run once. npm reports the error or skips an optional dependency.

## What preparation sees during `npm ci`

npm clears root and workspace trees before preparation. The hook records each move in `<store>/v2/aside/`, moves the old tree aside and leaves an empty `node_modules`.

Publication retires the old tree. A fallback or interrupt restores it first. After a forced kill the next install uses the records to retire the abandoned tree.

## Considered Options

- **Always fall back to npm for an unrecorded Git dependency.** Every project with Git dependencies took npm's normal path on a first install, after a Git dependency changed commit, or after a config or toolchain change, even when every registry package could be fetched.
- **Clone and prepare in npm-reflink's own code.** It would have to copy pacote's clone, host-tarball, inner-install config, and script behavior, and keep that copy matching npm 10, 11, and 12. ADR 0002 already keeps network fetches in npm.
- **Fetch registry packages first, then handle Git dependencies.** Simpler, but the Git preparation, the slowest step, would wait for every download. Instead the hook builds the Git keys first, and the Git session reports the missing registry packages and the unrecorded Git dependencies together so the hook fetches and prepares them concurrently.
