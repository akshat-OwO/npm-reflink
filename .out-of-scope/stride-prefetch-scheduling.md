# Reordering cold downloads by plan position

Skip fixed strides, shorter strides and variants that keep the first batch in order. Plan position cannot predict download size. Spreading adjacent large tarballs can delay a single large tarball until the end of the install.

## Why this is out of scope

[PR #157](https://github.com/akshat-OwO/npm-reflink/pull/157) tried starting every eighth request within each origin. It saved 1.37 s on Gutenberg, where nine large tarballs sit together. On a 408-package fixture with one 16 MiB tarball at index 7, that tarball started around request 358. Cold installs went from 1.688 to 2.169 s across 12 interleaved rounds on APFS, a 28% regression.

The model in #157 predicted that keeping the first 30 requests in order would retain little of the gain when the cluster came first. It predicted a saving of 0.07 s, compared with 0.84 s for the full stride.

A separate A/B measured both variants against plan order on APFS with npm 12.2.3, empty caches and a 50 ms, 200 Mbit/s mirror. Each fixture ran for eight interleaved cold `npm ci` rounds. The figures below are paired differences with 95% confidence intervals.

- With nine 6 MB tarballs first and 1,000 tiny ones after them, keeping the first 30 in order saved 5 ± 17 ms. The full stride of eight saved 1,329 ± 8 ms.
- With a single 40 MiB tarball at index 1, a stride of two added 669 ± 11 ms.

Waiting for several downloads to cross a byte threshold also failed to produce a repeatable Gutenberg gain. All nine requests reached the mirror within 66 ms, and the first response body started at 57 ms.

[Issue #153](https://github.com/akshat-OwO/npm-reflink/issues/153) covers the broader scheduling problem. Keep the sparse large tarball and clustered cases as controls for any distinct approach.
