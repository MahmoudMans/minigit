use crate::error::{MiniGitError, Result};
use crate::objects::{ObjectKind, ObjectStore, Oid, RawObject};
use std::cmp::Ordering;
use std::collections::BTreeMap;

/// Allowed Git tree entry modes. Directory mode is always serialized as `"40000"` (never `"040000"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TreeMode {
    Regular = 0o100644,
    Executable = 0o100755,
    Symlink = 0o120000,
    Directory = 0o040000,
}

impl TreeMode {
    /// Binary tree mode string (never leading-zero on directory: `"40000"`).
    pub fn as_octal_str(self) -> &'static str {
        match self {
            Self::Regular => "100644",
            Self::Executable => "100755",
            Self::Symlink => "120000",
            Self::Directory => "40000",
        }
    }

    /// Six-character display mode string used by `git ls-tree` and `git cat-file -p`.
    pub fn as_padded_octal_str(self) -> &'static str {
        match self {
            Self::Regular => "100644",
            Self::Executable => "100755",
            Self::Symlink => "120000",
            Self::Directory => "040000",
        }
    }

    pub fn parse_binary_mode(s: &str) -> Result<Self> {
        match s {
            "100644" => Ok(Self::Regular),
            "100755" => Ok(Self::Executable),
            "120000" => Ok(Self::Symlink),
            "40000" => Ok(Self::Directory),
            other => Err(MiniGitError::InvalidTree(format!(
                "invalid tree entry mode '{other}' (allowed: 100644, 100755, 120000, 40000)"
            ))),
        }
    }

    pub fn from_u32(mode: u32) -> Result<Self> {
        match mode {
            0o100644 => Ok(Self::Regular),
            0o100755 => Ok(Self::Executable),
            0o120000 => Ok(Self::Symlink),
            0o040000 => Ok(Self::Directory),
            other => Err(MiniGitError::InvalidTree(format!(
                "unsupported file mode {other:o}"
            ))),
        }
    }

    pub fn as_u32(self) -> u32 {
        self as u32
    }

    pub fn is_dir(self) -> bool {
        self == Self::Directory
    }

    pub fn object_kind(self) -> ObjectKind {
        if self.is_dir() {
            ObjectKind::Tree
        } else {
            ObjectKind::Blob
        }
    }
}

/// A single entry inside a Git tree object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    pub mode: TreeMode,
    pub name: Vec<u8>,
    pub oid: Oid,
}

impl TreeEntry {
    pub fn new(mode: TreeMode, name: impl Into<Vec<u8>>, oid: Oid) -> Self {
        Self {
            mode,
            name: name.into(),
            oid,
        }
    }

    pub fn name_lossy(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.name)
    }
}

/// Compare two tree entries byte-wise using Git's virtual trailing `/` (`0x2F`) rule for directories.
pub fn cmp_tree_entries(a: &TreeEntry, b: &TreeEntry) -> Ordering {
    let min_len = a.name.len().min(b.name.len());
    for i in 0..min_len {
        let ba = a.name.get(i).copied().unwrap_or(0);
        let bb = b.name.get(i).copied().unwrap_or(0);
        if ba != bb {
            return ba.cmp(&bb);
        }
    }
    match a.name.len().cmp(&b.name.len()) {
        Ordering::Equal => match (a.mode.is_dir(), b.mode.is_dir()) {
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            _ => Ordering::Equal,
        },
        Ordering::Less => {
            let next_b = b.name.get(min_len).copied().unwrap_or(0);
            if a.mode.is_dir() {
                b'/'.cmp(&next_b)
            } else {
                Ordering::Less
            }
        }
        Ordering::Greater => {
            let next_a = a.name.get(min_len).copied().unwrap_or(0);
            if b.mode.is_dir() {
                next_a.cmp(&b'/')
            } else {
                Ordering::Greater
            }
        }
    }
}

/// A parsed Git tree object whose entries follow canonical Git sorting order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tree {
    pub entries: Vec<TreeEntry>,
}

impl Tree {
    pub fn new(mut entries: Vec<TreeEntry>) -> Self {
        entries.sort_by(cmp_tree_entries);
        Self { entries }
    }

