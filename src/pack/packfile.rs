use crate::error::{MiniGitError, Result};
use crate::objects::{ObjectKind, Oid, RawObject};
use crate::pack::delta::{apply_delta, decode_ofs_delta_varint};
use crate::pack::idx::PackIndex;
use flate2::{Crc, Decompress, FlushDecompress, Status};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const PACK_MAGIC: &[u8; 4] = b"PACK";
pub const PACK_VERSION: u32 = 2;
pub const MAX_DELTA_DEPTH: usize = 64;
pub const LRU_CACHE_CAPACITY: usize = 256;

const PACK_HEADER_LEN: usize = 12;
const PACK_TRAILER_LEN: usize = 20;
const OBJ_OFS_DELTA: u8 = 6;
const OBJ_REF_DELTA: u8 = 7;

pub(crate) type DepthFallback<'a> =
    dyn Fn(Oid, usize, &mut Vec<Oid>) -> Result<Option<(RawObject, usize)>> + 'a;

/// Metadata reported for each entry by `PackFile::verify`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyEntry {
    pub oid: Oid,
    pub kind: ObjectKind,
    pub size: usize,
    pub size_in_pack: usize,
    pub offset: u64,
    pub depth: usize,
    pub base_oid: Option<Oid>,
}

#[derive(Debug)]
struct LruCache {
    cap: usize,
    map: HashMap<u64, (RawObject, usize)>,
    order: VecDeque<u64>,
}

impl LruCache {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&mut self, key: u64) -> Option<(RawObject, usize)> {
        let val = self.map.get(&key)?.clone();
        if let Some(pos) = self.order.iter().position(|&k| k == key) {
            self.order.remove(pos);
            self.order.push_back(key);
        }
        Some(val)
    }

    fn insert(&mut self, key: u64, val: RawObject, own_depth: usize) {
        if self.cap == 0 {
            return;
        }
        if let std::collections::hash_map::Entry::Occupied(mut e) = self.map.entry(key) {
            e.insert((val, own_depth));
            if let Some(pos) = self.order.iter().position(|&k| k == key) {
                self.order.remove(pos);
                self.order.push_back(key);
            }
            return;
        }
        if self.map.len() >= self.cap {
            if let Some(evicted) = self.order.pop_front() {
                self.map.remove(&evicted);
            }
        }
        self.order.push_back(key);
        self.map.insert(key, (val, own_depth));
    }
}

/// Zero-panic reader for Git packfile `.pack` v2 paired with its `.idx` v2 index.
#[derive(Debug)]
pub struct PackFile {
    idx_path: PathBuf,
    pack_path: PathBuf,
    idx: PackIndex,
    data: Vec<u8>,
    object_count: u32,
    pack_sha1: Oid,
    cache: Mutex<LruCache>,
}

impl PackFile {
    /// Open a packfile pair given either the `.idx` path or the `.pack` path.
    pub fn open(path: &Path) -> Result<Self> {
        let (idx_path, pack_path) = resolve_pair_paths(path)?;
        let idx = PackIndex::load(&idx_path)?;
        let data = fs::read(&pack_path)?;
        Self::from_parts(idx_path, pack_path, idx, data)
    }

