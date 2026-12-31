# Worker protocol

The Extract Hook starts one `npm-reflink worker` per install. The implementation lives in `crates/npm-reflink-cli/src/worker/`.

| Task | Operations |
| --- | --- |
| Check the connection | [ping](#ping) |
| Read or save a package | [extract](#extract), [ingest](#ingest), [ingest-cached](#ingest-cached), [memo](#memo), [bridge](#bridge) |
| Reuse prepared Git packages | [git-lookup](#git-lookup), [git-extract](#git-extract), [git-ingest](#git-ingest) |
| Restore or save builds | [build-extract](#build-extract), [build-ingest](#build-ingest) |
| Make files private | [copy-ahead](#copy-ahead), [isolate-tree](#isolate-tree), [isolate-for-scripts](#isolate-for-scripts), [own-files](#own-files), [isolate-package](#isolate-package) |
| Read or index registry metadata | [packument-index](#packument-index), [ingest-packument](#ingest-packument) |

## Transport

Send one JSON object per line on stdin. The worker writes and flushes each response in a single line on stdout. **Match responses by `id`.** Requests run concurrently and replies arrive in completion order.

The default thread count follows available parallelism, between two and eight. Override it with `--threads`. Closing stdin lets accepted requests finish before the worker exits.

Debug logs go to stderr only with `NPM_REFLINK_DEBUG`. Both the worker and `fast-path --git-session` ignore `SIGPIPE`. A closed pipe returns `BrokenPipe` so cleanup can release locks and remove staging directories.

### Errors and optional fields

Failures return `{"id":4,"ok":false,"error":"…"}`. Invalid JSON gives `"id":null`. A panic gives `"error":"worker panicked"`.

The first response can include earlier repairs. Fast-Path replies use the same field.

```json
{"repaired":[{"package":"left-pad@1.3.0","integrity":"sha512-…","damage":"`index.js` changed size","project":"/abs"}]}
```

`project` names the install that used the entry. An unreadable manifest omits `package`. The hook warns per entry and project, combining more than three warnings.

`"checksEntries":true` means the worker used or added entries. The hook leaves it running at npm exit so it can start `check-entries` after stdin closes.

### Paths and permissions

Use absolute paths for `dest`, `src`, `cwd` and `cachePath`. Pass npm's `opts.umask` as a nonnegative integer (default zero). Only `umask & 0o777` matters because pacote applies `mode & ~umask`.

## Operations

### `ping`

`{"id":4,"op":"ping"}` → `{"id":4,"ok":true}`

### `extract`

Send the package integrity and destination.

```json
{"id":1,"op":"extract","integrity":"sha512-…","dest":"/abs","mutable":false,"umask":0}
```

The worker returns a hit or a miss.

```json
{"id":1,"ok":true,"hit":true,"source":"store","mutable":false}
{"id":1,"ok":true,"hit":false,"reason":"not-cached"}
```

- `"manifestBins":["bin/cli.js"]` holds the bin targets of the registry manifest when pacote extracts by manifest. The worker marks those files executable, as pacote does. It must be an array of strings.
- With `"manifestKey":{"packument":"https://…","version":"1.0.0"}` next to `manifestBins`, the worker also records the bin targets in the Package Store's `v2/manifest-bins` memo. The record is tied to the digest of npm's cached packument, and only when that packument declares the same bin targets for the version.
- With `"mutable":true` the package always gets private files. Otherwise it gets them when its Store Entry has a nested `node_modules` or, unless `"ignoreScripts":true` is set, install scripts or a `binding.gyp`. `git-extract` takes the same two fields.
- A miss with `"reason":"bridge-failed"` also carries a `"detail"`.

### `ingest`

`{"id":2,"op":"ingest","integrity":"sha512-…","src":"/abs","umask":0}` → `{"id":2,"ok":true,"ingested":"cacache"}`

### `ingest-cached`

`{"id":9,"op":"ingest-cached","integrity":"sha512-…"}` → `{"id":9,"ok":true,"ingested":"cacache"}`, `"present"`, or `"not-cached"`.

It adds the package to the Package Store from `_cacache` only. Unlike `ingest`, it never copies a directory, so a missing or unusable blob publishes nothing. It accepts `manifestBins` and `manifestKey` like `extract` and ignores an invalid `manifestBins`.

### `memo`

`{"id":3,"op":"memo","key":{"tarball":"https://…"},"integrity":"sha512-…"}` or `{"id":3,"op":"memo","key":{"packument":"https://…/name","version":"1.0.0"},"integrity":"…"}` → `{"id":3,"ok":true}`.

It records the SHA-512 npm verified for a registry tarball whose lockfile entry has no integrity, in the Package Store's Integrity Memo. A `sha1-` in `integrity` is kept next to the SHA-512.

A tarball key is written only when it mirrors a `_cacache` record npm would reuse for every request for that URL, with the same SHA-512. A response that varies by request headers (such as `Vary: User-Agent`), or that npm did not cache, stays npm's to fetch next time.

### `bridge`

`{"id":10,"op":"bridge","integrity":"<SRI pacote returned>","key":{…}|null,"url":"https://…"}` → `{"id":10,"ok":true,"integrity":"sha512-…","ingested":"cacache","memo":true}`.

It handles a tarball npm just extracted whose lockfile entry has no SHA-512:

1. It adds the tarball to the Package Store from `_cacache` only, never from the extracted folder. When pacote reported only a `sha1-`, it learns the SHA-512 by hashing the cached tarball. `url` is the tarball URL npm fetched, where `_cacache` may index a SHA-1 tarball.
2. It records the SHA-512 in the Integrity Memo under `key`. `key` is a `memo` key, or `{"sha1":"sha1-…"}` for a lockfile entry whose only integrity is that SHA-1. A SHA-1 record is written only for the tarball whose bytes hash to that SHA-1.

`"memo"` is `true`, `null` without a key, or a string that says why no record was written. A memo that can't be written leaves the Store Entry in place. Without a SHA-512 or a cached SHA-1 tarball, the answer is `{"id":10,"ok":true,"ingested":"not-cached"}`. It accepts `manifestBins` and `manifestKey` like `ingest-cached`.

### `git-lookup`

`{"id":7,"op":"git-lookup","key":{…}}` → `{"id":7,"ok":true,"sources":["clone"]}`.

`key` is a Git dependency's `GitKeyInputs` (`npm_reflink_core::git_cache`, camelCase fields) without `source`. The answer lists the `GitSource`s the Git Memo has a record for. With no Git Memo secret yet, `sources` is empty.

### `git-extract`

`{"id":5,"op":"git-extract","key":{…},"dest":"/abs","umask":0}` → the `extract` response plus `"integrity"`, and `"packWarnings"` when the record has any, on a hit, or `{"id":5,"ok":true,"hit":false,"reason":"not-recorded"}`.

It materializes the Store Entry the Git Memo records for `key`, which names its `source`. It accepts `mutable` like `extract`.

### `git-ingest`

`{"id":6,"op":"git-ingest","key":{…},"integrity":"sha512-…"}` → `{"id":6,"ok":true,"ingested":"cacache","recorded":true}`.

It adds the tarball npm packed and extracted for a Git dependency to the Package Store from `_cacache`, then records its SHA-512 under the key. The optional `"packWarnings"` lists the arguments of each warning npm logged while it packed, such as `[["gitignore-fallback","No .npmignore file found, …"]]`. They are recorded with the SHA-512, and the hook prints them again whenever it reuses the record. `"ingested":"not-cached"` with `"recorded":false` means `_cacache` has no such tarball.

`git-*` requests validate `key` before they touch the store. Only a `git-ingest` that records something creates the Git Memo's secret, so a rejected or bypassed request writes nothing.

### `build-extract`

`{"id":8,"op":"build-extract","key":{…},"dest":"/abs","linkedBins":["cli.js"],"dependencies":[{"name":"a","dir":"/abs","integrity":"sha512-…"}],"umask":0}` → `{"id":8,"ok":true,"hit":true}` or `{"id":8,"ok":true,"hit":false,"reason":"not-recorded"}`.

It replaces the package folder `dest` with the Built Store Entry for `key`, keeping `dest/node_modules`. `key` is a `BuildKeyInputs` (`npm_reflink_core::build_cache`, camelCase fields).

- It stages beside `dest`, in `.npm-reflink-stage.npm-reflink-tmp-<pid>-b<id>-<name of dest>`. `hook.cjs` derives the same name to recover `dest` if the worker dies mid-request. If npm dies too, the next install removes the folder. `<id>` keeps only ASCII letters, digits, `-` and `_` of the request id, at most 32 of them.
- Before it renames anything, it writes `{"id":8,"staged":{"dest":"<dev>:<ino>","staging":"<dev>:<ino>"}}`: the identities of `dest` and of the staging directory. Only then does it write the final response. A rename keeps a directory's identity, so after the swap `dest` has the staging identity. That is how the hook tells this request's restore apart from another install's tree at `dest`.
- If writing the `staged` line fails, the request fails before it changes `dest`.
- `dependencies` lists direct installed dependencies without scripts. Bundled entries use the bundler's `integrity` and their own `bundlePath` inside it. `bins` lists linked targets.
- `kept: true` means npm retained the folder outside its build list. `keptDependencies` describes retained transitive packages, using their locations as `name`.
- Before touching `dest`, return `dependency-changed` for a missing retained Store Entry or different paths, symlinks, modes or contents. [Matching size and exact mtime](adr/0015-trust-size-and-mtime-of-kept-files.md) count as a content match.
- Restore recorded hardlinks to dependency files. A missing target or different size or execute bit returns `no-link-target` before changing `dest`.
- `linkedBins` lists the package's own bin targets that npm links, relative to `dest`. If the entry holds one of them without the execute bit, it answers `"reason":"command-not-executable"` before it changes `dest`. `key.package.unlinkedBins` names the targets of the package (`:<target>`) and of its direct dependencies (`<name>:<target>`) that npm leaves without the bit, because another package has the command's name.
- `key` has a version, 3 since v0.7.1. Builds that v0.7.0 or an earlier release saved have version 2, so no request finds them: those releases didn't compare dependencies before a save, and a build may come from an edited one. The package's scripts run once more after the upgrade, and `gc` removes the old entry by last use.
- An entry under the key for requests without `dependencies` has no such record. A request with `dependencies` also looks there, though since version 3 of the key no save leaves one for it to find. On its first use the worker compares such an entry with the dependencies.

  If the entry holds a copy of one of their files that the package didn't publish, a hardlink was lost, and the answer is `"reason":"lost-link"`, and an empty note under a third key keeps that answer. Otherwise it is saved again under the new key, with hardlinks to the same files. So each entry is compared once.
- On a platform without stable identities, it touches nothing and answers `"reason":"no-identity"`.

### `build-ingest`

`{"id":9,"op":"build-ingest","key":{…},"src":"/abs","nodeModules":["a"],"dependencies":[…],"umask":0}` → `{"id":9,"ok":true,"saved":"saved"}`, `"present"`, or `"skipped"` with a `"reason"`.

It saves the package folder `src`, after its install scripts ran, as the Built Store Entry for `key`. `nodeModules` is an optional list of strings.

After copying `src` to staging, the worker sends `{"id":9,"projectIsRead":true}`. It can now publish without reading the project again.

The hook waits for that message before workspace or root scripts, optional package removal or rollback. It waits for the final reply before npm exits so CI can't kill the worker mid-save. After a crash, `gc` removes abandoned staging directories. The [first Entry Check](adr/0012-check-store-entries-against-a-record.md#why-saving-a-build-doesnt-hash) hashes the contents.

#### Saving links and validating dependencies

With `dependencies`, a matching device and inode identify a hardlink into a direct dependency. Store an empty placeholder plus a record in `node_modules/.npm-reflink-links.json` containing both paths, dependency, size and mode. A separate key prevents older releases reading these entries.

Skip the save if:

- A linked file differs from its Store Entry, or a direct or retained dependency differs in paths, sizes, symlink targets or modes.
- A retained dependency lacks a Store Entry or a dependency file has different contents. Files whose size and exact mtime match the Store Entry skip reading contents.
- A linked `bins` target lacks execute permission. Only listed bins may lose one carriage return in a Windows shebang, and the remaining bytes must match.

`build-*` requests validate `key` before they touch the store. Without a Built Store Entry, `build-extract` writes only the store's key secret, if the store has none. It answers first and creates the secret while the script runs, because that waits for the disk and `build-ingest` needs it next. `build-ingest` checks `src` before it writes, so a skipped request writes nothing.

### `copy-ahead`

`{"id":17,"op":"copy-ahead","cwd":"/abs","umask":0}` → `{"id":17,"ok":true,"copied":10291}`.

It copies the files `isolate-tree` would copy, but leaves the project as it is ([ADR 0023](adr/0023-copy-shared-files-before-npm-needs-them.md)). The copies go to a new folder in `v2/trash`. `copied` is 0 when no linked folder has a `prepare` script, when the tree shares no file, or on macOS.

The next `isolate-tree` waits for a running copy and uses the copies made for the same `cwd` and `umask`. It then starts `reap-trash` for the replaced files, or deletes them before it answers with `NPM_REFLINK_SYNC_DELETE=1`. Closing stdin stops a running copy, and the worker deletes copies nobody used before it exits.

The hook sends it in the background once npm 10 has read its config, for `npm install` and `npm rebuild` with `--ignore-scripts` when `package.json` has `workspaces`, a `file:` or a `link:` dependency. An error only means that `isolate-tree` copies the files itself.

### `isolate-tree`

`{"id":13,"op":"isolate-tree","cwd":"/abs","umask":0}` → `{"id":13,"ok":true,"given":2,"recorded":false,"trees":["node_modules"]}`.

It makes sure that scripts of the project, its workspaces and its `file:` folders can't write to a file something else uses. It runs `npm_reflink_core::fast_path::OwnFiles::give_before_scripts` on every `node_modules` of the project, the same folders as `own-files`. Under the project lock, each file with a hardlink outside these folders gets its own copy.

- `given` counts the copied files. `recorded` is true when the attribute on `node_modules` answered, so it looked at no file. `trees` lists the folders for a later `own-files` `renew`.
- It skips a file or folder it isn't allowed to read, copies the rest and then answers with an error. After any other failure, such as a full disk, it stops and answers with an error. Each file it had copied by then keeps its copy, and the next request copies only the rest.
- `kept` appears, also next to an error, when a folder changed while an early copy took its place and couldn't be put back. Each item is `{"folder":"/abs/node_modules/a","path":"/store/v2/kept/a-…","inTrash":false}`, where `path` now holds the changed folder. `inTrash` is true when the move to `v2/kept` failed too, so the folder is still in `v2/trash`, where `gc` deletes it once it is an hour old. The hook prints a warning for each item, and with `inTrash` it asks the user to copy the folder elsewhere before running `gc`. Files in there can still be hardlinks to the store.
- With an error the scripts may run on shared files, so it queues the project's Store Entries for the next [check](#check-entries).

The hook sends it with hardlinks on, before `Arborist#reify` and before `@npmcli/run-script`, when npm runs project or workspace scripts during an install, `npm rebuild` or `npm uninstall`. It sends it before the first script of a `file:` folder (and for the folder's own `node_modules` if present), and with `--ignore-scripts` on npm 10 before the first `prepare` script of any linked folder. It has 30 minutes, as `give` has. With `NPM_REFLINK_HARDLINKS=0` it sends `own-files` instead.

If the worker reports a copy error, the hook logs it with `NPM_REFLINK_DEBUG=1` and npm continues. If the worker fails to start or stops without replying to `isolate-tree` or an `own-files` check or copy, the hook stops npm before a project, workspace or `file:` folder script runs. The same guard applies when npm takes over after the Fast-Path binary fails to start. Empty lifecycle events still succeed. An implicit `node-gyp rebuild` counts as an install command. A failed `renew` only affects the record for the next install.

### `own-files`

`{"id":15,"op":"own-files","step":"check","cwd":"/abs","umask":0}` → `{"id":15,"ok":true,"done":false,"shared":8033,"recorded":false,"trees":["node_modules"]}`.

The hook sends `check` and `give` with `NPM_REFLINK_HARDLINKS=0`, where it would send `isolate-tree` otherwise, and `renew` after either. It uses `npm_reflink_core::fast_path::OwnFiles` on every `node_modules` of the project: the root's, the workspaces' and the ones the lockfiles list packages in.

- `check` changes no file. `shared` counts the files that have a hardlink outside these folders. `done` is true when there are none and nothing an earlier hardlinked install left has to be cleaned up. `recorded` is true when the attribute on `node_modules` answered. `trees` lists the folders it knows, whether they exist or not.
- `give` takes the project lock and copies those files. It answers `"given":8033`, or an error that names the file that couldn't be read or copied. It has 30 minutes, because the copies can be several GB.
- `renew`, with the `trees` of the `check`, records the tree again after npm wrote the Hidden Lockfile. It records nothing when the project has a `node_modules` that isn't in `trees`.

The hook prints a warning between `check` and `give`, and another one when either fails.

### `isolate-for-scripts`

`{"id":16,"op":"isolate-for-scripts","cwd":"/abs","dirs":["/abs/node_modules/pkg"],"umask":0}` → `{"id":16,"ok":true,"scope":"direct-dependencies","isolatedFiles":2,"isolatedDirs":1,"trees":[]}`.

It runs `npm_reflink_core::fast_path::isolate_before_dependency_scripts` before dependency lifecycle scripts start, after Build Cache hits have been restored ([ADR 0022](adr/0022-isolate-dependencies-before-scripts.md)).

- With `CAP_DAC_OVERRIDE` (such as `root` on Linux) or `NPM_REFLINK_HARDLINKS=0`, `scope` is `"whole-tree"` and it delegates to `OwnFiles::give_before_scripts`, returning `trees` for later `own-files` `renew`.
- Without `CAP_DAC_OVERRIDE`, `scope` is `"direct-dependencies"`. It expands `dirs` with each package's installed direct dependencies from `package.json` (`dependencies`, `optionalDependencies`, `peerDependencies`, `peerDependenciesMeta`, following `.store` symlinks), isolates them in one locked batch, and registers remaining hardlinked entries for background `check-entries`.
- For packages extracted in the same worker session without xattr markers, the worker uses the integrity recorded during `extract` or `git-extract` even before `node_modules/.package-lock.json` exists.
- The hook treats a failure as fatal and does not start scripts against exposed store files.

### `isolate-package`

`{"id":14,"op":"isolate-package","cwd":"/abs","dir":"/abs/node_modules/pkg","umask":0}` → `{"id":14,"ok":true,"isolated":true}`.

It runs `npm_reflink_core::fast_path::isolate_hardlinked_package_in_cwd` on one package folder under a `node_modules` of `cwd`: every file that is the same file as one in the Package Store gets a private copy. It doesn't look into `node_modules` folders inside the package. A folder without the hardlink marker and without a file of more than one link answers `"isolated":false` after one walk, without reading the lockfile.

The hook sends it before `@npmcli/run-script` runs a script in a folder under `node_modules`, on installs that fall back to npm and in `npm rebuild`. A failure is only logged by the hook.

### `packument-index`

`{"id":11,"op":"packument-index","integrity":"sha512-…","cachePath":"/abs","force":false,"sync":false}`

- With `sync:false` (the default), it queues building the Packument Index for `integrity` and answers `{"id":11,"ok":true,"queued":true}`. Queued builds run in parallel across the worker's threads after stdin closes, so they add no CPU load while npm installs. A second request for the same integrity replaces `cachePath` and ORs `force`.
- With `sync:true`, it builds the index at once and answers `{"id":11,"ok":true,"indexed":"built"|"present"|"not-cached"}`.

`cachePath` defaults to the worker's `_cacache` directory.

### `ingest-packument`

`{"id":12,"op":"ingest-packument","src":"/abs","encoding":"gzip","cachePath":"/abs","deleteSrc":true}` → `{"id":12,"ok":true,"integrity":"sha512-…","size":123,"bodyPath":"/abs","indexPath":"/abs","indexed":true}`.

It decompresses `src` when `encoding` is `"gzip"` or `"x-gzip"`, hashes it with SHA-512, and atomically publishes the uncompressed body into `_cacache`. Then it builds the Packument Index in memory and publishes it atomically, and removes `src` when `deleteSrc` is true (the default). A body that fails to decompress answers `{"id":12,"ok":false,"code":"EDECOMPRESS","error":"…"}`.

## `ingest-stream`

`npm-reflink ingest-stream --integrity <sri> [--store-dir <dir>]` is a one-shot command, not a worker op. The hook pipes pacote's download into its stdin. It unpacks the tarball into the Package Store while it downloads and prints one JSON line: `{"ok":true,"ingested":"streamed"|"present"}` or `{"ok":false,"error":"…"}`. Nothing is published unless the whole tarball's SHA-512 matches.

## `check-entries`

`npm-reflink check-entries --store-dir <dir>` is a one-shot command, not a worker op. A Fast-Path Install and the worker each write a file to `<store>/v2/pending-checks/` and then start the command in its own process group. Neither starts it while another process holds `<store>/v2/check.lock`.

- The file's first line is a JSON array of installs: the project, npm's `_cacache` directory, npm's process id and PID namespace, when the install started and finished, and since when its check is owed. The other lines list the Store Entries they used, one `<index of the install> <directory under v2> <sha512 sri> [<sha1 sri>]` each. The SHA-1 is the lockfile's, under which npm's cache may hold the tarball.
- The command takes `<store>/v2/check.lock`, or exits if another process holds it. After it lets go of the lock, the holder looks for new files once more, so a file that an install left to it is never forgotten. `gc` and `verify` hold the lock for a moment too, and start the command at their end if files are left. The holder waits until each listed npm has exited, for up to an hour, and the store is quiet. It merges all files into `merged`, renames that to `checking` while it works, and deletes it afterwards.
- Before it checks anything, it files the records in `<store>/v2/new-records` in `<store>/v2/records`. It moves the file to `v2/records/filing` first, so installs can start a new one. A record that was cut off is skipped.
- Once no install has used the store for 60 seconds, it syncs the filesystem of the store if `<store>/v2/sync` holds a mark of this boot, `boot-<boot id>`. It renames the mark to `boot-<boot id>.syncing`, makes sure that no install holds the Store Lock, lists the entries, syncs, writes `confirmed` and deletes the mark.
- `<store>/v2/sync/confirmed` has one line per entry: `<directory under v2> <sha512 sri> <inode> <creation time in ns>`. Its last line is `blake3-` and the checksum of the lines above. While a mark of another boot is left, `vouched-<boot id>` lists the entries added or confirmed since the reboot in the same form, without a checksum.
- If one of the install's entries was repaired since the install started, the check drops every Built Store Entry.

What it sets aside goes to `<store>/v2/repairs`, and to `<store>/v2/repair-notices` with the project. The next install that opens the store takes the notices and prints them. Both files hold one JSON object per line.

## `run-scripts`

`npm-reflink run-scripts` is a one-shot command that runs an install's lifecycle scripts ([ADR 0019](adr/0019-run-lifecycle-scripts-without-npm.md)). stdin, stdout and stderr are npm's own, because scripts may inherit them. The hook and the command talk over file descriptor 3, a two-way socket that no script inherits, in JSON lines.

- The hook's first line is the job: `LifecycleJob` in `crates/npm-reflink-core/src/lifecycle/mod.rs`. The command inherits the environment npm's config left behind, and derives each script's from it.
- The command sends `ready` and waits for the hook's reply before it links bins or starts any script. The hook goes back to npm's lifecycle code only if the command ended without sending anything, so no script can ever run twice.
- The command sends one line per event. After those marked "waits", it goes on when the hook answers with an empty line.
- `done` or `failed` is the last line.
- When the hook's end closes, npm is gone, so the command exits at once. No further script starts, and npm's stdout and stderr don't stay open. A script that is still running keeps running, as it does when npm itself dies.
- Scripts run in npm's own process group, so they can read `/dev/tty`, and Ctrl-C reaches them and their children.

| `event` | Meaning |
| --- | --- |
| `ready` (waits) | The runner accepted the job and has not mutated the tree or started a script yet. |
| `started`, `finished`, `skipped` | A dependency script, by its index in the job's `scripts`. |
| `optional-failed` | A script of an optional package failed. The hook removes the package. |
| `failing` | A required script failed while others still run. The hook loads npm's modules in the meantime. |
| `banner` (waits) | Print npm's banner of a script that inherits npm's stdio. |
| `running`, `exited` | A foreground script runs as `pid`. The hook passes `SIGINT` and `SIGTERM` on to it, as npm does. |
| `ended-by-signal` (waits) | A signal ended such a script. The hook sends the same one to itself, as npm does. |
| `save-builds` (waits) | The dependency scripts are done and nothing has touched their packages yet. The Build Cache copies them now. |
| `plan-finished` (waits if project scripts follow) | Save the lockfiles, before the project's own scripts. |
| `dependencies-events`, `dependencies-event` | The root project's `dependencies` scripts that will run, and the one that starts. |
| `failed` | With `script` (what npm reports about a failed script), `unreadableManifest` or `message`. `alsoFailed` has the other required scripts that failed, in the order of `scripts`. `log` has the start and end of every dependency script, in the order they happened. The hook rolls back unless the plan had finished, writes the log lines npm writes for each script, lets npm report the error, and lists the others below it. |

## Fast-Path session lines

`npm-reflink fast-path` exchanges JSON lines with the hook too. Its `--help` describes each flag. These rules are not in the help:

- `--confirmed-by-npm` plans from `package-lock.json` as if npm had accepted the bundled packages in it that satisfy a tag, a Git repository or a URL. The hook passes it after npm's answers for them stayed the same. A fallback whose lockfile lacks only that check says so for `npm ci` with `"installsIfConfirmed":true`, and for `npm install` with `"confirmable":true` in `ifUnchanged`.
- `--resolved-lockfile-stdin` reads one frame: the length in bytes, in decimal, on a line of its own, then that many bytes of UTF-8. stdin stays open after the frame for the hook's grant.
- Only the exact line `{"publish":true}` (an object with that single key) grants publication. Any other line, or stdin closing, refuses.
- A post-resolve run that fails after it started to publish prints `{"notice":"rolledBack"}` when it put everything back. Otherwise it reports on stderr that `node_modules` may hold part of the update.
- With `--progress-fd`, the run draws its progress in the hook's style, and the hook keeps the run's step report on screen until its install summary. Keep `crates/npm-reflink-cli/src/progress.rs` in step with `createInstallProgress` and its colours with `UI_SGR` in the hook.
- `--git-session` works with `--resolved-lockfile-stdin` too. After the lockfile, the hook answers each `git`, `git_probe` and `prefetch` line with one line of keys, and the grant comes last. The hook answers `prefetch` once every package it lists is stored and every Git dependency is prepared. It doesn't combine this with a prefetch session, so a run with Git dependencies stages nothing early.
- With `--resolved-lockfile-stdin --prefetch` but no session, a run that lacks packages answers `prefetch` and ends before it stages anything. The hook starts the downloads and runs it again, as a prefetch session on a fresh install. If npm would run install scripts of the tree's packages, the run falls back instead of asking for downloads or Git preparation.
- A post-resolve session answers `{"fetched":true,"cacheOnly":true}` to a round with `readsBundles` or packages without a SHA-512. The bundles or hashes it then reads can add packages to a later round.
- In a prefetch session, a thread reads the hook's lines (`{"stored":…}`, `{"fetched":true}`, `{"publish":true}`) while the run materializes, so the hook never waits on the run.

## Test hooks

These environment variables exist for tests. Only debug builds read them. Release builds ignore them.

| Variable | Read by | Effect |
|---|---|---|
| `NPM_REFLINK_TEST_SESSION_CLOSE_DELAY_MS` | `fast-path --prefetch-session` | Once the hook closed stdin, sleeps this many milliseconds before the session cleans up its staging trees. |
| `NPM_REFLINK_TEST_SESSION_FETCHED_DELAY_MS` | `fast-path --prefetch-session` | Once the session staged the packages of a round the hook reported fetched, sleeps before it plans again. |
| `NPM_REFLINK_TEST_SESSION_PUBLISH_DELAY_MS` | `fast-path --prefetch-session`, `fast-path --resolved-lockfile-stdin` | Once the hook let the run publish, sleeps before its first swap. |
| `NPM_REFLINK_TEST_POST_RESOLVE_ASK_DELAY_MS` | `fast-path --resolved-lockfile-stdin` | Once the run staged its packages, sleeps before it asks the hook to publish. |
| `NPM_REFLINK_TEST_FAULT` | every command | Injects faults at named steps. See [Fault points](#fault-points). |
| `NPM_REFLINK_TEST_BUILD_STALL` | `worker` (`build-extract`, `build-ingest`) | `<step>[:<ms>]`, where `<step>` is `staged`, `nested-moved` or `swapped` for a restore, and `reading-project` or `project-read` for a save, before it reads the project and after its `projectIsRead` line. When the request reaches `<step>`, sleeps `ms` milliseconds, or 600,000 ms when `ms` is absent, which lets the hook's timeout kill the worker. |
| `NPM_REFLINK_TEST_WAIT_FOR_ENTRY_CHECK` | `fast-path`, `worker` | When set, the process waits for its `check-entries` process, which then waits neither for npm nor for a quiet store. |
| `NPM_REFLINK_TEST_ENTRY_CHECK_IDLE_MS` | `check-entries` | How long the store must have been unused before the check starts, instead of 5,000 ms, and before the sync, instead of 60,000 ms. With `0` it doesn't wait for npm either. |
| `NPM_REFLINK_TEST_BOOT_ID` | every command that uses the store | Replaces the boot id. The store then counts as one that can tell a reboot, whatever filesystem it is on. |
| `NPM_REFLINK_TEST_SKIP_SYNC` | `check-entries` | When set, writes the confirmed list without syncing the disk. |

The `fast-path` delays let a test hold a session at one step past the hook's timeout. Each delay that applies is logged on stderr as `[npm-reflink] test delay: <var>=<ms>`, so a test can check that it held the session.

### Fault points

`npm_reflink_core::fault` marks each step that changes the project or the Package Store. `fault::step` wraps an operation, and `fault::point` marks a place between two. A release build compiles both to nothing, and `scripts/release/verify-package.sh` fails when a packed binary contains `NPM_REFLINK_TEST_`.

`NPM_REFLINK_TEST_FAULT` holds a comma-separated list. Each item is `<step>[@<n>][=<action>]`, where `@<n>` picks the nth time the run reaches the step:

| Item | Effect |
|---|---|
| `<step>` | Exits with status 86 right after the step, without running any cleanup. |
| `<step>=ENOSPC` | Fails the step with a full-disk error instead of running it. Points ignore it. |
| `<step>=KILL_NPM` | Kills the parent process, npm, right after the step. The binary goes on. |
| `<step>=KILL_BOTH` | Kills npm, then exits with status 86. |
| `no-exchange` | Reports that the filesystem can't exchange two paths, so swaps take the fallback with three renames. |
| `trace` | Logs each step on stderr as `[npm-reflink] test fault: <outcome> <step>@<n>`, where the outcome is `done`, `failed`, `passed` (a point) or `injected`. |

`crates/npm-reflink-cli/tests/fast_path_cli/interruptions.rs` traces an install and repeats it once per traced step with a fault there, so a new step in a traced path is covered when it is added to `STEPS`.
