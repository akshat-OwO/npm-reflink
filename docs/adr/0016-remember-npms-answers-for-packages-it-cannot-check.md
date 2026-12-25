# Remember npm's answers for packages it can't check

A bundled package has no `resolved` in `package-lock.json`. When another package asks for it by a tag, a Git repository or a URL, such as `"part": "latest"`, npm can't tell whether the locked copy is the right one. npm therefore resolves that dependency again in every `npm install` and `npm ci`, and `npm ci` fails with `Missing: … from lock file` when the answer no longer fits the lockfile ([#322](https://github.com/akshat-OwO/npm-reflink/pull/322)).

Up to v0.7.0, npm-reflink trusted the lockfile there. It installed trees that npm would change or reject. Letting npm resolve the whole tree each time is correct, but about as slow as npm.

## Decisions

- **npm still gets asked.** npm-reflink never decides that an answer is still fresh. It repeats npm's own questions, usually one or two, through npm's pacote with npm's loaded config, so registry, authentication, caching, `before` and `--offline` work as in npm ([ADR 0006](0006-serve-cached-packuments-from-the-packument-index.md)).
- **What is remembered.** When npm resolved the tree and kept the lockfile as it is, the hook saves each question with a digest of npm's answer in `v2/npm-answers`: the version's whole manifest for a tag or a URL, the commit for a Git branch or tag.
- **When it is used.** The next install asks the same questions. If every answer is the same, npm would resolve to the same lockfile, so the Fast-Path installs it. If anything differs, fails or prints a notice or a warning, the record is deleted where it no longer applies and npm resolves the tree. npm's own error, output and exit code follow from that.
- **The key holds every input npm can see:** `package.json`, `package-lock.json`, `npm-shrinkwrap.json`, `yarn.lock`, each workspace's and linked folder's `package.json`, for `npm install` the Hidden Lockfile, npm's and Node's version, path and platform, the command line, npm's whole config except for display settings and credentials, and the hook's version. `npm install` and `npm ci` have separate records, because npm resolves over an existing tree only for the first.
- **When in doubt, nothing is saved.** That covers a notice or a warning while npm resolved, a question about something other than a package, URL or Git repository, a version picked to avoid an advisory, and an answer npm didn't get.
- **A pinned Git commit needs no contact with its server** when this machine has the prepared copy of that commit in the Git Memo. A commit's contents can't change. Without a copy, npm resolves, so a new machine still gets npm's error for a removed commit. For GitHub, GitLab and Bitbucket the tarball request stays, as for every Git Memo hit.
- **These installs may be slower than in v0.6.0 and v0.7.0,** which skipped npm's check, but not slower than npm. The accepted exception is macOS when npm resolves the tree again: up to about 6 ms, because npm's modules are then loaded without its compile cache ([why the hook leaves that cache empty](../../.out-of-scope/background-compile-cache.md)). Projects without such a dependency ask npm nothing. The lockfile check that finds the case is the one that ran before. Only `npm ci` does something more there: it looks for a saved answer before it starts the binary. That is one check for the `v2/npm-answers` folder, and when a project on the machine has a saved answer, also a hash of the project's path and an attempt to read its record.

## Considered options

- **Keep trusting the lockfile.** Rejected: it installs what npm would reject or replace.
- **Let npm resolve the tree every time.** Rejected as the only path: a repeated install would take about as long as npm. It stays the path for a first install and for every changed answer.
- **Remember the resolved lockfile for every project,** the Resolution Memo of [ADR 0006](0006-serve-cached-packuments-from-the-packument-index.md). Not done: it needs an answer for every package npm looks up, not for one or two.
- **Ask with our own HTTP requests.** Rejected: it would repeat npm's rules for registries, authentication and caching, and drift from them.
