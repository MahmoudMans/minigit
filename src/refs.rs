use crate::error::{MiniGitError, Result};
use crate::objects::{ObjectKind, ObjectStore, Oid, Tag};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

/// State of `.git/HEAD`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadState {
    Symbolic(String),
    Detached(Oid),
}

/// Manages `.git/HEAD`, loose refs under `.git/refs/`, and `.git/packed-refs`.
#[derive(Debug, Clone)]
pub struct RefStore {
    git_dir: PathBuf,
}

impl RefStore {
    pub fn new(git_dir: PathBuf) -> Self {
        Self { git_dir }
    }

    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    pub fn packed_refs_path(&self) -> PathBuf {
        self.git_dir.join("packed-refs")
    }

    pub fn read_head(&self) -> Result<HeadState> {
        let content = fs::read_to_string(self.git_dir.join("HEAD"))?;
        let trimmed = content.trim();
        if let Some(target) = trimmed.strip_prefix("ref:") {
            let ref_name = target.trim();
            validate_ref_name(ref_name)?;
            Ok(HeadState::Symbolic(ref_name.to_string()))
        } else {
            let oid = Oid::from_hex(trimmed)
                .map_err(|_| MiniGitError::InvalidRef(format!("HEAD ({trimmed})")))?;
            Ok(HeadState::Detached(oid))
        }
    }

    /// Return `(symbolic_ref_if_any, resolved_oid_if_exists)`.
    pub fn resolve_head(&self) -> Result<(Option<String>, Option<Oid>)> {
        match self.read_head()? {
            HeadState::Symbolic(ref_name) => {
                let oid = self.read_ref(&ref_name)?;
                Ok((Some(ref_name), oid))
            }
            HeadState::Detached(oid) => Ok((None, Some(oid))),
        }
    }

    pub fn current_branch(&self) -> Result<Option<String>> {
        match self.read_head()? {
            HeadState::Symbolic(ref_name) => {
                Ok(ref_name.strip_prefix("refs/heads/").map(str::to_string))
            }
            HeadState::Detached(_) => Ok(None),
        }
    }

    pub fn write_head_symbolic(&self, ref_name: &str) -> Result<()> {
        validate_ref_name(ref_name)?;
        write_ref_file_atomic(
            &self.git_dir.join("HEAD"),
            format!("ref: {ref_name}\n").as_bytes(),
        )
    }

    pub fn write_head_detached(&self, oid: Oid) -> Result<()> {
        write_ref_file_atomic(
            &self.git_dir.join("HEAD"),
            format!("{}\n", oid.to_hex()).as_bytes(),
        )
    }

    /// Read a ref by full name (e.g. `"refs/heads/main"`), checking loose refs first
    /// (following symbolic chains) and falling back to `.git/packed-refs`.
    pub fn read_ref(&self, ref_name: &str) -> Result<Option<Oid>> {
        self.read_ref_depth(ref_name, 0)
    }

    fn read_ref_depth(&self, ref_name: &str, depth: usize) -> Result<Option<Oid>> {
        if depth > 8 {
            return Err(MiniGitError::InvalidRef(format!(
                "symbolic ref loop at '{ref_name}'"
            )));
        }
        validate_ref_name(ref_name)?;
        let loose_path = self.git_dir.join(ref_name);
        if loose_path.is_file() {
            let content = fs::read_to_string(loose_path)?;
            let trimmed = content.trim();
            if let Some(target) = trimmed.strip_prefix("ref:") {
                return self.read_ref_depth(target.trim(), depth + 1);
            }
            let oid = Oid::from_hex(trimmed)
                .map_err(|_| MiniGitError::InvalidRef(format!("{ref_name} ({trimmed})")))?;
            return Ok(Some(oid));
        }
        let packed = self.read_packed_refs()?;
        Ok(packed.get(ref_name).map(|(oid, _)| *oid))
    }

    /// Write a loose ref atomically via `<ref>.lock` (`create_new(true)`).
    pub fn write_ref(&self, ref_name: &str, oid: Oid) -> Result<()> {
        validate_ref_name(ref_name)?;
        let path = self.git_dir.join(ref_name);
        write_ref_file_atomic(&path, format!("{}\n", oid.to_hex()).as_bytes())
    }

    /// Delete a ref from loose storage and/or `.git/packed-refs`.
    pub fn delete_ref(&self, ref_name: &str) -> Result<()> {
        validate_ref_name(ref_name)?;
        let loose_path = self.git_dir.join(ref_name);
        let mut removed = false;
        if loose_path.is_file() {
            fs::remove_file(&loose_path)?;
            removed = true;
            prune_empty_ref_dirs(&self.git_dir.join("refs"), loose_path.parent());
        }

        let mut packed = self.read_packed_refs()?;
        if packed.remove(ref_name).is_some() {
            write_packed_refs_atomic(&self.packed_refs_path(), &packed)?;
            removed = true;
        }

        if !removed {
            return Err(MiniGitError::RefNotFound(ref_name.to_string()));
        }
        Ok(())
    }