    pub fn from_parts(
        idx_path: PathBuf,
        pack_path: PathBuf,
        idx: PackIndex,
        data: Vec<u8>,
    ) -> Result<Self> {
        if data.len() < PACK_HEADER_LEN + PACK_TRAILER_LEN {
            return Err(MiniGitError::CorruptPack("packfile too short".into()));
        }
        let body_end = data
            .len()
            .checked_sub(PACK_TRAILER_LEN)
            .ok_or_else(|| MiniGitError::CorruptPack("packfile length underflow".into()))?;
        let body = data
            .get(..body_end)
            .ok_or_else(|| MiniGitError::CorruptPack("truncated packfile body".into()))?;
        let stored_sha = Oid::try_from_slice(
            data.get(body_end..)
                .ok_or_else(|| MiniGitError::CorruptPack("missing pack trailer".into()))?,
        )
        .map_err(|_| MiniGitError::CorruptPack("invalid pack trailer length".into()))?;
        let computed_sha = Oid::hash_bytes(body);
        if computed_sha != stored_sha {
            return Err(MiniGitError::CorruptPack(format!(
                "pack SHA-1 mismatch (stored {}, computed {})",
                stored_sha.to_hex(),
                computed_sha.to_hex()
            )));
        }
        if stored_sha != idx.pack_sha1() {
            return Err(MiniGitError::CorruptPack(
                "idx pack SHA-1 does not match .pack trailer SHA-1".into(),
            ));
        }

        let magic = data
            .get(0..4)
            .ok_or_else(|| MiniGitError::CorruptPack("truncated pack magic".into()))?;
        if magic != PACK_MAGIC {
            return Err(MiniGitError::CorruptPack(
                "invalid pack magic (expected PACK)".into(),
            ));
        }
        let version = read_be_u32(&data, 4)?;
        if version != PACK_VERSION {
            return Err(MiniGitError::CorruptPack(format!(
                "unsupported pack version {version} (expected 2)"
            )));
        }
        let object_count = read_be_u32(&data, 8)?;
        if object_count as usize != idx.len() {
            return Err(MiniGitError::CorruptPack(format!(
                "pack header object count ({object_count}) does not match idx count ({})",
                idx.len()
            )));
        }

        Ok(Self {
            idx_path,
            pack_path,
            idx,
            data,
            object_count,
            pack_sha1: stored_sha,
            cache: Mutex::new(LruCache::new(LRU_CACHE_CAPACITY)),
        })
    }

    pub fn idx_path(&self) -> &Path {
        &self.idx_path
    }

    pub fn pack_path(&self) -> &Path {
        &self.pack_path
    }

    pub fn index(&self) -> &PackIndex {
        &self.idx
    }

    pub fn object_count(&self) -> u32 {
        self.object_count
    }

    pub fn pack_sha1(&self) -> Oid {
        self.pack_sha1
    }

    pub fn contains(&self, oid: Oid) -> bool {
        self.idx.lookup(oid).is_some()
    }

    pub fn read_object(&self, oid: Oid) -> Result<Option<RawObject>> {
        self.read_object_with_fallback(oid, None)
    }

