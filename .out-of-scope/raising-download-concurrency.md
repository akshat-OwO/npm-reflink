# Raising Download Concurrency

npm-reflink fetches packuments and tarballs through npm's own pacote and agent, so downloads share npm's `maxsockets` limit (15 by default). This project keeps that limit. It does not open more sockets than npm's config allows, and it does not add an HTTP/2 or Rust fetcher to download faster.

## Why this is out of scope

Measurements show nothing to win. When Resolution Prefetch was designed (#75), raising the socket cap was tested for both packuments and tarballs:

- Fetching every packument of a `microsoft/TypeScript` resolution at once took a 5.00 s median with `maxSockets` at 64, no faster than with npm's default.
- A cold lockfile install of TypeScript spends about 2.7 s of 3.0 s downloading 33.4 MiB. `curl` takes the same 2.5–3.3 s over HTTP/1.1 and HTTP/2.
- `vscode` (520 MiB) shows the same: npm, npm-reflink and bun all finish within 1.2 s of `curl`'s 45–49 s.

Bandwidth sets the time. More sockets or another protocol only change how the same bytes share the link. ADR 0002 also keeps registry transport in npm, so a separate fetcher would have to repeat npm's auth, proxy, CA and scoped-registry handling for no measured gain.

A future proposal should start from an interleaved, multi-run cold benchmark that shows downloads limited by round trips instead of bandwidth, with a socket limit above npm's as the only change.

## Prior requests

- #75: "Resolution Prefetch: prefetch packuments and candidate tarballs in parallel during Arborist resolution" (section "Not worth pursuing (measured)")
