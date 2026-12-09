# Patch npm's source only on an exact text match

The hook wraps npm's exports and prototypes. It doesn't change npm's code. One cost can't be reached that way: `getKey` in `@npmcli/arborist/lib/arborist/isolated-reifier.js` is a module-local function, not an export. npm calls it once per external node, once per processed node and once per dependency edge, and on each call it walks and hashes the node's whole dependency subtree again. On `gutenberg` `cold-nolock` this blocks Node's main thread for about 2 s, and tarball downloads stall the whole time ([#130](https://github.com/akshat-OwO/npm-reflink/issues/130)). An upstream fix would only reach users when they upgrade npm.

We let the hook load a patched copy of an npm source file, with these rules:

- **Exact match only.** The hook patches a file only when the full text of each function it replaces appears exactly once, byte for byte, as in an npm release someone has read. Each supported text is listed by itself, and nothing uses a regex or an AST match.
- **Correct whatever the rest of the file does.** A patch may rely on the text it matched, never on code it didn't match, since npm can change that code without changing the matched text. For `getKey`, the matched text shows that the key depends only on the `packageName`, `version`, `resolved` and `patched` of each node reachable from the start node, and on each one's `dependencies` array in order. The cache records those inputs when it computes a key, and returns the cached key only after checking that none of them changed. If one did, it clears the cache and computes the key again, as npm would. A graph where an input npm turns into a string is an object, which could change in place unseen, isn't cached. A cheap identity walk replaces npm's path strings, sort and SHAKE256, and npm's other code can change the graph between calls without making a key stale.
- **Original file on any doubt.** On a mismatch, or if reading or compiling throws, Node loads npm's original file. The worst outcome is plain npm's speed.
- **Targeted loading.** The hook compiles the patched source into a `Module` in `require.cache` before it loads Arborist. It doesn't wrap `Module.prototype._compile`, so no other module load passes through it. The patch keeps every line number, so stack traces point where npm's would.
- **Drift fails CI.** An e2e test asserts that the patch applied on CI's npm 10, npm 11 and latest npm. When a new npm release changes the text, the test fails, and a maintainer either adds the new text or confirms that npm fixed the cost itself.
- **Measured gain only.** A patch needs an interleaved, multi-run benchmark that shows a gain, and must also show no slowdown on projects it can't help.

The patch covers the two module-level `getKey` texts: npm 10.9.5–10.9.11 and 11.11.1–11.21.3, and npm 12.0.0–12.2.3, which adds `patched`. On older npm, `getKey` is a closure inside the method. Those releases keep npm's speed, and users can upgrade within their major to get the patch. We also send a cache to npm/cli. Once an npm release fixes it, the old text stops matching there and npm's own fix runs.

## Considered options

- **Upstream fix only.** Rejected for now: users on current npm 10, 11 and 12 wait for a release and an upgrade. It still goes upstream.
- **A cache that trusts the rest of the file.** Rejected: an earlier version cached each key for the whole call, after checking that every call came after `createIsolatedTree`'s awaits and that no async code followed. A future npm could still write a key input synchronously between two calls while `getKey`'s text stayed the same, and the cache would then hand out a stale `.store` key.
- **Match a digest of the whole file.** Rejected: 23 releases ship 12 different files, so almost every release that touches the file would need a review and a new digest before the patch applies again.
- **Match by regex or AST.** Rejected: a looser match can patch text whose meaning nobody checked.
- **Wrap `Module.prototype._compile`.** Rejected: every module load would pass through it, for one file.
