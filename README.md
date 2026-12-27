# `minigit`

A 100% FOSS, offline Git implementation in Rust (edition 2021, `MIT OR Apache-2.0`), built from scratch and verified bidirectionally against real local `git` (`git fsck --full --strict`, `git verify-pack -v`, and `git gc --aggressive --prune=now`).

## Highlights & Invariants

- **Zero `git` shellouts in `src/`:** The real `git` binary is invoked exclusively inside `tests/` for interoperability verification.
- **Zero-panic binary parsers:** Strict bounds and checksum checking with typed `thiserror` errors across `src/objects/`, `src/index.rs`, `src/pack/`, and `src/diff/`.
- **Atomic writes:** Sibling temp-file + rename and exclusive `.lock` files (`create_new(true)`) for objects, `.git/index`, refs, and `.pack`/`.idx` files.
- **Exact Git binary formats:**
  - Loose object store (`blob`, `tree` with mode `40000` and virtual trailing-`/` sorting, `commit`, `tag`)
  - Binary `.git/index` v2 (`1..=8` NUL padding, optional extension skipping, trailing SHA-1 checksum, racy-git stat cache)
  - Hand-written Myers `O(ND)` diff over `&[&[u8]]` with 8,000-byte NUL binary detection and unified formatter
  - Packfile `.idx` v2 & `.pack` v2 reader/writer (`OFS_DELTA`, `REF_DELTA`, 64 KiB copy rule, depth guard = 64, 256-entry LRU base cache, IEEE CRC32 via `flate2::Crc`)

## CLI Commands

### Plumbing

- `minigit hash-object [-w] [-t <type>] <file>` (`-` for stdin)
- `minigit cat-file (-p | -t | -s) <rev>`
- `minigit ls-tree [-r] <rev>`
- `minigit write-tree`
- `minigit commit-tree <tree> [-p <parent>]... -m <msg>`
- `minigit verify-pack <idx_or_pack> [-v]`

### Porcelain

- `minigit init [--initial-branch <name>] [path]`
- `minigit add <paths>...`
- `minigit rm [--cached] <paths>...`
- `minigit status [--short]`
- `minigit commit [-m <msg>]` (`-m` optional when finalizing a merge with `.git/MERGE_MSG`)
- `minigit log [-n <count>] [--oneline] [--graph] [<rev>]`
- `minigit diff [--staged | --cached] [<revA> [<revB>]]`
- `minigit branch [-d | -D] [<name> [<start-point>]]`
- `minigit tag [-a] [-m <msg>] [<name> [<target>]]`
- `minigit checkout [-b <new>] [<target>]`
- `minigit merge <branch>`
- `minigit gc [--aggressive-delta] [--prune-refs]`

## Architecture

- `src/error.rs` — `MiniGitError` (`thiserror`) and `Result<T>`
- `src/repo.rs` — Repository discovery, `init`, Git INI config parser, identity/date resolution
- `src/objects/` — `oid`, `blob`, `tree`, `commit`, `tag`, and `store` (loose + transparent pack fallback)
- `src/index.rs` — Binary `.git/index` v2 codec, extension skip, `.lock` guard, stat cache
- `src/ignore.rs` — Root and nested `.gitignore` matcher (`globset` + `walkdir`)
- `src/refs.rs` — Symbolic/detached `HEAD`, loose refs, `packed-refs` fallback, atomic ref locks
- `src/revparse.rs` — `HEAD`, branches, tags with annotated peeling, `^`, `~N`, `>=4`-hex short SHAs
- `src/diff/` — Myers `O(ND)` shortest edit script and unified diff formatter
- `src/merge/` — Commit DAG LCA merge-base finder, line 3-way merge, conflict state (`MERGE_HEAD`/`MERGE_MSG`)
- `src/pack/` — `.idx` v2 reader, binary delta codec, `.pack` v2 reader with LRU cache, `.pack`/`.idx` v2 writer
- `src/cli/` — `clap` derive CLI (`plumbing.rs`, `porcelain.rs`)

## Building & Testing

On macOS with Homebrew `rustup`:

```sh
PATH="/opt/homebrew/opt/rustup/bin:$PATH" cargo build --release
PATH="/opt/homebrew/opt/rustup/bin:$PATH" cargo fmt --check
PATH="/opt/homebrew/opt/rustup/bin:$PATH" cargo clippy --all-targets -- -D warnings
PATH="/opt/homebrew/opt/rustup/bin:$PATH" cargo test
```

## Non-Goals (v1.0)

Network transport (`clone`/`fetch`/`push`/`pull`), submodules, rebase, cherry-pick, stash, hooks, and SHA-256 repositories.

## License

Dual-licensed under `MIT OR Apache-2.0`.
