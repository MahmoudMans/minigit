pub mod blob;
pub mod commit;
pub mod oid;
pub mod store;
pub mod tag;
pub mod tree;

pub use blob::Blob;
pub use commit::Commit;
pub use oid::Oid;
pub use store::ObjectStore;
pub use tag::Tag;
pub use tree::{
    build_tree_from_flat_entries, cmp_tree_entries, flatten_tree, Tree, TreeEntry, TreeMode,
};

use crate::error::{MiniGitError, Result};
use std::fmt;

/// Supported Git object kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ObjectKind {
    Commit = 1,
    Tree = 2,
    Blob = 3,
    Tag = 4,
}

impl ObjectKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Tree => "tree",
            Self::Blob => "blob",
            Self::Tag => "tag",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "commit" => Ok(Self::Commit),
            "tree" => Ok(Self::Tree),
            "blob" => Ok(Self::Blob),
            "tag" => Ok(Self::Tag),
            other => Err(MiniGitError::CorruptObject {
                oid: String::new(),
                reason: format!("unknown object type '{other}'"),
            }),
        }
    }

    pub fn from_pack_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Commit),
            2 => Some(Self::Tree),
            3 => Some(Self::Blob),
            4 => Some(Self::Tag),
            _ => None,
        }
    }

    pub fn pack_code(self) -> u8 {
        self as u8
    }
}

impl fmt::Display for ObjectKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Decoded raw object consisting of its kind and uncompressed payload body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawObject {
    pub kind: ObjectKind,
    pub body: Vec<u8>,
}

impl RawObject {
    pub fn new(kind: ObjectKind, body: Vec<u8>) -> Self {
        Self { kind, body }
    }

    pub fn oid(&self) -> Oid {
        Oid::hash_object(self.kind, &self.body)
    }

    /// Encode with Git's `"{kind} {len}\0{body}"` framing.
    pub fn frame(&self) -> Vec<u8> {
        let header = format!("{} {}\0", self.kind.as_str(), self.body.len());
        let mut out = Vec::with_capacity(header.len() + self.body.len());
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(&self.body);
        out
    }

    /// Parse Git's `"{kind} {len}\0{body}"` framing with strict length validation.
    pub fn parse_framed(data: &[u8], expected_oid: Option<Oid>) -> Result<Self> {
        let oid_str = expected_oid.map(|o| o.to_hex()).unwrap_or_default();
        let nul_pos =
            data.iter()
                .position(|&b| b == 0)
                .ok_or_else(|| MiniGitError::CorruptObject {
                    oid: oid_str.clone(),
                    reason: "missing NUL separator in object header".to_string(),
                })?;
        let header = data
            .get(..nul_pos)
            .ok_or_else(|| MiniGitError::CorruptObject {
                oid: oid_str.clone(),
                reason: "truncated object header".to_string(),
            })?;
        let header_str = std::str::from_utf8(header).map_err(|_| MiniGitError::CorruptObject {
            oid: oid_str.clone(),
            reason: "non-UTF-8 object header".to_string(),
        })?;
        let (kind_str, len_str) =
            header_str
                .split_once(' ')
                .ok_or_else(|| MiniGitError::CorruptObject {
                    oid: oid_str.clone(),
                    reason: "malformed object header".to_string(),
                })?;
        let kind = ObjectKind::parse(kind_str).map_err(|_| MiniGitError::CorruptObject {
            oid: oid_str.clone(),
            reason: format!("unknown object type '{kind_str}'"),
        })?;
        if len_str.is_empty()
            || !len_str.bytes().all(|b| b.is_ascii_digit())
            || (len_str.len() > 1 && len_str.starts_with('0'))
        {
            return Err(MiniGitError::CorruptObject {
                oid: oid_str,
                reason: format!("non-canonical object length '{len_str}'"),
            });
        }
        let declared_len: usize = len_str.parse().map_err(|_| MiniGitError::CorruptObject {
            oid: oid_str.clone(),
            reason: format!("invalid object length '{len_str}'"),
        })?;
        let body_start = nul_pos
            .checked_add(1)
            .ok_or_else(|| MiniGitError::CorruptObject {
                oid: oid_str.clone(),
                reason: "header length overflow".to_string(),
            })?;
        let body = data
            .get(body_start..)
            .ok_or_else(|| MiniGitError::CorruptObject {
                oid: oid_str.clone(),
                reason: "truncated object body".to_string(),
            })?;
        if body.len() != declared_len {
            return Err(MiniGitError::CorruptObject {
                oid: oid_str,
                reason: format!(
                    "declared length {declared_len} does not match actual length {}",
                    body.len()
                ),
            });
        }
        if let Some(expected) = expected_oid {
            let actual = Oid::hash_bytes(data);
            if actual != expected {
                return Err(MiniGitError::CorruptObject {
                    oid: expected.to_hex(),
                    reason: format!("SHA-1 mismatch (computed {})", actual.to_hex()),
                });
            }
        }
        Ok(Self {
            kind,
            body: body.to_vec(),
        })
    }
}
