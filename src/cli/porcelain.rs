use crate::error::{MiniGitError, Result};
use crate::ignore::{walk_worktree_files, GitIgnore};
use crate::index::{Index, IndexEntry, IndexLock};
use crate::objects::{
    build_tree_from_flat_entries, flatten_tree, Commit, ObjectKind, ObjectStore, Oid, TreeMode,
};
use crate::refs::RefStore;
use crate::repo::Repository;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Read working-tree file or symlink bytes, its Git `TreeMode`, and its `symlink_metadata`.
pub fn read_worktree_blob(path: &Path) -> Result<(Vec<u8>, TreeMode, fs::Metadata)> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(path)?;
        Ok((
            target.as_os_str().as_bytes().to_vec(),
            TreeMode::Symlink,
            meta,
        ))
    } else if meta.file_type().is_file() {
        let data = fs::read(path)?;
        let mode = if meta.mode() & 0o111 != 0 {
            TreeMode::Executable
        } else {
            TreeMode::Regular
        };
        Ok((data, mode, meta))
    } else {
        Err(MiniGitError::InvalidPath {
            path: path.to_path_buf(),
            reason: "unsupported file type".into(),
        })
    }
}

/// Remove empty parent directories starting at `dir` up to (but not including) `worktree`.
pub fn prune_empty_dirs(worktree: &Path, mut dir: &Path) {
    while dir != worktree && dir.starts_with(worktree) {
        match fs::read_dir(dir) {
            Ok(mut it) => {
                if it.next().is_none() {
                    if fs::remove_dir(dir).is_err() {
                        break;
                    }
                } else {
                    break;
                }
            }
            Err(_) => break,
        }
        match dir.parent() {
            Some(p) => dir = p,
            None => break,
        }
    }
}

pub fn cmd_add(cwd: &Path, paths: &[PathBuf]) -> Result<()> {
    if paths.is_empty() {
        return Err(MiniGitError::InvalidArgument(
            "nothing specified, nothing added".into(),
        ));
    }
    let repo = Repository::discover(cwd)?;
    let store = ObjectStore::new(repo.objects_dir());
    let lock = IndexLock::acquire(&repo.index_path())?;
    let mut index = Index::load(&repo.index_path())?;
    let ignore = GitIgnore::load_from_worktree(repo.worktree())?;
    let mut changed = false;

    for raw in paths {
        let abs = if raw.is_absolute() {
            raw.clone()
        } else {
            cwd.join(raw)
        };
        let rel = repo.rel_path(&abs)?;

        if rel.is_empty() {
            let files = walk_worktree_files(repo.worktree(), &ignore)?;
            let mut to_stage: BTreeSet<String> = files.into_iter().collect();
            let existing: BTreeSet<String> = index
                .entries
                .iter()
                .filter_map(|e| e.path_str().ok().map(str::to_string))
                .collect();
            // Refresh already-tracked entries even if ignored; remove deleted or dir-replaced ones.
            for p in &existing {
                match fs::symlink_metadata(repo.worktree().join(p)) {
                    Ok(m) if m.file_type().is_file() || m.file_type().is_symlink() => {
                        to_stage.insert(p.clone());
                    }
                    _ => {
                        index.remove_path(p);
                        changed = true;
                    }
                }
            }
            for f in to_stage {
                changed |= stage_file(&repo, &store, &mut index, &f)?;
            }
            continue;
        }

        let target = repo.worktree().join(&rel);
        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.file_type().is_dir() => {
                let prefix = format!("{rel}/");
                let files = walk_worktree_files(repo.worktree(), &ignore)?;
                let mut to_stage: BTreeSet<String> = files
                    .into_iter()
                    .filter(|f| f.starts_with(&prefix))
                    .collect();
                let tracked_under: Vec<String> = index
                    .entries
                    .iter()
                    .filter_map(|e| e.path_str().ok().map(str::to_string))
                    .filter(|p| p.starts_with(&prefix))
                    .collect();
                for p in tracked_under {
                    match fs::symlink_metadata(repo.worktree().join(&p)) {
                        Ok(m) if m.file_type().is_file() || m.file_type().is_symlink() => {
                            to_stage.insert(p);
                        }
                        _ => {
                            index.remove_path(&p);
                            changed = true;
                        }
                    }
                }
                // If `rel` itself was previously a tracked file replaced by a directory, remove it.
                if index.remove_path(&rel) {
                    changed = true;
                }
                for f in to_stage {
                    changed |= stage_file(&repo, &store, &mut index, &f)?;
                }
            }
            Ok(meta) if meta.file_type().is_file() || meta.file_type().is_symlink() => {
                let is_tracked = !index.entries_for_path(&rel).is_empty();
                if !is_tracked && ignore.is_ignored(&rel, false) {
                    return Err(MiniGitError::InvalidPath {
                        path: raw.clone(),
                        reason: "path is ignored by .gitignore".into(),
                    });
                }
                changed |= stage_file(&repo, &store, &mut index, &rel)?;
            }
            Ok(_) | Err(_) => {
                // Allow `minigit add <deleted_file_or_dir>` to stage deletions.
                let prefix = format!("{rel}/");
                let matched: Vec<String> = index
                    .entries
                    .iter()
                    .filter_map(|e| e.path_str().ok().map(str::to_string))
                    .filter(|p| p == &rel || p.starts_with(&prefix))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                if matched.is_empty() {
                    return Err(MiniGitError::InvalidPath {
                        path: raw.clone(),
                        reason: "pathspec did not match any files".into(),
                    });
                }
                for p in matched {
                    index.remove_path(&p);
                }
                changed = true;
            }
        }
    }

    if changed {
        lock.commit(&index)?;
    }
    Ok(())
}

fn stage_file(
    repo: &Repository,
    store: &ObjectStore,
    index: &mut Index,
    rel: &str,
) -> Result<bool> {
    let full = repo.worktree().join(rel);
    let meta = fs::symlink_metadata(&full)?;
    let existing = index.entries_for_path(rel);
    if existing.len() == 1 {
        let e = existing[0];
        if e.stage() == 0 && e.matches_stat(&meta) && !e.is_racy(index.file_mtime_sec) {
            return Ok(false);
        }
    }
    let (data, _mode, meta) = read_worktree_blob(&full)?;
    let oid = store.write_object(ObjectKind::Blob, &data)?;
    let entry = IndexEntry::from_metadata(rel, oid, &meta, 0);
    index.set_resolved(entry);
    Ok(true)
}

