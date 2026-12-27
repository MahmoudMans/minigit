use crate::error::{MiniGitError, Result};
use crate::objects::{Oid, TreeMode};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const INDEX_MAGIC: &[u8; 4] = b"DIRC";
const INDEX_VERSION: u32 = 2;
const HEADER_LEN: usize = 12;
const FIXED_ENTRY_LEN: usize = 62; // 10 * 4 + 20 + 2
const TRAILER_LEN: usize = 20;
const PATH_LEN_MASK: u16 = 0x0FFF;
const STAGE_MASK: u16 = 0x3000;
const EXTENDED_BIT: u16 = 0x4000;
const ASSUME_VALID_BIT: u16 = 0x8000;

/// Single entry inside a binary `.git/index` v2 file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntry {
    pub ctime_sec: u32,
    pub ctime_nsec: u32,
    pub mtime_sec: u32,
    pub mtime_nsec: u32,
    pub dev: u32,
    pub ino: u32,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub file_size: u32,
    pub oid: Oid,
    pub flags: u16,
    pub path: Vec<u8>,
}

impl IndexEntry {
    pub fn from_metadata(path: &str, oid: Oid, meta: &fs::Metadata, stage: u8) -> Self {
        let mode = if meta.file_type().is_symlink() {
            TreeMode::Symlink.as_u32()
        } else if meta.mode() & 0o111 != 0 {
            TreeMode::Executable.as_u32()
        } else {
            TreeMode::Regular.as_u32()
        };
        let path_bytes = path.as_bytes().to_vec();
        let len_field = path_bytes.len().min(usize::from(PATH_LEN_MASK)) as u16;
        let stage_bits = (u16::from(stage & 0x03)) << 12;
        Self {
            ctime_sec: meta.ctime() as u32,
            ctime_nsec: meta.ctime_nsec() as u32,
            mtime_sec: meta.mtime() as u32,
            mtime_nsec: meta.mtime_nsec() as u32,
            dev: meta.dev() as u32,
            ino: meta.ino() as u32,
            mode,
            uid: meta.uid(),
            gid: meta.gid(),
            file_size: meta.size() as u32,
            oid,
            flags: stage_bits | len_field,
            path: path_bytes,
        }
    }

    pub fn from_tree_entry(path: &str, mode: TreeMode, oid: Oid, stage: u8) -> Self {
        let path_bytes = path.as_bytes().to_vec();
        let len_field = path_bytes.len().min(usize::from(PATH_LEN_MASK)) as u16;
        let stage_bits = (u16::from(stage & 0x03)) << 12;
        Self {
            ctime_sec: 0,
            ctime_nsec: 0,
            mtime_sec: 0,
            mtime_nsec: 0,
            dev: 0,
            ino: 0,
            mode: mode.as_u32(),
            uid: 0,
            gid: 0,
            file_size: 0,
            oid,
            flags: stage_bits | len_field,
            path: path_bytes,
        }
    }

    pub fn stage(&self) -> u8 {
        ((self.flags & STAGE_MASK) >> 12) as u8
    }

    pub fn set_stage(&mut self, stage: u8) {
        let stage_bits = (u16::from(stage & 0x03)) << 12;
        self.flags = (self.flags & !STAGE_MASK) | stage_bits;
    }

    pub fn assume_valid(&self) -> bool {
        self.flags & ASSUME_VALID_BIT != 0
    }

    pub fn path_str(&self) -> Result<&str> {
        std::str::from_utf8(&self.path)
            .map_err(|_| MiniGitError::CorruptIndex("non-UTF-8 path in index entry".into()))
    }

    pub fn tree_mode(&self) -> Result<TreeMode> {
        TreeMode::from_u32(self.mode)
            .map_err(|_| MiniGitError::CorruptIndex(format!("unsupported mode {:o}", self.mode)))
    }

    /// Return `true` when working-tree stat metadata matches cached index metadata exactly.
    pub fn matches_stat(&self, meta: &fs::Metadata) -> bool {
        let meta_mode = if meta.file_type().is_symlink() {
            TreeMode::Symlink.as_u32()
        } else if meta.mode() & 0o111 != 0 {
            TreeMode::Executable.as_u32()
        } else {
            TreeMode::Regular.as_u32()
        };
        let meta_size = meta.size() as u32;
        self.ctime_sec == meta.ctime() as u32
            && self.ctime_nsec == meta.ctime_nsec() as u32
            && self.mtime_sec == meta.mtime() as u32
            && self.mtime_nsec == meta.mtime_nsec() as u32
            && self.dev == meta.dev() as u32
            && self.ino == meta.ino() as u32
            && self.mode == meta_mode
            && self.uid == meta.uid()
            && self.gid == meta.gid()
            && self.file_size == meta_size
    }

