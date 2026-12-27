use crate::error::{MiniGitError, Result};
use crate::objects::{ObjectKind, Oid, RawObject};
use crate::repo::Signature;

/// A parsed annotated Git tag object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub object: Oid,
    pub object_type: ObjectKind,
    pub tag_name: String,
    pub tagger: Option<Signature>,
    pub message: String,
}

impl Tag {
    pub fn new(
        object: Oid,
        object_type: ObjectKind,
        tag_name: String,
        tagger: Option<Signature>,
        message: String,
    ) -> Self {
        Self {
            object,
            object_type,
            tag_name,
            tagger,
            message,
        }
    }

    pub fn serialize(&self) -> Vec<u8> {
        let mut out = String::new();
        out.push_str(&format!("object {}\n", self.object.to_hex()));
        out.push_str(&format!("type {}\n", self.object_type.as_str()));
        out.push_str(&format!("tag {}\n", self.tag_name));
        if let Some(tagger) = &self.tagger {
            out.push_str(&format!("tagger {}\n", tagger.format_value()));
        }
        out.push('\n');
        out.push_str(&self.message);
        out.into_bytes()
    }

    pub fn parse(body: &[u8]) -> Result<Self> {
        let text = std::str::from_utf8(body)
            .map_err(|_| MiniGitError::InvalidTag("tag object is not valid UTF-8".into()))?;
        let (headers_section, message) = text.split_once("\n\n").ok_or_else(|| {
            MiniGitError::InvalidTag("missing blank line separating headers and message".into())
        })?;

        let mut object: Option<Oid> = None;
        let mut object_type: Option<ObjectKind> = None;
        let mut tag_name: Option<String> = None;
        let mut tagger: Option<Signature> = None;

        for line in headers_section.split('\n') {
            let (key, val) = line.split_once(' ').ok_or_else(|| {
                MiniGitError::InvalidTag(format!("malformed header line '{line}'"))
            })?;
            match key {
                "object" => {
                    if object.is_some() {
                        return Err(MiniGitError::InvalidTag("duplicate object header".into()));
                    }
                    object = Some(Oid::from_hex(val).map_err(|_| {
                        MiniGitError::InvalidTag(format!("invalid object oid '{val}'"))
                    })?);
                }
                "type" => {
                    if object_type.is_some() {
                        return Err(MiniGitError::InvalidTag("duplicate type header".into()));
                    }
                    object_type = Some(ObjectKind::parse(val).map_err(|_| {
                        MiniGitError::InvalidTag(format!("invalid object type '{val}'"))
                    })?);
                }
                "tag" => {
                    if tag_name.is_some() {
                        return Err(MiniGitError::InvalidTag("duplicate tag header".into()));
                    }
                    if val.contains('\r') {
                        return Err(MiniGitError::InvalidTag(format!(
                            "invalid CR byte in tag name '{val}'"
                        )));
                    }
                    tag_name = Some(val.to_string());
                }
                "tagger" => {
                    if tagger.is_some() {
                        return Err(MiniGitError::InvalidTag("duplicate tagger header".into()));
                    }
                    tagger = Some(Signature::parse_value(val).map_err(|_| {
                        MiniGitError::InvalidTag(format!("invalid tagger '{val}'"))
                    })?);
                }
                _ => {}
            }
        }

        Ok(Self {
            object: object
                .ok_or_else(|| MiniGitError::InvalidTag("missing object header".into()))?,
            object_type: object_type
                .ok_or_else(|| MiniGitError::InvalidTag("missing type header".into()))?,
            tag_name: tag_name
                .ok_or_else(|| MiniGitError::InvalidTag("missing tag header".into()))?,
            tagger,
            message: message.to_string(),
        })
    }

    pub fn oid(&self) -> Oid {
        Oid::hash_object(ObjectKind::Tag, &self.serialize())
    }

    pub fn to_raw(&self) -> RawObject {
        RawObject::new(ObjectKind::Tag, self.serialize())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_round_trip() {
        let target = Oid::hash_object(ObjectKind::Commit, b"x");
        let tagger = Signature {
            name: "Tagger".into(),
            email: "tagger@example.com".into(),
            timestamp: 1_700_000_000,
            tz_offset: "+0000".into(),
        };
        let tag = Tag::new(
            target,
            ObjectKind::Commit,
            "v1.0".into(),
            Some(tagger),
            "Release v1.0\n".into(),
        );
        let parsed = Tag::parse(&tag.serialize()).expect("parse tag");
        assert_eq!(parsed, tag);
    }
}