pub fn cmd_rm(cwd: &Path, cached: bool, paths: &[PathBuf]) -> Result<()> {
    if paths.is_empty() {
        return Err(MiniGitError::InvalidArgument(
            "rm requires at least one path".into(),
        ));
    }
    let repo = Repository::discover(cwd)?;
    let store = ObjectStore::new(repo.objects_dir());
    let refs = RefStore::new(repo.git_dir().to_path_buf());
    let lock = IndexLock::acquire(&repo.index_path())?;
    let mut index = Index::load(&repo.index_path())?;
    let mut removed_paths: Vec<String> = Vec::new();
    let mut seen_removed: BTreeSet<String> = BTreeSet::new();

    for raw in paths {
        let abs = if raw.is_absolute() {
            raw.clone()
        } else {
            cwd.join(raw)
        };
        let rel = repo.rel_path(&abs)?;
        let prefix = format!("{rel}/");

        let matches: Vec<String> = index
            .entries
            .iter()
            .filter_map(|e| e.path_str().ok().map(str::to_string))
            .filter(|p| rel.is_empty() || p == &rel || p.starts_with(&prefix))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        if matches.is_empty() {
            return Err(MiniGitError::InvalidPath {
                path: raw.clone(),
                reason: "pathspec did not match any tracked files".into(),
            });
        }
        for p in matches {
            if seen_removed.insert(p.clone()) {
                removed_paths.push(p);
            }
        }
    }

    if !cached {
        let head_map = match refs.resolve_head()?.1 {
            Some(oid) => {
                let tree = crate::revparse::peel_to_tree(&store, oid)?;
                flatten_tree(&store, tree)?
            }
            None => BTreeMap::new(),
        };
        // Pre-flight check ALL matched paths before deleting any file from disk.
        for p in &removed_paths {
            let Some(entry) = index.find_stage0(p) else {
                // Allow `minigit rm <path>` on unmerged entries (UD/DU/UU/AA) to resolve conflict.
                let full = repo.worktree().join(p);
                if fs::symlink_metadata(&full).is_ok_and(|m| m.file_type().is_dir()) {
                    return Err(MiniGitError::InvalidPath {
                        path: PathBuf::from(p),
                        reason: "tracked file was replaced by a directory".into(),
                    });
                }
                continue;
            };
            let entry_mode = entry.tree_mode()?;
            if let Some((h_mode, h_oid)) = head_map.get(p) {
                if *h_mode != entry_mode || *h_oid != entry.oid {
                    return Err(MiniGitError::InvalidPath {
                        path: PathBuf::from(p),
                        reason: "has changes staged in the index (use --cached to keep file)"
                            .into(),
                    });
                }
            } else {
                return Err(MiniGitError::InvalidPath {
                    path: PathBuf::from(p),
                    reason: "has changes staged in the index (use --cached to keep file)".into(),
                });
            }

            let full = repo.worktree().join(p);
            match fs::symlink_metadata(&full) {
                Err(_) => {}
                Ok(meta) if meta.file_type().is_dir() => {
                    return Err(MiniGitError::InvalidPath {
                        path: PathBuf::from(p),
                        reason: "tracked file was replaced by a directory".into(),
                    });
                }
                Ok(meta) => {
                    let dirty = if entry.matches_stat(&meta) && !entry.is_racy(index.file_mtime_sec)
                    {
                        false
                    } else {
                        let (data, wt_mode, _) = read_worktree_blob(&full)?;
                        let wt_oid = Oid::hash_object(ObjectKind::Blob, &data);
                        wt_mode != entry_mode || wt_oid != entry.oid
                    };
                    if dirty {
                        return Err(MiniGitError::InvalidPath {
                            path: PathBuf::from(p),
                            reason: "has local modifications (use --cached to keep file)".into(),
                        });
                    }
                }
            }
        }
    }

    for p in &removed_paths {
        index.remove_path(p);
    }

    if !cached {
        for p in &removed_paths {
            let full = repo.worktree().join(p);
            if fs::symlink_metadata(&full).is_ok() {
                fs::remove_file(&full)?;
                if let Some(parent) = full.parent() {
                    prune_empty_dirs(repo.worktree(), parent);
                }
            }
        }
    }

    lock.commit(&index)?;
    Ok(())
}

pub fn cmd_commit(cwd: &Path, message: Option<&str>) -> Result<()> {
    let repo = Repository::discover(cwd)?;
    let store = ObjectStore::new(repo.objects_dir());
    let index = Index::load(&repo.index_path())?;
    if index.has_unmerged() {
        return Err(MiniGitError::UnmergedEntries);
    }

    let merge_head = crate::merge::read_merge_head(&repo)?;
    let final_msg = match message {
        Some(m) => crate::cli::plumbing::normalize_commit_message(m),
        None => match crate::merge::read_merge_msg(&repo)? {
            Some(m) => m,
            None => {
                return Err(MiniGitError::InvalidArgument(
                    "commit requires -m <message>".into(),
                ));
            }
        },
    };

    if final_msg.trim().is_empty() {
        return Err(MiniGitError::InvalidCommit(
            "aborting commit due to empty commit message".into(),
        ));
    }

    let mut flat = Vec::with_capacity(index.entries.len());
    for entry in &index.entries {
        flat.push((entry.path_str()?.to_string(), entry.tree_mode()?, entry.oid));
    }
    let tree_oid = build_tree_from_flat_entries(&store, &flat)?;

    let refs = RefStore::new(repo.git_dir().to_path_buf());
    let (head_sym, parent_oid) = refs.resolve_head()?;
    if merge_head.is_none() {
        match parent_oid {
            Some(parent) => {
                let parent_raw = store.read_object(parent)?;
                let parent_commit = Commit::parse(&parent_raw.body)?;
                if parent_commit.tree == tree_oid {
                    return Err(MiniGitError::InvalidCommit(
                        "nothing to commit, working tree clean".into(),
                    ));
                }
            }
            None if index.entries.is_empty() => {
                return Err(MiniGitError::InvalidCommit(
                    "nothing to commit, working tree clean".into(),
                ));
            }
            None => {}
        }
    }

    let mut parents: Vec<Oid> = parent_oid.into_iter().collect();
    if let Some(mh) = merge_head {
        if !parents.contains(&mh) {
            parents.push(mh);
        }
    }
    let author = repo.resolve_author()?;
    let committer = repo.resolve_committer()?;
    let commit = Commit::new(tree_oid, parents, author, committer, final_msg);
    let commit_oid = store.write_raw(&commit.to_raw())?;

    match &head_sym {
        Some(ref_name) => refs.write_ref(ref_name, commit_oid)?,
        None => refs.write_head_detached(commit_oid)?,
    }
    if merge_head.is_some() {
        crate::merge::clear_merge_state(&repo);
    }

    let branch_label = head_sym
        .as_deref()
        .and_then(|r| r.strip_prefix("refs/heads/"))
        .unwrap_or("detached HEAD");
    println!(
        "[{branch_label} {}] {}",
        commit_oid.short(7),
        commit.subject()
    );
    Ok(())
}

