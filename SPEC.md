# `minigit` Technical Specification

## 1. Overview

- **Crate:** `minigit`
- **Rust edition:** `2021`
- **License:** `MIT OR Apache-2.0`
- **Runtime model:** 100% FOSS, completely offline, zero network access required.
- **Verification target:** Bidirectionally verified against real local `git` using `git fsck --full --strict`, `git verify-pack -v`, and `git gc --aggressive --prune=now`.

## 2. Dependencies

### `[dependencies]`

- `flate2 = "1"` (zlib compression/decompression and IEEE CRC32 via `flate2::Crc` — no extra CRC crate)
- `sha1 = "0.10"`
- `hex = "0.4"`
- `clap = { version = "4", features = ["derive"] }`
- `thiserror = "2"`
- `walkdir = "2"`
- `tempfile = "3"`
- `globset = "0.4"`

### `[dev-dependencies]`

- `assert_cmd = "2"`
- `predicates = "3"`

## 3. Hard Invariants & Non-Goals

### Hard Invariants

1. **Zero shelling out to `git` in `src/`:** The `git` binary may ONLY be spawned inside `tests/` for bidirectional interoperability verification.
2. **Zero-panic binary parsers:** Never use `.unwrap()`, `.expect()`, or unchecked slice indexing on untrusted binary or file input in `src/objects/`, `src/index.rs`, `src/pack/`, or `src/diff/`. Return structured `thiserror` errors instead.
3. **Atomic writes:** All writes to objects, `.git/index`, refs, and `.pack`/`.idx` files must use temp-file + rename or `.lock` files (`create_new(true)`).

### Non-Goals (v1.0)

- Network transport (clone/fetch/push/pull)
- Submodules
- Rebase
- Cherry-pick
- Stash
- Hooks
- SHA-256 repositories

## 4. Subsystems

### 4.1 Repository Discovery & `init`

- `minigit init [--initial-branch <name>]` (default initial branch: `main`) creates:
  - `.git/objects/info`
  - `.git/objects/pack`
  - `.git/refs/heads`
  - `.git/refs/tags`
  - `.git/HEAD` containing `ref: refs/heads/<branch>\n` (default `ref: refs/heads/main\n`)
  - Minimal `.git/config`:
    ```ini
    [core]
    	repositoryformatversion = 0
    	filemode = true
    	bare = false
    ```
- Upward `.git/` discovery walks parent directories from the current working directory until a `.git` directory is located.
- All repo-relative paths use forward slashes (`/`).

### 4.2 Loose Object Store (`src/objects/`)

- Framing: zlib-compressed `"{kind} {len}\0{raw}"`, addressed by SHA-1 OID (20 raw bytes / 40 lowercase hex chars).
- Storage path: `.git/objects/aa/bb...` (first 2 hex chars as directory, remaining 38 hex chars as filename).
- Atomic writes via temporary file in the target object directory followed by rename; skip rewrite if the destination object already exists.
- Object types:
  - **`blob`:** Raw file bytes.
  - **`tree`:** Concatenation of `"{octal_mode} {name}\0{20_byte_sha1}"` entries.
    - Allowed modes: `100644` (regular file), `100755` (executable), `120000` (symlink), `40000` (directory — **NEVER** `040000`).
    - Sorted byte-wise with a virtual trailing `/` (`0x2F`) appended to directory names during comparison, so `foo-bar` (`'-' = 0x2D`) sorts before `foo/` (`'/' = 0x2F`).
  - **`commit`:** Header lines `tree <oid>`, zero or more `parent <oid>`, `author <sig>`, `committer <sig>`, blank line, message.
    - Identity & timestamps resolved from `GIT_AUTHOR_NAME`, `GIT_AUTHOR_EMAIL`, `GIT_AUTHOR_DATE`, `GIT_COMMITTER_NAME`, `GIT_COMMITTER_EMAIL`, `GIT_COMMITTER_DATE`, falling back to `.git/config` and then `~/.gitconfig`.
  - **`tag`:** Header lines `object <oid>`, `type <kind>`, `tag <name>`, `tagger <sig>`, blank line, message.

### 4.3 Binary `.git/index` v2 (`src/index.rs`)

