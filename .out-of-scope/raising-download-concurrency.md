# Raising Download Concurrency

npm-reflink fetches packuments through npm's own pacote and agent, and tarballs through them or in the binary. Both keep npm's `maxsockets` limit (15 by default). This project does not open more sockets than npm's config allows, and it does not add HTTP/2 to download faster. The Rust fetcher ([ADR 0018](../docs/adr/0018-download-plain-registry-tarballs-in-rust.md)) saves the time to load pacote, not time on the wire.

## Why this is out of scope

The original Resolution Prefetch investigation (#75) measured bandwidth-bound downloads and packument fetching.

- Fetching every packument of a `microsoft/TypeScript` resolution at once took a 5.00 s median with `maxSockets` at 64, no faster than with npm's default.
- A cold lockfile install of TypeScript spends about 2.7 s of 3.0 s downloading 33.4 MiB. `curl` takes the same 2.5–3.3 s over HTTP/1.1 and HTTP/2.
- `vscode` (520 MiB) shows the same: npm, npm-reflink and bun all finish within 1.2 s of `curl`'s 45–49 s.

On those links, bandwidth sets the time. ADR 0002 keeps registry transport in npm so that npm handles proxies, CAs and everything else ADR 0018 does not model.

## Adaptive Fast-Path Prefetch queue depth

When fetching through pacote, keep the per-origin limit of twice `maxsockets` for outstanding downloads. Skip adaptive queue sizing and unbounded submission. A download releases its slot when pacote finishes, even if Package Store ingestion continues. The Rust fetcher keeps `maxsockets` fetch threads per origin and unpacks small tarballs on separate threads.

[Issue #154](https://github.com/akshat-OwO/npm-reflink/issues/154) varied only the queue depth on `9660a3b`. With 15 sockets, Gutenberg averaged 14.6 requests in flight. A socket waited just 0.57 ms for its next request. The link could sit idle while all sockets waited for responses.

| Cold npm ci, mean ± SD | 1× | 2× (current) | 4× |
| --- | ---: | ---: | ---: |
| Gutenberg, 15 sockets | 17.438 ± 0.207 s | 17.233 ± 0.090 s | 17.231 ± 0.041 s |
| TypeScript, 15 sockets | 1.660 ± 0.006 s | 1.649 ± 0.012 s | 1.662 ± 0.045 s |
| TypeScript, 4 sockets | 4.814 ± 0.049 s | 4.667 ± 0.007 s | 4.670 ± 0.006 s |

Doubling the queue again gave no measurable gain. Unbounded submission delayed Gutenberg’s first request from 263 to 580 ms. These were five interleaved rounds on Gutenberg and six on TypeScript, with empty caches on APFS, npm 12.2.3 and a 50 ms, 200 Mbit/s mirror.

## Changing the socket limit

A separate diagnostic in #154 varied npm’s configured socket count. Going from 15 to 30 cut Gutenberg from 17.242 to 15.994 s and TypeScript from 1.635 to 1.606 s. More sockets can hide round trips on latency-sensitive installs. That benefit requires changing the socket limit. Leave that choice to the user and honor npm’s configuration.

## Prior requests

- [#75](https://github.com/akshat-OwO/npm-reflink/issues/75) — Resolution Prefetch
- [#154](https://github.com/akshat-OwO/npm-reflink/issues/154) — Adaptive prefetch concurrency
