pub mod lca;
pub mod three_way;

pub use lca::{find_merge_base, find_merge_bases, is_ancestor};
pub use three_way::{merge_bytes, MergeOutcome};

use crate::cli::porcelain::{
    checkout_tree_safely, compute_status, prune_empty_dirs, write_worktree_entry,
};
use crate::error::{MiniGitError, Result};
use crate::index::{Index, IndexEntry};
use crate::objects::{
    build_tree_from_flat_entries, flatten_tree, Commit, ObjectKind, ObjectStore, Oid, TreeMode,
};
use crate::refs::RefStore;
use crate::repo::{write_file_atomic, Repository};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// Execute `minigit merge <target_spec>`.
pub fn cmd_merge(cwd: &Path, target_spec: &str) -> Result<()> {
    let repo = Repository::discover(cwd)?;
    let store = ObjectStore::new(repo.objects_dir());
    let refs = RefStore::new(repo.git_dir().to_path_buf());

    let merge_head_path = repo.git_dir().join("MERGE_HEAD");
    if merge_head_path.exists() {
        return Err(MiniGitError::MergeError(
            "a merge is already in progress (.git/MERGE_HEAD exists)".into(),
        ));
    }

    let index = Index::load(&repo.index_path())?;
    if index.has_unmerged() {
        return Err(MiniGitError::UnmergedEntries);
    }

    let (head_sym, head_opt) = refs.resolve_head()?;
    let ours_commit = head_opt
        .ok_or_else(|| MiniGitError::MergeError("cannot merge into unborn branch".into()))?;
    let theirs_raw = crate::revparse::revparse(&repo, &store, target_spec)?;
    let theirs_commit = crate::revparse::peel_to_commit(&store, theirs_raw)?;

    let status = compute_status(&repo)?;
    if !status.staged.is_empty() || !status.unstaged.is_empty() {
        return Err(MiniGitError::MergeError(
            "your local changes would be overwritten by merge; commit them first".into(),
        ));
    }

    let base_commit = find_merge_base(&store, ours_commit, theirs_commit)?
        .ok_or_else(|| MiniGitError::MergeError("refusing to merge unrelated histories".into()))?;

    if base_commit == theirs_commit {
        println!("Already up to date.");
        return Ok(());
    }

    let ours_tree = crate::revparse::peel_to_tree(&store, ours_commit)?;
    let theirs_tree = crate::revparse::peel_to_tree(&store, theirs_commit)?;

    if base_commit == ours_commit {
        checkout_tree_safely(&repo, &store, Some(ours_tree), theirs_tree)?;
        match &head_sym {
            Some(ref_name) => refs.write_ref(ref_name, theirs_commit)?,
            None => refs.write_head_detached(theirs_commit)?,
        }
        println!(
            "Fast-forward {}..{}",
            ours_commit.short(7),
            theirs_commit.short(7)
        );
        return Ok(());
    }

    let base_tree = crate::revparse::peel_to_tree(&store, base_commit)?;
    let base_map = flatten_tree(&store, base_tree)?;
    let ours_map = flatten_tree(&store, ours_tree)?;
    let theirs_map = flatten_tree(&store, theirs_tree)?;

    let all_paths: BTreeSet<String> = base_map
        .keys()
        .chain(ours_map.keys())
        .chain(theirs_map.keys())
        .cloned()
        .collect();

    let mut new_index = Index::new();
    let mut conflicts = Vec::new();

    for path in all_paths {
        let b = base_map.get(&path).copied();
        let o = ours_map.get(&path).copied();
        let t = theirs_map.get(&path).copied();

        if o == t {
            if let Some((mode, oid)) = o {
                add_stage0_from_disk(&repo, &mut new_index, &path, mode, oid)?;
            }
            continue;
        }
        if o == b {
            match t {
                Some((mode, oid)) => {
                    write_worktree_entry(repo.worktree(), &path, mode, oid, &store)?;
                    add_stage0_from_disk(&repo, &mut new_index, &path, mode, oid)?;
                }
                None => {
                    remove_worktree_file(repo.worktree(), &path)?;
                }
            }
            continue;
        }
        if t == b {
            if let Some((mode, oid)) = o {
                add_stage0_from_disk(&repo, &mut new_index, &path, mode, oid)?;
            }
            continue;
        }

        // Both sides diverged relative to base.
        match (b, o, t) {
            (Some((b_mode, b_oid)), Some((o_mode, o_oid)), Some((t_mode, t_oid))) => {
                let b_bytes = store.read_object(b_oid)?.body;
                let o_bytes = store.read_object(o_oid)?.body;
                let t_bytes = store.read_object(t_oid)?.body;
                let outcome = merge_bytes(&b_bytes, &o_bytes, &t_bytes, target_spec);
                let mode_conflict = o_mode != t_mode && o_mode != b_mode && t_mode != b_mode;
                let resolved_mode = if o_mode == b_mode { t_mode } else { o_mode };

                if !outcome.has_conflicts && !mode_conflict {
                    let merged_oid = store.write_object(ObjectKind::Blob, &outcome.content)?;
                    write_worktree_entry(
                        repo.worktree(),
                        &path,
                        resolved_mode,
                        merged_oid,
                        &store,
                    )?;
                    add_stage0_from_disk(&repo, &mut new_index, &path, resolved_mode, merged_oid)?;
                } else {
                    write_raw_worktree_bytes(repo.worktree(), &path, &outcome.content, o_mode)?;
                    new_index.upsert(IndexEntry::from_tree_entry(&path, b_mode, b_oid, 1));
                    new_index.upsert(IndexEntry::from_tree_entry(&path, o_mode, o_oid, 2));
                    new_index.upsert(IndexEntry::from_tree_entry(&path, t_mode, t_oid, 3));
                    conflicts.push(path);
                }
            }
            // Add/add conflict
            (None, Some((o_mode, o_oid)), Some((t_mode, t_oid))) => {
                let o_bytes = store.read_object(o_oid)?.body;
                let t_bytes = store.read_object(t_oid)?.body;
                let outcome = merge_bytes(&[], &o_bytes, &t_bytes, target_spec);
                write_raw_worktree_bytes(repo.worktree(), &path, &outcome.content, o_mode)?;
                new_index.upsert(IndexEntry::from_tree_entry(&path, o_mode, o_oid, 2));
                new_index.upsert(IndexEntry::from_tree_entry(&path, t_mode, t_oid, 3));
                conflicts.push(path);
            }
            // Modify/delete conflict (ours kept, theirs deleted)
            (Some((b_mode, b_oid)), Some((o_mode, o_oid)), None) => {
                new_index.upsert(IndexEntry::from_tree_entry(&path, b_mode, b_oid, 1));
                new_index.upsert(IndexEntry::from_tree_entry(&path, o_mode, o_oid, 2));
                conflicts.push(path);
            }
            // Modify/delete conflict (ours deleted, theirs modified)
            (Some((b_mode, b_oid)), None, Some((t_mode, t_oid))) => {
                write_worktree_entry(repo.worktree(), &path, t_mode, t_oid, &store)?;
                new_index.upsert(IndexEntry::from_tree_entry(&path, b_mode, b_oid, 1));
                new_index.upsert(IndexEntry::from_tree_entry(&path, t_mode, t_oid, 3));
                conflicts.push(path);
            }
            _ => {}
        }
    }

    new_index.write_atomic(&repo.index_path())?;

    if !conflicts.is_empty() {
        write_file_atomic(
            &merge_head_path,
            format!("{}\n", theirs_commit.to_hex()).as_bytes(),
        )?;
        let mut msg = format!("Merge branch '{target_spec}'\n\n# Conflicts:\n");
        for p in &conflicts {
            msg.push_str(&format!("#\t{p}\n"));
        }
        write_file_atomic(&repo.git_dir().join("MERGE_MSG"), msg.as_bytes())?;
        return Err(MiniGitError::MergeConflict(conflicts));
    }

    // Clean 3-way auto-merge: create 2-parent merge commit.
    let mut flat = Vec::with_capacity(new_index.entries.len());
    for entry in &new_index.entries {
        flat.push((entry.path_str()?.to_string(), entry.tree_mode()?, entry.oid));
    }
    let tree_oid = build_tree_from_flat_entries(&store, &flat)?;
    let author = repo.resolve_author()?;
    let committer = repo.resolve_committer()?;
    let message = format!("Merge branch '{target_spec}'\n");
    let commit = Commit::new(
        tree_oid,
        vec![ours_commit, theirs_commit],
        author,
        committer,
        message,
    );
    let commit_oid = store.write_raw(&commit.to_raw())?;
    match &head_sym {
        Some(ref_name) => refs.write_ref(ref_name, commit_oid)?,
        None => refs.write_head_detached(commit_oid)?,
    }
    println!(
        "Merge made by the 'ort' strategy: {} ({})",
        commit_oid.short(7),
        commit.subject()
    );
    Ok(())
}