#[derive(Debug, Default)]
pub struct StatusReport {
    pub branch: String,
    pub is_detached: bool,
    pub staged: Vec<(char, String)>,
    pub unstaged: Vec<(char, String)>,
    pub unmerged: Vec<(String, String)>,
    pub untracked: Vec<String>,
}

pub fn compute_status(repo: &Repository) -> Result<StatusReport> {
    let store = ObjectStore::new(repo.objects_dir());
    let index = Index::load(&repo.index_path())?;
    let ignore = GitIgnore::load_from_worktree(repo.worktree())?;
    let refs = RefStore::new(repo.git_dir().to_path_buf());
    let (head_sym, head_oid) = refs.resolve_head()?;

    let is_detached = head_sym.is_none() && head_oid.is_some();
    let branch = match &head_sym {
        Some(r) => r.strip_prefix("refs/heads/").unwrap_or(r).to_string(),
        None => match head_oid {
            Some(o) => format!("HEAD detached at {}", o.short(7)),
            None => "HEAD".to_string(),
        },
    };

    let head_tree_entries: BTreeMap<String, (TreeMode, Oid)> = match head_oid {
        Some(oid) => {
            let raw = store.read_object(oid)?;
            let commit = Commit::parse(&raw.body)?;
            flatten_tree(&store, commit.tree)?
        }
        None => BTreeMap::new(),
    };

    let mut stage0: BTreeMap<String, &IndexEntry> = BTreeMap::new();
    let mut conflict_stages: BTreeMap<String, (bool, bool, bool)> = BTreeMap::new();

    for entry in &index.entries {
        let path = entry.path_str()?.to_string();
        match entry.stage() {
            0 => {
                stage0.insert(path, entry);
            }
            1 => {
                conflict_stages.entry(path).or_default().0 = true;
            }
            2 => {
                conflict_stages.entry(path).or_default().1 = true;
            }
            3 => {
                conflict_stages.entry(path).or_default().2 = true;
            }
            _ => {}
        }
    }

    let mut report = StatusReport {
        branch,
        is_detached,
        ..Default::default()
    };

    // Unmerged conflicts.
    for (path, (b, o, t)) in &conflict_stages {
        let code = match (*b, *o, *t) {
            (true, false, false) => "DD",
            (false, true, false) => "AU",
            (true, true, false) => "UD",
            (false, false, true) => "UA",
            (true, false, true) => "DU",
            (false, true, true) => "AA",
            _ => "UU",
        };
        report.unmerged.push((code.to_string(), path.clone()));
    }

    // Staged: HEAD vs Index stage-0.
    for (path, entry) in &stage0 {
        let idx_mode = entry.tree_mode()?;
        match head_tree_entries.get(path) {
            None => report.staged.push(('A', path.clone())),
            Some((head_mode, head_oid)) => {
                if *head_mode != idx_mode || *head_oid != entry.oid {
                    let code =
                        if (*head_mode == TreeMode::Symlink) != (idx_mode == TreeMode::Symlink) {
                            'T'
                        } else {
                            'M'
                        };
                    report.staged.push((code, path.clone()));
                }
            }
        }
    }
    for path in head_tree_entries.keys() {
        if !stage0.contains_key(path) && !conflict_stages.contains_key(path) {
            report.staged.push(('D', path.clone()));
        }
    }
    report.staged.sort_by(|a, b| a.1.cmp(&b.1));

    // Unstaged: Index stage-0 vs Working Tree.
    for (path, entry) in &stage0 {
        let full = repo.worktree().join(path);
        match fs::symlink_metadata(&full) {
            Err(_) => report.unstaged.push(('D', path.clone())),
            Ok(meta) if !meta.file_type().is_file() && !meta.file_type().is_symlink() => {
                report.unstaged.push(('D', path.clone()));
            }
            Ok(meta) => {
                let idx_mode = entry.tree_mode()?;
                let status_code = if entry.matches_stat(&meta)
                    && !entry.is_racy(index.file_mtime_sec)
                {
                    None
                } else {
                    let (data, wt_mode, _) = read_worktree_blob(&full)?;
                    let wt_oid = Oid::hash_object(ObjectKind::Blob, &data);
                    if wt_mode != idx_mode || wt_oid != entry.oid {
                        let code =
                            if (wt_mode == TreeMode::Symlink) != (idx_mode == TreeMode::Symlink) {
                                'T'
                            } else {
                                'M'
                            };
                        Some(code)
                    } else {
                        None
                    }
                };
                if let Some(code) = status_code {
                    report.unstaged.push((code, path.clone()));
                }
            }
        }
    }
    report.unstaged.sort_by(|a, b| a.1.cmp(&b.1));

    // Untracked files minus .gitignore and tracked paths.
    let worktree_files = walk_worktree_files(repo.worktree(), &ignore)?;
    for f in worktree_files {
        if !stage0.contains_key(&f) && !conflict_stages.contains_key(&f) {
            report.untracked.push(f);
        }
    }

    Ok(report)
}

