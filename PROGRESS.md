# `minigit` Progress Tracker

## M1 — Repo Discovery & Loose Object Store

- [x] `M1.1` `feat(repo): add error types, .git discovery, init, and git identity/date resolution` — Added `MiniGitError`, `Repository::{init,discover,rel_path}`, Git INI config parser, and identity/date resolution with `git fsck` test.
- [x] `M1.2` `feat(objects): implement Oid, blob, commit, tag, and atomic loose object store` — Added `Oid`, `ObjectKind`, `RawObject`, `Blob`, `Commit`, `Tag`, and atomic `ObjectStore` with real-`git` interop test.
- [x] `M1.3` `feat(tree): implement binary tree codec with virtual trailing-slash sorting and tests` — Added `TreeMode`, `TreeEntry`, `Tree`, `cmp_tree_entries` (strict weak order with virtual `/`), recursive tree builder/flattener, and `tests/tree_sorting.rs`.
- [x] `M1.4` `feat(plumbing): add hash-object, cat-file, ls-tree, write-tree, and commit-tree CLI` — Added `clap` CLI and plumbing commands (`hash-object`, `cat-file`, `ls-tree`, `write-tree`, `commit-tree`) verified against real `git`.

## M2 — Binary Index v2, Ignore, Staging & Status

- [x] `M2.1` `feat(index): implement binary index v2 codec, 1..=8 NUL padding, extension skip, and lockfile` — Added zero-panic `Index`/`IndexEntry`/`IndexLock`, extension skipping, racy-git check, `write-tree` upgrade, and `tests/index_interop.rs`.
- [x] `M2.2` `feat(ignore): implement root and nested .gitignore matcher` — Added `GitIgnore` (`globset`, negation, dir-only, anchored, always ignore `.git/`) and `walk_worktree_files` with `git status` interop test.
- [x] `M2.3` `feat(porcelain): implement add, rm, commit, and status with git interop tests` — Added `add`, `rm [--cached]`, `commit -m`, `status [--short]` (with racy-git `file_mtime_sec` stat cache) and `tests/porcelain_stage.rs`.

## M3 — Refs, Revparse, Log, Branch, Tag & Checkout

- [x] `M3.1` `feat(refs): implement HEAD, loose refs, packed-refs fallback, and atomic ref locks` — Added `RefStore` (symbolic/detached `HEAD`, loose override over `packed-refs`, `<ref>.lock`, `pack_refs` with peeled tags) and `tests/refs_interop.rs`.
- [x] `M3.2` `feat(revparse): implement HEAD~N, ^, tag peeling, and abbreviated SHA-1 resolver` — Added `revparse`, `peel_to_commit`/`peel_to_tree`, wired `cat-file`/`ls-tree`, and added `tests/revparse_interop.rs`.
- [x] `M3.3` `feat(history): implement log (--oneline, --graph), branch (-d/-D), and tag (-a)` — Added max-heap `log` (`-n`, `--oneline`, `--graph`), `branch` (`-d`/`-D` w/ ancestor check), `tag` (`-a -m`), and `tests/history_interop.rs`.
- [x] `M3.4` `feat(checkout): implement safe checkout with dirty-tree guard and empty dir pruning` — Added `checkout_tree_safely` and `checkout [-b <new>] <target>` (dirty/untracked guards, `0o755`/symlink preservation, empty dir pruning) + `tests/checkout_interop.rs`.

## M4 — Myers Diff Engine & Unified Formatter

- [x] `M4.1` `feat(diff): implement Myers O(ND) shortest edit script over byte slices with fast paths` — Added zero-panic `myers_ses`/`diff_lines`/`split_lines_keep_newline` with prefix/suffix fast paths and 80-case DP fuzz test.
- [x] `M4.2` `feat(diff): implement unified formatter, binary check, diff CLI, and tests/myers_diff.rs` — Added unified formatter (8,000-byte binary check, context=3, `\ No newline`), `diff [--staged] [<revA> <revB>]`, and `tests/myers_diff.rs` verified against `git diff`.

## M5 — 3-Way Merge Engine & Conflict Resolution

- [x] `M5.1` `feat(merge): implement commit DAG LCA merge-base finder` — Added ancestor-coloring `find_merge_bases`/`find_merge_base` and shared `is_ancestor` with linear/fork/diamond/crisscross/disjoint unit tests.
- [x] `M5.2` `feat(merge): implement line-level 3-way merge and standard Git conflict markers` — Added Myers-based `merge_bytes` with `<<<<<<< HEAD`/`=======`/`>>>>>>>` markers, convergent edit auto-resolution, binary and trailing-newline handling.
- [x] `M5.3` `feat(merge): implement merge command, index stages 1-3, and MERGE_HEAD commit flow` — Added `merge <branch>` (up-to-date, FF, clean 3-way, content/add-add/modify-delete conflicts, stages 1–3, `MERGE_HEAD`/`MERGE_MSG`), `commit` merge flow, and `tests/merge_interop.rs`.

## M6 — Packfile Reader & Delta Reconstruction

- [x] `M6.1` `feat(pack): implement .idx v2 reader with fanout search, prefix lookup, and 64-bit offsets` — Added zero-panic `PackIndex` (`\xfftOc`, v2, monotonic fanout, binary search, prefix scan, 64-bit extended offsets, dual SHA-1 verification).
- [x] `M6.2` `feat(pack): implement binary delta reconstructor with 64 KiB copy rule and tests/pack_delta.rs` — Added zero-panic `apply_delta` (`size == 0 => 0x10000`, rejects `cmd == 0`), `OFS_DELTA` varint codec, and `tests/pack_delta.rs`.
- [x] `M6.3` `feat(pack): implement .pack v2 reader with OFS_DELTA/REF_DELTA chains and LRU cache` — Added zero-panic `PackFile` (exact zlib consumption, `OFS_DELTA`/`REF_DELTA`, depth limit 64, 256-entry LRU cache, CRC32 check) and `tests/pack_reader_interop.rs`.
- [x] `M6.4` `feat(pack): wire packfiles into ObjectStore, add verify-pack, and verify git gc --aggressive` — Added `PackSet`, lazy packfile fallback & prefix search in `ObjectStore`, `verify-pack <path> [-v]`, and full `git gc --aggressive --prune=now` reverse-interop CLI checks.

## M7 — Packfile Writer (gc), Full Interop Suite & Polish

- [x] `M7.1` `feat(pack): implement .pack/.idx v2 writer with CRC32 and optional OFS_DELTA encoder` — Added `create_delta`, atomic `PackWriter` (`OFS_DELTA` window + round-trip safety + `flate2::Crc`), and `tests/pack_writer_interop.rs` passing `git verify-pack -v` and `git fsck --full --strict`.
- [x] `M7.2` `feat(gc): implement minigit gc with reachability walk and loose object/ref pruning` — Added `gc [--aggressive-delta] [--prune-refs]` (reachability walk, atomic pack write, loose/pack pruning, `packed-refs`) and `tests/gc_interop.rs` passing strict real-`git` checks.
- [x] `M7.3` `test(interop): implement full bidirectional tests/git_interop.rs and README.md polish` — Added full forward, reverse (`git gc --aggressive --prune=now`), and diff-equivalence suite in `tests/git_interop.rs` plus `README.md`.
