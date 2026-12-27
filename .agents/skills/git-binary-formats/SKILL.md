---
name: git-binary-formats
description: >-
  Reference for exact Git binary formats implemented by minigit: loose objects,
  trees, index v2, packfile .idx v2, .pack v2, OFS_DELTA/REF_DELTA varints, and
  binary delta opcodes. Use when implementing or debugging src/objects/,
  src/index.rs, src/pack/, or diagnosing git fsck and verify-pack failures.
---

# Git Binary Formats Reference

All multi-byte integers in Git binary formats are **big-endian** unless explicitly marked little-endian (delta source/target sizes and copy operand bytes).

## 1. Loose Objects (`src/objects/`)

- Uncompressed payload: `"{kind} {decimal_len}\0{raw_bytes}"`
  - `kind`: `blob`, `tree`, `commit`, or `tag`
- Object ID (OID): SHA-1 of the uncompressed payload (20 raw bytes / 40 lowercase hex chars).
- On-disk path: `.git/objects/<oid[0..2]>/<oid[2..40]>`, zlib-compressed.
- Write atomically via temp file in the shard directory + rename; skip rewrite if destination exists.

## 2. Tree Entries

- Each entry: `"{octal_mode} {name}\0{20_byte_sha1}"`
- Allowed octal modes (no leading zero on dirs):
  - `100644` — regular file
  - `100755` — executable file
  - `120000` — symbolic link
  - `40000` — subdirectory (**NEVER** `040000`)
- Sort order: byte-wise compare entry names with a virtual trailing `/` (`0x2F`) appended to directory entries (mode `40000`). Example: `foo-bar` (`0x2D`) sorts before `foo/` (`0x2F`), which sorts before `foo0` (`0x30`).

## 3. Binary `.git/index` v2 (`src/index.rs`)

### Header (12 bytes)

| Offset | Size | Field |
| --- | --- | --- |
| `0` | 4 | Signature `b"DIRC"` |
| `4` | 4 | Version `2` (`u32` BE) |
| `8` | 4 | Entry count (`u32` BE) |

### Entry Layout (sorted by `(path_bytes ASC, stage ASC)`)

| Offset | Size | Field |
| --- | --- | --- |
| `0` | 40 | Ten `u32` BE fields: `ctime_sec`, `ctime_nsec`, `mtime_sec`, `mtime_nsec`, `dev`, `ino`, `mode`, `uid`, `gid`, `file_size` |
| `40` | 20 | `sha1` (`[u8; 20]`) |
| `60` | 2 | `flags` (`u16` BE) |
| `62` | `path_len` | `path_bytes` (repo-relative, `/` separators, no NUL) |
| `62 + path_len` | `pad` | `1..=8` NUL bytes |

- `flags` bitmask:
  - Bit `15` (`0x8000`): `assume-valid`
  - Bit `14` (`0x4000`): `extended` (must be `0` in v2)
  - Bits `13..12` (`0x3000`): `stage` (`0` normal, `1` base, `2` ours, `3` theirs)
  - Bits `11..0` (`0x0FFF`): `min(path_bytes.len(), 0x0FFF)`
- Padding formula: `pad = 8 - ((62 + path_len) % 8)` (yields `1..=8`; always at least 1 NUL byte even when `62 + path_len` is divisible by 8).

### Extensions & Trailer

- After `entry_count` entries, loop while remaining bytes `> 20`:
  - Read 4-byte signature + `u32` BE `ext_len`.
  - Optional extensions (`TREE`, `REUC`, `UNTR`, `FSMN`, `EOIE`, or any uppercase-initial signature) are skipped by advancing `ext_len` bytes (checked arithmetic).
  - Return error on truncation or unknown lowercase-initial required extension.
- Final 20 bytes: SHA-1 checksum over `data[..len - 20]`.

## 4. Pack Index `.idx` v2 (`src/pack/`)

