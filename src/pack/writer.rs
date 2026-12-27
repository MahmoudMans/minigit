use crate::error::{MiniGitError, Result};
use crate::objects::{Oid, RawObject};
use crate::pack::delta::{apply_delta, create_delta, encode_ofs_delta_varint};
use crate::pack::idx::{IdxEntry, IDX_MAGIC, IDX_VERSION};
use crate::pack::packfile::{PACK_MAGIC, PACK_VERSION};
use flate2::write::ZlibEncoder;
use flate2::{Compression, Crc};
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

const OBJ_OFS_DELTA: u8 = 6;
const OFFSET_64_FLAG: u32 = 0x8000_0000;
const DELTA_WINDOW: usize = 10;
const MAX_WRITE_DELTA_DEPTH: usize = 32;

/// Summary returned after writing a `.pack`/`.idx` v2 pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenPack {
    pub pack_sha1: Oid,
    pub pack_path: PathBuf,
    pub idx_path: PathBuf,
    pub object_count: usize,
    pub delta_count: usize,
}

/// Atomic writer for Git `.pack` v2 and `.idx` v2 files with optional `OFS_DELTA` compression.
pub struct PackWriter;

impl PackWriter {
    pub fn write_pack(
        pack_dir: &Path,
        objects: &[(Oid, RawObject)],
        aggressive_delta: bool,
    ) -> Result<WrittenPack> {
        fs::create_dir_all(pack_dir)?;

        // Deduplicate by OID.
        let mut unique: BTreeMap<Oid, RawObject> = BTreeMap::new();
        for (oid, raw) in objects {
            unique.insert(*oid, raw.clone());
        }

        // Order by (type, descending size, oid) so larger objects precede smaller targets
        // of the same type for backward `OFS_DELTA` references.
        let mut ordered: Vec<(Oid, RawObject)> = unique.into_iter().collect();
        ordered.sort_by(|a, b| {
            a.1.kind
                .pack_code()
                .cmp(&b.1.kind.pack_code())
                .then_with(|| Reverse(a.1.body.len()).cmp(&Reverse(b.1.body.len())))
                .then_with(|| a.0.cmp(&b.0))
        });

        let obj_count: u32 = ordered
            .len()
            .try_into()
            .map_err(|_| MiniGitError::CorruptPack("too many objects for packfile".into()))?;

        let mut pack_bytes = Vec::new();
        pack_bytes.extend_from_slice(PACK_MAGIC);
        pack_bytes.extend_from_slice(&PACK_VERSION.to_be_bytes());
        pack_bytes.extend_from_slice(&obj_count.to_be_bytes());

        let mut idx_entries = Vec::with_capacity(ordered.len());
        let mut delta_count = 0usize;
        // Per-kind sliding window: (ordered_idx, entry_offset, own_depth)
        let mut windows: [Vec<(usize, u64, usize)>; 5] = Default::default();

        for (i, (oid, raw)) in ordered.iter().enumerate() {
            let entry_offset = pack_bytes.len() as u64;
            let kind_slot = usize::from(raw.kind.pack_code()).min(4);

            // Optionally search the sliding window for a worthwhile OFS_DELTA encoding.
            let mut chosen_delta: Option<(u64, Vec<u8>, usize)> = None;
            if aggressive_delta && !raw.body.is_empty() {
                let threshold = (raw.body.len() / 4) * 3; // require >= 25% savings
                let mut best_len = threshold;
                for &(base_i, base_offset, base_depth) in windows[kind_slot].iter().rev() {
                    if base_depth >= MAX_WRITE_DELTA_DEPTH {
                        continue;
                    }
                    let base_body = &ordered[base_i].1.body;
                    if base_body.is_empty() {
                        continue;
                    }
                    let delta = create_delta(base_body, &raw.body);
                    if delta.len() < best_len
                        && apply_delta(base_body, &delta).ok().as_deref()
                            == Some(raw.body.as_slice())
                    {
                        best_len = delta.len();
                        chosen_delta = Some((base_offset, delta, base_depth + 1));
                    }
                }
            }

            let (entry_bytes, own_depth) = match chosen_delta {
                Some((base_offset, delta_body, depth)) => {
                    let dist = entry_offset.checked_sub(base_offset).ok_or_else(|| {
                        MiniGitError::CorruptPack("OFS_DELTA distance underflow".into())
                    })?;
                    let mut entry = encode_entry_header(OBJ_OFS_DELTA, delta_body.len() as u64);
                    entry.extend_from_slice(&encode_ofs_delta_varint(dist));
                    let compressed = zlib_compress(&delta_body)?;
                    entry.extend_from_slice(&compressed);
                    delta_count += 1;
                    (entry, depth)
                }
                None => {
                    let mut entry =
                        encode_entry_header(raw.kind.pack_code(), raw.body.len() as u64);
                    let compressed = zlib_compress(&raw.body)?;
                    entry.extend_from_slice(&compressed);
                    (entry, 0)
                }
            };

            let mut crc = Crc::new();
            crc.update(&entry_bytes);
            idx_entries.push(IdxEntry {
                oid: *oid,
                crc32: crc.sum(),
                offset: entry_offset,
            });
            pack_bytes.extend_from_slice(&entry_bytes);

            let win = &mut windows[kind_slot];
            win.push((i, entry_offset, own_depth));
            if win.len() > DELTA_WINDOW {
                win.remove(0);
            }
        }

        let pack_sha1 = Oid::hash_bytes(&pack_bytes);
        pack_bytes.extend_from_slice(pack_sha1.as_bytes());

        let idx_bytes = build_idx_v2(&mut idx_entries, pack_sha1)?;

        let stem = format!("pack-{}", pack_sha1.to_hex());
        let pack_path = pack_dir.join(format!("{stem}.pack"));
        let idx_path = pack_dir.join(format!("{stem}.idx"));

        // Write `.pack` atomically first, then `.idx`; clean up orphan `.pack` on `.idx` error.
        let pack_existed = pack_path.exists();
        write_atomic_in_dir(pack_dir, &pack_path, &pack_bytes)?;
        if let Err(err) = write_atomic_in_dir(pack_dir, &idx_path, &idx_bytes) {
            if !pack_existed {
                let _ = fs::remove_file(&pack_path);
            }
            return Err(err);
        }

        Ok(WrittenPack {
            pack_sha1,
            pack_path,
            idx_path,
            object_count: ordered.len(),
            delta_count,
        })
    }
}

