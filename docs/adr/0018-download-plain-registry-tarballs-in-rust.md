# Download plain registry tarballs in Rust

A cold `npm ci` with a lockfile spends 130 to 155 ms loading npm's config and pacote before the first request, and then moves every tarball through Node to the worker. The binary already knows every URL and SHA-512. So the Fast-Path run downloads the missing tarballs itself when the request is one it can make exactly as npm would. This amends [ADR 0002](0002-delegate-network-fetches-to-npm.md), which left every request to npm. Everything the binary can't reproduce still goes to npm, and so does every packument.

## Decision

- **One process.** The first `npm-reflink fast-path` plans, downloads, stages and swaps. The hook doesn't load pacote, start a worker or run the binary again.
- **npm's cache as npm leaves it.** Each tarball goes to `_cacache/content-v2` under its SHA-512 and gets an `index-v5` line for its URL, with the headers `make-fetch-happen` keeps. Redirects that npm caches (301 and 308) get their own line. Content and Store Entry are written to a temporary path, and renamed only after the SHA-512 matches.
- **An allowlist decides.** The binary reads npm's merged config and downloads only if it models every network setting: registries per scope, `_authToken`, `_auth`, `username` with `_password`, `maxsockets`, `fetch-timeout`, `scope`, `auth-type`, `user-agent` and hosts in `noproxy`. Anything else sends all requests to npm's pacote as before: `offline`, a proxy for that host, `ca`, `cafile`, client certificates, `strict-ssl=false`, `otp`, Node's TLS variables (`SSL_CERT_DIR` and `SSL_CERT_FILE` only for a Node that uses the system's OpenSSL, since other builds ignore them), or a Node option or preload that could change how npm downloads. So does a package without a SHA-512, from Git or from a remote URL, or a project with Git dependencies to prepare.
- **A failure never becomes an answer of ours.** After a 5xx, 408, 429, a broken connection or an untrusted certificate, the binary starts no new download and leaves the rest to pacote, which retries as npm does. After any other 4xx or a wrong SHA-512, the install goes to npm, which reports its own error. Both happen before `node_modules` changes.
- **npm's socket limit stays.** Downloads use at most `maxsockets` connections for each origin.

## Consequences

- `ureq` and `rustls` with `ring` and Mozilla's root certificates join the binary, which grows by about 2.2 MB. `ring` has no post-quantum key exchange, which Node's OpenSSL offers.
- A corporate root that only the operating system trusts fails the handshake, so such an install costs one failed connection before pacote starts. Node doesn't trust it either without an option, and with that option the binary doesn't try.
- The requests carry npm's headers, but not `pacote-version`. The `ci/` part of the user agent knows the common CI services only.
- `NPM_REFLINK_NATIVE_FETCH=0` sends every download through pacote again. Windows always uses pacote.

## Considered options

- **Load less of pacote in the hook.** Rejected here: Node still has to load an HTTP client and pass every byte to the worker.
- **A second binary run after the download.** Rejected: planning twice costs more than keeping the plan.
- **`aws-lc-rs` instead of `ring`.** Not yet: nobody has built it for every release target.
- **HTTP/2 or more sockets.** Rejected: see [Raising Download Concurrency](../../.out-of-scope/raising-download-concurrency.md).
