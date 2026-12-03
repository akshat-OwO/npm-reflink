# What npm config the Git Memo and Build Cache keys hold

The Git Memo and the Build Cache key on a keyed digest of npm's config. Until key versions 6 (Git) and 2 (build), that digest held every config layer separately (`default`, `builtin`, `global`, `user`, `env`, plus `project` and `cli` for builds) and every `npm_config_*` variable as an exact string (`rawEnv`). Only `local-prefix` was left out. The key was strict because npm exports its config to scripts and "an extra miss is cheaper than a wrong hit". In practice, though, identical installs missed each other for reasons no script can see or that only change npm's own output:

- A nested `npm ci`, run from a root `postinstall`, inherits the parent npm's exports (`cache`, `prefix`, `node-gyp`, `user-agent`, and so on). npm reads them back into its `env` layer, so the layer gains entries that a direct `npm ci` lacks. Yet `rawEnv`, which is what the scripts see, is identical in both runs.
- `--foreground-scripts`, `--loglevel`, `--no-fund`, a wrapper's `npm_config_update_notifier=false`, or an empty `npm_config_package`.
- `default` values that npm derives from the terminal and shell: `progress`, `color`, `unicode`, `editor`, and `shell`.

When one Git dependency misses, the Fast-Path falls back, so each of these turned a warm install into a full fallback that re-runs every `prepare` and build script.

pnpm sits at the other extreme. It keys its side-effects cache on `platform;arch;node<major>`, the dependency graph hash, and the patch hash, and its Git dependencies on the package id and whether the package was built. Neither key holds config. We keep config in the key, but only the parts a script can observe and that can change what it builds:

1. **Redundant `env` layer.** npm parses its `env` layer from the non-empty `npm_config_*` variables, the same ones `rawEnv` holds verbatim. When no `rawEnv` value contains `${` and no two names normalize to the same key under npm's `Config#loadEnv` rule, the layer is a function of `rawEnv` and is left out of the key. Otherwise the layer stays: a `${VAR}` value brings in another variable, and with colliding names the winner depends on the environment's order.
2. **Output-only keys.** These npm-defined keys only change npm's output or its interactive commands: `audit`, `color`, `editor`, `foreground-scripts`, `fund`, `loglevel`, `package`, `progress`, `shell`, `timing`, `unicode`, and `update-notifier`. They are left out of every layer, and out of `rawEnv` under any name npm reads as them.

Every other key stays in the key. That includes build inputs (`nodedir`, `python`, `arch`, registries, `node-gyp`) and keys npm doesn't define, such as a package's own `npm_config_<pkg>_binary_host`. A script can still read an output-only key's variable; a script whose build output depends on one keeps its first result. That risk is the same kind as the one `local-prefix` already accepts.

## Consequences

- Records written under the old key versions miss once and are rebuilt.
- Under `NPM_REFLINK_DEBUG`, the worker's Git and build responses include `config`, a 12-digit keyed digest of the config part of the key. Two runs that miss each other and show different `config` values keyed on different config. The digest uses its own label, so it never equals a digest stored in a key.
- Adding a key to the output-only list requires the same argument: npm defines it, and it changes only npm's own output or interactive behavior.
