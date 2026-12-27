use crate::error::{MiniGitError, Result};
use crate::ignore::{walk_worktree_files, GitIgnore};
use crate::index::{Index, IndexEntry};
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
            // Add entire worktree (excluding ignored and .git).
            let files = walk_worktree_files(repo.worktree(), &ignore)?;
            for f in files {
                stage_file(&repo, &store, &mut index, &f)?;
                changed = true;
            }
            // Remove any tracked paths that no longer exist on disk.
            let existing: BTreeSet<String> = index
                .entries
                .iter()
                .filter_map(|e| e.path_str().ok().map(str::to_string))
                .collect();
            for p in existing {
                if fs::symlink_metadata(repo.worktree().join(&p)).is_err() {
                    index.remove_path(&p);
                    changed = true;
                }
            }
            continue;
        }

        let target = repo.worktree().join(&rel);
        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.file_type().is_dir() => {
                let prefix = format!("{rel}/");
                let files = walk_worktree_files(repo.worktree(), &ignore)?;
                for f in files {
                    if f.starts_with(&prefix) {
                        stage_file(&repo, &store, &mut index, &f)?;
                        changed = true;
                    }
                }
                let tracked_under: Vec<String> = index
                    .entries
                    .iter()
                    .filter_map(|e| e.path_str().ok().map(str::to_string))
                    .filter(|p| p.starts_with(&prefix))
                    .collect();
                for p in tracked_under {
                    if fs::symlink_metadata(repo.worktree().join(&p)).is_err() {
                        index.remove_path(&p);
                        changed = true;
                    }
                }
            }
            Ok(_) => {
                stage_file(&repo, &store, &mut index, &rel)?;
                changed = true;
            }
            Err(_) => {
                // Allow `minigit add deleted_file` to stage deletions.
                if index.remove_path(&rel) {
                    changed = true;
                } else {
                    return Err(MiniGitError::InvalidPath {
                        path: raw.clone(),
                        reason: "pathspec did not match any files".into(),
                    });
                }
            }
        }
    }

    if changed {
        index.write_atomic(&repo.index_path())?;
    }
    Ok(())
}

fn stage_file(repo: &Repository, store: &ObjectStore, index: &mut Index, rel: &str) -> Result<()> {
    let full = repo.worktree().join(rel);
    let (data, _mode, meta) = read_worktree_blob(&full)?;
    let oid = store.write_object(ObjectKind::Blob, &data)?;
    let entry = IndexEntry::from_metadata(rel, oid, &meta, 0);
    index.set_resolved(entry);
    Ok(())
}

pub fn cmd_rm(cwd: &Path, cached: bool, paths: &[PathBuf]) -> Result<()> {
    if paths.is_empty() {
        return Err(MiniGitError::InvalidArgument(
            "rm requires at least one path".into(),
        ));
    }
    let repo = Repository::discover(cwd)?;
    let mut index = Index::load(&repo.index_path())?;
    let mut removed_paths = Vec::new();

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
            .filter(|p| p == &rel || p.starts_with(&prefix))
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
            index.remove_path(&p);
            removed_paths.push(p);
        }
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

    index.write_atomic(&repo.index_path())?;
    Ok(())
}

