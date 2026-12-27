use crate::objects::{ObjectKind, Oid, RawObject};

/// A Git blob holding raw file bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blob {
    pub data: Vec<u8>,
}

impl Blob {
    pub fn new(data: Vec<u8>) -> Self {
        Self { data }
    }

    pub fn oid(&self) -> Oid {
        Oid::hash_object(ObjectKind::Blob, &self.data)
    }

    pub fn to_raw(&self) -> RawObject {
        RawObject::new(ObjectKind::Blob, self.data.clone())
    }
}
