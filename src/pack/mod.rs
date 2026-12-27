pub mod delta;
pub mod idx;
pub mod packfile;
pub mod writer;

pub use delta::{apply_delta, create_delta, decode_ofs_delta_varint, encode_ofs_delta_varint};
pub use idx::{IdxEntry, PackIndex};
pub use packfile::{PackFile, VerifyEntry, LRU_CACHE_CAPACITY, MAX_DELTA_DEPTH};
pub use writer::{PackWriter, WrittenPack};

use crate::error::Result;
use crate::objects::{Oid, RawObject};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// Collection of all `.pack`/`.idx` v2 pairs loaded from `.git/objects/pack`.
#[derive(Debug, Default)]
pub struct PackSet {
    packs: Vec<PackFile>,
}

impl PackSet {
    pub fn load(pack_dir: &Path) -> Result<Self> {
        let mut idx_paths = Vec::new();
        if pack_dir.is_dir() {
            for entry in fs::read_dir(pack_dir)? {
                let entry = entry?;
                let path = entry.path();
                if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("idx") {
                    idx_paths.push(path);
                }
            }
        }
        idx_paths.sort();

        let mut packs = Vec::with_capacity(idx_paths.len());
        for idx_path in idx_paths {
            if idx_path.with_extension("pack").is_file() {
                packs.push(PackFile::open(&idx_path)?);
            }
        }
        Ok(Self { packs })
    }

    pub fn packs(&self) -> &[PackFile] {
        &self.packs
    }

    pub fn contains(&self, oid: Oid) -> bool {
        self.packs.iter().any(|p| p.contains(oid))
    }

    pub fn read_object(&self, oid: Oid) -> Result<Option<RawObject>> {
        self.read_object_with_loose(oid, None)
    }

    /// Read an object across packs, allowing `REF_DELTA` bases to resolve from other packs
    /// or from an optional loose-object reader closure.
    pub fn read_object_with_loose(
        &self,
        oid: Oid,
        loose: Option<&dyn Fn(Oid) -> Result<Option<RawObject>>>,
    ) -> Result<Option<RawObject>> {
        self.read_object_inner(oid, loose, 0)
    }

    fn read_object_inner(
        &self,
        oid: Oid,
        loose: Option<&dyn Fn(Oid) -> Result<Option<RawObject>>>,
        depth: usize,
    ) -> Result<Option<RawObject>> {
        if depth > MAX_DELTA_DEPTH {
            return Err(crate::error::MiniGitError::DeltaDepthExceeded(
                MAX_DELTA_DEPTH,
            ));
        }
        for (i, pack) in self.packs.iter().enumerate() {
            if !pack.contains(oid) {
                continue;
            }
            let fallback = |base_oid: Oid| -> Result<Option<RawObject>> {
                if let Some(loose_fn) = loose {
                    if let Some(obj) = loose_fn(base_oid)? {
                        return Ok(Some(obj));
                    }
                }
                for (j, other) in self.packs.iter().enumerate() {
                    if j != i && other.contains(base_oid) {
                        return self.read_object_inner(base_oid, loose, depth + 1);
                    }
                }
                Ok(None)
            };
            if let Some(obj) = pack.read_object_with_fallback(oid, Some(&fallback))? {
                return Ok(Some(obj));
            }
        }
        Ok(None)
    }

    pub fn find_by_prefix(&self, prefix: &str) -> Vec<Oid> {
        let mut matches = BTreeSet::new();
        for pack in &self.packs {
            for oid in pack.find_by_prefix(prefix) {
                matches.insert(oid);
            }
        }
        matches.into_iter().collect()
    }

    pub fn list_oids(&self) -> Vec<Oid> {
        let mut all = BTreeSet::new();
        for pack in &self.packs {
            for e in pack.index().entries() {
                all.insert(e.oid);
            }
        }
        all.into_iter().collect()
    }
}
