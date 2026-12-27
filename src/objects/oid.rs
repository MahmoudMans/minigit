use crate::error::{MiniGitError, Result};
use crate::objects::ObjectKind;
use sha1::{Digest, Sha1};
use std::fmt;
use std::str::FromStr;

/// 20-byte SHA-1 Git object identifier.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Oid([u8; 20]);

impl Oid {
    pub const ZERO: Self = Self([0u8; 20]);
    pub const BYTE_LEN: usize = 20;
    pub const HEX_LEN: usize = 40;

    pub const fn from_bytes(bytes: [u8; 20]) -> Self {
        Self(bytes)
    }

    pub fn try_from_slice(slice: &[u8]) -> Result<Self> {
        let arr: [u8; 20] = slice.try_into().map_err(|_| {
            MiniGitError::InvalidOid(format!("expected 20 bytes, got {}", slice.len()))
        })?;
        Ok(Self(arr))
    }

    pub fn as_bytes(&self) -> &[u8; 20] {
        &self.0
    }

    /// Compute the SHA-1 OID for `"{kind} {body.len()}\0{body}"`.
    pub fn hash_object(kind: ObjectKind, body: &[u8]) -> Self {
        let mut hasher = Sha1::new();
        let header = format!("{} {}\0", kind.as_str(), body.len());
        hasher.update(header.as_bytes());
        hasher.update(body);
        let digest = hasher.finalize();
        let mut out = [0u8; 20];
        out.copy_from_slice(&digest);
        Self(out)
    }

    /// Compute the raw SHA-1 digest of arbitrary bytes.
    pub fn hash_bytes(data: &[u8]) -> Self {
        let digest = Sha1::digest(data);
        let mut out = [0u8; 20];
        out.copy_from_slice(&digest);
        Self(out)
    }

    /// Parse a full 40-character hexadecimal OID (case-insensitive).
    pub fn from_hex(s: &str) -> Result<Self> {
        if s.len() != Self::HEX_LEN {
            return Err(MiniGitError::InvalidOid(s.to_string()));
        }
        let mut bytes = [0u8; 20];
        hex::decode_to_slice(s, &mut bytes).map_err(|_| MiniGitError::InvalidOid(s.to_string()))?;
        Ok(Self(bytes))
    }

    pub fn to_hex(self) -> String {
        hex::encode(self.0)
    }

    pub fn short(self, len: usize) -> String {
        let full = self.to_hex();
        let clamped = len.min(full.len());
        full.get(..clamped).unwrap_or(&full).to_string()
    }

    /// Return `true` if `self` matches the lowercase/uppercase hex prefix (even or odd length).
    pub fn matches_hex_prefix(self, prefix: &str) -> bool {
        if prefix.len() > Self::HEX_LEN || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        let full = self.to_hex();
        full.starts_with(&prefix.to_ascii_lowercase())
    }
}

impl fmt::Display for Oid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for Oid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Oid({})", self.to_hex())
    }
}

impl FromStr for Oid {
    type Err = MiniGitError;

    fn from_str(s: &str) -> Result<Self> {
        Self::from_hex(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_blob_matches_known_git_sha1() {
        let oid = Oid::hash_object(ObjectKind::Blob, b"");
        assert_eq!(oid.to_hex(), "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");
    }

    #[test]
    fn hello_blob_matches_known_git_sha1() {
        let oid = Oid::hash_object(ObjectKind::Blob, b"hello\n");
        assert_eq!(oid.to_hex(), "ce013625030ba8dba906f756967f9e9ca394464a");
    }

    #[test]
    fn hex_round_trip_and_prefix() {
        let oid = Oid::from_hex("CE013625030BA8DBA906F756967F9E9CA394464A").expect("hex");
        assert_eq!(oid.to_hex(), "ce013625030ba8dba906f756967f9e9ca394464a");
        assert!(oid.matches_hex_prefix("ce013"));
        assert!(oid.matches_hex_prefix("CE01"));
        assert!(!oid.matches_hex_prefix("ce014"));
        assert!(!oid.matches_hex_prefix("zzzz"));
        assert!(Oid::from_hex("ce01").is_err());
    }
}