pub fn cmd_status(cwd: &Path, short: bool) -> Result<()> {
    let repo = Repository::discover(cwd)?;
    let report = compute_status(&repo)?;

    if short {
        let mut lines: Vec<(String, String)> = Vec::new();
        let mut staged_map = BTreeMap::new();
        let mut unstaged_map = BTreeMap::new();
        let mut unmerged_set = BTreeSet::new();
        for (c, p) in &report.staged {
            staged_map.insert(p.clone(), *c);
        }
        for (c, p) in &report.unstaged {
            unstaged_map.insert(p.clone(), *c);
        }
        for (code, p) in &report.unmerged {
            unmerged_set.insert(p.clone());
            lines.push((p.clone(), format!("{code} {p}")));
        }
        let all_tracked: BTreeSet<String> = staged_map
            .keys()
            .chain(unstaged_map.keys())
            .cloned()
            .collect();
        for p in all_tracked {
            if unmerged_set.contains(&p) {
                continue;
            }
            let x = staged_map.get(&p).copied().unwrap_or(' ');
            let y = unstaged_map.get(&p).copied().unwrap_or(' ');
            lines.push((p.clone(), format!("{x}{y} {p}")));
        }
        lines.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        for (_, line) in lines {
            println!("{line}");
        }
        for p in &report.untracked {
            println!("?? {p}");
        }
        return Ok(());
    }

    if report.is_detached {
        println!("{}", report.branch);
    } else {
        println!("On branch {}", report.branch);
    }
    if report.staged.is_empty()
        && report.unstaged.is_empty()
        && report.unmerged.is_empty()
        && report.untracked.is_empty()
    {
        println!("nothing to commit, working tree clean");
        return Ok(());
    }
    if !report.staged.is_empty() {
        println!("Changes to be committed:");
        for (c, p) in &report.staged {
            let label = match c {
                'A' => "new file:",
                'M' => "modified:",
                'D' => "deleted:",
                'T' => "typechange:",
                _ => "changed:",
            };
            println!("\t{label:<12} {p}");
        }
    }
    if !report.unmerged.is_empty() {
        println!("Unmerged paths:");
        for (code, p) in &report.unmerged {
            println!("\t{code:<12} {p}");
        }
    }
    if !report.unstaged.is_empty() {
        println!("Changes not staged for commit:");
        for (c, p) in &report.unstaged {
            let label = match c {
                'M' => "modified:",
                'D' => "deleted:",
                'T' => "typechange:",
                _ => "changed:",
            };
            println!("\t{label:<12} {p}");
        }
    }
    if !report.untracked.is_empty() {
        println!("Untracked files:");
        for p in &report.untracked {
            println!("\t{p}");
        }
    }
    Ok(())
}

pub fn cmd_log(
    cwd: &Path,
    max_count: Option<usize>,
    oneline: bool,
    graph: bool,
    rev: Option<&str>,
) -> Result<()> {
    use std::collections::{BinaryHeap, HashSet};

    let repo = Repository::discover(cwd)?;
    let store = ObjectStore::new(repo.objects_dir());
    let start_oid = crate::revparse::revparse(&repo, &store, rev.unwrap_or("HEAD"))?;
    let start_commit = crate::revparse::peel_to_commit(&store, start_oid)?;

    let mut heap: BinaryHeap<(i64, u64, Oid)> = BinaryHeap::new();
    let mut visited: HashSet<Oid> = HashSet::new();
    let mut seq = 0u64;

    let raw0 = store.read_object(start_commit)?;
    let c0 = Commit::parse(&raw0.body)?;
    heap.push((c0.committer.timestamp, u64::MAX - seq, start_commit));
    visited.insert(start_commit);
    seq += 1;

    let mut lanes: Vec<Oid> = vec![start_commit];
    let mut printed = 0usize;

    while let Some((_, _, oid)) = heap.pop() {
        if max_count.is_some_and(|limit| printed >= limit) {
            break;
        }
        let raw = store.read_object(oid)?;
        let commit = Commit::parse(&raw.body)?;

        let prefix = if graph {
            let pos = lanes.iter().position(|&x| x == oid).unwrap_or_else(|| {
                lanes.push(oid);
                lanes.len() - 1
            });
            let mut line = String::new();
            for i in 0..lanes.len() {
                if i == pos {
                    line.push_str("* ");
                } else {
                    line.push_str("| ");
                }
            }
            // Update active lanes with this commit's parents.
            if let Some(&first_parent) = commit.parents.first() {
                lanes[pos] = first_parent;
                for &extra_parent in commit.parents.iter().skip(1) {
                    if !lanes.contains(&extra_parent) {
                        lanes.insert(pos + 1, extra_parent);
                    }
                }
                // Collapse duplicate lane references to the same commit.
                let mut seen_lane = HashSet::new();
                lanes.retain(|l| seen_lane.insert(*l));
            } else {
                lanes.remove(pos);
            }
            line
        } else {
            String::new()
        };

        if oneline {
            println!("{prefix}{} {}", oid.short(7), commit.subject());
        } else {
            if printed > 0 && !graph {
                println!();
            }
            println!("{prefix}commit {}", oid.to_hex());
            let cont = if graph {
                "| ".repeat(lanes.len())
            } else {
                String::new()
            };
            if commit.parents.len() > 1 {
                let parents_short: Vec<String> =
                    commit.parents.iter().map(|p| p.short(7)).collect();
                println!("{cont}Merge: {}", parents_short.join(" "));
            }
            println!(
                "{cont}Author: {} <{}>",
                commit.author.name, commit.author.email
            );
            println!(
                "{cont}Date:   {} {}",
                commit.author.timestamp, commit.author.tz_offset
            );
            println!("{cont}");
            for line in commit.message.lines() {
                println!("{cont}    {line}");
            }
        }
        printed += 1;

        for parent in commit.parents {
            if visited.insert(parent) {
                let p_raw = store.read_object(parent)?;
                let p_commit = Commit::parse(&p_raw.body)?;
                heap.push((p_commit.committer.timestamp, u64::MAX - seq, parent));
                seq += 1;
            }
        }
    }
    Ok(())
}

