# Compile the hook in two parts

The hook is one file, but Node compiles it in two parts. The first part is what an install from `package-lock.json` runs. The loader compiles it when npm starts. The later part is the code for installs that go through npm's resolver or installer: the Extract Hook, Resolution Prefetch, reading the Packument Index, the Post-Resolve Fast-Path and most patches to npm. The hook compiles it when an install first needs it, from the text the loader already read. Each part has its own V8 code cache.

V8 takes about 15 ms to compile the whole hook on the first install in a home, because there is no code cache yet. An install with a lockfile never calls about half of that code. With two parts, the first install with a lockfile takes 3 to 4 ms less.

## Rules

- **One file, read once.** Both parts come from the same text, so an upgrade or `npm-reflink enable` during an install can't mix two versions.
- **Code in the first part names the later part only as `laterPart().name`.** `cargo repo-lint` (L13) and nothing at run time catches a direct call. Without the rule, it would fail only in the installs that reach it.
- **`laterPart()` can fail**, for example on a file that was cut off. Before the hook hands an install to its later part, `canLoadLaterPart()` checks this. If it fails, npm goes on without the hook, and only the debug log says why. Nothing in `node_modules` has changed at that point.
- **The later part gets the first part's functions, classes and constants, not its `let` variables.** A copy of a variable would go stale. The later part calls a function of the first part to change one.

## Considered options

- **Two files.** Rejected: an upgrade between the two reads gives an install parts of two versions.
- **Compile the later part ahead of time.** Rejected: no moment exists in which no one waits. A background process and a later exit of npm are ruled out ([tried alternative](../../.out-of-scope/background-compile-cache.md)).
- **Let V8 compile functions when they are first called.** It already does. The time goes into scanning the text and into writing the code cache.

## Consequences

- The first install that needs the later part, after installs that didn't, compiles it then. That install takes about 7 ms longer than before, once for each home, hook version and Node version. The maintainer accepted this for 0.7.1.
- Without any code cache, as in a read-only home, installs with a lockfile get faster, and installs that need both parts compile the same code as before.
- A new fragment goes into the first part of `hook/main.order` only if an install from `package-lock.json` runs it.
