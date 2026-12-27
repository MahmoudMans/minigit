use crate::error::{MiniGitError, Result};
use globset::{GlobBuilder, GlobMatcher};
use std::fs;
use std::path::Path;
use walkdir::WalkDir;

#[derive(Debug, Clone)]
struct IgnoreRule {
    base_dir: String, // "" for root, "sub/dir" for nested .gitignore
    negated: bool,
    dir_only: bool,
    matchers: Vec<GlobMatcher>,
}

impl IgnoreRule {
    fn matches(&self, rel_path: &str, is_dir: bool) -> bool {
        if self.dir_only && !is_dir {
            return false;
        }
        let sub = if self.base_dir.is_empty() {
            rel_path
        } else {
            let prefix = format!("{}/", self.base_dir);
            match rel_path.strip_prefix(&prefix) {
                Some(rest) => rest,
                None => return false,
            }
        };
        if sub.is_empty() {
            return false;
        }
        self.matchers.iter().any(|m| m.is_match(sub))
    }
}

/// Root and nested `.gitignore` matcher backed by `globset`.
#[derive(Debug, Clone, Default)]
pub struct GitIgnore {
    rules: Vec<IgnoreRule>,
}

impl GitIgnore {
    pub fn new() -> Self {
        Self { rules: Vec::new() }
    }

    /// Parse a single `.gitignore` file scoped to `base_dir` (empty string for repo root).
    pub fn add_gitignore_content(&mut self, base_dir: &str, content: &str) -> Result<()> {
        let base = base_dir.trim_matches('/').to_string();
        for raw_line in content.lines() {
            if let Some(rule) = parse_rule(&base, raw_line)? {
                self.rules.push(rule);
            }
        }
        Ok(())
    }

    /// Parse a single `.gitignore` file skipping syntactically invalid glob lines (matching real `git`).
    pub fn add_gitignore_content_tolerant(&mut self, base_dir: &str, content: &str) {
        let base = base_dir.trim_matches('/').to_string();
        for raw_line in content.lines() {
            if let Ok(Some(rule)) = parse_rule(&base, raw_line) {
                self.rules.push(rule);
            }
        }
    }

    /// Load root and nested `.gitignore` files present inside `worktree` using top-down BFS,
    /// pruning `.git/` and already-ignored directories immediately.
    pub fn load_from_worktree(worktree: &Path) -> Result<Self> {
        use std::collections::VecDeque;
        use std::path::PathBuf;

        let mut gi = Self::new();
        let mut queue: VecDeque<(String, PathBuf)> = VecDeque::new();
        queue.push_back((String::new(), worktree.to_path_buf()));

        while let Some((rel_dir, full_dir)) = queue.pop_front() {
            let gi_path = full_dir.join(".gitignore");
            if gi_path.is_file() {
                let bytes = fs::read(&gi_path)?;
                let content = String::from_utf8_lossy(&bytes);
                gi.add_gitignore_content_tolerant(&rel_dir, &content);
            }

            let mut subdirs: Vec<(String, PathBuf)> = Vec::new();
            for entry in fs::read_dir(&full_dir)? {
                let entry = entry?;
                if !entry.file_type()?.is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.eq_ignore_ascii_case(".git") {
                    continue;
                }
                let child_rel = if rel_dir.is_empty() {
                    name
                } else {
                    format!("{rel_dir}/{name}")
                };
                if gi.is_ignored(&child_rel, true) {
                    continue;
                }
                subdirs.push((child_rel, entry.path()));
            }
            subdirs.sort_by(|a, b| a.0.cmp(&b.0));
            queue.extend(subdirs);
        }
        Ok(gi)
    }

    /// Check whether `rel_path` (forward-slash repo-relative) is ignored.
    /// Always ignores `.git` and everything inside `.git/`.
    /// Does not allow negations to un-ignore entries inside an already-ignored parent directory.
    pub fn is_ignored(&self, rel_path: &str, is_dir: bool) -> bool {
        let norm = rel_path.trim_start_matches("./").trim_matches('/');
        if norm.is_empty() {
            return false;
        }
        if norm.split('/').any(|seg| seg.eq_ignore_ascii_case(".git")) {
            return true;
        }

        // First check each ancestor directory; if any ancestor dir is ignored, children stay ignored.
        let parts: Vec<&str> = norm.split('/').collect();
        let mut ancestor = String::new();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            if !ancestor.is_empty() {
                ancestor.push('/');
            }
            ancestor.push_str(part);
            if self.matches_rules(&ancestor, true) {
                return true;
            }
        }

        self.matches_rules(norm, is_dir)
    }

    fn matches_rules(&self, rel_path: &str, is_dir: bool) -> bool {
        let mut ignored = false;
        for rule in &self.rules {
            if rule.matches(rel_path, is_dir) {
                ignored = !rule.negated;
            }
        }
        ignored
    }
}

