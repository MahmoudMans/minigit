# Engineering Decisions

Concise log of pragmatic defaults for details not pinned in `SPEC.md`.

| ID | Topic | Decision |
| --- | --- | --- |
| D01 | Exit codes | `0` on success; `1` on operational/Git errors (including merge conflicts and dirty-tree checkout guards); `2` on CLI usage errors (via `clap`). |
| D02 | Identity & date resolution | Order: `GIT_AUTHOR_*` / `GIT_COMMITTER_*` env vars (including `GIT_AUTHOR_DATE` / `GIT_COMMITTER_DATE`) -> `.git/config` `[user]` -> `~/.gitconfig` `[user]` -> return error if name or email is missing. Accepted date formats: `<unix> <±HHMM>`, `@<unix> [±HHMM]`, ISO-8601/RFC3339; otherwise current UTC system clock. |
| D03 | Default timezone offset | Use `+0000` when falling back to the system clock (no external timezone crate). Preserve parsed `±HHMM` offsets verbatim. |
| D04 | Racy-git threshold | Re-hash a working tree file against the index OID whenever `file_mtime_sec >= index_mtime_sec` (same-second or newer) or any cached stat field differs. |
| D05 | Delta limits & caching | Maximum recursive delta chain depth is `64`. Pack reader LRU base-object cache capacity is `256` entries. |
| D06 | IEEE CRC32 | Reuse `flate2::Crc` for `.idx` v2 checksums instead of adding an extra CRC crate. |
| D07 | Crate layout | Expose library modules from `src/lib.rs` for unit and integration testing; keep `src/main.rs` as a thin CLI entrypoint. |
| D08 | File modes | Track only `100644` (regular), `100755` (executable), `120000` (symlink), and `40000` (tree directory — never `040000`). |
| D09 | Index v2 extensions | Skip unknown optional extensions whose 4-byte signature starts with an ASCII uppercase byte (`A`–`Z`); fail cleanly on unknown lowercase-initial required extensions or truncated length fields. |
| D10 | Abbreviated OIDs | Minimum prefix length is `4` lowercase hex characters. Search both loose objects and packfiles; fail cleanly on ambiguous prefixes. |
| D11 | Checkout dirty-tree guard | When `target_tree != current_tree`, refuse checkout before touching disk if any entry is unmerged, staged, or unstaged, or if any target path would overwrite an untracked file or collide with a file/dir. |
| D12 | Unified diff hunk ranges | Omit `,1` when hunk line count is `1` (`@@ -1 +1 @@`) and emit `0,0` when count is `0` (`@@ -0,0 +1,2 @@`), matching `git diff --no-ext-diff --no-color`. |
| D13 | `ls-tree` & `status --short` scope | `ls-tree` always prints full paths relative to the target tree (even when invoked from a subdirectory), and `status --short` lists individual untracked files (equivalent to `git status --porcelain -uall`). |
| D14 | Detached `HEAD` label | Without a reflog, `status` and `branch` display detached `HEAD` using `oid.short(7)` (`HEAD detached at <short7>`) rather than remembering the tag/revname used at checkout. |
| D15 | Loose object fsync | `ObjectStore::write_object` uses atomic temp-file + `flush` + `persist_noclobber` without per-object `sync_all()` (matching Git's default `core.fsyncObjectFiles = false`), while keeping `sync_all()` on `.git/index`, refs, and `.pack`/`.idx`. |