    /// Racy-git check (decision D04): if the entry's mtime second is >= index file mtime second,
    /// fall back to content hashing even if stat fields look identical.
    pub fn is_racy(&self, index_mtime_sec: Option<u32>) -> bool {
        index_mtime_sec.is_none_or(|im| self.mtime_sec >= im)
    }
}

/// In-memory representation of `.git/index` v2.
#[derive(Debug, Clone, Default)]
pub struct Index {
    pub entries: Vec<IndexEntry>,
    pub file_mtime_sec: Option<u32>,
}

impl PartialEq for Index {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}

impl Eq for Index {}

impl Index {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            file_mtime_sec: None,
        }
    }

    /// Load `.git/index`, returning an empty `Index` if the file does not yet exist.
    pub fn load(index_path: &Path) -> Result<Self> {
        let file_mtime_sec = fs::metadata(index_path).ok().map(|m| m.mtime() as u32);
        match fs::read(index_path) {
            Ok(bytes) => {
                let mut idx = Self::parse(&bytes)?;
                idx.file_mtime_sec = file_mtime_sec;
                Ok(idx)
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::new()),
            Err(e) => Err(MiniGitError::Io(e)),
        }
    }

    /// Zero-panic parser for binary Git index v2 with extension skipping and SHA-1 verification.
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < HEADER_LEN + TRAILER_LEN {
            return Err(MiniGitError::CorruptIndex("index file too short".into()));
        }
        let payload_end = data
            .len()
            .checked_sub(TRAILER_LEN)
            .ok_or_else(|| MiniGitError::CorruptIndex("index length underflow".into()))?;
        let payload = data
            .get(..payload_end)
            .ok_or_else(|| MiniGitError::CorruptIndex("truncated index payload".into()))?;
        let stored_trailer = data
            .get(payload_end..)
            .ok_or_else(|| MiniGitError::CorruptIndex("missing index checksum trailer".into()))?;
        let stored_oid = Oid::try_from_slice(stored_trailer)
            .map_err(|_| MiniGitError::CorruptIndex("invalid checksum length".into()))?;
        let computed_oid = Oid::hash_bytes(payload);
        if computed_oid != stored_oid {
            return Err(MiniGitError::CorruptIndex(format!(
                "SHA-1 checksum mismatch (stored {}, computed {})",
                stored_oid.to_hex(),
                computed_oid.to_hex()
            )));
        }

        let magic = payload
            .get(0..4)
            .ok_or_else(|| MiniGitError::CorruptIndex("truncated magic".into()))?;
        if magic != INDEX_MAGIC {
            return Err(MiniGitError::CorruptIndex(
                "invalid index magic (expected DIRC)".into(),
            ));
        }
        let version = read_be_u32(payload, 4)?;
        if version != INDEX_VERSION {
            return Err(MiniGitError::CorruptIndex(format!(
                "unsupported index version {version} (expected 2)"
            )));
        }
        let entry_count = read_be_u32(payload, 8)? as usize;

        let mut pos = HEADER_LEN;
        let mut entries: Vec<IndexEntry> = Vec::with_capacity(entry_count.min(1024));

        for _ in 0..entry_count {
            let entry_start = pos;
            let fixed_end = entry_start
                .checked_add(FIXED_ENTRY_LEN)
                .ok_or_else(|| MiniGitError::CorruptIndex("entry offset overflow".into()))?;
            if fixed_end > payload_end {
                return Err(MiniGitError::CorruptIndex("truncated index entry".into()));
            }

            let ctime_sec = read_be_u32(payload, entry_start)?;
            let ctime_nsec = read_be_u32(payload, entry_start + 4)?;
            let mtime_sec = read_be_u32(payload, entry_start + 8)?;
            let mtime_nsec = read_be_u32(payload, entry_start + 12)?;
            let dev = read_be_u32(payload, entry_start + 16)?;
            let ino = read_be_u32(payload, entry_start + 20)?;
            let mode = read_be_u32(payload, entry_start + 24)?;
            let uid = read_be_u32(payload, entry_start + 28)?;
            let gid = read_be_u32(payload, entry_start + 32)?;
            let file_size = read_be_u32(payload, entry_start + 36)?;
            let oid_slice = payload
                .get(entry_start + 40..entry_start + 60)
                .ok_or_else(|| MiniGitError::CorruptIndex("truncated entry SHA-1".into()))?;
            let oid = Oid::try_from_slice(oid_slice)
                .map_err(|_| MiniGitError::CorruptIndex("invalid entry SHA-1".into()))?;
            let flags = read_be_u16(payload, entry_start + 60)?;
            if flags & EXTENDED_BIT != 0 {
                return Err(MiniGitError::CorruptIndex(
                    "extended flag bit must be 0 in index v2".into(),
                ));
            }

            let after_fixed = payload
                .get(fixed_end..payload_end)
                .ok_or_else(|| MiniGitError::CorruptIndex("truncated entry path".into()))?;
            let path_len = after_fixed
                .iter()
                .position(|&b| b == 0)
                .ok_or_else(|| MiniGitError::CorruptIndex("unterminated entry path".into()))?;
            if path_len == 0 {
                return Err(MiniGitError::CorruptIndex("empty index entry path".into()));
            }
            let expected_len_hint = path_len.min(usize::from(PATH_LEN_MASK));
            if usize::from(flags & PATH_LEN_MASK) != expected_len_hint {
                return Err(MiniGitError::CorruptIndex(format!(
                    "entry flags path length hint ({}) does not match actual ({expected_len_hint})",
                    flags & PATH_LEN_MASK
                )));
            }
            let path = after_fixed
                .get(..path_len)
                .ok_or_else(|| MiniGitError::CorruptIndex("truncated entry path bytes".into()))?
                .to_vec();

            let pad = 8 - ((FIXED_ENTRY_LEN + path_len) % 8);
            let next_pos = fixed_end
                .checked_add(path_len)
                .and_then(|p| p.checked_add(pad))
                .ok_or_else(|| MiniGitError::CorruptIndex("entry padding overflow".into()))?;
            if next_pos > payload_end {
                return Err(MiniGitError::CorruptIndex("truncated entry padding".into()));
            }
            let pad_slice = payload
                .get(fixed_end + path_len..next_pos)
                .ok_or_else(|| MiniGitError::CorruptIndex("truncated padding slice".into()))?;
            if pad_slice.iter().any(|&b| b != 0) {
                return Err(MiniGitError::CorruptIndex(
                    "non-zero byte in entry NUL padding".into(),
                ));
            }

            let entry = IndexEntry {
                ctime_sec,
                ctime_nsec,
                mtime_sec,
                mtime_nsec,
                dev,
                ino,
                mode,
                uid,
                gid,
                file_size,
                oid,
                flags,
                path,
            };
            if let Some(prev) = entries.last() {
                let ord = prev
                    .path
                    .cmp(&entry.path)
                    .then_with(|| prev.stage().cmp(&entry.stage()));
                if ord != std::cmp::Ordering::Less {
                    return Err(MiniGitError::CorruptIndex(
                        "index entries are not strictly sorted by (path, stage)".into(),
                    ));
                }
            }
            entries.push(entry);
            pos = next_pos;
        }

        // Skip optional extension blocks until the trailing 20-byte SHA-1 checksum.
        while pos < payload_end {
            let sig = payload
                .get(pos..pos.saturating_add(4))
                .filter(|s| s.len() == 4)
                .ok_or_else(|| {
                    MiniGitError::CorruptIndex("truncated extension signature".into())
                })?;
            let ext_len = read_be_u32(payload, pos + 4)? as usize;
            let first = sig.first().copied().unwrap_or(0);
            if !first.is_ascii_uppercase() {
                let sig_str = String::from_utf8_lossy(sig);
                return Err(MiniGitError::CorruptIndex(format!(
                    "unsupported required index extension '{sig_str}'"
                )));
            }
            pos = pos
                .checked_add(8)
                .and_then(|p| p.checked_add(ext_len))
                .ok_or_else(|| MiniGitError::CorruptIndex("extension length overflow".into()))?;
            if pos > payload_end {
                return Err(MiniGitError::CorruptIndex(
                    "truncated index extension body".into(),
                ));
            }
        }

        Ok(Self {
            entries,
            file_mtime_sec: None,
        })
    }

    /// Serialize to binary Git index v2 format sorted by `(path_bytes ASC, stage ASC)`.
    pub fn serialize(&self) -> Result<Vec<u8>> {
        let mut sorted = self.entries.clone();
        sorted.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.stage().cmp(&b.stage())));

        let entry_count: u32 = sorted
            .len()
            .try_into()
            .map_err(|_| MiniGitError::CorruptIndex("too many index entries".into()))?;

        let mut out = Vec::new();
        out.extend_from_slice(INDEX_MAGIC);
        out.extend_from_slice(&INDEX_VERSION.to_be_bytes());
        out.extend_from_slice(&entry_count.to_be_bytes());

        for (i, entry) in sorted.iter().enumerate() {
            if entry.path.is_empty() {
                return Err(MiniGitError::CorruptIndex(
                    "index entry path cannot be empty".into(),
                ));
            }
            if entry.path.contains(&0) {
                return Err(MiniGitError::CorruptIndex(
                    "index entry path contains NUL byte".into(),
                ));
            }
            if i > 0 {
                let prev = &sorted[i - 1];
                if prev.path == entry.path && prev.stage() == entry.stage() {
                    return Err(MiniGitError::CorruptIndex(
                        "duplicate (path, stage) entry in index".into(),
                    ));
                }
            }
            out.extend_from_slice(&entry.ctime_sec.to_be_bytes());
            out.extend_from_slice(&entry.ctime_nsec.to_be_bytes());
            out.extend_from_slice(&entry.mtime_sec.to_be_bytes());
            out.extend_from_slice(&entry.mtime_nsec.to_be_bytes());
            out.extend_from_slice(&entry.dev.to_be_bytes());
            out.extend_from_slice(&entry.ino.to_be_bytes());
            out.extend_from_slice(&entry.mode.to_be_bytes());
            out.extend_from_slice(&entry.uid.to_be_bytes());
            out.extend_from_slice(&entry.gid.to_be_bytes());
            out.extend_from_slice(&entry.file_size.to_be_bytes());
            out.extend_from_slice(entry.oid.as_bytes());
            let len_bits = entry.path.len().min(usize::from(PATH_LEN_MASK)) as u16;
            let flags = (entry.flags & (ASSUME_VALID_BIT | STAGE_MASK)) | len_bits;
            out.extend_from_slice(&flags.to_be_bytes());
            out.extend_from_slice(&entry.path);
            let pad = 8 - ((FIXED_ENTRY_LEN + entry.path.len()) % 8);
            out.resize(out.len() + pad, 0);
        }

        let checksum = Oid::hash_bytes(&out);
        out.extend_from_slice(checksum.as_bytes());
        Ok(out)
    }

    /// Persist atomically via `.git/index.lock` (`create_new(true)`).
    pub fn write_atomic(&self, index_path: &Path) -> Result<()> {
        let lock = IndexLock::acquire(index_path)?;
        lock.commit(self)
    }

    /// Sort entries in canonical `(path ASC, stage ASC)` order.
    pub fn sort(&mut self) {
        self.entries
            .sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.stage().cmp(&b.stage())));
    }

    /// Insert or replace an entry matching `(path, stage)` while keeping `entries` sorted.
    pub fn upsert(&mut self, entry: IndexEntry) {
        let stage = entry.stage();
        match self
            .entries
            .binary_search_by(|e| e.path.cmp(&entry.path).then_with(|| e.stage().cmp(&stage)))
        {
            Ok(idx) => {
                self.entries[idx] = entry;
            }
            Err(idx) => {
                self.entries.insert(idx, entry);
            }
        }
    }

    /// Replace all stages (0..=3) for `path` — and any conflicting directory/file paths —
    /// with a single stage-0 entry while keeping `entries` sorted.
    pub fn set_resolved(&mut self, mut entry: IndexEntry) {
        entry.set_stage(0);
        let new_path = entry.path.clone();

        // Fast path: replace an existing stage-0 entry in place when no adjacent conflict exists.
        if let Ok(idx) = self
            .entries
            .binary_search_by(|e| e.path.cmp(&new_path).then_with(|| e.stage().cmp(&0)))
        {
            let has_same_prev = idx
                .checked_sub(1)
                .and_then(|i| self.entries.get(i))
                .is_some_and(|e| e.path == new_path);
            let has_conflict_next = self.entries.get(idx + 1).is_some_and(|e| {
                e.path == new_path
                    || (e.path.len() > new_path.len()
                        && e.path.starts_with(&new_path)
                        && e.path.get(new_path.len()) == Some(&b'/'))
            });
            let mut has_ancestor_file = false;
            for (pos, &b) in new_path.iter().enumerate() {
                if b == b'/' {
                    let anc = &new_path[..pos];
                    if self
                        .entries
                        .binary_search_by(|e| {
                            e.path.as_slice().cmp(anc).then_with(|| e.stage().cmp(&0))
                        })
                        .is_ok()
                    {
                        has_ancestor_file = true;
                        break;
                    }
                }
            }
            if !has_same_prev && !has_conflict_next && !has_ancestor_file {
                self.entries[idx] = entry;
                return;
            }
        }

        self.entries.retain(|e| {
            if e.path == new_path {
                return false;
            }
            // Evict child entries if `new_path` was previously a directory (e.g. `foo/bar`).
            if e.path.len() > new_path.len()
                && e.path.starts_with(&new_path)
                && e.path.get(new_path.len()) == Some(&b'/')
            {
                return false;
            }
            // Evict parent file entry if `new_path` sits beneath it (e.g. `foo` vs `foo/bar`).
            if new_path.len() > e.path.len()
                && new_path.starts_with(&e.path)
                && new_path.get(e.path.len()) == Some(&b'/')
            {
                return false;
            }
            true
        });
        let insert_at = self
            .entries
            .binary_search_by(|e| e.path.cmp(&new_path).then_with(|| e.stage().cmp(&0)))
            .unwrap_or_else(|i| i);
        self.entries.insert(insert_at, entry);
    }

    /// Remove all entries (all stages) matching `path`. Returns `true` if anything was removed.
    pub fn remove_path(&mut self, path: &str) -> bool {
        let bytes = path.as_bytes();
        let before = self.entries.len();
        self.entries.retain(|e| e.path != bytes);
        self.entries.len() != before
    }

    pub fn find_stage0(&self, path: &str) -> Option<&IndexEntry> {
        let bytes = path.as_bytes();
        let idx = self
            .entries
            .binary_search_by(|e| e.path.as_slice().cmp(bytes).then_with(|| e.stage().cmp(&0)))
            .ok()?;
        self.entries.get(idx)
    }

    pub fn entries_for_path(&self, path: &str) -> Vec<&IndexEntry> {
        let bytes = path.as_bytes();
        self.entries.iter().filter(|e| e.path == bytes).collect()
    }

    pub fn has_unmerged(&self) -> bool {
        self.entries.iter().any(|e| e.stage() != 0)
    }
}