    pub fn read_object_with_fallback(
        &self,
        oid: Oid,
        fallback: Option<&dyn Fn(Oid) -> Result<Option<RawObject>>>,
    ) -> Result<Option<RawObject>> {
        let mut visiting_oids = Vec::new();
        let wrapped = fallback.map(|f| {
            move |base_oid: Oid, _next_depth: usize, _v_oids: &mut Vec<Oid>| {
                f(base_oid).map(|opt| opt.map(|raw| (raw, 0usize)))
            }
        });
        let fb_ref: Option<&DepthFallback<'_>> = wrapped.as_ref().map(|c| c as &DepthFallback<'_>);
        Ok(self
            .read_object_with_depth_fallback(oid, 0, &mut visiting_oids, fb_ref)?
            .map(|(raw, _)| raw))
    }

    pub(crate) fn read_object_with_depth_fallback(
        &self,
        oid: Oid,
        depth: usize,
        visiting_oids: &mut Vec<Oid>,
        fallback: Option<&DepthFallback<'_>>,
    ) -> Result<Option<(RawObject, usize)>> {
        let Some(entry) = self.idx.lookup(oid) else {
            return Ok(None);
        };
        if depth > MAX_DELTA_DEPTH {
            return Err(MiniGitError::DeltaDepthExceeded(MAX_DELTA_DEPTH));
        }
        if visiting_oids.contains(&oid) {
            return Err(MiniGitError::CorruptPack(format!(
                "cyclic cross-pack REF_DELTA detected at {}",
                oid.to_hex()
            )));
        }
        visiting_oids.push(oid);
        let mut visiting = Vec::new();
        let res = self.decode_at_offset(
            entry.offset,
            depth,
            &mut visiting,
            visiting_oids,
            fallback,
            None,
        );
        visiting_oids.pop();
        let (raw, _, own_depth, _) = res?;
        let actual = raw.oid();
        if actual != oid {
            return Err(MiniGitError::CorruptPack(format!(
                "reconstructed OID mismatch (idx {}, computed {})",
                oid.to_hex(),
                actual.to_hex()
            )));
        }
        if depth.saturating_add(own_depth) > MAX_DELTA_DEPTH {
            return Err(MiniGitError::DeltaDepthExceeded(MAX_DELTA_DEPTH));
        }
        Ok(Some((raw, own_depth)))
    }

    pub fn find_by_prefix(&self, prefix: &str) -> Vec<Oid> {
        self.idx.find_by_prefix(prefix)
    }

    /// Fully verify pack/idx trailers, per-entry CRC32 checksums, contiguous entry coverage,
    /// zlib streams, delta chains, and reconstructed SHA-1 OIDs.
    pub fn verify(&self) -> Result<Vec<VerifyEntry>> {
        let pack_body_end = self.data.len().saturating_sub(PACK_TRAILER_LEN) as u64;
        if self.idx.is_empty() {
            if pack_body_end != PACK_HEADER_LEN as u64 {
                return Err(MiniGitError::CorruptPack(
                    "empty packfile contains unindexed trailing bytes".into(),
                ));
            }
            return Ok(Vec::new());
        }

        let valid_offsets: HashSet<u64> = self.idx.entries().iter().map(|e| e.offset).collect();
        let mut results = Vec::with_capacity(self.idx.len());
        let mut spans: Vec<(u64, u64)> = Vec::with_capacity(self.idx.len());

        for entry in self.idx.entries() {
            let mut visiting = Vec::new();
            let mut visiting_oids = Vec::new();
            let (raw, raw_end, depth, base_oid) = self.decode_at_offset(
                entry.offset,
                0,
                &mut visiting,
                &mut visiting_oids,
                None,
                Some(&valid_offsets),
            )?;
            let start_u = usize::try_from(entry.offset)
                .map_err(|_| MiniGitError::CorruptPack("entry offset overflow".into()))?;
            let (_, entry_size, _) = parse_entry_header(&self.data, start_u)?;
            let size = usize::try_from(entry_size)
                .map_err(|_| MiniGitError::CorruptPack("entry size overflow".into()))?;
            let entry_bytes = self
                .data
                .get(start_u..raw_end)
                .ok_or_else(|| MiniGitError::CorruptPack("entry bytes out of range".into()))?;
            let mut crc = Crc::new();
            crc.update(entry_bytes);
            if crc.sum() != entry.crc32 {
                return Err(MiniGitError::CorruptPack(format!(
                    "CRC32 mismatch for {} (idx {:08x}, computed {:08x})",
                    entry.oid.to_hex(),
                    entry.crc32,
                    crc.sum()
                )));
            }

            let actual_oid = raw.oid();
            if actual_oid != entry.oid {
                return Err(MiniGitError::CorruptPack(format!(
                    "reconstructed OID mismatch (idx {}, computed {})",
                    entry.oid.to_hex(),
                    actual_oid.to_hex()
                )));
            }

            let raw_end_u64 = raw_end as u64;
            let size_in_pack = raw_end_u64.saturating_sub(entry.offset) as usize;
            spans.push((entry.offset, raw_end_u64));
            results.push(VerifyEntry {
                oid: entry.oid,
                kind: raw.kind,
                size,
                size_in_pack,
                offset: entry.offset,
                depth,
                base_oid,
            });
        }

        // Verify entries cover [PACK_HEADER_LEN .. pack_body_end) contiguously with no gaps or overlaps.
        spans.sort_by_key(|s| s.0);
        let mut cursor = PACK_HEADER_LEN as u64;
        for (start, end) in spans {
            if start != cursor {
                return Err(MiniGitError::CorruptPack(format!(
                    "non-contiguous pack entry span: expected offset {cursor}, found {start}"
                )));
            }
            if end <= start {
                return Err(MiniGitError::CorruptPack(format!(
                    "invalid pack entry span {start}..{end}"
                )));
            }
            cursor = end;
        }
        if cursor != pack_body_end {
            return Err(MiniGitError::CorruptPack(format!(
                "packfile entries end at {cursor}, expected {pack_body_end}"
            )));
        }

        results.sort_by_key(|r| r.offset);
        Ok(results)
    }

    fn decode_at_offset(
        &self,
        offset: u64,
        depth: usize,
        visiting: &mut Vec<u64>,
        visiting_oids: &mut Vec<Oid>,
        fallback: Option<&DepthFallback<'_>>,
        valid_offsets: Option<&HashSet<u64>>,
    ) -> Result<(RawObject, usize, usize, Option<Oid>)> {
        if visiting.contains(&offset) {
            return Err(MiniGitError::CorruptPack(format!(
                "cyclic delta chain detected at offset {offset}"
            )));
        }
        if depth > MAX_DELTA_DEPTH {
            return Err(MiniGitError::DeltaDepthExceeded(MAX_DELTA_DEPTH));
        }
        if depth > 0 {
            if let Ok(mut guard) = self.cache.lock() {
                if let Some((hit, own_depth)) = guard.get(offset) {
                    if depth.saturating_add(own_depth) > MAX_DELTA_DEPTH {
                        return Err(MiniGitError::DeltaDepthExceeded(MAX_DELTA_DEPTH));
                    }
                    return Ok((hit, 0, own_depth, None));
                }
            }
        }

        visiting.push(offset);
        let res = self.decode_at_offset_inner(
            offset,
            depth,
            visiting,
            visiting_oids,
            fallback,
            valid_offsets,
        );
        visiting.pop();
        res
    }

    fn decode_at_offset_inner(
        &self,
        offset: u64,
        depth: usize,
        visiting: &mut Vec<u64>,
        visiting_oids: &mut Vec<Oid>,
        fallback: Option<&DepthFallback<'_>>,
        valid_offsets: Option<&HashSet<u64>>,
    ) -> Result<(RawObject, usize, usize, Option<Oid>)> {
        let body_end = self
            .data
            .len()
            .checked_sub(PACK_TRAILER_LEN)
            .ok_or_else(|| MiniGitError::CorruptPack("pack too short".into()))?;
        let start = usize::try_from(offset)
            .map_err(|_| MiniGitError::CorruptPack("entry offset exceeds usize".into()))?;
        if start < PACK_HEADER_LEN || start >= body_end {
            return Err(MiniGitError::CorruptPack(format!(
                "entry offset {offset} out of pack bounds"
            )));
        }

        let (obj_type, expected_size, mut pos) = parse_entry_header(&self.data, start)?;
        match obj_type {
            1..=4 => {
                let kind = ObjectKind::from_pack_code(obj_type).ok_or_else(|| {
                    MiniGitError::CorruptPack(format!("invalid object type {obj_type}"))
                })?;
                let (body, consumed) = inflate_exact(&self.data, pos, body_end, expected_size)?;
                let end = pos
                    .checked_add(consumed)
                    .ok_or_else(|| MiniGitError::CorruptPack("entry end overflow".into()))?;
                let raw = RawObject::new(kind, body);
                if let Ok(mut guard) = self.cache.lock() {
                    guard.insert(offset, raw.clone(), 0);
                }
                Ok((raw, end, 0, None))
            }
            OBJ_OFS_DELTA => {
                let (dist, used) = decode_ofs_delta_varint(&self.data, pos)?;
                if dist == 0 {
                    return Err(MiniGitError::CorruptPack(
                        "OFS_DELTA distance cannot be zero".into(),
                    ));
                }
                let base_offset = offset.checked_sub(dist).ok_or_else(|| {
                    MiniGitError::CorruptPack("OFS_DELTA base offset underflow".into())
                })?;
                if base_offset < PACK_HEADER_LEN as u64 {
                    return Err(MiniGitError::CorruptPack(
                        "OFS_DELTA base offset points into header".into(),
                    ));
                }
                if let Some(offsets) = valid_offsets {
                    if !offsets.contains(&base_offset) {
                        return Err(MiniGitError::CorruptPack(format!(
                            "OFS_DELTA base offset {base_offset} is not an indexed entry"
                        )));
                    }
                }
                pos = pos
                    .checked_add(used)
                    .ok_or_else(|| MiniGitError::CorruptPack("OFS_DELTA header overflow".into()))?;
                let (delta_bytes, consumed) =
                    inflate_exact(&self.data, pos, body_end, expected_size)?;
                let end = pos
                    .checked_add(consumed)
                    .ok_or_else(|| MiniGitError::CorruptPack("OFS_DELTA end overflow".into()))?;
                let (base_raw, _, base_depth, _) = self.decode_at_offset(
                    base_offset,
                    depth + 1,
                    visiting,
                    visiting_oids,
                    fallback,
                    valid_offsets,
                )?;
                let own_depth = base_depth.saturating_add(1);
                if own_depth > MAX_DELTA_DEPTH || depth.saturating_add(own_depth) > MAX_DELTA_DEPTH
                {
                    return Err(MiniGitError::DeltaDepthExceeded(MAX_DELTA_DEPTH));
                }
                let reconstructed = apply_delta(&base_raw.body, &delta_bytes)?;
                let base_oid = base_raw.oid();
                let raw = RawObject::new(base_raw.kind, reconstructed);
                if let Ok(mut guard) = self.cache.lock() {
                    guard.insert(offset, raw.clone(), own_depth);
                }
                Ok((raw, end, own_depth, Some(base_oid)))
            }
            OBJ_REF_DELTA => {
                let oid_end = pos
                    .checked_add(Oid::BYTE_LEN)
                    .ok_or_else(|| MiniGitError::CorruptPack("REF_DELTA offset overflow".into()))?;
                let base_slice = self.data.get(pos..oid_end).ok_or_else(|| {
                    MiniGitError::CorruptPack("truncated REF_DELTA base OID".into())
                })?;
                let base_oid = Oid::try_from_slice(base_slice)
                    .map_err(|_| MiniGitError::CorruptPack("invalid REF_DELTA base OID".into()))?;
                pos = oid_end;
                let (delta_bytes, consumed) =
                    inflate_exact(&self.data, pos, body_end, expected_size)?;
                let end = pos
                    .checked_add(consumed)
                    .ok_or_else(|| MiniGitError::CorruptPack("REF_DELTA end overflow".into()))?;
                let (base_raw, base_depth) = if let Some(base_entry) = self.idx.lookup(base_oid) {
                    if base_entry.offset == offset {
                        return Err(MiniGitError::CorruptPack(
                            "REF_DELTA references itself".into(),
                        ));
                    }
                    let (br, _, bd, _) = self.decode_at_offset(
                        base_entry.offset,
                        depth + 1,
                        visiting,
                        visiting_oids,
                        fallback,
                        valid_offsets,
                    )?;
                    (br, bd)
                } else if let Some(resolve) = fallback {
                    match resolve(base_oid, depth + 1, visiting_oids)? {
                        Some((br, bd)) => (br, bd),
                        None => {
                            return Err(MiniGitError::CorruptPack(format!(
                                "REF_DELTA base object {} not found",
                                base_oid.to_hex()
                            )));
                        }
                    }
                } else {
                    return Err(MiniGitError::CorruptPack(format!(
                        "REF_DELTA base object {} not found in pack",
                        base_oid.to_hex()
                    )));
                };
                let own_depth = base_depth.saturating_add(1);
                if own_depth > MAX_DELTA_DEPTH || depth.saturating_add(own_depth) > MAX_DELTA_DEPTH
                {
                    return Err(MiniGitError::DeltaDepthExceeded(MAX_DELTA_DEPTH));
                }
                let reconstructed = apply_delta(&base_raw.body, &delta_bytes)?;
                let raw = RawObject::new(base_raw.kind, reconstructed);
                if let Ok(mut guard) = self.cache.lock() {
                    guard.insert(offset, raw.clone(), own_depth);
                }
                Ok((raw, end, own_depth, Some(base_oid)))
            }
            other => Err(MiniGitError::CorruptPack(format!(
                "invalid pack entry type {other}"
            ))),
        }
    }
}

