# Compile the hook in two parts

Keep one file and give each half its own V8 code cache.

- At startup, compile the part that installs from `package-lock.json`.
- On demand, compile the Extract Hook, Resolution Prefetch, Packument Index reader, post-resolution install and most npm patches. Reuse the text the loader already read.

Locked installs skip about half the hook. Previously even those installs read the full cache and the first run compiled everything before npm could start.

## Rules

- **One file, read once.** Both parts come from the same text, so an upgrade or `npm-reflink enable` during an install can't mix two versions. Error stacks name the file and its real lines.
- **Code in the first part names the later part only as `laterPart().name`.** `cargo repo-lint` (L14) rejects a direct use and a name that doesn't exist. Without the rule, such a mistake would fail only in the installs that reach it.
- **`laterPart()` can fail**, for example on a file that was cut off. Before the hook hands an install to its later part, `canLoadLaterPart()` checks this. If it fails, npm goes on without the hook, and only the debug log says why. Nothing in `node_modules` has changed at that point.
- **The later part gets the first part's functions, classes and constants, not its `let` variables.** A copy of a variable would go stale. The later part calls a function of the first part to change one.
- **A code cache is only a shortcut.** If one is missing, damaged, from another Node or can't be written, the hook compiles the text.

## The first install in a home

There is no code cache yet, so someone has to compile the later part, and an install that never uses it shouldn't wait for that. The first install therefore compiles it while the binary works. If the project has a lockfile, the hook starts the binary without blocking right away and compiles in the meantime. In every other install the binary starts blocking, and only starts again without blocking if it has something to download ([ADR 0018](0018-download-plain-registry-tarballs-in-rust.md)). An install that ends without such a wait compiles the later part when npm exits.

## The first part's cache waits for a clean Fast-Path

When the first install falls back to npm, downloads packages through Node (`pacote`), or runs npm's lifecycle loader, two things weaken the code cache written at exit: the Fast-Path finish code may never run, and V8 flushes unused bytecode after repeated major garbage collections (`--flush-bytecode`). Every later warm install would otherwise keep using that depleted cache until the next hook or Node update.

The first part therefore uses two cache paths, matching the later part's pattern:

- A clean Fast-Path install that neither loads the later part nor loads npm's lifecycle API writes the main cache (`*.v8cache`) directly.
- Any other served install writes a provisional `partial-` cache. Later installs read the main cache first and fall back to `partial-`. The first clean Fast-Path install upgrades `partial-` to the main cache at exit and removes `partial-`. After that, installs hit the main cache on the first read and register no exit handler.

## The later part's cache is written twice

V8 puts only the functions it has compiled so far into a code cache. A cache written before the later part has run holds little more than its top level, so each install that uses the part would compile its functions again. When an install has used the later part, the hook therefore writes a second cache, `later-used`, at npm's exit. Later installs read that one first. It is written once, and again only if V8 rejects it.

## Considered options

- **Two files.** Rejected: an upgrade between the two reads gives an install parts of two versions.
- **Compile the later part in a background process.** Rejected: it competes with the next install, and a container waits for it ([tried alternative](../../.out-of-scope/background-compile-cache.md)).
- **Let V8 compile functions when they are first called.** It already does. The time goes into scanning the text and into the code cache.

## Consequences

- The first install without a lockfile, and the first `npm install <package>`, take about 1 to 4 ms longer than with one part, once for each home, hook version and Node version. The maintainer accepted this for the faster installs after it.
- A new fragment goes into the first part of `hook/main.order` only if an install from `package-lock.json` runs it.
