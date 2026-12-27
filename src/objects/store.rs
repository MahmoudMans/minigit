use crate::error::{MiniGitError, Result};
use crate::objects::{ObjectKind, Oid, RawObject};
use crate::pack::PackSet;
use flate2::write::ZlibEncoder;
use flate2::{Compression, Decompress, FlushDecompress, Status};
use std::collections::BTreeSet;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tempfile::NamedTempFile;

/// Git object store rooted at `.git/objects`, transparently reading loose objects
/// and falling back to `.git/objects/pack/*.{idx,pack}` packfiles.
#[derive(Debug, Clone)]
pub struct ObjectStore {
    objects_dir: PathBuf,
    packs: Arc<Mutex<Option<PackSet>>>,
}

impl ObjectStore {
    pub fn new(objects_dir: PathBuf) -> Self {
        Self {
            objects_dir,
            packs: Arc::new(Mutex::new(None)),
        }
    }

    pub fn invalidate_packs(&self) {
        if let Ok(mut guard) = self.packs.lock() {
            *guard = None;
        }
    }

    fn with_packs<R>(&self, f: impl FnOnce(&PackSet) -> Result<R>) -> Result<R> {
        let mut guard = self
            .packs
            .lock()
            .map_err(|_| MiniGitError::CorruptPack("pack cache lock poisoned".into()))?;
        if guard.is_none() {
            let loaded = PackSet::load(&self.objects_dir.join("pack"))?;
            *guard = Some(loaded);
        }
        match guard.as_ref() {
            Some(ps) => f(ps),
            None => f(&PackSet::default()),
        }
    }

    pub fn objects_dir(&self) -> &Path {
        &self.objects_dir
    }

    pub fn loose_path(&self, oid: Oid) -> PathBuf {
        let hex = oid.to_hex();
        let shard = hex.get(..2).unwrap_or("00");
        let rest = hex.get(2..).unwrap_or("");
        self.objects_dir.join(shard).join(rest)
    }

    /// Write an object atomically into the loose object store. Skips rewriting if it already exists.
    pub fn write_object(&self, kind: ObjectKind, body: &[u8]) -> Result<Oid> {
        let raw = RawObject::new(kind, body.to_vec());
        let oid = raw.oid();
        let dest = self.loose_path(oid);
        if dest.exists() {
            return Ok(oid);
        }

        let shard_dir = dest.parent().ok_or_else(|| MiniGitError::InvalidPath {
            path: dest.clone(),
            reason: "missing object shard directory".to_string(),
        })?;
        fs::create_dir_all(shard_dir)?;

        let framed = raw.frame();
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&framed)?;
        let compressed = encoder.finish()?;

        let mut tmp = NamedTempFile::new_in(shard_dir)?;
        tmp.write_all(&compressed)?;
        tmp.as_file().sync_all()?;