pub fn resolve_pair_paths(path: &Path) -> Result<(PathBuf, PathBuf)> {
    match path.extension().and_then(|s| s.to_str()) {
        Some("idx") => Ok((path.to_path_buf(), path.with_extension("pack"))),
        Some("pack") => Ok((path.with_extension("idx"), path.to_path_buf())),
        _ => Err(MiniGitError::InvalidArgument(format!(
            "expected .idx or .pack path, got '{}'",
            path.display()
        ))),
    }
}

/// Parse pack entry varint header returning `(obj_type, uncompressed_size, next_pos)`.
pub fn parse_entry_header(data: &[u8], start: usize) -> Result<(u8, u64, usize)> {
    let mut pos = start;
    let mut b = *data
        .get(pos)
        .ok_or_else(|| MiniGitError::CorruptPack("truncated pack entry header".into()))?;
    pos = pos
        .checked_add(1)
        .ok_or_else(|| MiniGitError::CorruptPack("entry header overflow".into()))?;
    let obj_type = (b >> 4) & 0x07;
    let mut size = u64::from(b & 0x0F);
    let mut shift = 4u32;

    while b & 0x80 != 0 {
        b = *data
            .get(pos)
            .ok_or_else(|| MiniGitError::CorruptPack("truncated pack entry size varint".into()))?;
        pos = pos
            .checked_add(1)
            .ok_or_else(|| MiniGitError::CorruptPack("entry header overflow".into()))?;
        if shift >= 64 {
            return Err(MiniGitError::CorruptPack(
                "pack entry size varint overflow".into(),
            ));
        }
        let low = u64::from(b & 0x7F);
        if low > (u64::MAX >> shift) {
            return Err(MiniGitError::CorruptPack(
                "pack entry size varint overflow".into(),
            ));
        }
        size |= low << shift;
        shift += 7;
    }
    Ok((obj_type, size, pos))
}