/// Exclusive lockfile guard for `.git/index.lock`. Automatically cleans up on drop unless committed.
pub struct IndexLock {
    index_path: PathBuf,
    lock_path: PathBuf,
    file: Option<File>,
    committed: bool,
}

impl IndexLock {
    pub fn acquire(index_path: &Path) -> Result<Self> {
        let lock_path = lock_path_for(index_path);
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
            .map_err(|e| {
                if e.kind() == ErrorKind::AlreadyExists {
                    MiniGitError::LockContention {
                        path: lock_path.clone(),
                    }
                } else {
                    MiniGitError::Io(e)
                }
            })?;
        Ok(Self {
            index_path: index_path.to_path_buf(),
            lock_path,
            file: Some(file),
            committed: false,
        })
    }

    pub fn commit(mut self, index: &Index) -> Result<()> {
        let bytes = index.serialize()?;
        let mut file = self
            .file
            .take()
            .ok_or_else(|| MiniGitError::CorruptIndex("lockfile already consumed".into()))?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&self.lock_path, &self.index_path)?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for IndexLock {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.file.take();
            let _ = fs::remove_file(&self.lock_path);
        }
    }
}

fn lock_path_for(index_path: &Path) -> PathBuf {
    let mut os = index_path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

fn read_be_u32(buf: &[u8], offset: usize) -> Result<u32> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| MiniGitError::CorruptIndex("u32 offset overflow".into()))?;
    let slice = buf
        .get(offset..end)
        .ok_or_else(|| MiniGitError::CorruptIndex("truncated u32".into()))?;
    let arr: [u8; 4] = slice
        .try_into()
        .map_err(|_| MiniGitError::CorruptIndex("invalid u32 width".into()))?;
    Ok(u32::from_be_bytes(arr))
}