    pub fn serialize(&self) -> Vec<u8> {
        let mut sorted: Vec<&TreeEntry> = self.entries.iter().collect();
        sorted.sort_by(|a, b| cmp_tree_entries(a, b));
        let mut out = Vec::new();
        for entry in sorted {
            out.extend_from_slice(entry.mode.as_octal_str().as_bytes());
            out.push(b' ');
            out.extend_from_slice(&entry.name);
            out.push(0);
            out.extend_from_slice(entry.oid.as_bytes());
        }
        out
    }

    pub fn parse(body: &[u8]) -> Result<Self> {
        use std::collections::HashSet;

        let mut entries: Vec<TreeEntry> = Vec::new();
        let mut seen_names: HashSet<Vec<u8>> = HashSet::new();
        let mut pos = 0usize;

        while pos < body.len() {
            let rest = body
                .get(pos..)
                .ok_or_else(|| MiniGitError::InvalidTree("truncated tree body".into()))?;
            let space_rel = rest.iter().position(|&b| b == b' ').ok_or_else(|| {
                MiniGitError::InvalidTree("missing space after entry mode".into())
            })?;
            let mode_bytes = rest
                .get(..space_rel)
                .ok_or_else(|| MiniGitError::InvalidTree("truncated mode".into()))?;
            let mode_str = std::str::from_utf8(mode_bytes)
                .map_err(|_| MiniGitError::InvalidTree("non-UTF-8 mode".into()))?;
            let mode = TreeMode::parse_binary_mode(mode_str)?;

            let name_start = space_rel
                .checked_add(1)
                .ok_or_else(|| MiniGitError::InvalidTree("tree offset overflow".into()))?;
            let after_space = rest
                .get(name_start..)
                .ok_or_else(|| MiniGitError::InvalidTree("truncated tree entry name".into()))?;
            let nul_rel = after_space
                .iter()
                .position(|&b| b == 0)
                .ok_or_else(|| MiniGitError::InvalidTree("missing NUL after entry name".into()))?;
            let name = after_space
                .get(..nul_rel)
                .ok_or_else(|| MiniGitError::InvalidTree("truncated entry name".into()))?;
            if name.is_empty()
                || name.contains(&b'/')
                || name == b"."
                || name == b".."
                || name.eq_ignore_ascii_case(b".git")
            {
                return Err(MiniGitError::InvalidTree(
                    "invalid tree entry name (empty, '/', '.', '..', or '.git')".into(),
                ));
            }
            if !seen_names.insert(name.to_vec()) {
                return Err(MiniGitError::InvalidTree(format!(
                    "duplicate tree entry name '{}'",
                    String::from_utf8_lossy(name)
                )));
            }

            let oid_start = nul_rel
                .checked_add(1)
                .ok_or_else(|| MiniGitError::InvalidTree("tree offset overflow".into()))?;
            let oid_end = oid_start
                .checked_add(Oid::BYTE_LEN)
                .ok_or_else(|| MiniGitError::InvalidTree("tree offset overflow".into()))?;
            let oid_slice = after_space
                .get(oid_start..oid_end)
                .ok_or_else(|| MiniGitError::InvalidTree("truncated 20-byte entry SHA-1".into()))?;
            let oid = Oid::try_from_slice(oid_slice)?;

            let entry = TreeEntry {
                mode,
                name: name.to_vec(),
                oid,
            };
            if let Some(prev) = entries.last() {
                if cmp_tree_entries(prev, &entry) != Ordering::Less {
                    return Err(MiniGitError::InvalidTree(
                        "tree entries are not in canonical sorted order".into(),
                    ));
                }
            }
            entries.push(entry);

            pos = pos
                .checked_add(name_start)
                .and_then(|p| p.checked_add(oid_end))
                .ok_or_else(|| MiniGitError::InvalidTree("tree offset overflow".into()))?;
        }

        Ok(Self { entries })
    }

    pub fn oid(&self) -> Oid {
        Oid::hash_object(ObjectKind::Tree, &self.serialize())
    }

    pub fn to_raw(&self) -> RawObject {
        RawObject::new(ObjectKind::Tree, self.serialize())
    }
}

