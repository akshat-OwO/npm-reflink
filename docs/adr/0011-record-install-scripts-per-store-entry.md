# Record install scripts per Store Entry

npm writes `hasInstallScript` into the Hidden Lockfile of an `install-strategy=linked` tree from each package's unpacked `package.json`, not from `package-lock.json`. A linked Fast-Path Install has to match that, so it used to open and parse `package.json` in every Store Entry the lockfile didn't flag: about 2,100 files for Gutenberg on every install. A Store Entry never changes after Ingestion, so npm-reflink records the answer once per entry in `<store>/v2/install-scripts` and reads it back ([#175](https://github.com/akshat-OwO/npm-reflink/issues/175)).

## Decisions

- **Key.** The entry's own SHA-512. The answer depends only on the entry's bytes, so a record can't disagree with `package.json`.
- **Format.** One line per entry, its SHA-512 in hex followed by `Y` or `N`. The reader takes only whole lines of that shape. A torn tail or zero-filled bytes from a crash count as missing, so damage costs a re-read, never a wrong answer.
- **Writes append to the live file.** This is an exception to writing into a sibling temporary path and renaming it into the store. That rule protects Store Entries, which Materialization reads as whole trees. The record is a cache that can always be rebuilt. Each install appends its new answers with one `O_APPEND` write that starts with a newline, so concurrent installs never overwrite each other, and a torn tail from a crash ends at the next batch's newline. A reader stops at the length it checked first. `gc`, which runs with no install holding the Store Lock, rewrites the file through a temporary and a rename, keeping only entries still in the store.
- **Lazy fill.** The first linked Fast-Path Install that needs an entry reads its `package.json` and appends the answer. Ingestion doesn't record it: doing that would add a manifest read to cold installs on every ingest path.
- **Bounded cost.** An install reads the record only while it holds at most 64 lines per package the install needs, and it matches raw hex against the packages it needs without decoding other lines. Past that limit it reads each `package.json`, as before, and appends nothing. A small project on a large shared store is never slower than without the record.
- **Symlinks.** The record is opened without following symlinks, and `gc` creates its temporary exclusively.

## Considered options

- **A file inside each Store Entry.** Rejected: Materialization would copy it into `node_modules`, which breaks parity with npm.
- **A file per Store Entry beside it, or an extended attribute.** Rejected: one file system call per package is what the record removes. On APFS the opens were most of the cost.
- **Encode the answer in the entry directory's mode bits.** Rejected: APFS clones copy the root directory's mode into `node_modules`.
- **Snapshots published by temporary and rename on every install.** Rejected: concurrent installs would drop each other's answers unless they coordinated through a lock, and each install would rewrite the whole file.
