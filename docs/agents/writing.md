# Writing documentation

Start with what the reader needs to do. Show the command and its effect together. Put warnings before actions that can delete data. Link to the [install details](../install-details.md) or a [decision record](../adr/) for version-specific behavior and design tradeoffs.

## Check a change

```sh
cargo repo-lint docs
cargo repo-lint docs --advice docs/usage.md
```

The first command checks the README, glossary and Markdown under `docs/`. CI and `scripts/verify-pr.sh` run it on every verification that includes the lint gate. Pass files or directories to narrow the check. Generated benchmark archives outside `docs/` stay out of the default run.

The checker reads Markdown locally. It checks headings, paragraphs, lists, table cells and link labels. Code, link destinations, URLs and raw HTML blocks are outside its scope. Put literal flags and identifiers in backticks.

## What fails CI

The checker uses selected [Slop Sans phrase templates](https://github.com/context-dot-dev/slopsans/blob/main/source/phrases.txt) and project writing rules. It matches words and phrases without scoring authorship.

| Rules | What to change |
| --- | --- |
| `D001`, `D006`, `D009` | Prefer direct verbs. Change `utilize` to `use` and `in order to` to `to`. |
| `D002`, `D010` | Replace praise with an observable effect. Say which files a command writes. |
| `D003`–`D005` | Cut stock introductions, emphasis and conclusions. Start with the action or result. |
| `D007`, `D008` | Remove redundant words and formulaic contrasts. |
| `D011` | Use at most one exclamation mark. |

Edit the [phrase rules](../../crates/npm-reflink-lint/src/docs/rules.txt) to change a pattern or suggestion. Each line contains a rule ID, advice, ` | ` and a case-insensitive regular expression. The checker adds word boundaries, accepts flexible spacing and recognizes straight and curly apostrophes.

For a required verbatim quote, allow one rule on the next prose block. Other rules still apply.

```markdown
<!-- doc-lint-allow D002 -->

> The upstream release calls this a powerful tool.
```

## What to review

`--advice` adds suggestions without changing the exit code. Look for sentences over 30 words, paragraphs over 100 and sections over 300. The checker also flags repeated openings, heavy emphasis, repeated em dashes, indirect verbs and vague claims.

These counts are approximate. Keep a precise technical explanation together when splitting it would obscure a condition. Adjust length thresholds in the [checker](../../crates/npm-reflink-lint/src/docs/mod.rs). Run `cargo test -p npm-reflink-lint` after changing rules.