/// Recursive in-memory directory builder converting flat repo-relative paths into Git trees.
#[derive(Default)]
struct DirNode {
    files: BTreeMap<String, (TreeMode, Oid)>,
    dirs: BTreeMap<String, DirNode>,
}

impl DirNode {
    fn insert(&mut self, parts: &[&str], mode: TreeMode, oid: Oid) -> Result<()> {
        let Some((first, rest)) = parts.split_first() else {
            return Err(MiniGitError::InvalidTree(
                "empty path in tree builder".into(),
            ));
        };
        if rest.is_empty() {
            if self.dirs.contains_key(*first) {
                return Err(MiniGitError::InvalidTree(format!(
                    "path conflict between file and directory '{first}'"
                )));
            }
            if self.files.contains_key(*first) {
                return Err(MiniGitError::InvalidTree(format!(
                    "duplicate file entry '{first}' in tree builder"
                )));
            }
            self.files.insert((*first).to_string(), (mode, oid));
        } else {
            if self.files.contains_key(*first) {
                return Err(MiniGitError::InvalidTree(format!(
                    "path conflict between file and directory '{first}'"
                )));
            }
            self.dirs
                .entry((*first).to_string())
                .or_default()
                .insert(rest, mode, oid)?;
        }
        Ok(())
    }

    fn write(self, store: &ObjectStore) -> Result<Oid> {
        let mut entries = Vec::with_capacity(self.files.len() + self.dirs.len());
        for (name, (mode, oid)) in self.files {
            entries.push(TreeEntry::new(mode, name.into_bytes(), oid));
        }
        for (name, subdir) in self.dirs {
            let sub_oid = subdir.write(store)?;
            entries.push(TreeEntry::new(
                TreeMode::Directory,
                name.into_bytes(),
                sub_oid,
            ));
        }
        let tree = Tree::new(entries);
        store.write_raw(&tree.to_raw())
    }
}

/// Build and persist nested tree objects from flat `(repo_relative_path, mode, oid)` tuples.
pub fn build_tree_from_flat_entries(
    store: &ObjectStore,
    entries: &[(String, TreeMode, Oid)],
) -> Result<Oid> {
    let mut root = DirNode::default();
    for (path, mode, oid) in entries {
        if mode.is_dir() {
            return Err(MiniGitError::InvalidTree(format!(
                "flat tree builder expects leaf entries, got directory '{path}'"
            )));
        }
        let parts: Vec<&str> = path.split('/').collect();
        if parts
            .iter()
            .any(|p| p.is_empty() || *p == "." || *p == ".." || p.eq_ignore_ascii_case(".git"))
        {
            return Err(MiniGitError::InvalidTree(format!(
                "invalid path component in tree entry '{path}'"
            )));
        }
        root.insert(&parts, *mode, *oid)?;
    }
    root.write(store)
}

pub const MAX_TREE_DEPTH: usize = 4_096;

/// Recursively flatten a tree object into `path -> (mode, oid)` for all non-directory entries.
pub fn flatten_tree(
    store: &ObjectStore,
    tree_oid: Oid,
) -> Result<BTreeMap<String, (TreeMode, Oid)>> {
    use std::collections::HashSet;
    let mut out = BTreeMap::new();
    let mut active = HashSet::new();
    flatten_tree_rec(store, tree_oid, "", 0, &mut active, &mut out)?;
    Ok(out)
}

