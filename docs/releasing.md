# Releasing

A release publishes the `npm-reflink` npm package and creates a GitHub Release with six
prebuilt binaries. The workflow is `.github/workflows/release.yml`. It runs only when someone
dispatches it. Pushing a tag does not start a release.

## What a release produces

- npm: `npm-reflink@<version>`. A stable version goes to the `latest` dist-tag. A prerelease
  goes to the dist-tag named after its first prerelease identifier, so `0.2.0-alpha.1` goes to
  `alpha`.
- git: the tag `v<version>` on the dispatched commit.
- GitHub Release `v<version>`, with notes generated from the merged pull requests. These are the
  assets:
  - `npm-reflink-<target>.tar.gz` and `npm-reflink-<target>.tar.gz.sha256` for each target:
    `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`,
    `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-musl`, and `aarch64-unknown-linux-musl`.
  - `npm-reflink-<version>.tgz`, the npm tarball.
- Stable versions only: the website in `site/`, deployed to Cloudflare with the results of a
  Benchmark run. A prerelease doesn't change the website.

Versions are never committed. `main` carries `0.0.0` in `Cargo.toml` and
`npm/npm-reflink/package.json`. `scripts/release/stamp-version.sh` writes the release version
over it in each job that builds.

## Before the first release

The maintainer does these steps once:

1. Publish a placeholder version of `npm-reflink` by hand, so the package name exists.
2. On npmjs.com, add a trusted publisher for the package. Use repository
   `akshat-OwO/npm-reflink`, workflow `release.yml`, and environment `release`. Select
   **Allow npm publish**: the workflow runs `npm publish` directly, and a new trusted publisher
   allows only staged publishing by default.
3. In the repository settings, create the `release` environment. Under **Deployment branches
   and tags**, select **Selected branches and tags** and add the branch rule `main`. Optionally,
   add required reviewers so that each real release waits for approval.

4. For the website, create a Cloudflare API token from the **Edit Cloudflare Workers** template,
   limited to your account and, under zone resources, the `4kshat.dev` zone. Add it as the
   secret `CLOUDFLARE_API_TOKEN` of the `release` environment, and your Cloudflare account ID as
   the secret `CLOUDFLARE_ACCOUNT_ID`. The first deploy creates the Worker `npm-reflink` and
   serves it at `https://npm-reflink.4kshat.dev`, a Custom Domain set in
   `site/cloudflare.config.ts`: Cloudflare creates its DNS record and certificate. The
   `4kshat.dev` zone must be in the same account, and `npm-reflink.4kshat.dev` must not already
   have a CNAME record.

The publish job authenticates through OIDC. There is no `NPM_TOKEN` secret.

The `main` branch rule is the boundary that keeps branches from publishing. A dispatch runs the
workflow file from the ref it targets, so a branch could remove the workflow's own `main`
check. It cannot change the environment rule, and npm accepts OIDC tokens only from the
`release` environment.

## Do a dry run

A dry run builds, packs, and verifies everything, and runs `npm publish --dry-run` in the
`publish-dry-run` job. That job has read-only repository access, no OIDC token, and does not
use the `release` environment. A dry run does not publish to npm, push a tag, or create a GitHub
Release. Do a dry run before every real release.