    /// Parse `.git/packed-refs`, ignoring `#` comment lines and attaching `^<oid>` peeled targets
    /// to the preceding ref entry.
    pub fn read_packed_refs(&self) -> Result<BTreeMap<String, (Oid, Option<Oid>)>> {
        let path = self.packed_refs_path();
        let content = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => return Err(MiniGitError::Io(e)),
        };

        let mut map: BTreeMap<String, (Oid, Option<Oid>)> = BTreeMap::new();
        let mut last_ref: Option<String> = None;

        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(peeled_hex) = line.strip_prefix('^') {
                if let Some(ref key) = last_ref {
                    let peeled = Oid::from_hex(peeled_hex.trim()).map_err(|_| {
                        MiniGitError::InvalidRef(format!("bad peeled ref '{line}'"))
                    })?;
                    if let Some(entry) = map.get_mut(key) {
                        entry.1 = Some(peeled);
                    }
                }
                continue;
            }
            let Some((oid_str, ref_name)) = line.split_once(' ') else {
                continue;
            };
            let oid = Oid::from_hex(oid_str.trim())
                .map_err(|_| MiniGitError::InvalidRef(format!("bad packed-refs line '{line}'")))?;
            let name = ref_name.trim().to_string();
            map.insert(name.clone(), (oid, None));
            last_ref = Some(name);
        }
        Ok(map)
    }

    /// List all refs starting with `prefix` (e.g. `"refs/heads/"` or `"refs/tags/"`).
    /// Loose refs override entries in `.git/packed-refs`.
    pub fn list_refs(&self, prefix: &str) -> Result<BTreeMap<String, Oid>> {
        let mut out = BTreeMap::new();
        for (name, (oid, _)) in self.read_packed_refs()? {
            if name.starts_with(prefix) {
                out.insert(name, oid);
            }
        }
        let refs_dir = self.git_dir.join("refs");
        if refs_dir.is_dir() {
            for entry in WalkDir::new(&refs_dir).follow_links(false) {
                let entry = entry.map_err(|e| MiniGitError::Io(e.into()))?;
                if !entry.file_type().is_file() {
                    continue;
                }
                let Ok(rel) = entry.path().strip_prefix(&self.git_dir) else {
                    continue;
                };
                let name = path_to_ref_name(rel);
                if name.ends_with(".lock") || !name.starts_with(prefix) {
                    continue;
                }
                if let Some(oid) = self.read_ref(&name)? {
                    out.insert(name, oid);
                }
            }
        }
        Ok(out)
    }

    pub fn list_all_refs(&self) -> Result<BTreeMap<String, Oid>> {
        self.list_refs("refs/")
    }

    pub fn list_branches(&self) -> Result<BTreeMap<String, Oid>> {
        let mut out = BTreeMap::new();
        for (full, oid) in self.list_refs("refs/heads/")? {
            if let Some(short) = full.strip_prefix("refs/heads/") {
                out.insert(short.to_string(), oid);
            }
        }
        Ok(out)
    }

    pub fn list_tags(&self) -> Result<BTreeMap<String, Oid>> {
        let mut out = BTreeMap::new();
        for (full, oid) in self.list_refs("refs/tags/")? {
            if let Some(short) = full.strip_prefix("refs/tags/") {
                out.insert(short.to_string(), oid);
            }
        }
        Ok(out)
    }

    /// Pack all loose refs into `.git/packed-refs` atomically and remove packed loose files.
    /// Writes `^<peeled>` lines for annotated tag objects.
    pub fn pack_refs(&self, store: &ObjectStore) -> Result<usize> {
        let all = self.list_all_refs()?;
        let mut packed = BTreeMap::new();
        for (name, oid) in &all {
            let peeled = peel_tag_if_annotated(store, *oid)?;
            packed.insert(name.clone(), (*oid, peeled));
        }
        write_packed_refs_atomic(&self.packed_refs_path(), &packed)?;

        let mut pruned = 0usize;
        let refs_dir = self.git_dir.join("refs");
        if refs_dir.is_dir() {
            let mut to_remove = Vec::new();
            for entry in WalkDir::new(&refs_dir).follow_links(false) {
                let entry = entry.map_err(|e| MiniGitError::Io(e.into()))?;
                if !entry.file_type().is_file() {
                    continue;
                }
                let Ok(rel) = entry.path().strip_prefix(&self.git_dir) else {
                    continue;
                };
                let name = path_to_ref_name(rel);
                if !name.ends_with(".lock") && packed.contains_key(&name) {
                    to_remove.push(entry.path().to_path_buf());
                }
            }
            for p in to_remove {
                let parent = p.parent().map(Path::to_path_buf);
                fs::remove_file(&p)?;
                pruned += 1;
                prune_empty_ref_dirs(&refs_dir, parent.as_deref());
            }
        }
        Ok(pruned)
    }
}

