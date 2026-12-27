pub mod lca;
pub mod three_way;

pub use lca::{find_merge_base, find_merge_bases, is_ancestor};
pub use three_way::{merge_bytes, MergeOutcome};

use crate::cli::porcelain::{
    checkout_tree_safely, compute_status, prune_empty_dirs, write_worktree_entry,
};
use crate::error::{MiniGitError, Result};
use crate::index::{Index, IndexEntry, IndexLock};
use crate::objects::{
    build_tree_from_flat_entries, flatten_tree, Commit, ObjectKind, ObjectStore, Oid, TreeMode,
};
use crate::refs::RefStore;
use crate::repo::{write_file_atomic, Repository};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

enum MergeDiskAction {
    Delete(String),
    WriteObject {
        path: String,
        mode: TreeMode,
        oid: Oid,
        creating: bool,
    },
    WriteRaw {
        path: String,
        mode: TreeMode,
        content: Vec<u8>,
        creating: bool,
    },
}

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
        let mut ref_lock = match &head_sym {
            Some(ref_name) => refs.lock_ref(ref_name)?,
            None => refs.lock_head()?,
        };
        checkout_tree_safely(&repo, &store, Some(ours_tree), theirs_tree)?;
        ref_lock.commit(format!("{}\n", theirs_commit.to_hex()).as_bytes())?;
        println!(
            "Fast-forward {}..{}",
            ours_commit.short(7),
            theirs_commit.short(7)
        );
        return Ok(());
    }

    // Resolve identity before mutating disk so clean merges cannot abort mid-way without MERGE_HEAD.
    let author = repo.resolve_author()?;
    let committer = repo.resolve_committer()?;
    let lock = IndexLock::acquire(&repo.index_path())?;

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

    let mut actions: Vec<MergeDiskAction> = Vec::new();
    let mut index_plan: Vec<(String, TreeMode, Oid, u8)> = Vec::new();
    let mut conflicts: Vec<String> = Vec::new();
    let mut deleted_paths: BTreeSet<String> = BTreeSet::new();

    for path in all_paths {
        let b = base_map.get(&path).copied();
        let o = ours_map.get(&path).copied();
        let t = theirs_map.get(&path).copied();

        if o == t {
            if let Some((mode, oid)) = o {
                index_plan.push((path, mode, oid, 0));
            }
            continue;
        }
        if o == b {
            match t {
                Some((mode, oid)) => {
                    actions.push(MergeDiskAction::WriteObject {
                        path: path.clone(),
                        mode,
                        oid,
                        creating: o.is_none(),
                    });
                    index_plan.push((path, mode, oid, 0));
                }
                None => {
                    deleted_paths.insert(path.clone());
                    actions.push(MergeDiskAction::Delete(path));
                }
            }
            continue;
        }
        if t == b {
            if let Some((mode, oid)) = o {
                index_plan.push((path, mode, oid, 0));
            }
            continue;
        }

        // Both sides diverged relative to base.
        match (b, o, t) {
            (Some((b_mode, b_oid)), Some((o_mode, o_oid)), Some((t_mode, t_oid))) => {
                let any_symlink = b_mode == TreeMode::Symlink
                    || o_mode == TreeMode::Symlink
                    || t_mode == TreeMode::Symlink;
                if any_symlink {
                    // Never line-merge symlink targets or mix symlink vs regular file; preserve ours on disk.
                    index_plan.push((path.clone(), b_mode, b_oid, 1));
                    index_plan.push((path.clone(), o_mode, o_oid, 2));
                    index_plan.push((path.clone(), t_mode, t_oid, 3));
                    conflicts.push(path);
                    continue;
                }

                let b_bytes = store.read_object(b_oid)?.body;
                let o_bytes = store.read_object(o_oid)?.body;
                let t_bytes = store.read_object(t_oid)?.body;
                let outcome = merge_bytes(&b_bytes, &o_bytes, &t_bytes, target_spec);
                let mode_conflict = o_mode != t_mode && o_mode != b_mode && t_mode != b_mode;
                let resolved_mode = if o_mode == b_mode { t_mode } else { o_mode };

                if !outcome.has_conflicts && !mode_conflict {
                    let merged_oid = store.write_object(ObjectKind::Blob, &outcome.content)?;
                    actions.push(MergeDiskAction::WriteObject {
                        path: path.clone(),
                        mode: resolved_mode,
                        oid: merged_oid,
                        creating: false,
                    });
                    index_plan.push((path, resolved_mode, merged_oid, 0));
                } else {
                    actions.push(MergeDiskAction::WriteRaw {
                        path: path.clone(),
                        mode: o_mode,
                        content: outcome.content,
                        creating: false,
                    });
                    index_plan.push((path.clone(), b_mode, b_oid, 1));
                    index_plan.push((path.clone(), o_mode, o_oid, 2));
                    index_plan.push((path.clone(), t_mode, t_oid, 3));
                    conflicts.push(path);
                }
            }
            // Add/add conflict
            (None, Some((o_mode, o_oid)), Some((t_mode, t_oid))) => {
                if o_mode != TreeMode::Symlink && t_mode != TreeMode::Symlink {
                    let o_bytes = store.read_object(o_oid)?.body;
                    let t_bytes = store.read_object(t_oid)?.body;
                    let outcome = merge_bytes(&[], &o_bytes, &t_bytes, target_spec);
                    actions.push(MergeDiskAction::WriteRaw {
                        path: path.clone(),
                        mode: o_mode,
                        content: outcome.content,
                        creating: false,
                    });
                }
                // If either side is a symlink, leave `ours` untouched on disk.
                index_plan.push((path.clone(), o_mode, o_oid, 2));
                index_plan.push((path.clone(), t_mode, t_oid, 3));
                conflicts.push(path);
            }
            // Modify/delete conflict (ours kept, theirs deleted)
            (Some((b_mode, b_oid)), Some((o_mode, o_oid)), None) => {
                index_plan.push((path.clone(), b_mode, b_oid, 1));
                index_plan.push((path.clone(), o_mode, o_oid, 2));
                conflicts.push(path);
            }
            // Modify/delete conflict (ours deleted, theirs modified)
            (Some((b_mode, b_oid)), None, Some((t_mode, t_oid))) => {
                actions.push(MergeDiskAction::WriteObject {
                    path: path.clone(),
                    mode: t_mode,
                    oid: t_oid,
                    creating: true,
                });
                index_plan.push((path.clone(), b_mode, b_oid, 1));
                index_plan.push((path.clone(), t_mode, t_oid, 3));
                conflicts.push(path);
            }
            _ => {}
        }
    }

    // Pre-flight check 1: reject cross-branch file/directory collisions among resulting paths.
    let resulting_paths: BTreeSet<&str> =
        index_plan.iter().map(|(p, _, _, _)| p.as_str()).collect();
    for p in &resulting_paths {
        let mut prefix = String::new();
        let parts: Vec<&str> = p.split('/').collect();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            if resulting_paths.contains(prefix.as_str()) {
                return Err(MiniGitError::MergeError(format!(
                    "directory/file conflict between '{prefix}' and '{p}'"
                )));
            }
        }
    }

    // Pre-flight check 2: prevent overwriting untracked/ignored files or directories on newly created paths.
    for action in &actions {
        let (path, creating) = match action {
            MergeDiskAction::WriteObject { path, creating, .. }
            | MergeDiskAction::WriteRaw { path, creating, .. } => (path, *creating),
            MergeDiskAction::Delete(_) => continue,
        };
        if !creating {
            continue;
        }
        let full = repo.worktree().join(path);
        if let Ok(meta) = fs::symlink_metadata(&full) {
            if meta.file_type().is_dir() {
                if let Some(reason) = crate::cli::porcelain::check_dir_cleanly_removable(
                    &repo,
                    &full,
                    path,
                    &deleted_paths,
                )? {
                    return Err(MiniGitError::MergeError(format!(
                        "{reason} would be overwritten by merge"
                    )));
                }
            } else {
                return Err(MiniGitError::MergeError(format!(
                    "untracked working tree file '{path}' would be overwritten by merge"
                )));
            }
        }
        let mut ancestor = repo.worktree().to_path_buf();
        let parts: Vec<&str> = path.split('/').collect();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            ancestor.push(part);
            if let Ok(meta) = fs::symlink_metadata(&ancestor) {
                if !meta.file_type().is_dir() {
                    let anc_rel = repo.rel_path(&ancestor).unwrap_or_default();
                    if !deleted_paths.contains(&anc_rel) {
                        return Err(MiniGitError::MergeError(format!(
                            "file '{anc_rel}' blocks directory for '{path}'"
                        )));
                    }
                }
            }
        }
    }

    // Acquire ref lock BEFORE mutating working tree or index on clean 3-way merges.
    let mut ref_lock = if conflicts.is_empty() {
        Some(match &head_sym {
            Some(ref_name) => refs.lock_ref(ref_name)?,
            None => refs.lock_head()?,
        })
    } else {
        None
    };

    // Execute deletions first (and prune empty dirs), then writes.
    for action in &actions {
        if let MergeDiskAction::Delete(path) = action {
            remove_worktree_file(repo.worktree(), path)?;
        }
    }
    for action in &actions {
        match action {
            MergeDiskAction::Delete(_) => {}
            MergeDiskAction::WriteObject {
                path, mode, oid, ..
            } => {
                write_worktree_entry(repo.worktree(), path, *mode, *oid, &store)?;
            }
            MergeDiskAction::WriteRaw {
                path,
                mode,
                content,
                ..
            } => {
                write_raw_worktree_bytes(repo.worktree(), path, content, *mode)?;
            }
        }
    }

    let mut new_index = Index::new();
    for (path, mode, oid, stage) in index_plan {
        if stage == 0 {
            add_stage0_from_disk(&repo, &mut new_index, &path, mode, oid)?;
        } else {
            new_index.upsert(IndexEntry::from_tree_entry(&path, mode, oid, stage));
        }
    }

    lock.commit(&new_index)?;

    if !conflicts.is_empty() {
        // Write MERGE_MSG before MERGE_HEAD so MERGE_HEAD always implies MERGE_MSG exists.
        let mut msg = format!("Merge branch '{target_spec}'\n\n# Conflicts:\n");
        for p in &conflicts {
            msg.push_str(&format!("#\t{p}\n"));
        }
        write_file_atomic(&repo.git_dir().join("MERGE_MSG"), msg.as_bytes())?;
        write_file_atomic(
            &merge_head_path,
            format!("{}\n", theirs_commit.to_hex()).as_bytes(),
        )?;
        return Err(MiniGitError::MergeConflict(conflicts));
    }

    // Clean 3-way auto-merge: create 2-parent merge commit.
    let mut flat = Vec::with_capacity(new_index.entries.len());
    for entry in &new_index.entries {
        flat.push((entry.path_str()?.to_string(), entry.tree_mode()?, entry.oid));
    }
    let tree_oid = build_tree_from_flat_entries(&store, &flat)?;
    let message = format!("Merge branch '{target_spec}'\n");
    let commit = Commit::new(
        tree_oid,
        vec![ours_commit, theirs_commit],
        author,
        committer,
        message,
    );
    let commit_oid = store.write_raw(&commit.to_raw())?;
    if let Some(mut r_lock) = ref_lock.take() {
        r_lock.commit(format!("{}\n", commit_oid.to_hex()).as_bytes())?;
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
            return Err(MiniGitError::MergeError(format!(
                "directory '{rel}' blocks writing conflict file"
            )));
        }
        fs::remove_file(&full)?;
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
