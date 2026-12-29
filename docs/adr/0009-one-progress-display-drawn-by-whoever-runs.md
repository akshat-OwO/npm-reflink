# One progress display, drawn by whichever process is working

Show one line per completed step and one live line. Each process draws while it owns the work.

1. The hook starts `fast-path` with `spawnSync`. Node's event loop blocks, so the hook passes stderr as descriptor 3 (`--progress-fd`).
2. The binary draws there, clears its live line and returns the completed steps. The hook keeps those lines visible.
3. After npm loads, four spinner methods in `lib/utils/display.js` delegate to the hook. npm clears and redraws progress around its own messages.

The [exact-match rule](0008-patch-npm-source-only-on-an-exact-text-match.md) preserves line numbers. Known texts cover npm 10.9.3–10.9.11, 11.13.0–11.21.3 and 12.0.0–12.2.3. Otherwise the hook closes its display before npm loads and npm uses its own spinner.

## Considered options

- **Run `fast-path` asynchronously and stream its progress to the hook.** Rejected: every install, warm ones included, would then defer npm's main module and pay for an async spawn, only so that the display can move on installs slow enough to show it.
- **Draw from the hook only, with a static line during `fast-path`.** Rejected: building `node_modules` and unpacking from npm's cache are the longest silent steps on a warm npm cache, and a frozen line looks like a hang.
- **Disable npm's spinner and draw beside it.** Rejected: npm's log lines don't know about a second line on screen, so they would land in the middle of it.

## Consequences

The binary and `hook.cjs` both render the display, so its look is defined twice, in `src/progress.rs` and `createInstallProgress`. Tests pin the shared formatting in both.