| Section | Size | Description |
| --- | --- | --- |
| Magic | 4 | `0xFF 0x74 0x4F 0x63` (`\xfftOc`) |
| Version | 4 | `2` (`u32` BE) |
| Fanout | `256 * 4` | Cumulative object counts indexed by first OID byte (`fanout[255] == N`) |
| OIDs | `N * 20` | Sorted 20-byte SHA-1 hashes (supports binary search and prefix lookup) |
| CRC32 | `N * 4` | Big-endian IEEE CRC32 per packed entry (compute with `flate2::Crc`) |
| Offsets (32-bit) | `N * 4` | Big-endian `u32`; if MSB (`0x8000_0000`) is set, lower 31 bits index into 64-bit table |
| Offsets (64-bit) | `M * 8` | Optional big-endian `u64` extended offsets |
| Pack SHA-1 | 20 | SHA-1 of corresponding `.pack` file (equals the `.pack` trailing 20-byte SHA-1) |
| Idx SHA-1 | 20 | SHA-1 of all preceding bytes in `.idx` |

## 5. Packfile `.pack` v2 (`src/pack/`)

### Header (12 bytes) & Trailer (20 bytes)

- Header: `b"PACK"`, version `2` (`u32` BE), object count (`u32` BE).
- Trailer: 20-byte SHA-1 over all preceding `.pack` bytes.

### Entry Header Varint

- First byte `b`:
  - `obj_type = (b >> 4) & 0x07`
  - `size = (b & 0x0F) as u64`
  - `shift = 4`
- While `(b & 0x80) != 0`:
  - Read next byte `b`
  - `size |= ((b & 0x7F) as u64) << shift`
  - `shift += 7` (guard against shift overflow)

Object type codes:

- `1`: `commit`
- `2`: `tree`
- `3`: `blob`
- `4`: `tag`
- `6`: `OFS_DELTA`
- `7`: `REF_DELTA`

### Delta Headers

- **`OFS_DELTA` (type `6`):**
  ```rust
  let mut val = u64::from(b & 0x7F);
  while (b & 0x80) != 0 {
      b = read_byte()?;
      val = ((val + 1) << 7) | u64::from(b & 0x7F); // checked arithmetic
  }
  let base_offset = entry_offset.checked_sub(val)?;
  ```
- **`REF_DELTA` (type `7`):** 20-byte base object SHA-1 immediately following the entry varint.
- Decompress zlib payload using a bounded decoder (`flate2::bufread::ZlibDecoder`) so `total_in()` gives the exact end of the compressed stream.

## 6. Binary Delta Format (`src/pack/delta.rs`)

1. **Source size:** LE 7-bit varint (`size |= (b & 0x7F) << shift`, `shift += 7`).
2. **Target size:** LE 7-bit varint.
3. **Instruction stream** (until EOF):
   - **`cmd == 0`:** Reserved/invalid — return an error immediately.
   - **Copy (`cmd & 0x80 != 0`):**
     - Bits `0..=3` indicate present LE `offset` bytes (`0x01`, `0x02`, `0x04`, `0x08` -> shifts `0`, `8`, `16`, `24`).
     - Bits `4..=6` indicate present LE `size` bytes (`0x10`, `0x20`, `0x40` -> shifts `0`, `8`, `16`).
     - If decoded `size == 0`, set `size = 0x10000` (64 KiB).
     - Validate `offset + size <= source.len()` (checked arithmetic) before copying.
   - **Insert (`0 < cmd < 0x80`):** Copy next `cmd` literal bytes into target.
4. Verify `target.len() == expected_target_size` and `source.len() == expected_source_size`.

## 7. Diagnostic Commands (for `tests/` and manual debugging)

- `git fsck --full --strict` — Validates object hashes, tree sorting/modes, connectivity, and refs.
- `git verify-pack -v .git/objects/pack/pack-<hash>.idx` — Verifies pack/idx checksums, offsets, and delta chain depths.
- `git ls-files --debug` — Prints index entry stat fields, flags, stage, and SHA-1.
- `git cat-file -p <oid>` — Inspects parsed object content as real `git` sees it.
