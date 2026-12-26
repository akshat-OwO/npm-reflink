# Skip npm's audit on the Fast-Path unless the user asked for it

With npm's default config, `npm ci` and `npm install` send the package list to the registry and print the known vulnerabilities. A Fast-Path Install straight from `package-lock.json` sends nothing, so it prints no audit result ([#237](https://github.com/akshat-OwO/npm-reflink/issues/237)). Matching npm here conflicts with "No slowdowns": the request takes longer than most warm installs.

## Decisions

- **Nobody asked: no audit.** npm's `audit` setting is on by default, and the default alone doesn't count as asking. The user docs state the difference and how to get the audit.
- **The user asked: npm installs.** `--audit`, or `audit=true` in an `.npmrc` file or as `npm_config_audit`, falls back to npm. Skipping a check that someone turned on is worse than a slower install. npm's own precedence decides which value counts. As in npm, only the literal `false` turns the audit off, so `audit=0` and `audit=null` ask for it. When `npm_config_audit` and `NPM_CONFIG_AUDIT` disagree, the last one in the environment counts, as in npm.
- **No audited count without an audit.** The Fast-Path never prints "audited N packages" or "found 0 vulnerabilities".
- **Installs npm resolves still audit.** When npm resolves the tree first, the hook runs npm's audit while the Fast-Path installs. `audit=true` doesn't make these installs fall back, so it is checked only after every other reason. The In-Process Resolver replaces npm there, so an install it finishes counts as a Fast-Path Install: no audit by default, and `audit=true` leaves the tree to npm ([ADR 0018](0018-resolve-simple-projects-without-arborist.md)).

## What the experiment measured

A prototype on 0f1535e started the request in a worker thread as soon as npm started, so that it overlapped the install. It used npm's own config, `npm-registry-fetch` and audit report. Each number is a median of 10 interleaved runs with a warm store and cache, on Linux with Node 26.15.1, npm 11.21.3 and the public registry. The commands were `npm ci --ignore-scripts` and `npm install --ignore-scripts`, with `--no-audit` in the middle column.

| Project | Command | npm, with audit | Fast-Path, no audit | Fast-Path, with audit |
| --- | --- | ---: | ---: | ---: |
| 6 packages, no advisory | `ci` | 519 ms | 39 ms | 432 ms |
| | `install`, no changes | 507 ms | 36 ms | 436 ms |
| 7 packages, one advisory | `ci` | 518 ms | 37 ms | 551 ms |
| | `install`, no changes | 517 ms | 38 ms | 545 ms |
| Playwright | `ci` | 4,214 ms | 309 ms | 550 ms |
| | `install`, no changes | 868 ms | 49 ms | 453 ms |

The request took about 300 ms and left about 100 ms after npm started, or 190 ms for Playwright's `ci`. The audit added 240 to 510 ms to every install. With an advisory, the small project was slower than plain npm, because the report also needs npm's dependency tree.

A slow registry makes it worse, because npm waits for the answer. Against a local stub that answered after 3 s, the prototype took 3.15 s. Against one that never answered, plain npm 11 and 12 waited 5 minutes, which is the default `fetch-timeout`, and then exited with status 0 and no message.

## Considered options

- **Audit exactly as npm does.** Rejected for the cost above.
- **Audit with a short time limit.** Rejected: it keeps most of the added time, and the result would sometimes be missing where npm prints it.
- **Ignore `audit=true` in config and support only the `--audit` flag.** Rejected: an install would silently skip a security check the project had turned on.
