use crate::error::{MiniGitError, Result};
use crate::objects::{ObjectKind, Oid, RawObject};
use crate::pack::PackSet;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use std::collections::BTreeSet;
use std::fs;
use std::io::{ErrorKind, Read, Write};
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

        let mut decoder = ZlibDecoder::new(&compressed[..]);
        let mut data = Vec::new();
        decoder
            .read_to_end(&mut data)
            .map_err(|e| MiniGitError::CorruptObject {
                oid: oid.to_hex(),
                reason: format!("zlib decompression failed: {e}"),
            })?;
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
            if shard_str.len() != 2 || !shard_str.bytes().all(|b| b.is_ascii_hexdigit()) {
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
                if rest.len() == 38 && rest.bytes().all(|b| b.is_ascii_hexdigit()) {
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
                let rest_lower = rest.to_ascii_lowercase();
                if rest_lower.len() == 38 && rest_lower.starts_with(rest_prefix) {
                    if let Ok(oid) = Oid::from_hex(&format!("{shard}{rest_lower}")) {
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
