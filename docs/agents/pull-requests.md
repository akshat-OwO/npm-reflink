# Pull requests, review and merging

## Public text

The repository is public. Issues, PR descriptions, commit messages and review replies must not name the user's private projects, internal packages, paths or numbers taken from them. Reproduce the case with a public fixture (`scripts/e2e/fixtures/`, the `bench.sh` repos) and describe it in those terms.

## Pushes and Pullfrog

Before opening or updating a PR, run `scripts/verify-pr.sh` (use `--full` or `--npm 10,11,latest` when touching the hook, Script Policy, eligibility, cache keys, config handling, or tests that drive npm; see [testing.md](testing.md#local-pr-verification)).

Pullfrog, the review bot, reviews every push. Collect every fix for a review round, run `scripts/verify-pr.sh`, and push once to minimize extra CI and GitHub macOS runner runs.

- The required checks are `ci-ok` and `pullfrog-approval`. `pullfrog-approval` stays red while any blocking review thread is open, and a later run can turn it red again with a new thread.
- **Resolve non-blocking Pullfrog findings too:** Pullfrog can approve (`pullfrog-approval` green) while still posting non-blocking comments or review suggestions. Inspect every Pullfrog comment and review thread, fix valid non-blocking findings as well as blocking ones (batching them into one push), and reply to and resolve each thread before merging.
- To ask for a fresh review, comment `@pullfrog review` on the PR.
- When a second finding hits the same class of bug, fix the whole class with one exact mechanism, such as an identity check against the source of truth, instead of adding another heuristic. Patching each reported case on its own leaves the next case open.
- Push back in the thread, with the reason, on findings that are genuinely wrong, inapplicable, or about dev-only tooling or states the product doesn't support.

## Merging

Squash-merge only. The repository's squash setting appends every branch commit to the message body, so set the message explicitly:

```bash
gh pr merge <n> --squash --subject "<PR title> (#<n>)" --body ""
```

Then check the result with `git log -1 --format=%B origin/main`.
