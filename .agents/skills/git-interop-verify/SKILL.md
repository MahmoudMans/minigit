---
name: git-interop-verify
description: >-
  Workflow for verifying minigit bidirectionally against real local git in
  integration tests. Use when writing or running tests under tests/ that compare
  minigit repositories, objects, index files, diffs, or packfiles with git.
---

# Git Interoperability Verification Workflow

## 1. Strict Boundary Rule

- Spawn `git` **ONLY** inside `tests/`.
- Never invoke `git` from `src/` or build scripts.
- Verify this invariant before every commit:
  ```sh
  ! grep -rn 'Command::new("git")' src/
  ```

## 2. Deterministic Environment Variables

Isolate every test repo inside a `tempfile::TempDir` and pass deterministic identity, timestamps, and disabled global/system config to both `minigit` and `git`:

```rust
const ENV: &[(&str, &str)] = &[
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_AUTHOR_NAME", "Test Author"),
    ("GIT_AUTHOR_EMAIL", "author@example.com"),
    ("GIT_AUTHOR_DATE", "1700000000 +0000"),
    ("GIT_COMMITTER_NAME", "Test Committer"),
    ("GIT_COMMITTER_EMAIL", "committer@example.com"),
    ("GIT_COMMITTER_DATE", "1700000000 +0000"),
];
```

Always set `current_dir(repo_path)` and check exit status + capture stdout/stderr on failure for clear diagnostics.

## 3. Forward Verification (`minigit` -> `git`)

Run real `git` against a repository created and mutated by `minigit`:

1. `git fsck --full --strict` (must exit `0` with no errors or warnings)
2. `git status --porcelain` (matches expected clean/staged/unstaged/untracked state)
3. `git ls-files --stage` (verifies index v2 entries, modes, OIDs, and conflict stages)
4. `git log --format=%H%x20%P%x20%s` (verifies commit DAG, parents, messages, and ordering)
5. After `minigit gc` (with and without `--aggressive-delta`):
   `git verify-pack -v .git/objects/pack/pack-*.idx` followed by `git fsck --full --strict`

## 4. Reverse Verification (`git` -> `minigit`)

Run `minigit` against a repository created and aggressively repacked by real `git`:

1. Create commits, branches, annotated tags, binary files, nested directories, executable files, and merges using real `git`.
2. Run `git gc --aggressive --prune=now` so objects live inside delta-compressed `.pack`/`.idx` v2 files and refs live in `.git/packed-refs`.
3. Verify `minigit`:
   - `minigit verify-pack <idx_or_pack> -v` succeeds
   - `minigit cat-file -p/-t/-s` matches `git cat-file`
   - `minigit ls-tree -r` matches `git ls-tree -r`
   - `minigit log --oneline` matches `git log --oneline`
   - `minigit status --short` reports clean working tree
   - `minigit checkout <branch>` cleanly switches branches and updates working tree

## 5. Diff Equivalence

Compare `minigit diff` / `minigit diff --staged` / `minigit diff <revA> <revB>` against:

```sh
git diff --no-ext-diff --no-color ...
```

Check hunk headers (`@@ -old_start,old_count +new_start,new_count @@`), added/removed/context lines, binary file messages (`Binary files a/<p> and b/<p> differ`), and `\ No newline at end of file`.

## 6. Running Verification Locally

```sh
PATH="/opt/homebrew/opt/rustup/bin:$PATH" cargo test --test git_interop
```
