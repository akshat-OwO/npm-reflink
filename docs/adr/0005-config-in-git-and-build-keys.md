# What npm config the Git Memo and Build Cache keys hold

The Git Memo and the Build Cache key on a keyed digest of npm's config. Until key versions 6 (Git) and 2 (build), that digest held every config layer separately (`default`, `builtin`, `global`, `user`, `env`, plus `project` and `cli` for builds) and every `npm_config_*` variable as an exact string (`rawEnv`). Only `local-prefix` was left out. Two cases then split the key even though no script could tell the runs apart:

- **Nested `npm ci`.** A nested `npm ci` run from a root `postinstall` inherits the parent npm's exports (`cache`, `prefix`, `node-gyp`, `user-agent`, and so on). npm reads them back into its `env` layer, so that layer has entries a direct `npm ci` lacks. Yet `rawEnv`, which is what scripts get, is identical in both runs.
- **Terminal and shell defaults.** npm derives the defaults of `progress` (stdout and stderr TTYs), `unicode` (`LANG` and the like), and `shell` (`SHELL`) from the terminal and shell. An install in a terminal and the same install from a pipe or an agent shell keyed differently.

When one Git dependency misses, the Fast-Path falls back, so either case turned a warm install into a full fallback that re-runs every `prepare` and build script.

pnpm keeps no config in its keys. Its side-effects cache is keyed on `platform;arch;node<major>`, the dependency graph hash, and the patch hash, and its Git dependencies on the package id and whether the package was built. We don't follow pnpm here. A key leaves something out only when no script can observe it, so no hit ever serves a build that npm would have made differently:

1. **The `env` layer.** npm parses its `env` layer from the non-empty `npm_config_*` variables, the same ones `rawEnv` holds verbatim. Each value npm acts on is either in `rawEnv` unchanged or hidden by a higher layer, which `set-envs` then exports into `rawEnv`. So when no `rawEnv` value contains `${`, and no two names normalize to the same key under npm's `Config#loadEnv` rule, the `env` layer is left out of the key. Otherwise the layer stays: a `${VAR}` value brings in another variable, and when names collide the winner depends on the environment's order.
2. **Unseen defaults.** `progress`, `shell`, and `unicode` are left out of the `default` layer only. npm uses them only for its own output and interactive commands, and `set-envs` exports a key only when its value differs from the default, so a script never sees a default of theirs. A value set in any other layer stays in the key, because npm exports it.

These stay in the key, because a script can see them:

- Every `npm_config_*` variable, including a wrapper's `npm_config_update_notifier=false` or an empty `npm_config_package`. Scripts inherit them as they are.
- `color`, whose value npm passes to scripts as `COLOR`.
- `editor`, whose value npm passes to scripts as `EDITOR`.
- `foreground-scripts`, which hands scripts npm's stdio and runs them one at a time.
- Every flag set on the command line, because npm exports it. So `--foreground-scripts` and `--loglevel` still build and save separately.

## Consequences

- Records written under the old key versions miss once and are rebuilt.
- Under `NPM_REFLINK_DEBUG`, the worker's Git and build responses include `config`, a 12-digit keyed digest of the config part of the key. When two runs miss each other and show different `config` values, they were keyed on different config. The digest uses its own label, so it never equals a digest stored in a key.
- To add a key to `UNSEEN_DEFAULTS`, show that its default never reaches a script, either through `set-envs` or through an environment variable npm sets itself.