1. Start the run. A stable version needs the ID of a Benchmark run for the website (see
   [The website](#the-website)); a prerelease doesn't:

   ```sh
   gh workflow run release.yml --ref main -f version=0.1.0 -f dry_run=true \
     -f benchmark_run_id=<run id>
   ```

2. Watch it until it finishes:

   ```sh
   gh run watch "$(gh run list --workflow release.yml --limit 1 --json databaseId -q '.[0].databaseId')"
   ```

3. Make sure that nothing was published:

   ```sh
   npm view npm-reflink versions
   git ls-remote --tags origin v0.1.0
   gh release view v0.1.0
   ```

   The version list must not contain `0.1.0`. The tag lookup must print nothing, and
   `gh release view` must report that the release was not found.

A dry run can target any branch, for example `--ref my-branch`.

## Do a real release

1. Do a dry run of the same version on `main`, and make sure that it passes.
2. Start the release:

   ```sh
   gh workflow run release.yml --ref main -f version=0.1.0 -f dry_run=false \
     -f benchmark_run_id=<run id>
   ```

3. If the `release` environment requires approval, approve the `Publish` job, and for a stable
   version the `Deploy website` job.
4. When the run finishes, check the results:

   ```sh
   npm view npm-reflink dist-tags
   gh release view v0.1.0
   ```

A real release runs only from `main`. For a prerelease, use a version such as `0.2.0-alpha.1`.
Users install it with `npm i -g npm-reflink@alpha`.

## Jobs

| Job | What it does |
| --- | --- |
| `preflight` | Runs `scripts/release/resolve.sh` to resolve the tag, dist-tag, and release flags. |
| `quality` | Runs the CI workflow (`ci.yml`) on the dispatched commit, without its `site` job, so a broken website never stops an npm release. |
| `build` | Builds and smoke-tests the six binaries, then archives them with checksums. |
| `package` | Vendors every binary into the npm package and runs `npm pack`. |
| `verify` | Installs the tarball with `npm i -g` on macOS and Linux (x64 and arm64), then runs `--version`, `doctor`, `enable`, and `install.sh`. It also checks that the hook records the native binary. |
| `publish-dry-run` | Dry runs only. Checks the artifacts and runs `npm publish --dry-run`. |
| `publish` | Real releases only. Rechecks release ordering, publishes to npm, pushes the tag, and creates the GitHub Release. |
| `site` | Stable versions only. Builds the website with the Benchmark run's results and runs `cf deploy --dry-run`. |
| `deploy-site` | Stable real releases only, after `publish`. Reruns `resolve.sh --allow-published` and deploys the website with `cf deploy` only while this is the newest stable release, so rerunning an older release's deploy never replaces a newer page. |

`preflight` stops the run if one of these conditions is true:

- The version is not a semantic version, or it has `+build` metadata.
- The version is already on npm.
- The version is stable, and a higher stable tag exists or npm's `latest` dist-tag is higher.
  Publishing it to `latest` would move that dist-tag backwards. npm is checked too because a
  release that published and then failed to push its tag leaves npm ahead of the tags.
- The prerelease identifier cannot be an npm dist-tag. Examples are `1.0.0-1`, `1.0.0-x.1`,
  `1.0.0-latest.1`, and identifiers with uppercase letters.
- The tag `v<version>` already exists at another commit.
- The run is a real release from a branch other than `main`.
- The version is stable, and `benchmark_run_id` is empty or doesn't name a passed Benchmark run
  that still has its `benchmark-report` artifact (`scripts/release/check-benchmark-run.sh`).

`scripts/release/resolve.test.sh` tests these rules. CI runs the test in the `release scripts`
job, together with the launcher tests and a pack-and-install check with the runner's own
binary.

## The website

`site/` is an Astro site: the logo, what npm-reflink does, the install commands, and its install
times against npm, pnpm and bun. A stable release rebuilds it from a Benchmark run
(`.github/workflows/benchmark.yml`) and deploys it to Cloudflare with the `cf` CLI.

1. Run the Benchmark workflow on `main` with no commit, so it measures the commit you will
   release against the previous release:

   ```sh
   gh workflow run benchmark.yml --ref main
   ```

2. Wait for it to pass. A run that confirms a slowdown fails, and the release refuses it. A
   full run takes several hours; the macOS jobs take longest.
3. Pass its ID, the number at the end of the run's URL, as `benchmark_run_id`.

The `site` job downloads the run's `benchmark-report` artifact, which GitHub keeps for 90 days,
and imports it with `site/scripts/import-benchmarks.mjs`. It warns when the run measured another
commit than the one released; the page names the commit it measured. If `site` or
`deploy-site` fails, npm and the GitHub Release are already done: fix the cause and select
**Re-run failed jobs**.

To work on the page:

```sh
cd site
npm ci
node scripts/import-benchmarks.mjs --report <unzipped benchmark-report>   # optional
npm run dev
```

`src/data/benchmarks.json` in the repository holds the last imported results, so the page
builds without a report.

## Run the steps locally

The jobs call scripts that also run on a workstation. For example, to build and check a macOS
package:

```sh
scripts/release/stamp-version.sh 0.1.0
cargo build --release --locked -p npm-reflink-cli --target aarch64-apple-darwin
git checkout -- Cargo.toml Cargo.lock npm/npm-reflink/package.json
scripts/release/archive.sh aarch64-apple-darwin target/aarch64-apple-darwin/release/npm-reflink /tmp/rel/archives
scripts/release/assemble-npm.sh --version 0.1.0 --archives /tmp/rel/archives --out /tmp/rel/npm \
  --targets aarch64-apple-darwin
scripts/release/verify-package.sh --tarball /tmp/rel/npm/npm-reflink-0.1.0.tgz --version 0.1.0 \
  --archives /tmp/rel/archives
```

`verify-package.sh` uses a temporary HOME, npm cache, and npm config. It does not change your
`~/.npm-reflink`, shell profiles, or npm settings. Delete `/tmp/rel` when you are done.

## If a release fails

- **In `site` or `deploy-site`:** npm and the GitHub Release are unaffected. Fix the cause and
  select **Re-run failed jobs**.
- **Before `publish`:** nothing was published. Fix the cause, and dispatch the release again.
- **In `publish`, after `npm publish`:** select **Re-run failed jobs**. The publish step detects
  that npm already has this exact tarball and skips it. The tag and GitHub Release steps then
  run again. The tag step accepts a tag that already exists at the dispatched commit. The
  rerun first runs `resolve.sh --allow-published` again. If a newer stable version was released
  in the meantime, the rerun stops when this version is not on npm yet. When it is, the rerun
  finishes the tag and GitHub Release without marking the release latest.
- **If the GitHub Release exists but is incomplete:** delete it with `gh release delete v<version>`
  (keep the tag), then re-run the failed jobs.

npm versions are immutable. If a published version is broken, release a new patch version.
Do not unpublish it.