pub fn cmd_branch(cwd: &Path, delete: bool, force_delete: bool, args: &[String]) -> Result<()> {
    let repo = Repository::discover(cwd)?;
    let store = ObjectStore::new(repo.objects_dir());
    let refs = RefStore::new(repo.git_dir().to_path_buf());

    if delete || force_delete {
        if args.is_empty() {
            return Err(MiniGitError::BranchError(
                "branch name required for deletion".into(),
            ));
        }
        let current = refs.current_branch()?;
        let head_commit = if delete && !force_delete {
            let (_, head_oid) = refs.resolve_head()?;
            Some(head_oid.ok_or_else(|| {
                MiniGitError::BranchError("cannot verify merge status on unborn HEAD".into())
            })?)
        } else {
            None
        };
        let mut to_delete: Vec<(&str, String, Oid)> = Vec::new();
        let mut seen = BTreeSet::new();
        for branch_name in args {
            if !seen.insert(branch_name.as_str()) {
                continue;
            }
            if current.as_deref() == Some(branch_name.as_str()) {
                return Err(MiniGitError::BranchError(format!(
                    "cannot delete checked-out branch '{branch_name}'"
                )));
            }
            let full_ref = format!("refs/heads/{branch_name}");
            let target_oid = refs.read_ref(&full_ref)?.ok_or_else(|| {
                MiniGitError::BranchError(format!("branch '{branch_name}' not found"))
            })?;
            if let Some(hc) = head_commit {
                if !crate::merge::is_ancestor(&store, target_oid, hc)? {
                    return Err(MiniGitError::BranchError(format!(
                        "branch '{branch_name}' is not fully merged (use -D to force delete)"
                    )));
                }
            }
            to_delete.push((branch_name.as_str(), full_ref, target_oid));
        }
        for (branch_name, full_ref, target_oid) in to_delete {
            refs.delete_ref(&full_ref)?;
            println!(
                "Deleted branch {branch_name} (was {}).",
                target_oid.short(7)
            );
        }
        return Ok(());
    }

    if args.is_empty() {
        let (head_sym, head_oid) = refs.resolve_head()?;
        let current = head_sym
            .as_deref()
            .and_then(|r| r.strip_prefix("refs/heads/"));
        if head_sym.is_none() {
            if let Some(oid) = head_oid {
                println!("* (HEAD detached at {})", oid.short(7));
            }
        }
        for b in refs.list_branches()?.keys() {
            if current == Some(b.as_str()) {
                println!("* {b}");
            } else {
                println!("  {b}");
            }
        }
        return Ok(());
    }

    if args.len() > 2 {
        return Err(MiniGitError::InvalidArgument(
            "branch accepts at most <name> [<start-point>]".into(),
        ));
    }

    let branch_name = args[0].as_str();
    let start_point = args.get(1).map(String::as_str);
    crate::repo::validate_branch_name(branch_name)?;
    let full_ref = format!("refs/heads/{branch_name}");
    if refs.read_ref(&full_ref)?.is_some() {
        return Err(MiniGitError::BranchError(format!(
            "a branch named '{branch_name}' already exists"
        )));
    }
    let start_rev = start_point.unwrap_or("HEAD");
    let raw_oid = crate::revparse::revparse(&repo, &store, start_rev)?;
    let commit_oid = crate::revparse::peel_to_commit(&store, raw_oid)?;
    refs.write_ref(&full_ref, commit_oid)?;
    Ok(())
}

pub fn cmd_tag(
    cwd: &Path,
    annotated: bool,
    message: Option<&str>,
    name: Option<&str>,
    target: Option<&str>,
) -> Result<()> {
    let repo = Repository::discover(cwd)?;
    let store = ObjectStore::new(repo.objects_dir());
    let refs = RefStore::new(repo.git_dir().to_path_buf());

    let Some(tag_name) = name else {
        if annotated || message.is_some() {
            return Err(MiniGitError::TagError(
                "tag name required with -a or -m".into(),
            ));
        }
        for t in refs.list_tags()?.keys() {
            println!("{t}");
        }
        return Ok(());
    };

    crate::repo::validate_branch_name(tag_name)
        .map_err(|_| MiniGitError::TagError(format!("invalid tag name '{tag_name}'")))?;
    let full_ref = format!("refs/tags/{tag_name}");
    if refs.read_ref(&full_ref)?.is_some() {
        return Err(MiniGitError::TagError(format!(
            "tag '{tag_name}' already exists"
        )));
    }

    let target_oid = crate::revparse::revparse(&repo, &store, target.unwrap_or("HEAD"))?;
    let ref_oid = if annotated || message.is_some() {
        let msg = message.ok_or_else(|| {
            MiniGitError::TagError("annotated tag (-a) requires a message (-m)".into())
        })?;
        let target_raw = store.read_object(target_oid)?;
        let tagger = repo.resolve_committer()?;
        let tag_obj = crate::objects::Tag::new(
            target_oid,
            target_raw.kind,
            tag_name.to_string(),
            Some(tagger),
            crate::cli::plumbing::normalize_commit_message(msg),
        );
        store.write_raw(&tag_obj.to_raw())?
    } else {
        target_oid
    };

    refs.write_ref(&full_ref, ref_oid)?;
    Ok(())
}

/// Return `Some(reason)` if replacing directory `full` (repo-relative `dir_rel`) with a file
/// would overwrite an untracked file or an untracked/empty directory not fully emptied by `deleted_paths`.
pub(crate) fn check_dir_cleanly_removable(
    repo: &Repository,
    full: &Path,
    dir_rel: &str,
    deleted_paths: &BTreeSet<String>,
) -> Result<Option<String>> {
    for entry in walkdir::WalkDir::new(full).follow_links(false) {
        let entry = entry.map_err(|e| MiniGitError::Io(e.into()))?;
        if entry.file_type().is_dir() {
            let d_rel = if entry.path() == full {
                dir_rel.to_string()
            } else {
                repo.rel_path(entry.path())?
            };
            let prefix = format!("{d_rel}/");
            if !deleted_paths.iter().any(|p| p.starts_with(&prefix)) {
                return Ok(Some(format!("untracked directory '{d_rel}'")));
            }
            continue;
        }
        let rel = repo.rel_path(entry.path())?;
        if !deleted_paths.contains(&rel) {
            return Ok(Some(format!("untracked working tree file '{rel}'")));
        }
    }
    Ok(None)
}

