# `AGENTS.md` — Always-On Rules for `minigit`

## 1. Autonomous Operating Mode

- Work autonomously end-to-end without pausing for questions, brainstorming interviews, or confirmations.
- Record minor unspecified design decisions concisely in [docs/decisions.md](./docs/decisions.md).

## 2. Zero `git` Shellouts in `src/`

- Never spawn `git` anywhere in `src/`.
- Invoking the real `git` binary is allowed ONLY inside `tests/` for bidirectional interoperability verification.

## 3. Zero-Panic Binary Parsers & Atomicity

- Never use `.unwrap()`, `.expect()`, or unchecked slice indexing on untrusted binary or file data in `src/objects/`, `src/index.rs`, `src/pack/`, or `src/diff/`. Return typed errors via `thiserror`.
- Use atomic temp-file + rename / `.lock` files (`create_new(true)`) for all object, index, ref, and pack/idx writes.

## 4. Git Format Invariants

- **Tree modes:** Directory mode MUST be `40000` (never `040000`). Allowed modes: `100644`, `100755`, `120000`, `40000`.
- **Tree sorting:** Sort entries byte-wise with a virtual trailing `/` (`0x2F`) on directory names so `foo-bar` sorts before `foo/`.
- **Index v2:** Write `1..=8` NUL padding bytes (`pad = 8 - ((62 + path_len) % 8)`), skip optional extension blocks until 20 bytes remain, and verify/write the trailing 20-byte SHA-1 checksum.
- **Diff:** Hand-written Myers `O(ND)` over `&[&[u8]]` with 8,000-byte NUL binary detection.
- **`OFS_DELTA`:** Big-endian varint `val = ((val + 1) << 7) | (next & 0x7F)`, subtracted from the delta entry offset.
- **Delta copy:** Decoded copy `size == 0` means `0x10000` (64 KiB). Reject opcode `cmd == 0`.

## 5. macOS Rustup Environment

- Prepend `/opt/homebrew/opt/rustup/bin` to `PATH` when invoking `cargo`, `rustc`, `clippy`, or `rustfmt`:
  ```sh
  PATH="/opt/homebrew/opt/rustup/bin:$PATH" cargo ...
  ```

## 6. Atomic Commit Gate

After completing **EVERY** sub-feature in [PROGRESS.md](./PROGRESS.md), run all steps in order:

1. `cargo fmt`
2. `cargo clippy --all-targets -- -D warnings`
3. `cargo test`
4. Verify `! grep -rn 'Command::new("git")' src/`
5. Mark the sub-feature `[x]` in `PROGRESS.md` with a 1-line summary
6. Run `git add -A && git commit -m "<conventional commit>"` (local commits ONLY — never push) and verify `git status` is clean.
