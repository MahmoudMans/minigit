use crate::error::{MiniGitError, Result};
use crate::objects::{build_tree_from_flat_entries, Commit, ObjectKind, ObjectStore, Oid, Tree};
use crate::repo::Repository;
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

pub fn hash_object(
    cwd: &Path,
    file: Option<&Path>,
    stdin: bool,
    kind_str: &str,
    write: bool,
) -> Result<()> {
    let kind = ObjectKind::parse(kind_str)
        .map_err(|_| MiniGitError::InvalidArgument(format!("invalid object type '{kind_str}'")))?;
    if stdin && file.is_some() {
        return Err(MiniGitError::InvalidArgument(
            "cannot specify both --stdin and a file".into(),
        ));
    }
    if !stdin && file.is_none() {
        return Err(MiniGitError::InvalidArgument(
            "hash-object requires <file> or --stdin".into(),
        ));
    }
    let data = if stdin || file == Some(Path::new("-")) {
        let mut buf = Vec::new();
        io::stdin().read_to_end(&mut buf)?;
        buf
    } else if let Some(file) = file {
        let path = if file.is_absolute() {
            file.to_path_buf()
        } else {
            cwd.join(file)
        };
        fs::read(path)?
    } else {
        return Err(MiniGitError::InvalidArgument(
            "hash-object requires <file> or --stdin".into(),
        ));
    };

    let oid = if write {
        let repo = Repository::discover(cwd)?;
        let store = ObjectStore::new(repo.objects_dir());
        store.write_object(kind, &data)?
    } else {
        Oid::hash_object(kind, &data)
    };
    println!("{}", oid.to_hex());
    Ok(())
}

pub fn cat_file(
    cwd: &Path,
    rev: &str,
    pretty: bool,
    show_type: bool,
    show_size: bool,
) -> Result<()> {
    if !pretty && !show_type && !show_size {
        return Err(MiniGitError::InvalidArgument(
            "cat-file requires one of -p, -t, or -s".into(),
        ));
    }
    let repo = Repository::discover(cwd)?;
    let store = ObjectStore::new(repo.objects_dir());
    let oid = crate::revparse::revparse(&repo, &store, rev)?;
    let raw = store.read_object(oid)?;

    if show_type {
        println!("{}", raw.kind.as_str());
    } else if show_size {
        println!("{}", raw.body.len());
    } else {
        let stdout = io::stdout();
        let mut out = stdout.lock();
        if raw.kind == ObjectKind::Tree {
            let tree = Tree::parse(&raw.body)?;
            for entry in tree.entries {
                writeln!(
                    out,
                    "{} {} {}\t{}",
                    entry.mode.as_padded_octal_str(),
                    entry.mode.object_kind().as_str(),
                    entry.oid.to_hex(),
                    entry.name_lossy()
                )?;
            }
        } else {
            out.write_all(&raw.body)?;
        }
    }
    Ok(())
}

pub fn ls_tree(cwd: &Path, rev: &str, recursive: bool) -> Result<()> {
    let repo = Repository::discover(cwd)?;
    let store = ObjectStore::new(repo.objects_dir());
    let oid = crate::revparse::revparse(&repo, &store, rev)?;
    let tree_oid = crate::revparse::peel_to_tree(&store, oid)?;

    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut active = std::collections::HashSet::new();
    print_tree_entries(&store, tree_oid, "", recursive, 0, &mut active, &mut out)?;
    Ok(())
}