/// Walk `worktree` yielding sorted forward-slash repo-relative paths for all non-ignored files
/// and symlinks. Never descends into `.git/` or ignored directories.
pub fn walk_worktree_files(worktree: &Path, ignore: &GitIgnore) -> Result<Vec<String>> {
    let mut files = Vec::new();
    let walker = WalkDir::new(worktree)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let Ok(rel) = e.path().strip_prefix(worktree) else {
                return false;
            };
            let rel_str = path_to_forward_slash(rel);
            if rel_str
                .split('/')
                .any(|seg| seg.eq_ignore_ascii_case(".git"))
            {
                return false;
            }
            if e.file_type().is_dir() && ignore.is_ignored(&rel_str, true) {
                return false;
            }
            true
        });

    for entry in walker {
        let entry = entry.map_err(|e| MiniGitError::Io(e.into()))?;
        if entry.depth() == 0 || entry.file_type().is_dir() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(worktree)
            .map_err(|_| MiniGitError::InvalidPath {
                path: entry.path().to_path_buf(),
                reason: "walkdir entry escaped worktree".into(),
            })?;
        let rel_str = path_to_forward_slash(rel);
        if !ignore.is_ignored(&rel_str, false) {
            files.push(rel_str);
        }
    }
    files.sort();
    Ok(files)
}

fn path_to_forward_slash(path: &Path) -> String {
    let mut parts = Vec::new();
    for comp in path.components() {
        if let std::path::Component::Normal(os) = comp {
            parts.push(os.to_string_lossy().into_owned());
        }
    }
    parts.join("/")
}

fn parse_rule(base_dir: &str, raw_line: &str) -> Result<Option<IgnoreRule>> {
    let line = trim_unescaped_trailing_spaces(raw_line.trim_end_matches('\r'));
    if line.is_empty() || line.starts_with('#') {
        return Ok(None);
    }

    let mut pattern = line;
    let negated = if let Some(rest) = pattern.strip_prefix('!') {
        pattern = rest;
        true
    } else {
        false
    };

    // Unescape leading \# or \!
    let pattern = if let Some(rest) = pattern.strip_prefix("\\#") {
        format!("#{rest}")
    } else if let Some(rest) = pattern.strip_prefix("\\!") {
        format!("!{rest}")
    } else {
        pattern.to_string()
    };

    if pattern.is_empty() {
        return Ok(None);
    }

    let (pattern, dir_only) = match pattern.strip_suffix('/') {
        Some(stripped) => (stripped, true),
        None => (pattern.as_str(), false),
    };

    if pattern.is_empty() {
        return Ok(None);
    }

    let anchored = pattern.contains('/');
    let clean = pattern.strip_prefix('/').unwrap_or(pattern);

    let mut matchers = Vec::new();
    if anchored {
        matchers.push(compile_glob(clean, raw_line)?);
    } else {
        matchers.push(compile_glob(clean, raw_line)?);
        matchers.push(compile_glob(&format!("**/{clean}"), raw_line)?);
    }

    Ok(Some(IgnoreRule {
        base_dir: base_dir.to_string(),
        negated,
        dir_only,
        matchers,
    }))
}

fn compile_glob(pattern: &str, original: &str) -> Result<GlobMatcher> {
    let glob = GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .map_err(|e| MiniGitError::InvalidIgnorePattern {
            pattern: original.to_string(),
            reason: e.to_string(),
        })?;
    Ok(glob.compile_matcher())
}

fn trim_unescaped_trailing_spaces(mut s: &str) -> &str {
    while s.ends_with(' ') {
        if s.ends_with("\\ ") {
            break;
        }
        s = &s[..s.len() - 1];
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_and_nested_rules() {
        let mut gi = GitIgnore::new();
        gi.add_gitignore_content(
            "",
            r#"
# comment
*.log
!important.log
/root_only.txt
build/
docs/**/*.tmp
"#,
        )
        .expect("root rules");
        gi.add_gitignore_content("sub", "*.gen\n!keep.gen\n")
            .expect("nested rules");

        assert!(gi.is_ignored(".git", true));
        assert!(gi.is_ignored(".git/HEAD", false));
        assert!(gi.is_ignored("debug.log", false));
        assert!(gi.is_ignored("a/b/debug.log", false));
        assert!(!gi.is_ignored("important.log", false));
        assert!(!gi.is_ignored("a/important.log", false));
        assert!(gi.is_ignored("root_only.txt", false));
        assert!(!gi.is_ignored("sub/root_only.txt", false));
        assert!(gi.is_ignored("build", true));
        assert!(gi.is_ignored("build/out.o", false));
        assert!(!gi.is_ignored("build", false));
        assert!(gi.is_ignored("docs/a/b/note.tmp", false));
        assert!(gi.is_ignored("sub/foo.gen", false));
        assert!(!gi.is_ignored("sub/keep.gen", false));
        assert!(!gi.is_ignored("foo.gen", false));
    }
}
