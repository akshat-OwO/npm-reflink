# Reordering cold downloads by plan position

Skip fixed strides, shorter strides and variants that keep the first batch in order. Plan position cannot predict download size. Spreading adjacent large tarballs can delay a single large tarball until the end of the install.

## Why this is out of scope

[PR #157](https://github.com/akshat-OwO/npm-reflink/pull/157) tried starting every eighth request within each origin. It saved 1.37 s on Gutenberg, where nine large tarballs sit together. On a 408-package fixture with one 16 MiB tarball at index 7, that tarball started around request 358. Cold installs went from 1.688 to 2.169 s across 12 interleaved rounds on APFS, a 28% regression.

A stride of two delayed a 40 MiB tarball at index 1 by enough to add 669 ms to the install. Keeping the first 30 requests in order lost the gain on a cluster at the start. Waiting for several downloads to cross a byte threshold also failed to produce a repeatable Gutenberg gain. All nine requests reached the mirror within 66 ms, and the first response body started at 57 ms.

[Issue #153](https://github.com/akshat-OwO/npm-reflink/issues/153) covers the broader scheduling problem. Keep the sparse large tarball and clustered cases as controls for any distinct approach.
