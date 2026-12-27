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
        let mut visiting_oids = Vec::new();
        Ok(self
            .read_object_inner(oid, loose, 0, &mut visiting_oids)?
            .map(|(raw, _)| raw))
    }

    fn read_object_inner(
        &self,
        oid: Oid,
        loose: Option<&dyn Fn(Oid) -> Result<Option<RawObject>>>,
        depth: usize,
        visiting_oids: &mut Vec<Oid>,
    ) -> Result<Option<(RawObject, usize)>> {
        if depth > MAX_DELTA_DEPTH {
            return Err(crate::error::MiniGitError::DeltaDepthExceeded(
                MAX_DELTA_DEPTH,
            ));
        }
        if visiting_oids.contains(&oid) {
            return Err(crate::error::MiniGitError::CorruptPack(format!(
                "cyclic cross-pack REF_DELTA detected at {}",
                oid.to_hex()
            )));
        }
        for (i, pack) in self.packs.iter().enumerate() {
            if !pack.contains(oid) {
                continue;
            }
            let fallback = |base_oid: Oid, next_depth: usize, v_oids: &mut Vec<Oid>| {
                if let Some(loose_fn) = loose {
                    if let Some(obj) = loose_fn(base_oid)? {
                        return Ok(Some((obj, 0)));
                    }
                }
                for (j, other) in self.packs.iter().enumerate() {
                    if j != i && other.contains(base_oid) {
                        return self.read_object_inner(base_oid, loose, next_depth, v_oids);
                    }
                }
                Ok(None)
            };
            if let Some(res) =
                pack.read_object_with_depth_fallback(oid, depth, visiting_oids, Some(&fallback))?
            {
                return Ok(Some(res));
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
