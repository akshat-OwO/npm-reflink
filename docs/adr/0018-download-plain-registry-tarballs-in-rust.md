# Download plain registry tarballs in Rust

A cold `npm ci` with a lockfile spends 130 to 155 ms loading npm's config and pacote before the first request, and then moves every tarball through Node to the worker. The binary already knows every URL and SHA-512. So the Fast-Path run downloads the missing tarballs itself when the request is one it can make exactly as npm would. This amends [ADR 0002](0002-delegate-network-fetches-to-npm.md), which left every request to npm. Everything the binary can't reproduce still goes to npm, and so does every packument.

## Decision

- **One process.** The first `npm-reflink fast-path` plans, downloads, stages and swaps. The hook doesn't load pacote, start a worker or run the binary again.
- **npm's cache as npm leaves it.** Each tarball goes to `_cacache/content-v2` under its SHA-512 and gets an `index-v5` line for its URL, with the headers `make-fetch-happen` keeps. Redirects that npm caches (301 and 308) get their own line. After `cache-control: no-store`, npm caches nothing, so the tarball goes to the Package Store only. Content and Store Entry are written to a temporary path, and renamed only after the SHA-512 matches.
- **An allowlist decides.** The binary reads npm's merged config and downloads only if it models every network setting: registries per scope, `_authToken`, `_auth`, `username` with `_password`, `maxsockets`, `fetch-timeout`, `scope`, `auth-type`, `user-agent` and hosts in `noproxy`. Anything else sends all requests to npm's pacote as before: `offline`, a proxy for that host, `ca`, `cafile`, client certificates, `strict-ssl=false`, `otp`, Node's TLS variables (`SSL_CERT_DIR` and `SSL_CERT_FILE` only for a Node that uses the system's OpenSSL, since other builds ignore them), or a Node option or preload that could change how npm downloads. So does a package without a SHA-512, from Git or from a remote URL, or a project with Git dependencies to prepare.
- **A failure never becomes an answer of ours.** After a 5xx, 408, 429 or a broken connection, the binary starts no new download and leaves the rest to pacote, which retries as npm does. After any other 4xx or a wrong SHA-512, the install goes to npm, which reports its own error. Both happen before `node_modules` changes.
- **Node decides about certificates.** The binary never continues after `rustls` rejects a certificate. It hands the presented certificates to the hook, which compares their issuers with the subjects of the roots built into the running Node. If no root could have issued any of them, Node would reject the server too, so npm installs at once and reports its own error. If one could have, if a certificate can't be read, or if this Node may trust more than its built-in roots, the hook asks Node with a TLS connection of its own: if Node accepts the server, pacote downloads, and otherwise npm installs. The comparison can only choose between those two. It never makes a certificate trusted.
- **A server that only Node trusts is remembered.** When Node accepts a server that Mozilla's roots rejected, the hook writes a record to the Package Store. For the next 30 days, installs that download from the same origin leave it to pacote from the start, so only the first one pays for a failed handshake. The record's name is a digest of the origin of the tarball URL and of the binary's roots, and its content is the time. A server that redirects to a rejected host counts under its own origin, because that is all a plan knows. A rejection is never recorded. The record only chooses who downloads: pacote and Node check the certificate every time. A missing, expired or damaged record means that the binary tries as before.
- **Waiting for a certificate loads npm.** An install that ends in npm's error would otherwise be slower than npm by the time the failed handshake takes. So the hook runs the binary without blocking, and loads npm's modules in small steps from the first TLS handshake until the binary accepts a certificate. A registry over plain HTTP, and a warm install, load nothing.
- **npm's socket limit stays.** Downloads use at most `maxsockets` connections for each origin.

## Consequences

- `ureq` and `rustls` with `ring` and Mozilla's root certificates join the binary, which grows by about 2.2 MB. `ring` has no post-quantum key exchange, which Node's OpenSSL offers.
- A corporate root that only the operating system trusts fails the handshake. Most builds of Node don't trust it either without an option, so the install ends in npm's error about as fast as with npm alone. With that option the binary doesn't try. A Node built to use OpenSSL's certificates, such as Homebrew's, may trust it: then the first install from that registry takes about two round trips longer.
- `ring` lists P-384 first, and most servers answer a P-384 key share by asking for X25519, which costs a round trip on each new connection. The binary therefore offers X25519 first. Servers that accept only P-256 or P-384 still work, after that extra round trip.
- `ureq` doesn't expose the certificates a server presented, so `npm-reflink-fetch` has its own TLS connector. It leaves every decision to the verifier of `rustls` and keeps the certificates only when that verifier rejects them.
- The requests carry npm's headers, but not `pacote-version`. The `ci/` part of the user agent knows the common CI services only.
- `NPM_REFLINK_NATIVE_FETCH=0` sends every download through pacote again. Windows always uses pacote.

## Considered options

- **Load less of pacote in the hook.** Rejected here: Node still has to load an HTTP client and pass every byte to the worker.
- **A second binary run after the download.** Rejected: planning twice costs more than keeping the plan.
- **`aws-lc-rs` instead of `ring`.** Not yet: nobody has built it for every release target.
- **Always ask Node with a second connection.** Rejected: at 50 ms of latency it made a failing install about 100 ms slower than npm.
- **Ask Node before or beside the binary's own handshake.** Rejected: every working install would open a connection for the few that fail.
- **HTTP/2 or more sockets.** Rejected: see [Raising Download Concurrency](../../.out-of-scope/raising-download-concurrency.md).