/// Safely replace the working tree and index from `current_tree` to `target_tree`.
/// Holds `.git/index.lock` across the entire operation and runs strict pre-flight
/// dirty-tree and untracked-overwrite checks before modifying disk.
pub fn checkout_tree_safely(
    repo: &Repository,
    store: &ObjectStore,
    current_tree: Option<Oid>,
    target_tree: Oid,
) -> Result<()> {
    let lock = IndexLock::acquire(&repo.index_path())?;
    let index = Index::load(&repo.index_path())?;
    if index.has_unmerged() {
        return Err(MiniGitError::CheckoutAborted(
            "index has unmerged entries; resolve conflicts first".into(),
        ));
    }

    if current_tree == Some(target_tree) {
        return Ok(());
    }

    let status = compute_status(repo)?;
    if !status.staged.is_empty() || !status.unstaged.is_empty() || !status.unmerged.is_empty() {
        return Err(MiniGitError::CheckoutAborted(
            "your local changes would be overwritten by checkout; commit or discard them first"
                .into(),
        ));
    }

    let current_map = match current_tree {
        Some(t) => flatten_tree(store, t)?,
        None => BTreeMap::new(),
    };
    let target_map = flatten_tree(store, target_tree)?;
    let deleted_paths: BTreeSet<String> = current_map
        .keys()
        .filter(|p| !target_map.contains_key(*p))
        .cloned()
        .collect();

    // Pre-flight check for untracked file / directory collisions before touching disk.
    for path in target_map.keys() {
        if current_map.contains_key(path) {
            continue;
        }
        let full = repo.worktree().join(path);
        if let Ok(meta) = fs::symlink_metadata(&full) {
            if meta.file_type().is_dir() {
                // Allow clean dir -> file transition iff every descendant file AND dir is emptied by deletions.
                if let Some(reason) =
                    check_dir_cleanly_removable(repo, &full, path, &deleted_paths)?
                {
                    return Err(MiniGitError::CheckoutAborted(format!(
                        "{reason} would be overwritten by checkout"
                    )));
                }
            } else {
                return Err(MiniGitError::CheckoutAborted(format!(
                    "untracked working tree file '{path}' would be overwritten by checkout"
                )));
            }
        }
        // Check no ancestor of `path` is an untracked regular file or symlink.
        let mut ancestor = repo.worktree().to_path_buf();
        let parts: Vec<&str> = path.split('/').collect();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            ancestor.push(part);
            if let Ok(meta) = fs::symlink_metadata(&ancestor) {
                if !meta.file_type().is_dir() {
                    let anc_rel = repo.rel_path(&ancestor).unwrap_or_default();
                    if !current_map.contains_key(&anc_rel) {
                        return Err(MiniGitError::CheckoutAborted(format!(
                            "untracked file '{anc_rel}' blocks directory for '{path}'"
                        )));
                    }
                }
            }
        }
    }

    // Step 1: Delete tracked files absent in target tree and prune empty parent directories.
    for path in current_map.keys() {
        if !target_map.contains_key(path) {
            let full = repo.worktree().join(path);
            if fs::symlink_metadata(&full).is_ok() {
                fs::remove_file(&full)?;
                if let Some(parent) = full.parent() {
                    prune_empty_dirs(repo.worktree(), parent);
                }
            }
        }
    }

    // Step 2: Materialize new or changed entries preserving modes (0o755, 0o644) and symlinks.
    let mut new_index = Index::new();
    for (path, (mode, oid)) in &target_map {
        let full = repo.worktree().join(path);
        let unchanged =
            current_map.get(path) == Some(&(*mode, *oid)) && fs::symlink_metadata(&full).is_ok();
        if !unchanged {
            write_worktree_entry(repo.worktree(), path, *mode, *oid, store)?;
        }
        let meta = fs::symlink_metadata(&full)?;
        new_index.upsert(IndexEntry::from_metadata(path, *oid, &meta, 0));
    }

    lock.commit(&new_index)?;
    Ok(())
}

pub fn write_worktree_entry(
    worktree: &Path,
    rel_path: &str,
    mode: TreeMode,
    oid: Oid,
    store: &ObjectStore,
) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;

    let raw = store.read_object(oid)?;
    let full = worktree.join(rel_path);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Ok(existing) = fs::symlink_metadata(&full) {
        if existing.file_type().is_dir() {
            return Err(MiniGitError::CheckoutAborted(format!(
                "directory '{rel_path}' blocks writing file"
            )));
        }
        fs::remove_file(&full)?;
    }
    match mode {
        TreeMode::Symlink => {
            let target = std::ffi::OsStr::from_bytes(&raw.body);
            std::os::unix::fs::symlink(target, &full)?;
        }
        TreeMode::Executable => {
            fs::write(&full, &raw.body)?;
            let mut perms = fs::metadata(&full)?.permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&full, perms)?;
        }
        TreeMode::Regular => {
            fs::write(&full, &raw.body)?;
            let mut perms = fs::metadata(&full)?.permissions();
            perms.set_mode(0o644);
            fs::set_permissions(&full, perms)?;
        }
        TreeMode::Directory => {
            return Err(MiniGitError::InvalidTree(format!(
                "cannot write directory entry '{rel_path}' as file"
            )));
        }
    }
    Ok(())
}

