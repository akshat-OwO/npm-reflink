# One progress display, drawn by whichever process is working

On a terminal, an install shows one progress display: a line for each finished step and a live line for the running step. Three processes do the work in turn. The hook runs `npm-reflink fast-path` with `spawnSync`, which blocks Node's event loop, so the hook can't animate anything while the binary plans and builds `node_modules`. Later, npm's own display runs while npm installs or runs scripts. We let each of them draw the display while it is working. The hook passes its stderr to `fast-path` as descriptor 3 (`--progress-fd`). The binary draws its steps there, clears its live line before it exits, and reports its steps in its answer, so the hook keeps them on screen. Once npm loads, the four methods of npm's spinner (`class Progress` in `lib/utils/display.js`) hand their calls to the hook's display. npm's own writes then clear the display first and redraw it afterwards, the same way npm handles its own spinner. The spinner patch follows [ADR 0008](0008-patch-npm-source-only-on-an-exact-text-match.md): it matches the exact text of each method (npm 10.9.3–10.9.11, 11.13.0–11.21.3, 12.0.0–12.2.3) and keeps every line number. On any other text, the hook closes its display before npm loads, and npm draws its bare spinner as before.

## Considered options

- **Run `fast-path` asynchronously and stream its progress to the hook.** Rejected: every install, warm ones included, would then defer npm's main module and pay for an async spawn, only so that the display can move on installs slow enough to show it.
- **Draw from the hook only, with a static line during `fast-path`.** Rejected: building `node_modules` and unpacking from npm's cache are the longest silent steps on a warm npm cache, and a frozen line looks like a hang.
- **Disable npm's spinner and draw beside it.** Rejected: npm's log lines don't know about a second line on screen, so they would land in the middle of it.

## Consequences

The binary and `hook.cjs` both render the display, so its look is defined twice, in `src/progress.rs` and `createInstallProgress`. Tests pin the shared formatting in both.
