# Patch npm's source only on an exact text match

The hook wraps npm's exports and prototypes. It doesn't change npm's code. One cost can't be reached that way: `getKey` in `@npmcli/arborist/lib/arborist/isolated-reifier.js` is a module-local function, not an export. npm calls it once per external node, once per processed node and once per dependency edge, and on each call it walks and hashes the node's whole dependency subtree again. On `gutenberg` `cold-nolock` this blocks Node's main thread for about 2 s, and tarball downloads stall the whole time ([#130](https://github.com/akshat-OwO/npm-reflink/issues/130)). An upstream fix would only reach users when they upgrade npm.

We let the hook load a patched copy of an npm source file, with these rules:

- **Exact match only.** The hook reads the file and patches it only when the full text of each function it replaces appears exactly once. The guards it relies on for correctness must also appear in the expected order. For `getKey`, every call must come after the opening of `createIsolatedTree`, whose `await this.makeIdealGraph()` and `await this.#createBundledTree()` complete the graph, and no `await`, `async`, `yield` or `.then(` may appear from the first call to the end of the file. Each supported npm text is listed by itself, and nothing uses a regex or an AST match.
- **Original file on any doubt.** On a mismatch, or if reading or compiling throws, Node loads npm's original file. The worst outcome is plain npm's speed.
- **Targeted loading.** The hook compiles the patched source into a `Module` in `require.cache` before it loads Arborist. It doesn't wrap `Module.prototype._compile`, so no other module load passes through it.
- **Proven safe for each text.** A patch must keep npm's output byte for byte. For `getKey`, a `WeakMap` cache keyed by graph node is correct because every supported text finishes building the graph (`makeIdealGraph`) before its first `getKey` call, and the synchronous code after that never writes a field `getKey` reads.
- **Drift fails CI.** An e2e test asserts that the patch applied on CI's npm 10, npm 11 and latest npm. When a new npm release changes the text, the test fails, and a maintainer either adds the new text or confirms that npm fixed the cost itself.
- **Measured gain only.** A patch needs an interleaved, multi-run benchmark that shows a gain, and must also show no slowdown on projects it can't help.

The patch covers the two module-level `getKey` texts: npm 10.9.5–10.9.11 and 11.11.1–11.21.3, and npm 12.0.0–12.2.3, which adds `patched`. On older npm, `getKey` is a closure inside the method. Those releases keep npm's speed, and users can upgrade within their major to get the patch. We also send the cache to npm/cli. Once an npm release fixes it, the old text stops matching there and npm's own fix runs.

## Considered options

- **Upstream fix only.** Rejected for now: users on current npm 10, 11 and 12 wait for a release and an upgrade. It still goes upstream.
- **Match a digest of the whole file.** Rejected: any unrelated edit to the file turns the patch off.
- **Match by regex or AST.** Rejected: a looser match can patch text whose safety nobody checked.
- **Wrap `Module.prototype._compile`.** Rejected: every module load would pass through it, for one file.
