use crate::error::{MiniGitError, Result};
use crate::objects::Oid;
use std::fs;
use std::path::Path;

pub const IDX_MAGIC: &[u8; 4] = b"\xfftOc";
pub const IDX_VERSION: u32 = 2;
const FANOUT_ENTRIES: usize = 256;
const FANOUT_BYTES: usize = FANOUT_ENTRIES * 4;
const HEADER_LEN: usize = 8 + FANOUT_BYTES; // 1032
const TRAILER_LEN: usize = 40; // pack SHA-1 (20) + idx SHA-1 (20)
const OFFSET_64_FLAG: u32 = 0x8000_0000;

/// Single entry parsed from a packfile `.idx` v2 table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdxEntry {
    pub oid: Oid,
    pub crc32: u32,
    pub offset: u64,
}

/// Zero-panic reader for Git packfile index `.idx` v2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackIndex {
    fanout: [u32; 256],
    entries: Vec<IdxEntry>,
    pack_sha1: Oid,
}

impl PackIndex {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = fs::read(path)?;
        Self::parse(&bytes)
    }

    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < HEADER_LEN + TRAILER_LEN {
            return Err(MiniGitError::CorruptPackIndex("idx file too short".into()));
        }

        // Verify trailing 20-byte idx SHA-1 checksum over all preceding bytes.
        let idx_body_end = data
            .len()
            .checked_sub(20)
            .ok_or_else(|| MiniGitError::CorruptPackIndex("idx length underflow".into()))?;
        let idx_body = data
            .get(..idx_body_end)
            .ok_or_else(|| MiniGitError::CorruptPackIndex("truncated idx body".into()))?;
        let stored_idx_sha = Oid::try_from_slice(
            data.get(idx_body_end..)
                .ok_or_else(|| MiniGitError::CorruptPackIndex("missing idx trailer".into()))?,
        )
        .map_err(|_| MiniGitError::CorruptPackIndex("invalid idx trailer length".into()))?;
        let computed_idx_sha = Oid::hash_bytes(idx_body);
        if computed_idx_sha != stored_idx_sha {
            return Err(MiniGitError::CorruptPackIndex(format!(
                "idx SHA-1 mismatch (stored {}, computed {})",
                stored_idx_sha.to_hex(),
                computed_idx_sha.to_hex()
            )));
        }

        let magic = data
            .get(0..4)
            .ok_or_else(|| MiniGitError::CorruptPackIndex("truncated magic".into()))?;
        if magic != IDX_MAGIC {
            return Err(MiniGitError::CorruptPackIndex(
                "invalid idx magic (expected \\xfftOc)".into(),
            ));
        }
        let version = read_be_u32(data, 4)?;
        if version != IDX_VERSION {
            return Err(MiniGitError::CorruptPackIndex(format!(
                "unsupported idx version {version} (expected 2)"
            )));
        }

        let mut fanout = [0u32; 256];
        let mut prev = 0u32;
        for (i, slot) in fanout.iter_mut().enumerate() {
            let val = read_be_u32(data, 8 + i * 4)?;
            if val < prev {
                return Err(MiniGitError::CorruptPackIndex(
                    "non-monotonic fanout table".into(),
                ));
            }
            *slot = val;
            prev = val;
        }
        let count = prev as usize;

        let oids_start = HEADER_LEN;
        let oids_len = count
            .checked_mul(20)
            .ok_or_else(|| MiniGitError::CorruptPackIndex("OID table overflow".into()))?;
        let crcs_start = oids_start
            .checked_add(oids_len)
            .ok_or_else(|| MiniGitError::CorruptPackIndex("CRC table offset overflow".into()))?;
        let crcs_len = count
            .checked_mul(4)
            .ok_or_else(|| MiniGitError::CorruptPackIndex("CRC table overflow".into()))?;
        let offs32_start = crcs_start
            .checked_add(crcs_len)
            .ok_or_else(|| MiniGitError::CorruptPackIndex("offset table offset overflow".into()))?;
        let offs32_len = count
            .checked_mul(4)
            .ok_or_else(|| MiniGitError::CorruptPackIndex("offset table overflow".into()))?;
        let offs64_start = offs32_start
            .checked_add(offs32_len)
            .ok_or_else(|| MiniGitError::CorruptPackIndex("64-bit offset table overflow".into()))?;
        let pack_sha_start = data
            .len()
            .checked_sub(TRAILER_LEN)
            .ok_or_else(|| MiniGitError::CorruptPackIndex("trailer offset underflow".into()))?;

        if offs64_start > pack_sha_start {
            return Err(MiniGitError::CorruptPackIndex(
                "idx tables extend into trailer".into(),
            ));
        }
        let offs64_bytes = pack_sha_start - offs64_start;
        if offs64_bytes % 8 != 0 {
            return Err(MiniGitError::CorruptPackIndex(
                "64-bit offset table length is not a multiple of 8".into(),
            ));
        }
        let num_offs64 = offs64_bytes / 8;
        if num_offs64 > count {
            return Err(MiniGitError::CorruptPackIndex(
                "64-bit offset table exceeds entry count".into(),
            ));
        }

        let pack_sha1 =
            Oid::try_from_slice(data.get(pack_sha_start..idx_body_end).ok_or_else(|| {
                MiniGitError::CorruptPackIndex("missing pack SHA-1 trailer".into())
            })?)
            .map_err(|_| MiniGitError::CorruptPackIndex("invalid pack SHA-1 trailer".into()))?;

        let mut entries = Vec::with_capacity(count.min(4096));
        let mut last_oid: Option<Oid> = None;
        let mut used_offs64 = vec![false; num_offs64];

        for i in 0..count {
            let oid_pos = oids_start + i * 20;
            let oid_slice = data
                .get(oid_pos..oid_pos + 20)
                .ok_or_else(|| MiniGitError::CorruptPackIndex("truncated OID entry".into()))?;
            let oid = Oid::try_from_slice(oid_slice)
                .map_err(|_| MiniGitError::CorruptPackIndex("invalid OID entry".into()))?;
            if let Some(prev_oid) = last_oid {
                if oid <= prev_oid {
                    return Err(MiniGitError::CorruptPackIndex(
                        "OID table is not strictly sorted".into(),
                    ));
                }
            }
            last_oid = Some(oid);

            let crc32 = read_be_u32(data, crcs_start + i * 4)?;
            let raw_off = read_be_u32(data, offs32_start + i * 4)?;
            let offset = if raw_off & OFFSET_64_FLAG != 0 {
                let ext_idx = (raw_off & !OFFSET_64_FLAG) as usize;
                let used = used_offs64.get_mut(ext_idx).ok_or_else(|| {
                    MiniGitError::CorruptPackIndex(format!(
                        "64-bit offset index {ext_idx} out of bounds ({num_offs64})"
                    ))
                })?;
                if *used {
                    return Err(MiniGitError::CorruptPackIndex(format!(
                        "duplicate 64-bit offset index {ext_idx}"
                    )));
                }
                *used = true;
                read_be_u64(data, offs64_start + ext_idx * 8)?
            } else {
                u64::from(raw_off)
            };

            entries.push(IdxEntry { oid, crc32, offset });
        }

        if used_offs64.iter().any(|&u| !u) {
            return Err(MiniGitError::CorruptPackIndex(
                "unused entries in 64-bit offset table".into(),
            ));
        }

        // Cross-check fanout counts against parsed first bytes.
        for (bucket, &expected_cum) in fanout.iter().enumerate() {
            let lo = if bucket == 0 {
                0
            } else {
                fanout[bucket - 1] as usize
            };
            let hi = expected_cum as usize;
            for entry in entries.get(lo..hi).unwrap_or(&[]) {
                if usize::from(entry.oid.as_bytes()[0]) != bucket {
                    return Err(MiniGitError::CorruptPackIndex(
                        "fanout table does not match OID buckets".into(),
                    ));
                }
            }
        }

        Ok(Self {
            fanout,
            entries,
            pack_sha1,
        })
    }

    pub fn pack_sha1(&self) -> Oid {
        self.pack_sha1
    }

    pub fn entries(&self) -> &[IdxEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Look up an exact OID using the 256-entry fanout table + binary search.
    pub fn lookup(&self, oid: Oid) -> Option<&IdxEntry> {
        let bucket = usize::from(oid.as_bytes()[0]);
        let lo = if bucket == 0 {
            0
        } else {
            self.fanout[bucket - 1] as usize
        };
        let hi = self.fanout[bucket] as usize;
        let slice = self.entries.get(lo..hi)?;
        let pos = slice.binary_search_by(|e| e.oid.cmp(&oid)).ok()?;
        slice.get(pos)
    }

    /// Return all OIDs matching a lowercase/uppercase hex prefix (narrowed via fanout when len >= 2).
    pub fn find_by_prefix(&self, prefix: &str) -> Vec<Oid> {
        let lower = prefix.to_ascii_lowercase();
        if lower.is_empty()
            || lower.len() > Oid::HEX_LEN
            || !lower.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Vec::new();
        }
        let (lo, hi) = if lower.len() >= 2 {
            if let Ok(first_byte) = u8::from_str_radix(&lower[..2], 16) {
                let b = usize::from(first_byte);
                let l = if b == 0 {
                    0
                } else {
                    self.fanout[b - 1] as usize
                };
                (l, self.fanout[b] as usize)
            } else {
                (0, self.entries.len())
            }
        } else {
            (0, self.entries.len())
        };

        self.entries
            .get(lo..hi)
            .unwrap_or(&[])
            .iter()
            .filter(|e| e.oid.matches_hex_prefix(&lower))
            .map(|e| e.oid)
            .collect()
    }
}