fn read_be_u16(buf: &[u8], offset: usize) -> Result<u16> {
    let end = offset
        .checked_add(2)
        .ok_or_else(|| MiniGitError::CorruptIndex("u16 offset overflow".into()))?;
    let slice = buf
        .get(offset..end)
        .ok_or_else(|| MiniGitError::CorruptIndex("truncated u16".into()))?;
    let arr: [u8; 2] = slice
        .try_into()
        .map_err(|_| MiniGitError::CorruptIndex("invalid u16 width".into()))?;
    Ok(u16::from_be_bytes(arr))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn padding_covers_1_through_8_nul_bytes() {
        for path_len in 1..=16 {
            let path: String = "a".repeat(path_len);
            let mut idx = Index::new();
            idx.upsert(IndexEntry::from_tree_entry(
                &path,
                TreeMode::Regular,
                Oid::ZERO,
                0,
            ));
            let raw = idx.serialize().expect("serialize");
            let expected_pad = 8 - ((FIXED_ENTRY_LEN + path_len) % 8);
            assert!((1..=8).contains(&expected_pad));
            assert_eq!(
                raw.len(),
                HEADER_LEN + FIXED_ENTRY_LEN + path_len + expected_pad + TRAILER_LEN
            );
            let parsed = Index::parse(&raw).expect("parse");
            assert_eq!(parsed, idx);
        }
        // Specifically verify pad == 1 (path_len = 1) and pad == 8 (path_len = 2).
        let pad_for = |len: usize| 8 - ((FIXED_ENTRY_LEN + len) % 8);
        assert_eq!(pad_for(1), 1);
        assert_eq!(pad_for(2), 8);
    }

    #[test]
    fn skips_optional_extensions_and_rejects_required() {
        let mut idx = Index::new();
        idx.upsert(IndexEntry::from_tree_entry(
            "file.txt",
            TreeMode::Regular,
            Oid::ZERO,
            0,
        ));
        let raw = idx.serialize().expect("serialize");
        let mut with_ext = raw[..raw.len() - TRAILER_LEN].to_vec();
        with_ext.extend_from_slice(b"TREE");
        with_ext.extend_from_slice(&4u32.to_be_bytes());
        with_ext.extend_from_slice(&[1, 2, 3, 4]);
        let checksum = Oid::hash_bytes(&with_ext);
        with_ext.extend_from_slice(checksum.as_bytes());
        assert_eq!(Index::parse(&with_ext).expect("skip TREE"), idx);

        // Lowercase-initial extension is required and must fail cleanly.
        let mut with_req = raw[..raw.len() - TRAILER_LEN].to_vec();
        with_req.extend_from_slice(b"abcd");
        with_req.extend_from_slice(&0u32.to_be_bytes());
        let bad_cs = Oid::hash_bytes(&with_req);
        with_req.extend_from_slice(bad_cs.as_bytes());
        assert!(Index::parse(&with_req).is_err());
    }

    #[test]
    fn detects_checksum_mismatch_and_lock_contention() {
        let mut idx = Index::new();
        idx.upsert(IndexEntry::from_tree_entry(
            "a",
            TreeMode::Regular,
            Oid::ZERO,
            0,
        ));
        let mut raw = idx.serialize().expect("serialize");
        raw[0] ^= 0x01;
        assert!(Index::parse(&raw).is_err());

        let dir = TempDir::new().expect("tempdir");
        let index_path = dir.path().join("index");
        let lock_path = dir.path().join("index.lock");
        fs::write(&lock_path, b"busy").expect("create lock");
        let err = idx.write_atomic(&index_path).expect_err("lock contention");
        assert!(matches!(err, MiniGitError::LockContention { .. }));
        fs::remove_file(&lock_path).expect("cleanup");
        idx.write_atomic(&index_path).expect("write ok");
        assert!(!lock_path.exists());
        assert_eq!(Index::load(&index_path).expect("reload"), idx);
    }

    #[test]
    fn stage_sorting_and_resolution() {
        let mut idx = Index::new();
        idx.upsert(IndexEntry::from_tree_entry(
            "a.txt",
            TreeMode::Regular,
            Oid::ZERO,
            3,
        ));
        idx.upsert(IndexEntry::from_tree_entry(
            "a.txt",
            TreeMode::Regular,
            Oid::ZERO,
            1,
        ));
        idx.upsert(IndexEntry::from_tree_entry(
            "a.txt",
            TreeMode::Regular,
            Oid::ZERO,
            2,
        ));
        assert!(idx.has_unmerged());
        let stages: Vec<u8> = idx.entries.iter().map(IndexEntry::stage).collect();
        assert_eq!(stages, vec![1, 2, 3]);

        idx.set_resolved(IndexEntry::from_tree_entry(
            "a.txt",
            TreeMode::Regular,
            Oid::ZERO,
            0,
        ));
        assert!(!idx.has_unmerged());
        assert_eq!(idx.entries.len(), 1);
        assert_eq!(idx.entries[0].stage(), 0);
    }
}