fn print_tree_entries(
    store: &ObjectStore,
    tree_oid: Oid,
    prefix: &str,
    recursive: bool,
    depth: usize,
    active: &mut std::collections::HashSet<Oid>,
    out: &mut impl Write,
) -> Result<()> {
    if depth > crate::objects::tree::MAX_TREE_DEPTH {
        return Err(MiniGitError::InvalidTree(format!(
            "tree nesting depth exceeded {}",
            crate::objects::tree::MAX_TREE_DEPTH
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
            let full = if prefix.is_empty() {
                entry.name_lossy().into_owned()
            } else {
                format!("{prefix}/{}", entry.name_lossy())
            };
            if recursive && entry.mode.is_dir() {
                print_tree_entries(store, entry.oid, &full, true, depth + 1, active, out)?;
            } else {
                writeln!(
                    out,
                    "{} {} {}\t{}",
                    entry.mode.as_padded_octal_str(),
                    entry.mode.object_kind().as_str(),
                    entry.oid.to_hex(),
                    full
                )?;
            }
        }
        Ok(())
    })();
    active.remove(&tree_oid);
    res
}

pub fn write_tree(cwd: &Path) -> Result<()> {
    let repo = Repository::discover(cwd)?;
    let store = ObjectStore::new(repo.objects_dir());
    let index = crate::index::Index::load(&repo.index_path())?;
    if index.has_unmerged() {
        return Err(MiniGitError::UnmergedEntries);
    }
    let mut flat = Vec::with_capacity(index.entries.len());
    for entry in &index.entries {
        flat.push((entry.path_str()?.to_string(), entry.tree_mode()?, entry.oid));
    }
    let oid = build_tree_from_flat_entries(&store, &flat)?;
    println!("{}", oid.to_hex());
    Ok(())
}

pub fn commit_tree(
    cwd: &Path,
    tree_rev: &str,
    parents_rev: &[String],
    message: &str,
) -> Result<()> {
    let repo = Repository::discover(cwd)?;
    let store = ObjectStore::new(repo.objects_dir());
    let tree_raw_oid = crate::revparse::revparse(&repo, &store, tree_rev)?;
    let tree_oid = crate::revparse::peel_to_tree(&store, tree_raw_oid)?;

    let mut parents = Vec::with_capacity(parents_rev.len());
    for p in parents_rev {
        let p_raw_oid = crate::revparse::revparse(&repo, &store, p)?;
        let p_oid = crate::revparse::peel_to_commit(&store, p_raw_oid)?;
        parents.push(p_oid);
    }

    let author = repo.resolve_author()?;
    let committer = repo.resolve_committer()?;
    let msg = normalize_commit_message(message);
    let commit = Commit::new(tree_oid, parents, author, committer, msg);
    let oid = store.write_raw(&commit.to_raw())?;
    println!("{}", oid.to_hex());
    Ok(())
}

pub fn normalize_commit_message(msg: &str) -> String {
    if msg.is_empty() || msg.ends_with('\n') {
        msg.to_string()
    } else {
        format!("{msg}\n")
    }
}

pub fn verify_pack(cwd: &Path, path: &Path, verbose: bool) -> Result<()> {
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let pack = crate::pack::PackFile::open(&full)?;
    let entries = pack.verify()?;
    if verbose {
        let mut chain_counts: std::collections::BTreeMap<usize, usize> =
            std::collections::BTreeMap::new();
        for e in &entries {
            if e.depth > 0 {
                *chain_counts.entry(e.depth).or_insert(0) += 1;
                let base_hex = e.base_oid.map(|o| o.to_hex()).unwrap_or_default();
                println!(
                    "{} {:<6} {} {} {} {} {}",
                    e.oid.to_hex(),
                    e.kind.as_str(),
                    e.size,
                    e.size_in_pack,
                    e.offset,
                    e.depth,
                    base_hex
                );
            } else {
                println!(
                    "{} {:<6} {} {} {}",
                    e.oid.to_hex(),
                    e.kind.as_str(),
                    e.size,
                    e.size_in_pack,
                    e.offset
                );
            }
        }
        let non_delta = entries.iter().filter(|e| e.depth == 0).count();
        let nd_word = if non_delta == 1 { "object" } else { "objects" };
        println!("non delta: {non_delta} {nd_word}");
        for (depth, count) in chain_counts {
            let word = if count == 1 { "object" } else { "objects" };
            println!("chain length = {depth}: {count} {word}");
        }
        println!("{}: ok", pack.pack_path().display());
    }
    Ok(())
}
