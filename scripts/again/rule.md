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
