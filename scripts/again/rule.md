# Written before the data

Question: is a repeated `npm install` with nothing to do slower with the fix than with plain npm, in projects where npm resolves a dependency again on every install?

## What is timed

- Projects: `tag` (a tag that only a bundled package satisfies, 5 packages) and `peer` (a peer dependency on `^01.0.0`, 4 packages). npm 11.21.3, ext4, a registry on the same machine.
- Arms: `plain` (npm), `plain-again` (npm with its own folders, the control), `fix` (this branch), `v060` (the v0.6.0 release).
- A job makes five setups. A setup gives each arm, in random order, a new project, npm cache and Package Store, then runs `npm ci` and two untimed `npm install`.
- After each setup come 20 rounds, so 100 rounds per project. A round has one block per arm, in random order. A block waits one second, then runs `npm install` twice: `after-pause`, and `right-after`, which starts when the first has ended and so also feels what the first left running.
- Wall time from start to exit, and the CPU time of npm and the processes it waited for.

## What counts

Per round `fix` - `plain` and `plain-again` - `plain`, for each project and each of the two kinds. The median of the differences with a 95% interval, from resampling setups and then rounds within them.

- **Slower:** the interval of `fix` lies above zero and doesn't touch the interval of the control. The result is the median in ms and in percent of `plain`. There is no size below which a slowdown is dropped.
- **Not slower:** anything else. The upper end of the interval is the largest slowdown the data allows.
- **Doesn't count:** the interval of the control lies more than 1% of `plain` away from zero. Then that case is measured again.

`fix` - `v060` is reported the same way. In `tag`, v0.6.0 leaves the wrong packages installed, so it isn't a fair comparison there. In `peer`, both do the same work.

# Second run, written before its data

The first run found `fix` slower in both projects. Most of the extra instructions come from loading npm's modules before npm's `lib/cli.js` turns on Node's compile cache. The arm `v060` makes way for `early`: the same binary and hook as `fix`, with the cache turned on by a file loaded before the hook. It shows what turning it on there would save. The rule above applies to `early` - `plain`, and `early` - `fix` is reported the same way.

# Third run: the compile cache in the hook, written before its data

Question: with the hook turning on npm's compile cache before it loads npm's modules, is an install that npm takes over or resolves first still slower than plain npm?

- One job per npm version: 10.9.11, 11.21.3 and 12.2.3, on ext4.
- Arms: `plain`, `plain-again` (the control), `main` (without the change), `cache` (main plus the change), `v060`.
- Each arm has its own temp folder, so its own compile cache.
- Scenarios:
  - `fallback:install`: 4 packages with `install-strategy=nested`, which always falls back. `npm install` with nothing to do.
  - `peer:install`: 4 packages with a peer dependency on `^01.0.0`, where npm resolves first. `npm install` with nothing to do.
  - `mid:install`: 400 packages with `install-strategy=nested`. `npm install` with nothing to do.
  - `mid:ci`: the same project, `npm ci`.
- 4 setups with 15 rounds each. A block is half a second of pause, one `warm` install, then one `empty-compile-cache` install, before which the arm's compile cache is deleted.

What counts as slower is the rule at the top, for `cache` - `plain` in each scenario, npm version and kind. `cache` - `main` and `cache` - `v060` are reported the same way: the change must not be slower than either in any of them.

# Fourth run: the table for the decision on #322, written before its data

`tag:install` and `peer:install` on ext4 with npm 11.21.3, 5 setups with 20 rounds each. Arms: `plain`, `plain-again`, `v060`, `main`, and `cache`, which here is #322 plus the compile cache change. #322 now also reads ranges with leading zeros, so `peer` should no longer reach npm there.

What counts as slower is the rule at the top, for `cache` - `plain`.

# Fifth run: macOS, written before its data

`fallback:install` on APFS with npm 11.21.3 and npm@latest, one job, 4 setups with 15 rounds each. Arms: `plain`, `plain-again`, `v060`, and `cache`, the head of #338 with the cheaper check. No CPU times.

- **Empty cache:** `cache` - `v060` in `empty-compile-cache` and `second-run` must lie within the noise, which is the interval of `plain-again` - `plain`.
- **Filled cache:** `cache` - `v060` in `after-npm-ls` shows the gain.

# Sixth run: npm's modules from one file, written before its data

A prototype: `pack.cjs`, loaded before the hook, keeps the source, the code cache and the resolved paths of npm's own modules in one file. Arms: `plain`, `plain-again`, `v060`, `main`, `cache` (#322) and `cache-pack` (#322 with the prototype). `tag:install`, `peer:install` and `fallback:install` on ext4, 4 setups with 15 rounds.

