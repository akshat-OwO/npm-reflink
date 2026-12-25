# Starting the entry check later or earlier

Don't move the start of `check-entries` to make small first installs faster. The Fast-Path run starts this process while it installs, and on a machine with few cores the two compete. Two ways to avoid that were built and measured on Linux (25 December 2026, npm 11.21.3 unless noted, projects with 4 packages, differences in ms with 95% intervals, plus is slower).

## The worker starts it after a downloading install

The worker starts a check anyway once npm has exited, so the run left it to the worker ([#376](https://github.com/akshat-OwO/npm-reflink/pull/376)). Compared with `main`, 360 rounds over npm 10, 11 and 12:

| Install | Difference |
| --- | --- |
| Downloads its packages | 0.0 [−1.7, 2.2] |
| npm's cache is full, the Package Store is empty | +0.5 [−0.1, 1.0] |
| Warm | −0.3 [−0.7, 0.3] |
| Nothing to do | −0.3 [−0.8, 0.3] |

From the last downloaded byte to npm's exit, 390 rounds gave −0.5 [−1.4, 0.3]. On macOS no row differed measurably. The same processes run, one of them later, and it needs a new field in the worker protocol.

## The run starts it as its first step

The run started the check before it planned the install and passed it the list of used entries through a pipe. This was on top of the change above. 450 rounds of the binary alone, compared with v0.6.0, npm's cache full and the Package Store empty:

| Build | Difference |
| --- | --- |
| The change above | +1.5 [0.9, 2.1] |
| Both changes | +0.6 [0.1, 1.0] |
| v0.6.0 against itself | +0.5 |

It gains about 1 ms for some 120 lines and a process that waits during the install. Nobody tested whether that process ends when the install dies early, or whether it holds a terminal open.

Compiling less of the hook at start gained more ([ADR 0018](../docs/adr/0018-compile-the-hook-in-two-parts.md)).