pub fn cmd_checkout(cwd: &Path, new_branch: Option<&str>, target: Option<&str>) -> Result<()> {
    let repo = Repository::discover(cwd)?;
    let store = ObjectStore::new(repo.objects_dir());
    let refs = RefStore::new(repo.git_dir().to_path_buf());

    if let Some(branch) = new_branch {
        crate::repo::validate_branch_name(branch)?;
        let ref_name = format!("refs/heads/{branch}");
        if refs.read_ref(&ref_name)?.is_some() {
            return Err(MiniGitError::BranchError(format!(
                "a branch named '{branch}' already exists"
            )));
        }
    }

    let (current_head_sym, current_head_oid) = refs.resolve_head()?;

    // Support `minigit checkout -b <new>` on an unborn repository.
    if let (Some(branch), None, None) = (new_branch, target, current_head_oid) {
        let ref_name = format!("refs/heads/{branch}");
        let mut head_lock = refs.lock_head()?;
        head_lock.commit(format!("ref: {ref_name}\n").as_bytes())?;
        crate::merge::clear_merge_state(&repo);
        println!("Switched to a new branch '{branch}'");
        return Ok(());
    }

    let target_spec = match (new_branch, target) {
        (_, Some(t)) => t,
        (Some(_), None) => "HEAD",
        (None, None) => {
            return Err(MiniGitError::InvalidArgument(
                "checkout requires a target branch, tag, or commit".into(),
            ));
        }
    };

    let current_tree = match current_head_oid {
        Some(oid) => Some(crate::revparse::peel_to_tree(&store, oid)?),
        None => None,
    };

    // Prefer exact local branch ref over tags when checking out a branch name (avoids tag/branch collision).
    let branch_ref = format!("refs/heads/{target_spec}");
    let branch_oid = refs.read_ref(&branch_ref).ok().flatten();
    let is_existing_branch = branch_oid.is_some();
    let target_oid = match (new_branch, branch_oid) {
        (None, Some(oid)) => oid,
        _ => crate::revparse::revparse(&repo, &store, target_spec)?,
    };
    let target_commit = crate::revparse::peel_to_commit(&store, target_oid)?;
    let target_tree = crate::revparse::peel_to_tree(&store, target_commit)?;

    // Acquire ref locks BEFORE mutating working tree or index so lock/dir conflicts leave disk clean.
    let mut branch_lock = if let Some(branch) = new_branch {
        let ref_name = format!("refs/heads/{branch}");
        Some(refs.lock_ref(&ref_name)?)
    } else {
        None
    };
    let mut head_lock = if new_branch.is_none() && target_spec == "HEAD" {
        None
    } else {
        Some(refs.lock_head()?)
    };

    checkout_tree_safely(&repo, &store, current_tree, target_tree)?;

    if let Some(branch) = new_branch {
        let ref_name = format!("refs/heads/{branch}");
        if let Some(mut b_lock) = branch_lock.take() {
            b_lock.commit(format!("{}\n", target_commit.to_hex()).as_bytes())?;
        }
        if let Some(mut h_lock) = head_lock.take() {
            h_lock.commit(format!("ref: {ref_name}\n").as_bytes())?;
        }
        println!("Switched to a new branch '{branch}'");
    } else if target_spec == "HEAD" {
        // Checking out HEAD preserves symbolic branch HEAD when attached, or stays detached.
        let _ = current_head_sym;
    } else if is_existing_branch {
        if let Some(mut h_lock) = head_lock.take() {
            h_lock.commit(format!("ref: {branch_ref}\n").as_bytes())?;
        }
        println!("Switched to branch '{target_spec}'");
    } else {
        if let Some(mut h_lock) = head_lock.take() {
            h_lock.commit(format!("{}\n", target_commit.to_hex()).as_bytes())?;
        }
        println!("HEAD is now at {}", target_commit.short(7));
    }
    crate::merge::clear_merge_state(&repo);
    Ok(())
}

pub fn cmd_diff(cwd: &Path, staged: bool, revs: &[String]) -> Result<()> {
    use crate::diff::{format_file_diff_bytes, FileDiffInput, DEFAULT_CONTEXT};
    use std::io::Write;

    let repo = Repository::discover(cwd)?;
    let store = ObjectStore::new(repo.objects_dir());
    let refs = RefStore::new(repo.git_dir().to_path_buf());

    let mut out: Vec<u8> = Vec::new();

    if staged {
        let old_map = if revs.is_empty() {
            let (_, head_oid) = refs.resolve_head()?;
            match head_oid {
                Some(oid) => {
                    let tree = crate::revparse::peel_to_tree(&store, oid)?;
                    flatten_tree(&store, tree)?
                }
                None => BTreeMap::new(),
            }
        } else if revs.len() == 1 {
            let oid = crate::revparse::revparse(&repo, &store, &revs[0])?;
            let tree = crate::revparse::peel_to_tree(&store, oid)?;
            flatten_tree(&store, tree)?
        } else {
            return Err(MiniGitError::InvalidArgument(
                "diff --staged accepts at most one revision argument".into(),
            ));
        };
        let index = Index::load(&repo.index_path())?;
        let mut new_map = BTreeMap::new();
        for e in &index.entries {
            if e.stage() == 0 {
                new_map.insert(e.path_str()?.to_string(), (e.tree_mode()?, e.oid));
            }
        }
        diff_tree_maps(&store, &old_map, &new_map, &mut out)?;
    } else if revs.len() == 2 {
        let oid_a = crate::revparse::revparse(&repo, &store, &revs[0])?;
        let oid_b = crate::revparse::revparse(&repo, &store, &revs[1])?;
        let tree_a = crate::revparse::peel_to_tree(&store, oid_a)?;
        let tree_b = crate::revparse::peel_to_tree(&store, oid_b)?;
        let map_a = flatten_tree(&store, tree_a)?;
        let map_b = flatten_tree(&store, tree_b)?;
        diff_tree_maps(&store, &map_a, &map_b, &mut out)?;
    } else if revs.is_empty() || revs.len() == 1 {
        let index = Index::load(&repo.index_path())?;
        let mut idx_map = BTreeMap::new();
        for e in &index.entries {
            if e.stage() == 0 {
                idx_map.insert(e.path_str()?.to_string(), (e.tree_mode()?, e.oid));
            }
        }
        let old_map = if let Some(rev) = revs.first() {
            let oid = crate::revparse::revparse(&repo, &store, rev)?;
            let tree = crate::revparse::peel_to_tree(&store, oid)?;
            flatten_tree(&store, tree)?
        } else {
            idx_map.clone()
        };

        let all_paths: BTreeSet<String> = old_map.keys().chain(idx_map.keys()).cloned().collect();

        for path in all_paths {
            let old_entry = old_map.get(&path).copied();
            let old_body = match old_entry {
                Some((_, oid)) => Some(store.read_object(oid)?.body),
                None => None,
            };
            let old_tuple = match (old_entry, old_body.as_deref()) {
                (Some((m, o)), Some(b)) => Some((m, o, b)),
                _ => None,
            };
            let diff_chunk = if !idx_map.contains_key(&path) {
                format_file_diff_bytes(
                    &FileDiffInput {
                        path: &path,
                        old: old_tuple,
                        new: None,
                    },
                    DEFAULT_CONTEXT,
                )
            } else {
                let full = repo.worktree().join(&path);
                match fs::symlink_metadata(&full) {
                    Ok(meta) if meta.file_type().is_file() || meta.file_type().is_symlink() => {
                        let (wt_bytes, wt_mode, _) = read_worktree_blob(&full)?;
                        let wt_oid = Oid::hash_object(ObjectKind::Blob, &wt_bytes);
                        format_file_diff_bytes(
                            &FileDiffInput {
                                path: &path,
                                old: old_tuple,
                                new: Some((wt_mode, wt_oid, &wt_bytes)),
                            },
                            DEFAULT_CONTEXT,
                        )
                    }
                    _ => format_file_diff_bytes(
                        &FileDiffInput {
                            path: &path,
                            old: old_tuple,
                            new: None,
                        },
                        DEFAULT_CONTEXT,
                    ),
                }
            };
            out.extend_from_slice(&diff_chunk);
        }
    } else {
        return Err(MiniGitError::InvalidArgument(
            "diff accepts at most two revisions".into(),
        ));
    }

    let stdout = std::io::stdout();
    let mut handle = stdout.lock();
    handle.write_all(&out)?;
    Ok(())
}