fn peel_tag_if_annotated(store: &ObjectStore, oid: Oid) -> Result<Option<Oid>> {
    let mut cur = oid;
    let mut peeled = None;
    for _ in 0..16 {
        let Ok(raw) = store.read_object(cur) else {
            break;
        };
        if raw.kind != ObjectKind::Tag {
            break;
        }
        let tag = Tag::parse(&raw.body)?;
        cur = tag.object;
        peeled = Some(cur);
    }
    Ok(peeled)
}

fn write_packed_refs_atomic(
    path: &Path,
    refs: &BTreeMap<String, (Oid, Option<Oid>)>,
) -> Result<()> {
    let mut buf = String::from("# pack-refs with: peeled fully-peeled sorted \n");
    for (name, (oid, peeled)) in refs {
        buf.push_str(&format!("{} {name}\n", oid.to_hex()));
        if let Some(p) = peeled {
            buf.push_str(&format!("^{}\n", p.to_hex()));
        }
    }
    write_ref_file_atomic(path, buf.as_bytes())
}

/// Write a ref file atomically using an exclusive `<path>.lock` created with `create_new(true)`.
pub fn write_ref_file_atomic(dest: &Path, data: &[u8]) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut lock_os = dest.as_os_str().to_os_string();
    lock_os.push(".lock");
    let lock_path = PathBuf::from(lock_os);

    let mut guard = RefLock {
        dest: dest.to_path_buf(),
        lock_path: lock_path.clone(),
        file: Some(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
                .map_err(|e| {
                    if e.kind() == ErrorKind::AlreadyExists {
                        MiniGitError::LockContention { path: lock_path }
                    } else {
                        MiniGitError::Io(e)
                    }
                })?,
        ),
        committed: false,
    };
    guard.commit(data)
}

struct RefLock {
    dest: PathBuf,
    lock_path: PathBuf,
    file: Option<File>,
    committed: bool,
}

impl RefLock {
    fn commit(&mut self, data: &[u8]) -> Result<()> {
        let mut f = self
            .file
            .take()
            .ok_or_else(|| MiniGitError::InvalidRef("ref lock already consumed".into()))?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&self.lock_path, &self.dest)?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for RefLock {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.file.take();
            let _ = fs::remove_file(&self.lock_path);
        }
    }
}

pub fn validate_ref_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.starts_with('/')
        || name.ends_with('/')
        || name.contains("..")
        || name.contains("//")
        || name.contains('\\')
        || name.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(MiniGitError::InvalidRef(name.to_string()));
    }
    Ok(())
}

fn path_to_ref_name(rel: &Path) -> String {
    rel.components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn prune_empty_ref_dirs(refs_root: &Path, mut dir: Option<&Path>) {
    let keep_heads = refs_root.join("heads");
    let keep_tags = refs_root.join("tags");
    while let Some(d) = dir {
        if d == refs_root || d == keep_heads || d == keep_tags || !d.starts_with(refs_root) {
            break;
        }
        match fs::read_dir(d) {
            Ok(mut it) => {
                if it.next().is_none() {
                    if fs::remove_dir(d).is_err() {
                        break;
                    }
                } else {
                    break;
                }
            }
            Err(_) => break,
        }
        dir = d.parent();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::Repository;
    use tempfile::TempDir;

    #[test]
    fn loose_overrides_packed_and_lock_contention() {
        let dir = TempDir::new().expect("tempdir");
        let repo = Repository::init(dir.path(), None).expect("init");
        let refs = RefStore::new(repo.git_dir().to_path_buf());
        let o1 = Oid::hash_object(ObjectKind::Blob, b"1");
        let o2 = Oid::hash_object(ObjectKind::Blob, b"2");

        fs::write(
            refs.packed_refs_path(),
            format!(
                "# pack-refs with: peeled fully-peeled sorted \n{} refs/heads/main\n{} refs/tags/v1\n^{}\n",
                o1.to_hex(),
                o1.to_hex(),
                o2.to_hex()
            ),
        )
        .expect("packed");
        assert_eq!(refs.read_ref("refs/heads/main").expect("r"), Some(o1));
        assert_eq!(refs.read_ref("refs/tags/v1").expect("t"), Some(o1));

        refs.write_ref("refs/heads/main", o2).expect("override");
        assert_eq!(refs.read_ref("refs/heads/main").expect("r2"), Some(o2));

        // Lockfile contention fails cleanly.
        let lock = repo.git_dir().join("refs/heads/main.lock");
        fs::write(&lock, b"busy").expect("lock");
        let err = refs
            .write_ref("refs/heads/main", o1)
            .expect_err("contention");
        assert!(matches!(err, MiniGitError::LockContention { .. }));
        fs::remove_file(&lock).expect("rm lock");

        refs.delete_ref("refs/heads/main").expect("del");
        assert_eq!(refs.read_ref("refs/heads/main").expect("r3"), None);
    }
}
