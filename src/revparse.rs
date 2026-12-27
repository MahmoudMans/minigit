use crate::error::{MiniGitError, Result};
use crate::objects::{Commit, ObjectKind, ObjectStore, Oid, Tag};
use crate::refs::RefStore;
use crate::repo::Repository;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Modifier {
    Caret(usize),
    Tilde(usize),
}

/// Resolve a Git revision expression (`HEAD`, branches, tags, `refs/...`, 40-hex or `>=4`-hex
/// unique prefixes, chained `^`, `^N`, `~`, `~N`, and annotated tag peeling).
pub fn revparse(repo: &Repository, store: &ObjectStore, spec: &str) -> Result<Oid> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err(MiniGitError::InvalidRevision(spec.to_string()));
    }
    let (base, modifiers) = split_modifiers(spec)?;
    let refs = RefStore::new(repo.git_dir().to_path_buf());
    let mut oid = resolve_base(&refs, store, base)?;

    for m in modifiers {
        match m {
            Modifier::Caret(0) => {
                oid = peel_to_commit(store, oid)?;
            }
            Modifier::Caret(n) => {
                let commit_oid = peel_to_commit(store, oid)?;
                let raw = store.read_object(commit_oid)?;
                let commit = Commit::parse(&raw.body)?;
                let idx = n.checked_sub(1).ok_or_else(|| {
                    MiniGitError::InvalidRevision(format!("invalid parent index ^{n} in '{spec}'"))
                })?;
                oid = commit.parents.get(idx).copied().ok_or_else(|| {
                    MiniGitError::InvalidRevision(format!(
                        "commit {} does not have parent #{n} for '{spec}'",
                        commit_oid.short(7)
                    ))
                })?;
            }
            Modifier::Tilde(n) => {
                oid = peel_to_commit(store, oid)?;
                let mut seen = std::collections::HashSet::new();
                for _ in 0..n {
                    if !seen.insert(oid) {
                        return Err(MiniGitError::InvalidRevision(format!(
                            "cyclic commit parent chain for '{spec}'"
                        )));
                    }
                    let raw = store.read_object(oid)?;
                    let commit = Commit::parse(&raw.body)?;
                    oid = commit.parents.first().copied().ok_or_else(|| {
                        MiniGitError::InvalidRevision(format!(
                            "commit {} has no first parent for '{spec}'",
                            oid.short(7)
                        ))
                    })?;
                }
            }
        }
    }
    Ok(oid)
}

/// Follow annotated tag objects until reaching a `Commit`.
pub fn peel_to_commit(store: &ObjectStore, oid: Oid) -> Result<Oid> {
    let mut cur = oid;
    for _ in 0..16 {
        let raw = store.read_object(cur)?;
        match raw.kind {
            ObjectKind::Commit => return Ok(cur),
            ObjectKind::Tag => {
                let tag = Tag::parse(&raw.body)?;
                cur = tag.object;
            }
            other => {
                return Err(MiniGitError::InvalidRevision(format!(
                    "object {} is {other}, expected commit",
                    cur.to_hex()
                )));
            }
        }
    }
    Err(MiniGitError::InvalidRevision(format!(
        "tag peeling depth exceeded for {}",
        oid.to_hex()
    )))
}

/// Follow annotated tag objects and commits until reaching a `Tree`.
pub fn peel_to_tree(store: &ObjectStore, oid: Oid) -> Result<Oid> {
    let mut cur = oid;
    for _ in 0..16 {
        let raw = store.read_object(cur)?;
        match raw.kind {
            ObjectKind::Tree => return Ok(cur),
            ObjectKind::Commit => {
                let commit = Commit::parse(&raw.body)?;
                return Ok(commit.tree);
            }
            ObjectKind::Tag => {
                let tag = Tag::parse(&raw.body)?;
                cur = tag.object;
            }
            other => {
                return Err(MiniGitError::InvalidRevision(format!(
                    "object {} is {other}, expected tree or commit",
                    cur.to_hex()
                )));
            }
        }
    }
    Err(MiniGitError::InvalidRevision(format!(
        "tag peeling depth exceeded for {}",
        oid.to_hex()
    )))
}

fn resolve_base(refs: &RefStore, store: &ObjectStore, base: &str) -> Result<Oid> {
    if base.is_empty() {
        return Err(MiniGitError::InvalidRevision("empty revision base".into()));
    }
    if base == "HEAD" {
        let (_, opt_oid) = refs.resolve_head()?;
        return opt_oid.ok_or_else(|| MiniGitError::RefNotFound("HEAD (unborn branch)".into()));
    }
    if base.starts_with("refs/") {
        if let Some(oid) = refs.read_ref(base)? {
            return Ok(oid);
        }
    }
    for candidate in [
        format!("refs/tags/{base}"),
        format!("refs/heads/{base}"),
        format!("refs/remotes/{base}"),
    ] {
        if let Ok(Some(oid)) = refs.read_ref(&candidate) {
            return Ok(oid);
        }
    }
    if base.len() >= 4 && base.len() <= Oid::HEX_LEN && base.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return store.resolve_prefix(base);
    }
    Err(MiniGitError::InvalidRevision(base.to_string()))
}

fn split_modifiers(spec: &str) -> Result<(&str, Vec<Modifier>)> {
    let first_mod = spec.find(['^', '~']).unwrap_or(spec.len());
    let base = &spec[..first_mod];
    if base.is_empty() {
        return Err(MiniGitError::InvalidRevision(spec.to_string()));
    }
    let rest = &spec[first_mod..];
    let mut modifiers = Vec::new();
    let bytes = rest.as_bytes();
    let mut pos = 0usize;

    while pos < bytes.len() {
        let op = bytes[pos];
        if !matches!(op, b'^' | b'~') {
            return Err(MiniGitError::InvalidRevision(spec.to_string()));
        }
        pos += 1;
        let num_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        let num_str = &rest[num_start..pos];
        let n = if num_str.is_empty() {
            1usize
        } else {
            num_str
                .parse::<usize>()
                .map_err(|_| MiniGitError::InvalidRevision(spec.to_string()))?
        };
        match op {
            b'^' => modifiers.push(Modifier::Caret(n)),
            b'~' => modifiers.push(Modifier::Tilde(n)),
            _ => return Err(MiniGitError::InvalidRevision(spec.to_string())),
        }
    }
    Ok((base, modifiers))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_chained_modifiers() {
        let (base, mods) = split_modifiers("HEAD~3^2~^0").expect("split");
        assert_eq!(base, "HEAD");
        assert_eq!(
            mods,
            vec![
                Modifier::Tilde(3),
                Modifier::Caret(2),
                Modifier::Tilde(1),
                Modifier::Caret(0)
            ]
        );
        assert!(split_modifiers("^1").is_err());
    }
}