fn flatten_tree_rec(
    store: &ObjectStore,
    tree_oid: Oid,
    prefix: &str,
    depth: usize,
    active: &mut std::collections::HashSet<Oid>,
    out: &mut BTreeMap<String, (TreeMode, Oid)>,
) -> Result<()> {
    if depth > MAX_TREE_DEPTH {
        return Err(MiniGitError::InvalidTree(format!(
            "tree nesting depth exceeded {MAX_TREE_DEPTH}"
        )));
    }
    if !active.insert(tree_oid) {
        return Err(MiniGitError::InvalidTree(format!(
            "cyclic tree reference detected at {}",
            tree_oid.to_hex()
        )));
    }
    let res = (|| {
        let raw = store.read_object(tree_oid)?;
        if raw.kind != ObjectKind::Tree {
            return Err(MiniGitError::InvalidTree(format!(
                "object {} is {}, expected tree",
                tree_oid.to_hex(),
                raw.kind
            )));
        }
        let tree = Tree::parse(&raw.body)?;
        for entry in tree.entries {
            let name = std::str::from_utf8(&entry.name)
                .map_err(|_| MiniGitError::InvalidTree("non-UTF-8 tree entry name".into()))?;
            let full = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}/{name}")
            };
            if entry.mode.is_dir() {
                flatten_tree_rec(store, entry.oid, &full, depth + 1, active, out)?;
            } else {
                out.insert(full, (entry.mode, entry.oid));
            }
        }
        Ok(())
    })();
    active.remove(&tree_oid);
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_leading_zero_directory_mode() {
        let oid = Oid::hash_object(ObjectKind::Tree, b"");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"040000 sub\0");
        bytes.extend_from_slice(oid.as_bytes());
        assert!(Tree::parse(&bytes).is_err());
    }

    #[test]
    fn virtual_slash_sorting_order() {
        let oid = Oid::ZERO;
        let tree = Tree::new(vec![
            TreeEntry::new(TreeMode::Regular, "foo_bar", oid),
            TreeEntry::new(TreeMode::Regular, "foo0", oid),
            TreeEntry::new(TreeMode::Directory, "foo", oid),
            TreeEntry::new(TreeMode::Regular, "foo.txt", oid),
            TreeEntry::new(TreeMode::Regular, "foo-bar", oid),
        ]);
        let names: Vec<(&str, &str)> = tree
            .entries
            .iter()
            .map(|e| {
                (
                    e.mode.as_octal_str(),
                    std::str::from_utf8(&e.name).expect("utf8"),
                )
            })
            .collect();
        // '-' (0x2D) < '.' (0x2E) < '/' (0x2F, virtual on dir "foo") < '0' (0x30) < '_' (0x5F)
        assert_eq!(
            names,
            vec![
                ("100644", "foo-bar"),
                ("100644", "foo.txt"),
                ("40000", "foo"),
                ("100644", "foo0"),
                ("100644", "foo_bar"),
            ]
        );
        let serialized = tree.serialize();
        assert_eq!(Tree::parse(&serialized).expect("parse sorted"), tree);

        // Verify strict comparator order between regular "foo" and directory "foo/".
        let file_foo = TreeEntry::new(TreeMode::Regular, "foo", oid);
        let dir_foo = TreeEntry::new(TreeMode::Directory, "foo", oid);
        assert_eq!(cmp_tree_entries(&file_foo, &dir_foo), Ordering::Less);
        assert_eq!(cmp_tree_entries(&dir_foo, &file_foo), Ordering::Greater);
    }

    #[test]
    fn parse_rejects_unsorted_duplicates_and_dangerous_names() {
        let oid = Oid::ZERO;
        let entry = |mode: &str, name: &str| {
            let mut v = format!("{mode} {name}\0").into_bytes();
            v.extend_from_slice(oid.as_bytes());
            v
        };
        for bad_name in [".", "..", ".git", ".GIT", "a/b", ""] {
            assert!(
                Tree::parse(&entry("100644", bad_name)).is_err(),
                "{bad_name}"
            );
        }
        // Unsorted
        let mut unsorted = entry("100644", "b");
        unsorted.extend_from_slice(&entry("100644", "a"));
        assert!(Tree::parse(&unsorted).is_err());
        // Duplicate file + dir with same name
        let mut dup = entry("100644", "foo");
        dup.extend_from_slice(&entry("100644", "foo-bar"));
        dup.extend_from_slice(&entry("40000", "foo"));
        assert!(Tree::parse(&dup).is_err());
    }

    #[test]
    fn parse_rejects_truncated_and_invalid_names() {
        assert!(Tree::parse(b"100644 a\0short").is_err());
        let mut bad = Vec::new();
        bad.extend_from_slice(b"100644 a/b\0");
        bad.extend_from_slice(Oid::ZERO.as_bytes());
        assert!(Tree::parse(&bad).is_err());
        let mut empty_name = Vec::new();
        empty_name.extend_from_slice(b"100644 \0");
        empty_name.extend_from_slice(Oid::ZERO.as_bytes());
        assert!(Tree::parse(&empty_name).is_err());
    }
}