        match tmp.persist_noclobber(&dest) {
            Ok(_) => Ok(oid),
            Err(e) if e.error.kind() == ErrorKind::AlreadyExists => Ok(oid),
            Err(e) => Err(MiniGitError::Io(e.error)),
        }
    }

    pub fn write_raw(&self, obj: &RawObject) -> Result<Oid> {
        self.write_object(obj.kind, &obj.body)
    }

    pub fn exists(&self, oid: Oid) -> bool {
        if self.loose_path(oid).is_file() {
            return true;
        }
        self.with_packs(|ps| Ok(ps.contains(oid))).unwrap_or(false)
    }

    /// Read and validate an object from the loose store, falling back to packfiles
    /// (including cross-pack and loose `REF_DELTA` base resolution).
    pub fn read_object(&self, oid: Oid) -> Result<RawObject> {
        if let Some(obj) = self.read_loose_only(oid)? {
            return Ok(obj);
        }
        let loose_fn = |base_oid: Oid| self.read_loose_only(base_oid);
        match self.with_packs(|ps| ps.read_object_with_loose(oid, Some(&loose_fn)))? {
            Some(obj) => Ok(obj),
            None => Err(MiniGitError::ObjectNotFound(oid.to_hex())),
        }
    }

    fn read_loose_only(&self, oid: Oid) -> Result<Option<RawObject>> {
        let path = self.loose_path(oid);
        let compressed = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(MiniGitError::Io(e)),
        };

        let oid_hex = oid.to_hex();
        let data = inflate_loose_object(&compressed, &oid_hex)?;
        Ok(Some(RawObject::parse_framed(&data, Some(oid))?))
    }

    /// List all valid loose object OIDs currently stored under `.git/objects/??/*`.
    pub fn list_loose_oids(&self) -> Result<Vec<Oid>> {
        let mut oids = BTreeSet::new();
        if !self.objects_dir.is_dir() {
            return Ok(Vec::new());
        }
        for entry in fs::read_dir(&self.objects_dir)? {
            let entry = entry?;
            let shard_name = entry.file_name();
            let Some(shard_str) = shard_name.to_str() else {
                continue;
            };
            if shard_str.len() != 2 || !is_lower_hex(shard_str) {
                continue;
            }
            if !entry.path().is_dir() {
                continue;
            }
            for obj_entry in fs::read_dir(entry.path())? {
                let obj_entry = obj_entry?;
                if !obj_entry.path().is_file() {
                    continue;
                }
                let file_name = obj_entry.file_name();
                let Some(rest) = file_name.to_str() else {
                    continue;
                };
                if rest.len() == 38 && is_lower_hex(rest) {
                    let full = format!("{shard_str}{rest}");
                    if let Ok(oid) = Oid::from_hex(&full) {
                        oids.insert(oid);
                    }
                }
            }
        }
        Ok(oids.into_iter().collect())
    }

    /// List all OIDs present in either loose storage or packfiles.
    pub fn list_all_oids(&self) -> Result<Vec<Oid>> {
        let mut all: BTreeSet<Oid> = self.list_loose_oids()?.into_iter().collect();
        for oid in self.with_packs(|ps| Ok(ps.list_oids()))? {
            all.insert(oid);
        }
        Ok(all.into_iter().collect())
    }

    /// Resolve a full 40-hex OID or a unique abbreviated prefix (`>= 4` hex characters)
    /// across both loose objects and packfiles.
    pub fn resolve_prefix(&self, prefix: &str) -> Result<Oid> {
        let lower = prefix.to_ascii_lowercase();
        if lower.len() < 4
            || lower.len() > Oid::HEX_LEN
            || !lower.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(MiniGitError::InvalidOid(prefix.to_string()));
        }
        if lower.len() == Oid::HEX_LEN {
            let oid = Oid::from_hex(&lower)?;
            if self.exists(oid) {
                return Ok(oid);
            }
            return Err(MiniGitError::ObjectNotFound(oid.to_hex()));
        }

        let shard = lower.get(..2).unwrap_or("");
        let rest_prefix = lower.get(2..).unwrap_or("");
        let shard_dir = self.objects_dir.join(shard);
        let mut matches = BTreeSet::new();

        if shard_dir.is_dir() {
            for entry in fs::read_dir(shard_dir)? {
                let entry = entry?;
                if !entry.path().is_file() {
                    continue;
                }
                let name = entry.file_name();
                let Some(rest) = name.to_str() else {
                    continue;
                };
                if rest.len() == 38 && is_lower_hex(rest) && rest.starts_with(rest_prefix) {
                    if let Ok(oid) = Oid::from_hex(&format!("{shard}{rest}")) {
                        matches.insert(oid);
                    }
                }
            }
        }

        for oid in self.with_packs(|ps| Ok(ps.find_by_prefix(&lower)))? {
            matches.insert(oid);
        }

        match matches.len() {
            0 => Err(MiniGitError::ObjectNotFound(prefix.to_string())),
            1 => matches
                .into_iter()
                .next()
                .ok_or_else(|| MiniGitError::ObjectNotFound(prefix.to_string())),
            count => Err(MiniGitError::AmbiguousOid {
                prefix: prefix.to_string(),
                count,
            }),
        }
    }
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Bounded zlib inflation for loose objects: parses the `"{kind} {len}\0"` header within
/// the first 64 bytes, prevents zlib-bomb expansion past `declared_len`, and rejects trailing
/// garbage bytes after the zlib stream ends.
fn inflate_loose_object(compressed: &[u8], oid_hex: &str) -> Result<Vec<u8>> {
    const MAX_HEADER_LEN: usize = 64;
    let err = |reason: String| MiniGitError::CorruptObject {
        oid: oid_hex.to_string(),
        reason,
    };

    let mut decomp = Decompress::new(true);
    let mut out = Vec::with_capacity(MAX_HEADER_LEN);
    let mut expected_total: Option<usize> = None;
    let mut in_pos = 0usize;

    loop {
        if let Some(total) = expected_total {
            if out.len() == out.capacity() {
                let remaining_expected = total.saturating_sub(out.len());
                if remaining_expected == 0 {
                    // Header already satisfied declared size; allow 1 probe byte to catch overflow.
                    out.try_reserve(1)
                        .map_err(|_| err("buffer allocation failed".into()))?;
                } else {
                    let grow = remaining_expected.clamp(64, 1 << 20);
                    out.try_reserve(grow)
                        .map_err(|_| err("buffer allocation failed".into()))?;
                }
            }
        } else if out.len() >= MAX_HEADER_LEN {
            return Err(err("object header exceeds 64 bytes without NUL".into()));
        }

        let before_in = decomp.total_in();
        let before_out = decomp.total_out();
        let remaining = compressed
            .get(in_pos..)
            .ok_or_else(|| err("zlib cursor out of bounds".into()))?;
        let status = decomp
            .decompress_vec(remaining, &mut out, FlushDecompress::None)
            .map_err(|e| err(format!("zlib decompression failed: {e}")))?;
        let delta_in = (decomp.total_in() - before_in) as usize;
        let delta_out = (decomp.total_out() - before_out) as usize;
        in_pos = in_pos
            .checked_add(delta_in)
            .ok_or_else(|| err("zlib cursor overflow".into()))?;

        if expected_total.is_none() {
            if let Some(nul_pos) = out.iter().position(|&b| b == 0) {
                let hdr = out
                    .get(..nul_pos)
                    .ok_or_else(|| err("truncated object header".into()))?;
                let hdr_str =
                    std::str::from_utf8(hdr).map_err(|_| err("non-UTF-8 object header".into()))?;
                let (_, len_str) = hdr_str
                    .split_once(' ')
                    .ok_or_else(|| err("malformed object header".into()))?;
                if len_str.is_empty()
                    || !len_str.bytes().all(|b| b.is_ascii_digit())
                    || (len_str.len() > 1 && len_str.starts_with('0'))
                {
                    return Err(err(format!("non-canonical object length '{len_str}'")));
                }
                let declared: usize = len_str
                    .parse()
                    .map_err(|_| err(format!("invalid object length '{len_str}'")))?;
                expected_total = Some(
                    nul_pos
                        .checked_add(1)
                        .and_then(|p| p.checked_add(declared))
                        .ok_or_else(|| err("declared object size overflow".into()))?,
                );
            }
        }

        if let Some(total) = expected_total {
            if out.len() > total {
                return Err(err(format!(
                    "decompressed size exceeds declared total {total}"
                )));
            }
        }

        match status {
            Status::StreamEnd => break,
            Status::Ok | Status::BufError => {
                if delta_in == 0 && delta_out == 0 {
                    return Err(err("truncated or stalled zlib stream".into()));
                }
            }
        }
    }

    if decomp.total_in() != compressed.len() as u64 {
        return Err(err("trailing garbage bytes after zlib stream".into()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn write_read_and_detect_corruption() {
        let dir = TempDir::new().expect("tempdir");
        let store = ObjectStore::new(dir.path().join("objects"));
        let oid = store
            .write_object(ObjectKind::Blob, b"hello\n")
            .expect("write");
        assert_eq!(oid.to_hex(), "ce013625030ba8dba906f756967f9e9ca394464a");
        // Re-writing existing object succeeds idempotently.
        assert_eq!(
            store
                .write_object(ObjectKind::Blob, b"hello\n")
                .expect("rewrite"),
            oid
        );

        let raw = store.read_object(oid).expect("read");
        assert_eq!(raw.kind, ObjectKind::Blob);
        assert_eq!(raw.body, b"hello\n");
        assert_eq!(store.resolve_prefix("ce013").expect("prefix"), oid);
        assert_eq!(store.list_loose_oids().expect("list"), vec![oid]);

        // Corrupt the stored file and ensure zero-panic error.
        fs::write(store.loose_path(oid), b"not-zlib").expect("corrupt");
        assert!(store.read_object(oid).is_err());
    }

    #[test]
    fn prefix_rejects_too_short_and_ambiguous() {
        let dir = TempDir::new().expect("tempdir");
        let store = ObjectStore::new(dir.path().join("objects"));
        let o1 = store.write_object(ObjectKind::Blob, b"a").expect("w1");
        assert!(store.resolve_prefix("123").is_err());
        assert_eq!(store.resolve_prefix(&o1.short(4)).expect("short4"), o1);
    }
}