pub fn encode_entry_header(obj_type: u8, mut size: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(10);
    let mut first = (obj_type & 0x07) << 4 | ((size & 0x0F) as u8);
    size >>= 4;
    if size != 0 {
        first |= 0x80;
    }
    out.push(first);
    while size != 0 {
        let mut b = (size & 0x7F) as u8;
        size >>= 7;
        if size != 0 {
            b |= 0x80;
        }
        out.push(b);
    }
    out
}

fn zlib_compress(data: &[u8]) -> Result<Vec<u8>> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data)?;
    Ok(enc.finish()?)
}

fn build_idx_v2(entries: &mut [IdxEntry], pack_sha1: Oid) -> Result<Vec<u8>> {
    entries.sort_by_key(|e| e.oid);

    let mut fanout = [0u32; 256];
    for e in entries.iter() {
        let b = usize::from(e.oid.as_bytes()[0]);
        for slot in fanout.iter_mut().skip(b) {
            *slot = slot
                .checked_add(1)
                .ok_or_else(|| MiniGitError::CorruptPackIndex("fanout overflow".into()))?;
        }
    }

    let mut out = Vec::new();
    out.extend_from_slice(IDX_MAGIC);
    out.extend_from_slice(&IDX_VERSION.to_be_bytes());
    for v in fanout {
        out.extend_from_slice(&v.to_be_bytes());
    }
    for e in entries.iter() {
        out.extend_from_slice(e.oid.as_bytes());
    }
    for e in entries.iter() {
        out.extend_from_slice(&e.crc32.to_be_bytes());
    }
    let mut ext64 = Vec::new();
    for e in entries.iter() {
        if e.offset >= u64::from(OFFSET_64_FLAG) {
            let ext_idx: u32 = ext64
                .len()
                .try_into()
                .map_err(|_| MiniGitError::CorruptPackIndex("64-bit table overflow".into()))?;
            ext64.push(e.offset);
            out.extend_from_slice(&(OFFSET_64_FLAG | ext_idx).to_be_bytes());
        } else {
            out.extend_from_slice(&(e.offset as u32).to_be_bytes());
        }
    }
    for big in ext64 {
        out.extend_from_slice(&big.to_be_bytes());
    }
    out.extend_from_slice(pack_sha1.as_bytes());
    let idx_sha1 = Oid::hash_bytes(&out);
    out.extend_from_slice(idx_sha1.as_bytes());
    Ok(out)
}

fn write_atomic_in_dir(dir: &Path, dest: &Path, data: &[u8]) -> Result<()> {
    let mut tmp = NamedTempFile::new_in(dir)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(dest).map_err(|e| MiniGitError::Io(e.error))?;
    Ok(())
}
