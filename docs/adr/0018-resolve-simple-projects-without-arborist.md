# Resolve simple projects without Arborist

A warm `npm install` that has to resolve the tree spends most of its time starting npm and running Arborist, even with the Packument Index and the post-resolve Fast-Path. [ADR 0006](0006-serve-cached-packuments-from-the-packument-index.md) rejected a general resolver in Rust, because peers, overrides, workspaces and bundles carry too much parity risk. Many projects use none of these except peers. For those, npm-reflink now resolves the tree inside the Fast-Path Install and never loads npm's modules.

## Decisions

- **A closed set, checked before anything changes.** The resolver runs only where `npm install` would otherwise go to npm because `package-lock.json` is missing or out of date. Whatever it doesn't model goes to Arborist: overrides, workspaces, Git, `file:` and URL dependencies, unusual lockfiles, and config that changes how npm resolves. [How it works](../how-it-works.md#in-process-resolver) lists all of it.
- **Peers by Arborist's rules, conflicts by Arborist.** Most applications have a peer somewhere, so a resolver without them helps few. `peer_sets.rs`, `can_place.rs` and `place.rs` follow `#loadPeerSet`, `CanPlaceDep` and `PlaceDep` step by step, including the order in which npm visits edges, because the result depends on it. Where npm would stop with `ERESOLVE`, the project goes to npm, which reports it. Where npm only warns about a peer it overrides, as in most Gatsby projects, the resolver records the same facts at the same step, and npm's own `explain-eresolve.js` words them. A wording of our own would drift from npm's. Some peer graphs make npm place the same packages forever. The resolver stops there and leaves those to npm too.
- **No depth limit.** Peers can nest as deep as the machine's memory allows. Everything that grows with the project works on the heap, because a limit would be a new reason to fall back. A project that npm would resolve forever is recognised by its whole state, never by a count or a hash alone.
- **The Fast-Path does the rest.** The resolver produces the text of `package-lock.json`. The usual evaluation then plans the install from that text, as if the user had committed it, and the hook saves the text after publication. If that plan would save the lockfile differently, the project goes to npm.
- **A failed attempt loses nothing.** When the Fast-Path can't install the resolved tree, it runs again without the resolver, so the hook gets the same answer as before and npm's post-resolve Fast-Path still applies.
- **Freshness is stricter than npm's.** The resolver accepts a cached response only when npm's own request stored it, with a `max-age` that has at least 10 seconds left and no directive that asks for revalidation. It never sends a request ([ADR 0002](0002-delegate-network-fetches-to-npm.md)). It reads versions through the Packument Index and checks the BLAKE3 of each one.
- **npm 11.11.0 to 12.** Older versions leave `libc` out of the lockfile. Arborist's placement code for the modelled set is the same from 11.11.0 to 12.2.3.
- **No audit.** An install that finishes here sends no audit request, like other Fast-Path Installs ([ADR 0013](0013-no-audit-on-the-fast-path-unless-asked.md)). Before, npm resolved these installs and audited them.

## Consequences

- The npm registry sends `max-age=300`. The resolver therefore helps repeated installs within about five minutes, such as switching branches, trying a version, or a second worktree. The first install after a break still starts npm.
- Most applications have a package with a peer dependency somewhere in the tree, and go to npm. Such a project pays for the attempt until the resolver meets that package. A lockfile that lists a peer ends the attempt right away. Without a lockfile, and while every packument is fresh, the attempt costs about 0.05 ms per package it reads. In a chain of 300 packages with the peer on the last one, that made the install 16 ms (2%) slower on tmpfs. With 18 packages the difference was too small to measure. A stale packument ends the attempt after the first one, in under 1 ms.
- A change to Arborist's placement, `npm-pick-manifest` or the lockfile format needs a check here. The generated parity run compares both lockfiles byte for byte.

## Considered options

- **Resolve with an existing `node_modules` and no lockfile.** Rejected: Arborist starts from the installed tree there.
- **A separate resolver process.** Rejected: it adds a process start and a second read of the lockfile.
- **Remember resolved lockfiles.** Rejected in ADR 0006. It misses on every change to `package.json`, which is where this helps.