/// Inflate a zlib stream starting at `start`, returning `(decompressed_bytes, compressed_bytes_consumed)`.
fn inflate_exact(
    data: &[u8],
    start: usize,
    limit: usize,
    expected_size: u64,
) -> Result<(Vec<u8>, usize)> {
    let input = data
        .get(start..limit)
        .ok_or_else(|| MiniGitError::CorruptPack("zlib slice out of bounds".into()))?;
    let expected: usize = expected_size
        .try_into()
        .map_err(|_| MiniGitError::CorruptPack("object size exceeds usize".into()))?;

    let mut decomp = Decompress::new(true);
    let mut out = Vec::with_capacity(expected.min(1 << 20));
    let mut in_pos = 0usize;

    loop {
        if out.len() == out.capacity() {
            let grow = expected.saturating_sub(out.len()).clamp(64, 1 << 20);
            out.try_reserve(grow)
                .map_err(|_| MiniGitError::CorruptPack("zlib buffer allocation failed".into()))?;
        }
        let before_in = decomp.total_in();
        let before_out = decomp.total_out();
        let remaining = input
            .get(in_pos..)
            .ok_or_else(|| MiniGitError::CorruptPack("zlib input cursor out of bounds".into()))?;
        let status = decomp
            .decompress_vec(remaining, &mut out, FlushDecompress::None)
            .map_err(|e| MiniGitError::CorruptPack(format!("zlib inflate error: {e}")))?;
        if out.len() > expected {
            return Err(MiniGitError::CorruptPack(
                "inflated size exceeds declared entry size".into(),
            ));
        }
        let delta_in = (decomp.total_in() - before_in) as usize;
        let delta_out = (decomp.total_out() - before_out) as usize;
        in_pos = in_pos
            .checked_add(delta_in)
            .ok_or_else(|| MiniGitError::CorruptPack("zlib input overflow".into()))?;

        match status {
            Status::StreamEnd => break,
            Status::Ok | Status::BufError => {
                if delta_in == 0 && delta_out == 0 {
                    return Err(MiniGitError::CorruptPack(
                        "truncated or stalled zlib stream in packfile".into(),
                    ));
                }
            }
        }
    }

    if out.len() != expected {
        return Err(MiniGitError::CorruptPack(format!(
            "inflated size mismatch: header declared {expected}, got {}",
            out.len()
        )));
    }
    let consumed = usize::try_from(decomp.total_in())
        .map_err(|_| MiniGitError::CorruptPack("zlib consumed byte count overflow".into()))?;
    Ok((out, consumed))
}

fn read_be_u32(buf: &[u8], offset: usize) -> Result<u32> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| MiniGitError::CorruptPack("u32 offset overflow".into()))?;
    let slice = buf
        .get(offset..end)
        .ok_or_else(|| MiniGitError::CorruptPack("truncated u32".into()))?;
    let arr: [u8; 4] = slice
        .try_into()
        .map_err(|_| MiniGitError::CorruptPack("invalid u32 width".into()))?;
    Ok(u32::from_be_bytes(arr))
}