fn read_be_u32(buf: &[u8], offset: usize) -> Result<u32> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| MiniGitError::CorruptPackIndex("u32 offset overflow".into()))?;
    let slice = buf
        .get(offset..end)
        .ok_or_else(|| MiniGitError::CorruptPackIndex("truncated u32".into()))?;
    let arr: [u8; 4] = slice
        .try_into()
        .map_err(|_| MiniGitError::CorruptPackIndex("invalid u32 width".into()))?;
    Ok(u32::from_be_bytes(arr))
}

fn read_be_u64(buf: &[u8], offset: usize) -> Result<u64> {
    let end = offset
        .checked_add(8)
        .ok_or_else(|| MiniGitError::CorruptPackIndex("u64 offset overflow".into()))?;
    let slice = buf
        .get(offset..end)
        .ok_or_else(|| MiniGitError::CorruptPackIndex("truncated u64".into()))?;
    let arr: [u8; 8] = slice
        .try_into()
        .map_err(|_| MiniGitError::CorruptPackIndex("invalid u64 width".into()))?;
    Ok(u64::from_be_bytes(arr))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_synthetic_idx(entries: &[(Oid, u32, u64)], pack_sha: Oid) -> Vec<u8> {
        let mut sorted = entries.to_vec();
        sorted.sort_by_key(|e| e.0);

        let mut out = Vec::new();
        out.extend_from_slice(IDX_MAGIC);
        out.extend_from_slice(&IDX_VERSION.to_be_bytes());

        let mut fanout = [0u32; 256];
        for (oid, _, _) in &sorted {
            for slot in fanout.iter_mut().skip(usize::from(oid.as_bytes()[0])) {
                *slot += 1;
            }
        }
        for v in fanout {
            out.extend_from_slice(&v.to_be_bytes());
        }
        for (oid, _, _) in &sorted {
            out.extend_from_slice(oid.as_bytes());
        }
        for (_, crc, _) in &sorted {
            out.extend_from_slice(&crc.to_be_bytes());
        }
        let mut ext64 = Vec::new();
        for (_, _, off) in &sorted {
            if *off >= u64::from(OFFSET_64_FLAG) {
                let idx = ext64.len() as u32;
                ext64.push(*off);
                out.extend_from_slice(&(OFFSET_64_FLAG | idx).to_be_bytes());
            } else {
                out.extend_from_slice(&(*off as u32).to_be_bytes());
            }
        }
        for big in ext64 {
            out.extend_from_slice(&big.to_be_bytes());
        }
        out.extend_from_slice(pack_sha.as_bytes());
        let idx_sha = Oid::hash_bytes(&out);
        out.extend_from_slice(idx_sha.as_bytes());
        out
    }

    #[test]
    fn parse_lookup_prefix_and_64bit_offset() {
        let o1 = Oid::from_hex("00112233445566778899aabbccddeeff00112233").expect("o1");
        let o2 = Oid::from_hex("0011ff33445566778899aabbccddeeff00112233").expect("o2");
        let o3 = Oid::from_hex("ff00000000000000000000000000000000000001").expect("o3");
        let pack_sha = Oid::from_hex("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").expect("ps");
        let big_off = 0x0001_0000_1234_5678u64;

        let raw = build_synthetic_idx(
            &[
                (o1, 0x1111_2222, 12),
                (o2, 0x3333_4444, 500),
                (o3, 0x5555_6666, big_off),
            ],
            pack_sha,
        );
        let idx = PackIndex::parse(&raw).expect("parse");
        assert_eq!(idx.len(), 3);
        assert_eq!(idx.pack_sha1(), pack_sha);
        assert_eq!(idx.lookup(o1).expect("l1").offset, 12);
        assert_eq!(idx.lookup(o3).expect("l3").offset, big_off);
        assert_eq!(idx.lookup(o3).expect("l3").crc32, 0x5555_6666);
        assert_eq!(idx.find_by_prefix("0011"), vec![o1, o2]);
        assert_eq!(idx.find_by_prefix("0011ff"), vec![o2]);
        assert!(idx.lookup(Oid::ZERO).is_none());

        // Corrupt checksum.
        let mut bad = raw.clone();
        bad[10] ^= 0xFF;
        assert!(PackIndex::parse(&bad).is_err());

        // Non-monotonic fanout with recomputed trailer.
        let mut bad_fan = raw[..raw.len() - 20].to_vec();
        bad_fan[8..12].copy_from_slice(&5u32.to_be_bytes());
        bad_fan[12..16].copy_from_slice(&1u32.to_be_bytes());
        let sha = Oid::hash_bytes(&bad_fan);
        bad_fan.extend_from_slice(sha.as_bytes());
        assert!(PackIndex::parse(&bad_fan).is_err());
    }
}