- `empty`: neither npm's compile cache nor the file exists. `second-run`: right after it. `filled`: after an untimed `npm ls`. `empty-tmp`: npm's compile cache is gone, the file is still there, as after a reboot.

The rule at the top decides for `cache-pack` - `plain`: it must not be slower in any of the four. `cache-pack` - `v060` is reported too.

# Seventh run: the cheaper hand-over, written before its data

Arms: `plain`, `plain-again`, `v060`, `main`, `cache` (the branch `t3/cheaper-hand-over`: the compile cache always on, a smaller hook, no second run of the binary when nothing changed) and `cache-paths` (the same plus `paths.cjs`, a prototype that remembers where npm's own modules are, so Node doesn't search for them, and still loads them from npm's files). `peer:install` and `fallback:install` on ext4 with npm 10.9.11, 11.21.3 and 12.2.3, 4 setups with 15 rounds. The kinds are those of the sixth run.

The rule at the top decides for `cache` - `plain` and `cache-paths` - `plain`. For the kind `empty`, `cache` - `v060` is reported too.

# Eighth run: npm loads while the binary answers, written before its data

Arms as in the seventh run, with `cache` at the commit "Load npm while the binary answers". `paths.cjs` changed: it wraps `Module._findPath` instead of filling `Module._pathCache`, and before it uses what it remembers it checks that no folder of npm that Node searched, and no `package.json` it read there, has changed since. The file is written when npm exits, so `empty` includes writing it.

- All three npm versions, `peer:install` and `fallback:install`, 4 setups with 15 rounds, on all cores.
- The same on one core (`taskset -c 1`) with npm 11.21.3.

The rule at the top decides for `cache` - `plain` and `cache-paths` - `plain`.

# Ninth run: a faster search without saved state, written before its data

`cache` is `t3/cheaper-hand-over` without npm loading early, which gained nothing in the eighth run. `cache-search` adds `search.cjs`: it wraps `Module._findPath`, lists each folder of npm once per process and answers from the lists where npm's own modules are. It writes nothing, so a file that moved or appeared is seen by the next process as by npm. What it can't answer goes to Node's own search.

`fallback:install` and `peer:install`, npm 10.9.11, 11.21.3 and 12.2.3, 4 setups with 15 rounds. The rule at the top decides for `cache-search` - `plain`, and `cache` must not be slower than `main` or `v060` in `second-run` and `filled`.

# Tenth run: the cache filled after npm has ended, written before its data

`cache` is `t3/cheaper-hand-over` at "Fill npm's compile cache after the install": with an empty cache the install doesn't turn it on early, and a detached process fills it after npm's exit. `cache-search` adds `search.cjs`.

- `empty`: the cache was deleted. `at-once`: the next install, started as soon as `empty` ended, so the detached process still works. `second-run`: the cache was deleted, then an untimed install and 1.5 s, or 4 s on one core, then this one. `filled`: after an untimed `npm ls`.
- All cores with npm 10.9.11, 11.21.3 and 12.2.3, one core with 11.21.3. `fallback:install` and `peer:install`, 4 setups with 15 rounds.

`cache` must not be slower than `v060` or `main` in any of the four. The rule at the top is reported for `cache` - `plain` and `cache-search` - `plain`.

# Eleventh run: the filled cache lies in the store, written before its data

As the tenth run, with `cache` at a merge of main and "Keep the filled compile cache in the store": the detached process writes to `v2/compile-cache` in the Package Store instead of the folder for temporary files. `empty` and `second-run` delete both folders. `filled` uses npm's own folder, `second-run` the one in the store.

`mid:install` is added: an install with nothing to do, which the Fast-Path answers. There `cache` must not be slower than `v060` or `main` in any kind.

# Twelfth run: always on with the search in the hook, written before its data

`cache` is `t3/cheaper-hand-over`: the hook turns npm's compile cache on in every install npm resolves, so the first install fills it, and finds npm's modules without Node's search. Arms: `plain`, `plain-again`, `v060`, `main`, `cache`. npm 10.9.11, 11.21.3 and 12.2.3, ext4, all cores, 4 setups with 15 rounds.

- Projects with nothing to do: `fallback` (4 packages, npm does everything), `peer` (4 packages, npm resolves), `mid` (400 packages, npm does everything), `fastmid` (400 packages, the Fast-Path answers).
- `npm install added`, a package the project doesn't have yet, with a lockfile and a warm npm cache and store: `fast` (4 packages) and `fastmid`. Before the next install the harness deletes the package and puts back `package.json` and both lockfiles, without running npm.
- Each block deletes npm's compile cache. `first` is the next install, `second` starts as soon as it ended, `later` half a second after that. `after-npm-ls` follows an untimed `npm ls`, the only command that fills the cache for `main` and `v060`.

The user accepted `first` up to 40 ms slower than `v060`, and up to 10 ms above `plain` in any row. Every row of `cache` above `plain` is reported, by the median and its interval. `cache` must not be slower than `main` or `v060` in the other kinds, and in no kind of `fastmid:install`.

# Thirteenth run: three more cases npm resolves, written before its data

Arms, kinds, npm versions, limits and rules of the twelfth run. `fast` (4 packages) and `fastmid` (400 packages), with a warm npm cache and store:

- `nolock:install` and `nolockmid:install`: the same projects with `package-lock=false` and nothing to do. npm resolves in every install.
- `fast:edit` and `fastmid:edit`: `package.json` gets a range for a package that is already installed for another one. npm changes only the lockfile. The first run of the binary plans the kept lockfile and finds no answer.
- `fast:stale` and `fastmid:stale`: a lockfile written with `--legacy-peer-deps` holds `core@1.0.0`, and another package needs a newer one as its peer. The first run prepares an answer, npm then installs `core@1.0.1`, and the answer isn't used.

After each timed `edit` and `stale` the harness puts back `package.json`, both lockfiles and `core`, without running npm.

The arm `noprep` is `cache` without the prepared answer: the first run of the binary never plans the kept lockfile. `cache` - `noprep` is what preparing costs in `edit` and `stale`, where no answer is used, and in `nolock`, where none is prepared. `peer:install` runs again with this arm, to show what a used answer saves.

# Fourteenth run: a repeated install with nothing to do, on the final head, written before its data

`cache` is 3f109dd and `main` is fea5d81. Arms, kinds, npm versions, limits and rules of the twelfth run. The rule for using the first run's answer changed with #350 and #355, so only the installs that reach it run again:

- `fast:install` and `fastmid:install`: the Fast-Path finds nothing to do, 4 and 400 packages.
- `peer:install` and `peermid:install`: npm resolves, and the first run's answer is used, 4 and 400 packages. `peermid` is `fastmid` with a peer range on `p0` that only npm reads.

# Fifteenth run: first and repeated installs without a slower one, written before its data

The user wants no install slower than v0.6.0 and none slower than npm, so the first install may no longer pay for npm's compile cache. All builds are 3f109dd plus "Load npm's signature checks when used":

- `always`: the cache is always on and the first install fills it, as in 3f109dd.
- `nofill`: the cache is used only when npm filled it, as on main.
- `detached`: `nofill`, plus a process that starts at npm's exit, waits two seconds and fills the cache.
- `more`: `nofill`, plus npm's query code loaded when used, plus no first run of the binary for `npm install <package>`.
- `most`: `more` with the cache always on.

Projects: `npm install added` (`fast`, `fastmid`), an install npm resolves every time (`peer`, `peermid`), an install without a lockfile (`nolock`, `nolockmid`), 4 and 400 packages. npm 10.9.11, 11.21.3 and 12.2.3, 3 setups with 8 rounds.

- `fresh`: a new home, npm cache, Package Store, folder for temporary files and app without `node_modules`, for every sample.
- `first`: a warm npm cache and Package Store and an installed app, but npm's compile cache was deleted. `second` starts as soon as it ended.
- `later`: after every arm had its `first` and `second`, and 4.5 s after those of `detached`.

A build keeps the rule in a row unless the whole interval of its difference to `plain`, or to `v060`, lies above zero. Rows whose median is above zero are listed too. `plain-again` - `plain` shows the noise.

# Sixteenth run: the two open rows of `most`, written before its data

In the fifteenth run no row of `most` broke the rule, but two medians were above `v060`: `fastmid:add` on 10.9.11 in `first`, +7 [-0, +15] ms, and `peermid:install` on 12.2.3 in `fresh`, +7 [-27, +43] ms. Both run again on four runners each, 3 setups with 10 rounds per runner, with `plain`, `plain-again`, `v060`, `main` and `most`. The new data decides alone, by the same rule.

`fastmid:install` and `fastmid:ci` run on all three npm versions, 3 setups with 10 rounds: installs the Fast-Path answers. There `most` must not be slower than `v060`, `main` or `plain`.
