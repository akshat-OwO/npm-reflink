# Filling npm's compile cache in the background on macOS

Don't start a separate process that fills npm's compile cache for the next install. On macOS, the hook leaves an empty cache alone and uses one that already holds npm's installer.

An install that npm resolves loads about 410 of npm's modules. Node writes one cache file for each when npm exits, after npm's summary. On APFS that takes 65 to 77 ms; v0.6.0 wrote about 50 files in 8 to 9 ms. As one file the same 1.08 MB would take under 1 ms, but Node's API can't write one.

## What the experiment measured

A detached Node process loaded npm's modules with the cache on. It started either together with the install ("start") or when npm exited ("exit"). "None" doesn't fill the cache. "Always" fills it during the install, as on `main` at 5a74cf9. macOS runner of GitHub Actions, APFS, npm 12.2.3, Node.js 26.15.1, hardlinks, projects with 4 packages, 24 installs per value (25 December 2026). Differences to v0.6.0 in ms with 95% intervals; plus is slower. The first value is `npm install <package>`, the second a project npm resolves on every install.

| Install | None | Start | Exit | Always |
| --- | --- | --- | --- | --- |
| Very first, empty Package Store | −44 [−61, 22]<br>−40 [−75, −1] | +57 [−57, 97]<br>+23 [−68, 73] | −41 [−113, 34]<br>−35 [−119, −14] | +63 [11, 93]<br>+71 [−17, 104] |
| First, empty compile cache | −48 [−64, −12]<br>−56 [−122, −11] | +33 [−16, 85]<br>+14 [−23, 38] | −41 [−80, 0]<br>−40 [−108, −14] | +59 [24, 80]<br>+63 [−9, 131] |
| Right after the first | −35 [−49, −11]<br>−40 [−52, 11] | +9 [−64, 34]<br>+2 [−63, 62] | **+48 [5, 70]**<br>**+25 [3, 70]** | −8 [−52, 28]<br>−29 [−70, 15] |
| Later | −52 [−73, −32]<br>−48 [−82, −17] | −56 [−77, −36]<br>−66 [−91, −17] | −60 [−75, −35]<br>−57 [−101, −23] | −70 [−95, −57]<br>−61 [−95, 17] |

- "Start" competes with npm while the user waits, and loses what the first install would gain.
- "Exit" makes an install right after the first one slower than v0.6.0 and plain npm.
- A filled cache saves later installs about 10 to 23 ms against "none", which this run can't tell from noise.
- A parent that waits for every remaining process, such as the init process of a container, also waits for the background process. On a CI machine that installs once, nothing ever uses the cache.

On Linux, filling the cache during the install costs less than the hook's other savings, so the hook still does it there. Revisit if Node can write the cache as one file.
