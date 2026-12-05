# Pull requests, review and merging

## Public text

The repository is public. Issues, PR descriptions, commit messages and review replies must not name the user's private projects, internal packages, paths or numbers taken from them. Reproduce the case with a public fixture (`scripts/e2e/fixtures/`, the `bench.sh` repos) and describe it in those terms.

## Pushes and Pullfrog

Pullfrog, the review bot, reviews every push. Collect every fix for a review round, run the Rust gate, and push once.

- The required checks are `ci-ok` and `pullfrog-approval`. `pullfrog-approval` stays red while any review thread is open, so reply to each thread and resolve it. A later run can turn the check red again with a new thread.
- To ask for a fresh review, comment `@pullfrog review` on the PR.
- When a second finding hits the same class of bug, fix the whole class with one exact mechanism, such as an identity check against the source of truth, instead of adding another heuristic. Patching each reported case on its own leaves the next case open.
- Push back in the thread, with the reason, on findings about dev-only tooling or states the product doesn't support.

## Merging

Squash-merge only. The repository's squash setting appends every branch commit to the message body, so set the message explicitly:

```bash
gh pr merge <n> --squash --subject "<PR title> (#<n>)" --body ""
```

Then check the result with `git log -1 --format=%B origin/main`.