pub fn cmd_gc(cwd: &Path, aggressive_delta: bool, prune_refs: bool) -> Result<()> {
    use crate::objects::{Tag, Tree};
    use crate::pack::PackWriter;
    use std::collections::HashSet;

    let repo = Repository::discover(cwd)?;
    let store = ObjectStore::new(repo.objects_dir());
    let refs = RefStore::new(repo.git_dir().to_path_buf());

    // Collect reachability roots: HEAD, all refs, MERGE_HEAD, and index entries.
    let mut stack: Vec<Oid> = Vec::new();
    let (_, head_oid) = refs.resolve_head()?;
    if let Some(h) = head_oid {
        stack.push(h);
    }
    for oid in refs.list_all_refs()?.into_values() {
        stack.push(oid);
    }
    if let Some(mh) = crate::merge::read_merge_head(&repo)? {
        stack.push(mh);
    }
    let index = Index::load(&repo.index_path())?;
    for entry in &index.entries {
        stack.push(entry.oid);
    }

    let mut visited: HashSet<Oid> = HashSet::new();
    let mut collected = Vec::new();

    while let Some(oid) = stack.pop() {
        if !visited.insert(oid) {
            continue;
        }
        let raw = store.read_object(oid)?;
        match raw.kind {
            ObjectKind::Blob => {}
            ObjectKind::Tree => {
                let tree = Tree::parse(&raw.body)?;
                for entry in tree.entries {
                    stack.push(entry.oid);
                }
            }
            ObjectKind::Commit => {
                let commit = Commit::parse(&raw.body)?;
                stack.push(commit.tree);
                for parent in commit.parents {
                    stack.push(parent);
                }
            }
            ObjectKind::Tag => {
                let tag = Tag::parse(&raw.body)?;
                stack.push(tag.object);
            }
        }
        collected.push((oid, raw));
    }

    if collected.is_empty() {
        if prune_refs {
            let _ = refs.pack_refs(&store)?;
        }
        println!("Nothing to pack.");
        return Ok(());
    }

    let pack_dir = repo.objects_dir().join("pack");
    fs::create_dir_all(&pack_dir)?;
    let existing_pack_files: Vec<PathBuf> = fs::read_dir(&pack_dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            matches!(
                p.extension().and_then(|s| s.to_str()),
                Some("pack") | Some("idx")
            )
        })
        .collect();

    let written = PackWriter::write_pack(&pack_dir, &collected, aggressive_delta)?;

    // Remove superseded old idx files first, then old pack files.
    let (old_idxs, old_packs): (Vec<PathBuf>, Vec<PathBuf>) = existing_pack_files
        .into_iter()
        .filter(|p| *p != written.pack_path && *p != written.idx_path)
        .partition(|p| p.extension().and_then(|s| s.to_str()) == Some("idx"));
    for old in old_idxs.into_iter().chain(old_packs) {
        let _ = fs::remove_file(old);
    }

    store.invalidate_packs();

    // Prune loose objects that are now safely stored in the new packfile.
    let mut pruned_loose = 0usize;
    for loose_oid in store.list_loose_oids()? {
        if visited.contains(&loose_oid) {
            let path = store.loose_path(loose_oid);
            if fs::remove_file(&path).is_ok() {
                pruned_loose += 1;
                if let Some(shard_dir) = path.parent() {
                    if let Ok(mut it) = fs::read_dir(shard_dir) {
                        if it.next().is_none() {
                            let _ = fs::remove_dir(shard_dir);
                        }
                    }
                }
            }
        }
    }

    let pruned_refs = if prune_refs {
        refs.pack_refs(&store)?
    } else {
        0
    };

    println!(
        "Packed {} objects ({} deltas) into {} (pruned {} loose objects, {} loose refs).",
        written.object_count,
        written.delta_count,
        written
            .pack_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("pack"),
        pruned_loose,
        pruned_refs
    );
    Ok(())
}

fn diff_tree_maps(
    store: &ObjectStore,
    old_map: &BTreeMap<String, (TreeMode, Oid)>,
    new_map: &BTreeMap<String, (TreeMode, Oid)>,
    out: &mut Vec<u8>,
) -> Result<()> {
    use crate::diff::{format_file_diff_bytes, FileDiffInput, DEFAULT_CONTEXT};

    let all_paths: BTreeSet<&String> = old_map.keys().chain(new_map.keys()).collect();
    for path in all_paths {
        let old_meta = old_map.get(path).copied();
        let new_meta = new_map.get(path).copied();
        if old_meta == new_meta {
            continue;
        }
        let old_body = match old_meta {
            Some((_, oid)) => Some(store.read_object(oid)?.body),
            None => None,
        };
        let new_body = match new_meta {
            Some((_, oid)) => Some(store.read_object(oid)?.body),
            None => None,
        };
        let old_tuple = match (old_meta, old_body.as_deref()) {
            (Some((m, o)), Some(b)) => Some((m, o, b)),
            _ => None,
        };
        let new_tuple = match (new_meta, new_body.as_deref()) {
            (Some((m, o)), Some(b)) => Some((m, o, b)),
            _ => None,
        };
        out.extend_from_slice(&format_file_diff_bytes(
            &FileDiffInput {
                path,
                old: old_tuple,
                new: new_tuple,
            },
            DEFAULT_CONTEXT,
        ));
    }
    Ok(())
}
