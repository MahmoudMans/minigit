use crate::error::{MiniGitError, Result};
use crate::objects::{ObjectKind, Oid, RawObject};
use crate::repo::Signature;

/// A parsed Git commit object preserving header order and unknown extra headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub tree: Oid,
    pub parents: Vec<Oid>,
    pub author: Signature,
    pub committer: Signature,
    pub extra_headers: Vec<(String, String)>,
    pub message: String,
}

impl Commit {
    pub fn new(
        tree: Oid,
        parents: Vec<Oid>,
        author: Signature,
        committer: Signature,
        message: String,
    ) -> Self {
        Self {
            tree,
            parents,
            author,
            committer,
            extra_headers: Vec::new(),
            message,
        }
    }

    pub fn serialize(&self) -> Vec<u8> {
        let mut out = String::new();
        out.push_str(&format!("tree {}\n", self.tree.to_hex()));
        for parent in &self.parents {
            out.push_str(&format!("parent {}\n", parent.to_hex()));
        }
        out.push_str(&format!("author {}\n", self.author.format_value()));
        out.push_str(&format!("committer {}\n", self.committer.format_value()));
        for (k, v) in &self.extra_headers {
            out.push_str(&format!("{k} {v}\n"));
        }
        out.push('\n');
        out.push_str(&self.message);
        out.into_bytes()
    }

    pub fn parse(body: &[u8]) -> Result<Self> {
        let text = std::str::from_utf8(body)
            .map_err(|_| MiniGitError::InvalidCommit("commit object is not valid UTF-8".into()))?;
        let (headers_section, message) = text.split_once("\n\n").ok_or_else(|| {
            MiniGitError::InvalidCommit("missing blank line separating headers and message".into())
        })?;

        let mut tree: Option<Oid> = None;
        let mut parents = Vec::new();
        let mut author: Option<Signature> = None;
        let mut committer: Option<Signature> = None;
        let mut extra_headers = Vec::new();

        // Handle multi-line extra headers (continuation lines begin with a space).
        let mut lines = headers_section.split('\n').peekable();
        while let Some(line) = lines.next() {
            let (key, val) = line.split_once(' ').ok_or_else(|| {
                MiniGitError::InvalidCommit(format!("malformed header line '{line}'"))
            })?;
            let mut full_val = val.to_string();
            while let Some(next_line) = lines.peek() {
                if next_line.starts_with(' ') {
                    full_val.push('\n');
                    full_val.push_str(next_line);
                    lines.next();
                } else {
                    break;
                }
            }
            match key {
                "tree" => {
                    if tree.is_some() {
                        return Err(MiniGitError::InvalidCommit("duplicate tree header".into()));
                    }
                    tree = Some(Oid::from_hex(&full_val).map_err(|_| {
                        MiniGitError::InvalidCommit(format!("invalid tree oid '{full_val}'"))
                    })?);
                }
                "parent" => {
                    let parent = Oid::from_hex(&full_val).map_err(|_| {
                        MiniGitError::InvalidCommit(format!("invalid parent oid '{full_val}'"))
                    })?;
                    parents.push(parent);
                }
                "author" => {
                    if author.is_some() {
                        return Err(MiniGitError::InvalidCommit(
                            "duplicate author header".into(),
                        ));
                    }
                    author = Some(Signature::parse_value(&full_val).map_err(|_| {
                        MiniGitError::InvalidCommit(format!("invalid author '{full_val}'"))
                    })?);
                }
                "committer" => {
                    if committer.is_some() {
                        return Err(MiniGitError::InvalidCommit(
                            "duplicate committer header".into(),
                        ));
                    }
                    committer = Some(Signature::parse_value(&full_val).map_err(|_| {
                        MiniGitError::InvalidCommit(format!("invalid committer '{full_val}'"))
                    })?);
                }
                other => {
                    extra_headers.push((other.to_string(), full_val));
                }
            }
        }

        Ok(Self {
            tree: tree.ok_or_else(|| MiniGitError::InvalidCommit("missing tree header".into()))?,
            parents,
            author: author
                .ok_or_else(|| MiniGitError::InvalidCommit("missing author header".into()))?,
            committer: committer
                .ok_or_else(|| MiniGitError::InvalidCommit("missing committer header".into()))?,
            extra_headers,
            message: message.to_string(),
        })
    }

    pub fn oid(&self) -> Oid {
        Oid::hash_object(ObjectKind::Commit, &self.serialize())
    }

    pub fn to_raw(&self) -> RawObject {
        RawObject::new(ObjectKind::Commit, self.serialize())
    }

    pub fn subject(&self) -> &str {
        self.message.lines().next().unwrap_or("")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_round_trip_with_extra_headers() {
        let sig = Signature {
            name: "Ada Lovelace".into(),
            email: "ada@example.com".into(),
            timestamp: 1_700_000_000,
            tz_offset: "+0000".into(),
        };
        let tree = Oid::hash_object(ObjectKind::Tree, b"");
        let parent = Oid::hash_object(ObjectKind::Blob, b"p");
        let mut commit = Commit::new(
            tree,
            vec![parent],
            sig.clone(),
            sig,
            "Initial\n\nBody\n".into(),
        );
        commit
            .extra_headers
            .push(("gpgsig".into(), "line1\n line2".into()));

        let bytes = commit.serialize();
        let parsed = Commit::parse(&bytes).expect("parse commit");
        assert_eq!(parsed, commit);
        assert_eq!(parsed.subject(), "Initial");
    }
}