- **Header (12 bytes, big-endian):** magic `b"DIRC"`, version `2` (`u32`), `entry_count` (`u32`).
- **Entries:** Sorted by `(path_bytes ASC, stage ASC)`:
  - 10 × big-endian `u32`: `ctime_sec`, `ctime_nsec`, `mtime_sec`, `mtime_nsec`, `dev`, `ino`, `mode`, `uid`, `gid`, `file_size`
  - `sha1`: `[u8; 20]`
  - `flags`: big-endian `u16`:
    - Bit 15: `assume-valid`
    - Bit 14: `extended` (must be `0` for v2)
    - Bits 13..12: `stage` (`0` normal; `1` base, `2` ours, `3` theirs during merge conflicts)
    - Bits 11..0: `min(path.len(), 0x0FFF)`
  - `path_bytes`: raw repo-relative path bytes (no NUL)
  - Padding: `1..=8` NUL bytes to align the total entry length to a multiple of 8 bytes (`pad = 8 - ((62 + path_len) % 8)` — always at least 1 NUL byte even when `62 + path_len` is already a multiple of 8).
- **Extensions:** Gracefully skip optional extension blocks (`TREE`, `REUC`, `UNTR`, `FSMN`, `EOIE`, and any other uppercase-initial extension) by reading 4-byte signature + big-endian `u32` length until exactly 20 bytes remain.
- **Checksum:** Trailing 20-byte SHA-1 over all preceding bytes; verify on read, compute on write.
- **Atomicity & locking:** Write via `.git/index.lock` created with `create_new(true)` (fail cleanly if already locked), fsync/flush, and rename over `.git/index`.
- **Stat cache & racy-git:** Skip re-hashing unchanged files when stat fields match; fall back to re-hashing blob content on same-second (racy-git) timestamps.

### 4.4 Working Tree Status & `.gitignore` (`src/ignore.rs`)

- 3-way comparison:
  - `HEAD` vs Index (staged changes)
  - Index vs Working Tree (unstaged changes)
  - Untracked files minus `.gitignore`
  - Index entries with `stage != 0` (unmerged conflicts)
- `.gitignore` support:
  - Root and nested `.gitignore` files
  - `#` comments and blank lines
  - `!` negation patterns
  - Trailing `/` directory-only matching
  - Leading `/` anchored matching
  - `*`, `?`, `**` globbing via `globset`
  - Always ignore `.git/`

### 4.5 Hand-Written Myers `O(ND)` Diff (`src/diff/`)

- **`src/diff/myers.rs`:** Operates over `&[&[u8]]` with common prefix/suffix fast paths and `V`-array snapshot backtracking.
- **Binary detection:** Scan for NUL (`0x00`) in the first 8,000 bytes; if present, emit `Binary files a/<p> and b/<p> differ`.
- **`src/diff/unified.rs`:**
  - Headers: `diff --git a/<p> b/<p>`, `index <old>..<new> [mode]`, `--- a/<p>` (or `/dev/null`), `+++ b/<p>` (or `/dev/null`)
  - Context grouping: `context = 3` (merge hunks separated by `<= 2 * context` unchanged lines)
  - Hunk headers: exact `@@ -old_start,old_count +new_start,new_count @@` (using `0` when count is `0`)
  - Missing trailing newline marker: `\ No newline at end of file`
- **CLI forms:** `diff`, `diff --staged`, `diff <revA> <revB>`.

### 4.6 Refs, DAG, Branches, Tags & Checkout

- **`src/refs.rs`:** Symbolic and detached `HEAD`, loose refs, `.git/packed-refs` fallback with loose override and `#`/`^` line skipping, atomic `<ref>.lock` updates.
- **`src/revparse.rs`:** Resolve `HEAD`, branches, tags (with annotated tag peeling), `^`, `~N`, full 40-hex OIDs, and unique `>= 4`-hex prefixes across both loose objects and packfiles.
- **`log`:** Max-heap traversal ordered by committer timestamp; supports `-n`, `--oneline`, `--graph`, `<rev>`.
- **`branch`:** List, create, delete (`-d` safe merged check / `-D` force).
- **`tag`:** List, lightweight tags, annotated tags (`-a -m`).
- **`checkout [-b <new>] <target>`:** Strict pre-flight dirty-tree and untracked-overwrite guard before modifying disk; preserves `0o755` executable mode, removes tracked files absent in target, prunes empty directories, rewrites index, updates `HEAD`.

### 4.7 3-Way Merge (`src/merge/`)

- **`src/merge/lca.rs`:** Commit DAG lowest common ancestor (merge-base) via ancestor coloring / bidirectional BFS.
- **`src/merge/three_way.rs`:** Myers-based line-level 3-way merge emitting standard conflict markers:
  ```text
  <<<<<<< HEAD
  ...
  =======
  ...
  >>>>>>> <branch>
  ```