pub fn cmd_commit(cwd: &Path, message: &str) -> Result<()> {
    let repo = Repository::discover(cwd)?;
    let store = ObjectStore::new(repo.objects_dir());
    let index = Index::load(&repo.index_path())?;
    if index.has_unmerged() {
        return Err(MiniGitError::UnmergedEntries);
    }

    let mut flat = Vec::with_capacity(index.entries.len());
    for entry in &index.entries {
        flat.push((entry.path_str()?.to_string(), entry.tree_mode()?, entry.oid));
    }
    let tree_oid = build_tree_from_flat_entries(&store, &flat)?;

    let refs = RefStore::new(repo.git_dir().to_path_buf());
    let (head_sym, parent_oid) = refs.resolve_head()?;
    if let Some(parent) = parent_oid {
        let parent_raw = store.read_object(parent)?;
        let parent_commit = Commit::parse(&parent_raw.body)?;
        if parent_commit.tree == tree_oid {
            return Err(MiniGitError::InvalidCommit(
                "nothing to commit, working tree clean".into(),
            ));
        }
    }

    let parents = parent_oid.into_iter().collect();
    let author = repo.resolve_author()?;
    let committer = repo.resolve_committer()?;
    let msg = crate::cli::plumbing::normalize_commit_message(message);
    let commit = Commit::new(tree_oid, parents, author, committer, msg);
    let commit_oid = store.write_raw(&commit.to_raw())?;

    match &head_sym {
        Some(ref_name) => refs.write_ref(ref_name, commit_oid)?,
        None => refs.write_head_detached(commit_oid)?,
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
                    report.staged.push(('M', path.clone()));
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
                let modified = if entry.matches_stat(&meta) && !entry.is_racy(index.file_mtime_sec)
                {
                    false
                } else {
                    let (data, wt_mode, _) = read_worktree_blob(&full)?;
                    let wt_oid = Oid::hash_object(ObjectKind::Blob, &data);
                    wt_mode != entry.tree_mode()? || wt_oid != entry.oid
                };
                if modified {
                    report.unstaged.push(('M', path.clone()));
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

    println!("On branch {}", report.branch);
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

pub fn is_ancestor(store: &ObjectStore, ancestor: Oid, descendant: Oid) -> Result<bool> {
    use std::collections::{HashSet, VecDeque};

    if ancestor == descendant {
        return Ok(true);
    }
    let mut queue = VecDeque::new();
    let mut visited = HashSet::new();
    queue.push_back(descendant);
    visited.insert(descendant);

    while let Some(cur) = queue.pop_front() {
        let raw = store.read_object(cur)?;
        let commit = Commit::parse(&raw.body)?;
        for parent in commit.parents {
            if parent == ancestor {
                return Ok(true);
            }
            if visited.insert(parent) {
                queue.push_back(parent);
            }
        }
    }
    Ok(false)
}

pub fn cmd_branch(
    cwd: &Path,
    delete: bool,
    force_delete: bool,
    name: Option<&str>,
    start_point: Option<&str>,
) -> Result<()> {
    let repo = Repository::discover(cwd)?;
    let store = ObjectStore::new(repo.objects_dir());
    let refs = RefStore::new(repo.git_dir().to_path_buf());

    if delete || force_delete {
        let branch_name = name
            .ok_or_else(|| MiniGitError::BranchError("branch name required for deletion".into()))?;
        let current = refs.current_branch()?;
        if current.as_deref() == Some(branch_name) {
            return Err(MiniGitError::BranchError(format!(
                "cannot delete checked-out branch '{branch_name}'"
            )));
        }
        let full_ref = format!("refs/heads/{branch_name}");
        let target_oid = refs.read_ref(&full_ref)?.ok_or_else(|| {
            MiniGitError::BranchError(format!("branch '{branch_name}' not found"))
        })?;
        if delete && !force_delete {
            let (_, head_oid) = refs.resolve_head()?;
            let head_commit = head_oid.ok_or_else(|| {
                MiniGitError::BranchError("cannot verify merge status on unborn HEAD".into())
            })?;
            if !is_ancestor(&store, target_oid, head_commit)? {
                return Err(MiniGitError::BranchError(format!(
                    "branch '{branch_name}' is not fully merged (use -D to force delete)"
                )));
            }
        }
        refs.delete_ref(&full_ref)?;
        println!(
            "Deleted branch {branch_name} (was {}).",
            target_oid.short(7)
        );
        return Ok(());
    }

    let Some(branch_name) = name else {
        let current = refs.current_branch()?;
        for b in refs.list_branches()?.keys() {
            if current.as_deref() == Some(b.as_str()) {
                println!("* {b}");
            } else {
                println!("  {b}");
            }
        }
        return Ok(());
    };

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