fn add_stage0_from_disk(
    repo: &Repository,
    index: &mut Index,
    path: &str,
    mode: TreeMode,
    oid: Oid,
) -> Result<()> {
    let full = repo.worktree().join(path);
    match fs::symlink_metadata(&full) {
        Ok(meta) => index.upsert(IndexEntry::from_metadata(path, oid, &meta, 0)),
        Err(_) => index.upsert(IndexEntry::from_tree_entry(path, mode, oid, 0)),
    }
    Ok(())
}

fn remove_worktree_file(worktree: &Path, rel: &str) -> Result<()> {
    let full = worktree.join(rel);
    if fs::symlink_metadata(&full).is_ok() {
        fs::remove_file(&full)?;
        if let Some(parent) = full.parent() {
            prune_empty_dirs(worktree, parent);
        }
    }
    Ok(())
}

fn write_raw_worktree_bytes(worktree: &Path, rel: &str, data: &[u8], mode: TreeMode) -> Result<()> {
    let full = worktree.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Ok(existing) = fs::symlink_metadata(&full) {
        if existing.file_type().is_dir() {
            fs::remove_dir_all(&full)?;
        } else {
            fs::remove_file(&full)?;
        }
    }
    fs::write(&full, data)?;
    if mode == TreeMode::Executable {
        let mut perms = fs::metadata(&full)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&full, perms)?;
    }
    Ok(())
}