- **Merge cases:** Up-to-date, fast-forward, clean 3-way auto-merge, content conflicts, modify/delete and add/add conflicts.
- **Conflict state:** Record index stages `1` (base), `2` (ours), `3` (theirs); write `.git/MERGE_HEAD` and `.git/MERGE_MSG`.
- **Resolution flow:** `minigit add <path>` clears stages `1..3` to stage `0`; `minigit commit` auto-attaches `MERGE_HEAD` as the second parent and deletes `.git/MERGE_HEAD` and `.git/MERGE_MSG`.

### 4.8 Packfiles (`src/pack/`)

- **`.idx` v2:**
  - Magic `0xFF 0x74 0x4F 0x63` (`\xfftOc`), version `2` (big-endian `u32`)
  - 256-entry big-endian `u32` fanout table
  - Sorted 20-byte SHA-1 table supporting binary search and prefix lookup
  - 4-byte IEEE CRC32 table (`flate2::Crc`)
  - 4-byte offset table; MSB `0x8000_0000` indexes into the 8-byte extended offset table
  - Trailing 20-byte pack SHA-1 and 20-byte idx SHA-1
- **`.pack` v2:**
  - Header: `b"PACK"`, version `2` (`u32`), object count (`u32`)
  - Entry header: variable-length byte encoding with 3-bit object type and size
  - Base object types: `1` (commit), `2` (tree), `3` (blob), `4` (tag)
  - `6` = `OFS_DELTA`: big-endian varint `val = ((val + 1) << 7) | (next & 0x7F)` subtracted from `entry_offset`
  - `7` = `REF_DELTA`: 20-byte base object SHA-1
  - Exact zlib stream consumption (track bytes consumed accurately for subsequent entries)
  - Trailing 20-byte pack SHA-1 checksum
- **Binary delta reconstructor (`src/pack/delta.rs`):**
  - Little-endian 7-bit varints for source length and target length
  - Copy opcode (`cmd & 0x80 != 0`): decode optional offset/size bytes; if decoded `size == 0`, treat as `0x10000` (64 KiB)
  - Insert opcode (`0 < cmd < 0x80`): copy next `cmd` literal bytes
  - Reject `cmd == 0` as malformed
  - Guard against excessive recursion depth (limit = 64) and cache base objects in an LRU cache
- **Integration & writing:**
  - Transparent `ObjectStore` fallback and prefix search across loose objects and packs
  - `src/pack/writer.rs` + `minigit gc [--aggressive-delta] [--prune-refs]`: reachability walk from all refs, atomic `.pack` + `.idx` v2 write, optional `OFS_DELTA` encoding, prune packed loose objects
  - `verify-pack <idx|pack> [-v]`

## 5. CLI Reference

### Plumbing

- `minigit hash-object [-w] [-t <type>] <file>`
- `minigit cat-file (-p | -t | -s) <rev>`
- `minigit ls-tree [-r] <rev>`
- `minigit write-tree`
- `minigit commit-tree <tree> [-p <parent>]... -m <msg>`
- `minigit verify-pack <path> [-v]`

### Porcelain

- `minigit init [--initial-branch <name>]`
- `minigit add <paths>...`
- `minigit rm [--cached] <paths>...`
- `minigit status [--short]`
- `minigit commit -m <msg>`
- `minigit log [-n <count>] [--oneline] [--graph] [<rev>]`
- `minigit diff [--staged] [<revA> <revB>]`
- `minigit branch [-d | -D] [<name>]`
- `minigit tag [-a -m <msg>] [<name>]`
- `minigit checkout [-b <new>] <target>`
- `minigit merge <branch>`
- `minigit gc [--aggressive-delta] [--prune-refs]`

## 6. Test Suite

- `tests/tree_sorting.rs` — Virtual trailing-`/` tree sorting and octal mode invariants.
- `tests/myers_diff.rs` — Myers `O(ND)` diff edge cases, binary detection, context grouping, and trailing newline handling.
- `tests/pack_delta.rs` — Binary delta reconstruction, 64 KiB copy rule, `cmd == 0` rejection, depth guard, and `OFS_DELTA` varints.
- `tests/git_interop.rs` — Forward (`minigit -> git`), reverse (`git gc --aggressive --prune=now -> minigit`), and diff equivalence against real local `git`.
