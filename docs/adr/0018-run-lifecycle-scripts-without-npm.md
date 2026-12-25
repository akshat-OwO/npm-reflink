# Run lifecycle scripts without npm's modules

After a Fast-Path Install, npm was loaded only to run lifecycle scripts: `npm.load()`, `@npmcli/run-script` and what they pull in. That is a fixed cost in every install with a script to run, however short the script.

## Decision

`npm-reflink run-scripts` runs the scripts. The hook starts it once per install and talks to it over [a socket](../worker-protocol.md#run-scripts). The hook still loads npm's config with npm's own `@npmcli/config`, because the scripts' environment and the Build Cache keys come from it.

- **npm's environment, in npm's order.** The order of variables is visible: `node-gyp` writes `npm_config_*` into `config.gypi` as it finds them. Rust's `Command` sorts variables, so the child calls `execve` with its own list. For the same reason `package.json` is parsed in JavaScript's key order.
- **npm reports failures.** After a failed script the hook rolls back, loads npm and hands it an error with the fields `@npmcli/promise-spawn` sets. npm prints it, writes its debug log and picks the exit code.
- **Every script starts from one process that isn't Node.** Starting a shell from it is cheap, and it adds `.bin` links between phases itself.

When several required scripts fail in the same instant, the error can name another one of them than npm's would. Which one npm names depends on the order in which Node sees the processes end.

npm's lifecycle code still runs the scripts:

- on Windows
- with `--timing`, or a log level above `notice`, where npm logs more about each script
- when npm has Git warnings or unknown config to warn about first
- when `script-shell` is `cmd`
- when the project's `package.json` has `directories.bin` and no `bin`, and its own scripts run
- for a version of `@npmcli/run-script` or npm's script banner that npm-reflink doesn't know
- with `NPM_REFLINK_NATIVE_SCRIPTS=0`

`NPM_REFLINK_DEBUG=1` prints the reason.

## Considered options

- **Run them in the hook with `node:child_process`.** Rejected: the hook would need npm's modules or a second port of them, in the process whose start-up time we want to cut.
- **A separate helper binary.** Rejected: another file to ship, verify and keep in step, and `npm-reflink` is already there.
- **Remember npm's loaded config between installs.** Not done. It would save the rest of npm's start-up, but its result depends on the whole environment, the command line, every `.npmrc` and the terminal, and it can hold credentials, which must not reach the disk.