/// Read `.git/MERGE_HEAD` if a merge is currently in progress.
pub fn read_merge_head(repo: &Repository) -> Result<Option<Oid>> {
    let path = repo.git_dir().join("MERGE_HEAD");
    if !path.is_file() {
        return Ok(None);
    }
    let content = fs::read_to_string(path)?;
    let first = content.lines().next().unwrap_or("").trim();
    if first.is_empty() {
        return Ok(None);
    }
    Ok(Some(Oid::from_hex(first)?))
}

/// Read `.git/MERGE_MSG` stripping comment lines (`# ...`).
pub fn read_merge_msg(repo: &Repository) -> Result<Option<String>> {
    let path = repo.git_dir().join("MERGE_MSG");
    if !path.is_file() {
        return Ok(None);
    }
    let content = fs::read_to_string(path)?;
    let lines: Vec<&str> = content
        .lines()
        .filter(|line| !line.starts_with('#'))
        .collect();
    let msg = lines.join("\n").trim_end().to_string();
    if msg.is_empty() {
        Ok(None)
    } else {
        Ok(Some(format!("{msg}\n")))
    }
}

/// Remove `.git/MERGE_HEAD` and `.git/MERGE_MSG` after a merge commit completes.
pub fn clear_merge_state(repo: &Repository) {
    let _ = fs::remove_file(repo.git_dir().join("MERGE_HEAD"));
    let _ = fs::remove_file(repo.git_dir().join("MERGE_MSG"));
}
