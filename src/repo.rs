use crate::error::{MiniGitError, Result};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const DEFAULT_CONFIG: &str = "\
[core]
\trepositoryformatversion = 0
\tfilemode = true
\tbare = false
";

/// Represents a discovered or initialized Git repository.
#[derive(Debug, Clone)]
pub struct Repository {
    worktree: PathBuf,
    git_dir: PathBuf,
}

impl Repository {
    /// Initialize a new repository at `path` with the given initial branch name (defaults to `main`).
    /// Re-initializing an existing repository ensures required directories exist without clobbering
    /// an existing `HEAD` or `config`.
    pub fn init(path: &Path, initial_branch: Option<&str>) -> Result<Self> {
        let branch = initial_branch.unwrap_or("main");
        validate_branch_name(branch)?;

        fs::create_dir_all(path)?;
        let worktree = path.canonicalize()?;
        let git_dir = worktree.join(".git");

        for rel in ["objects/info", "objects/pack", "refs/heads", "refs/tags"] {
            fs::create_dir_all(git_dir.join(rel))?;
        }

        let head_path = git_dir.join("HEAD");
        if !head_path.exists() {
            write_file_atomic(&head_path, format!("ref: refs/heads/{branch}\n").as_bytes())?;
        }

        let config_path = git_dir.join("config");
        if !config_path.exists() {
            write_file_atomic(&config_path, DEFAULT_CONFIG.as_bytes())?;
        }

        Ok(Self { worktree, git_dir })
    }

    /// Discover the enclosing repository by walking parent directories from `start`.
    pub fn discover(start: &Path) -> Result<Self> {
        let abs = if start.is_absolute() {
            start.to_path_buf()
        } else {
            env::current_dir()?.join(start)
        };
        let mut current = abs.canonicalize().unwrap_or(abs);
        loop {
            let candidate = current.join(".git");
            if candidate.is_dir() {
                return Ok(Self {
                    worktree: current,
                    git_dir: candidate,
                });
            }
            if !current.pop() {
                return Err(MiniGitError::NotARepository);
            }
        }
    }

    /// Construct a `Repository` from explicit paths (used by tests or helpers).
    pub fn from_paths(worktree: PathBuf, git_dir: PathBuf) -> Self {
        Self { worktree, git_dir }
    }

    pub fn worktree(&self) -> &Path {
        &self.worktree
    }

    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    pub fn objects_dir(&self) -> PathBuf {
        self.git_dir.join("objects")
    }

    pub fn index_path(&self) -> PathBuf {
        self.git_dir.join("index")
    }

    /// Convert `path` (absolute or relative to `worktree` / CWD) into a normalized
    /// forward-slash repository-relative path. Preserves leaf symlinks, rejects paths
    /// beyond intermediate symlinks, rejects `.git` (case-insensitive, at any depth),
    /// and rejects paths escaping the worktree.
    pub fn rel_path(&self, path: &Path) -> Result<String> {
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else {
            let cwd = env::current_dir()?;
            let cwd_canon = cwd.canonicalize().unwrap_or(cwd);
            cwd_canon.join(path)
        };

        let abs_norm = normalize_lexical(&abs);
        let wt_norm = normalize_lexical(&self.worktree);
        let canon_wt = self
            .worktree
            .canonicalize()
            .unwrap_or_else(|_| wt_norm.clone());

        let rel = if let Ok(r) = abs_norm.strip_prefix(&wt_norm) {
            r.to_path_buf()
        } else if let Ok(r) = abs_norm.strip_prefix(&canon_wt) {
            r.to_path_buf()
        } else if fs::symlink_metadata(&abs_norm).is_ok_and(|m| m.file_type().is_dir())
            && abs_norm.canonicalize().ok().as_ref() == Some(&canon_wt)
        {
            PathBuf::new()
        } else {
            rel_path_from_canonical_ancestor(&abs_norm, &canon_wt).ok_or_else(|| {
                MiniGitError::InvalidPath {
                    path: path.to_path_buf(),
                    reason: "path is outside repository worktree".to_string(),
                }
            })?
        };

        let mut parts = Vec::new();
        for comp in rel.components() {
            match comp {
                Component::Normal(os) => {
                    let s = os.to_str().ok_or_else(|| MiniGitError::InvalidPath {
                        path: path.to_path_buf(),
                        reason: "non-UTF-8 path component".to_string(),
                    })?;
                    parts.push(s);
                }
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(MiniGitError::InvalidPath {
                        path: path.to_path_buf(),
                        reason: "path escapes repository worktree".to_string(),
                    });
                }
            }
        }

        if parts.iter().any(|p| p.eq_ignore_ascii_case(".git")) {
            return Err(MiniGitError::InvalidPath {
                path: path.to_path_buf(),
                reason: "path inside .git directory is not allowed".to_string(),
            });
        }

        // Reject paths traversing through any intermediate symlink inside the worktree.
        let mut cursor = self.worktree.clone();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            cursor.push(part);
            if let Ok(meta) = fs::symlink_metadata(&cursor) {
                if meta.file_type().is_symlink() {
                    return Err(MiniGitError::InvalidPath {
                        path: path.to_path_buf(),
                        reason: format!("path is beyond a symbolic link '{part}'"),
                    });
                }
            }
        }

        Ok(parts.join("/"))
    }

    /// Resolve a Git config key (case-insensitive section & key, e.g. `"user.name"`).
    /// Reads `.git/config` first, then `GIT_CONFIG_GLOBAL` or `~/.gitconfig`.
    pub fn config_get(&self, key: &str) -> Option<String> {
        let lookup = key.to_ascii_lowercase();
        let local_path = self.git_dir.join("config");
        if let Ok(content) = fs::read_to_string(local_path) {
            if let Some(val) = parse_git_config(&content).get(&lookup) {
                return Some(val.clone());
            }
        }
        if let Some(global_path) = global_config_path() {
            if let Ok(content) = fs::read_to_string(global_path) {
                if let Some(val) = parse_git_config(&content).get(&lookup) {
                    return Some(val.clone());
                }
            }
        }
        None
    }

    /// Resolve author and committer signatures from environment variables and config files.
    pub fn resolve_author(&self) -> Result<Signature> {
        self.resolve_signature("author", "AUTHOR")
    }

    pub fn resolve_committer(&self) -> Result<Signature> {
        self.resolve_signature("committer", "COMMITTER")
    }

    pub fn resolve_signature(&self, role: &str, role_upper: &str) -> Result<Signature> {
        let env_lookup = |k: &str| env::var(k).ok().filter(|v| !v.is_empty());
        let env_name = env_lookup(&format!("GIT_{role_upper}_NAME"));
        let env_email = env_lookup(&format!("GIT_{role_upper}_EMAIL"));
        let env_date = env_lookup(&format!("GIT_{role_upper}_DATE"));

        let name = env_name
            .or_else(|| self.config_get("user.name"))
            .ok_or_else(|| MiniGitError::MissingIdentity {
                role: role.to_string(),
                role_upper: role_upper.to_string(),
            })?;
        let email = env_email
            .or_else(|| self.config_get("user.email"))
            .ok_or_else(|| MiniGitError::MissingIdentity {
                role: role.to_string(),
                role_upper: role_upper.to_string(),
            })?;

        let (timestamp, tz_offset) = match env_date {
            Some(raw) => parse_git_date(&raw)?,
            None => current_utc_timestamp(),
        };

        Ok(Signature {
            name: sanitize_identity_field(&name),
            email: sanitize_identity_field(&email),
            timestamp,
            tz_offset,
        })
    }
}

/// Author, committer, or tagger signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature {
    pub name: String,
    pub email: String,
    pub timestamp: i64,
    pub tz_offset: String,
}

impl Signature {
    /// Format as `"Name <email> <unix> <±HHMM>"`.
    pub fn format_value(&self) -> String {
        format!(
            "{} <{}> {} {}",
            self.name, self.email, self.timestamp, self.tz_offset
        )
    }

    /// Parse from `"Name <email> <unix> <±HHMM>"` right-to-left so spaces in names are preserved.
    pub fn parse_value(s: &str) -> Result<Self> {
        let mut parts = s.rsplitn(3, ' ');
        let tz_offset = parts
            .next()
            .filter(|tz| is_valid_tz_offset(tz))
            .ok_or_else(|| MiniGitError::InvalidDate(s.to_string()))?;
        let ts_str = parts
            .next()
            .ok_or_else(|| MiniGitError::InvalidDate(s.to_string()))?;
        let timestamp = ts_str
            .parse::<i64>()
            .map_err(|_| MiniGitError::InvalidDate(s.to_string()))?;
        let name_email = parts
            .next()
            .ok_or_else(|| MiniGitError::InvalidDate(s.to_string()))?;

        let lt = name_email
            .rfind('<')
            .ok_or_else(|| MiniGitError::InvalidDate(s.to_string()))?;
        let gt = name_email
            .rfind('>')
            .ok_or_else(|| MiniGitError::InvalidDate(s.to_string()))?;
        if gt < lt || gt + 1 != name_email.len() {
            return Err(MiniGitError::InvalidDate(s.to_string()));
        }
        let raw_name = &name_email[..lt];
        let raw_email = &name_email[lt + 1..gt];
        if raw_name.contains(['<', '>', '\n', '\r']) || raw_email.contains(['<', '>', '\n', '\r']) {
            return Err(MiniGitError::InvalidDate(s.to_string()));
        }
        let name = raw_name.trim_end().to_string();
        let email = raw_email.to_string();

        Ok(Self {
            name,
            email,
            timestamp,
            tz_offset: tz_offset.to_string(),
        })
    }
}

/// Write bytes atomically to `dest` via a sibling temp file + rename.
pub fn write_file_atomic(dest: &Path, data: &[u8]) -> Result<()> {
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    use std::io::Write;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(dest).map_err(|e| MiniGitError::Io(e.error))?;
    Ok(())
}

/// Validate a Git branch name against structural rules on every `/`-separated component.
pub fn validate_branch_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.starts_with('/')
        || name.ends_with('/')
        || name.starts_with('-')
        || name.contains("..")
        || name.contains("//")
        || name.contains("@{")
        || name == "@"
        || name == "HEAD"
        || name.chars().any(|c| {
            c.is_ascii_control() || matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        })
        || name.split('/').any(|seg| {
            seg.is_empty() || seg == "." || seg.starts_with('.') || seg.ends_with(".lock")
        })
    {
        return Err(MiniGitError::InvalidBranchName(name.to_string()));
    }
    Ok(())
}

/// Parse a minimal subset of Git INI config syntax into lowercase `"section.key"` -> value.
pub fn parse_git_config(content: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut section = String::new();

    for raw_line in content.lines() {
        let line = strip_inline_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            if let Some(end) = rest.find(']') {
                let header = rest[..end].trim();
                section = parse_section_header(header);
            }
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            if !section.is_empty() {
                let key = format!("{}.{}", section, k.trim().to_ascii_lowercase());
                let val = unquote_config_value(v.trim());
                map.insert(key, val);
            }
        }
    }
    map
}

fn strip_inline_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '#' | ';' if !in_quotes => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn parse_section_header(header: &str) -> String {
    if let Some((sec, rest)) = header.split_once(|c: char| c.is_ascii_whitespace()) {
        let sub = rest.trim().trim_matches('"');
        if sub.is_empty() {
            sec.to_ascii_lowercase()
        } else {
            format!("{}.{sub}", sec.to_ascii_lowercase())
        }
    } else {
        header.to_ascii_lowercase()
    }
}

fn unquote_config_value(val: &str) -> String {
    if val.len() >= 2 && val.starts_with('"') && val.ends_with('"') {
        let inner = &val[1..val.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => out.push(other),
                    None => break,
                }
            } else {
                out.push(c);
            }
        }
        out
    } else {
        val.to_string()
    }
}

fn global_config_path() -> Option<PathBuf> {
    if let Ok(explicit) = env::var("GIT_CONFIG_GLOBAL") {
        if explicit == "/dev/null" || explicit.is_empty() {
            return None;
        }
        return Some(PathBuf::from(explicit));
    }
    env::var_os("HOME").map(|home| PathBuf::from(home).join(".gitconfig"))
}

fn sanitize_identity_field(s: &str) -> String {
    s.chars()
        .filter(|&c| c != '<' && c != '>' && c != '\n' && c != '\r')
        .collect::<String>()
        .trim()
        .to_string()
}

pub fn current_utc_timestamp() -> (i64, String) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    (secs, "+0000".to_string())
}

/// Parse Git date strings:
/// - `<unix> <±HHMM>`
/// - `@<unix> [±HHMM]`
/// - ISO-8601 / RFC3339 (`YYYY-MM-DDTHH:MM:SS[Z|±HH:MM|±HHMM]` or space-separated)
pub fn parse_git_date(raw: &str) -> Result<(i64, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MiniGitError::InvalidDate(raw.to_string()));
    }

    // Format: @<unix> [±HHMM]
    if let Some(rest) = trimmed.strip_prefix('@') {
        let mut parts = rest.split_whitespace();
        let ts_str = parts
            .next()
            .ok_or_else(|| MiniGitError::InvalidDate(raw.to_string()))?;
        let ts = ts_str
            .parse::<i64>()
            .map_err(|_| MiniGitError::InvalidDate(raw.to_string()))?;
        let tz = match parts.next() {
            Some(z) => normalize_tz_offset(z)?,
            None => "+0000".to_string(),
        };
        if parts.next().is_some() {
            return Err(MiniGitError::InvalidDate(raw.to_string()));
        }
        return Ok((ts, tz));
    }

    // Format: <unix> <±HHMM>
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.len() == 2 {
        if let Ok(ts) = tokens[0].parse::<i64>() {
            let tz = normalize_tz_offset(tokens[1])?;
            return Ok((ts, tz));
        }
    }

    // Format: ISO-8601 / RFC3339
    parse_iso8601_date(trimmed).ok_or_else(|| MiniGitError::InvalidDate(raw.to_string()))
}

fn is_valid_tz_offset(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 5
        && (bytes[0] == b'+' || bytes[0] == b'-')
        && bytes[1..].iter().all(|b| b.is_ascii_digit())
}

fn normalize_tz_offset(s: &str) -> Result<String> {
    if s == "Z" || s == "z" {
        return Ok("+0000".to_string());
    }
    if is_valid_tz_offset(s) {
        return Ok(s.to_string());
    }
    let bytes = s.as_bytes();
    if bytes.len() == 6
        && (bytes[0] == b'+' || bytes[0] == b'-')
        && bytes[3] == b':'
        && bytes[1..3].iter().all(|b| b.is_ascii_digit())
        && bytes[4..6].iter().all(|b| b.is_ascii_digit())
    {
        return Ok(format!("{}{}", &s[..3], &s[4..6]));
    }
    Err(MiniGitError::InvalidDate(format!("invalid timezone '{s}'")))
}

fn parse_tz_offset_seconds(tz: &str) -> Option<i64> {
    if !is_valid_tz_offset(tz) {
        return None;
    }
    let sign = if tz.starts_with('-') { -1_i64 } else { 1_i64 };
    let hours: i64 = tz[1..3].parse().ok()?;
    let mins: i64 = tz[3..5].parse().ok()?;
    if hours > 23 || mins > 59 {
        return None;
    }
    Some(sign * (hours * 3600 + mins * 60))
}

fn parse_iso8601_date(s: &str) -> Option<(i64, String)> {
    // Expect at least "YYYY-MM-DDTHH:MM:SS" or "YYYY-MM-DD HH:MM:SS" (19 chars)
    if s.len() < 19 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' || (bytes[10] != b'T' && bytes[10] != b' ') {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let minute: i64 = s.get(14..16)?.parse().ok()?;
    let second: i64 = s.get(17..19)?.parse().ok()?;

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }

    let mut rest = s.get(19..)?.trim();
    // Skip fractional seconds if present.
    if let Some(after_dot) = rest.strip_prefix('.') {
        let non_digit = after_dot
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(after_dot.len());
        rest = after_dot.get(non_digit..)?.trim();
    }

    let tz = if rest.is_empty() || rest == "Z" || rest == "z" {
        "+0000".to_string()
    } else {
        normalize_tz_offset(rest).ok()?
    };

    let tz_secs = parse_tz_offset_seconds(&tz)?;
    let days = days_from_civil(year, month, day);
    let local_secs = days * 86_400 + hour * 3_600 + minute * 60 + second;
    let utc_secs = local_secs - tz_secs;
    Some((utc_secs, tz))
}

/// Howard Hinnant's civil-from/to-days algorithm (proleptic Gregorian calendar, epoch 1970-01-01).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Match `abs_norm` against `canon_wt` by peeling components upward starting with the leaf
/// (so leaf symlinks and in-repo intermediate symlinks are preserved verbatim instead of followed).
fn rel_path_from_canonical_ancestor(abs_norm: &Path, canon_wt: &Path) -> Option<PathBuf> {
    let mut tail = Vec::new();
    let mut cur = abs_norm.to_path_buf();
    // Always peel at least the leaf component so leaf symlinks are never canonicalized.
    let leaf = cur.file_name()?;
    tail.push(leaf.to_os_string());
    if !cur.pop() {
        return None;
    }

    loop {
        if let Ok(canon_cur) = cur.canonicalize() {
            if canon_cur == canon_wt {
                let mut rel = PathBuf::new();
                for name in tail.iter().rev() {
                    rel.push(name);
                }
                return Some(rel);
            }
        }
        let name = cur.file_name()?;
        tail.push(name.to_os_string());
        if !cur.pop() {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn init_and_discover_from_nested_dir() {
        let dir = TempDir::new().expect("tempdir");
        let repo = Repository::init(dir.path(), Some("trunk")).expect("init");
        assert!(repo.git_dir().join("objects/info").is_dir());
        assert!(repo.git_dir().join("objects/pack").is_dir());
        assert!(repo.git_dir().join("refs/heads").is_dir());
        assert!(repo.git_dir().join("refs/tags").is_dir());
        assert_eq!(
            fs::read_to_string(repo.git_dir().join("HEAD")).expect("read head"),
            "ref: refs/heads/trunk\n"
        );

        let nested = dir.path().join("a/b/c");
        fs::create_dir_all(&nested).expect("mkdir");
        let found = Repository::discover(&nested).expect("discover");
        assert_eq!(found.worktree(), repo.worktree());
        assert_eq!(found.git_dir(), repo.git_dir());
    }

    #[test]
    fn reinit_preserves_existing_head() {
        let dir = TempDir::new().expect("tempdir");
        let repo = Repository::init(dir.path(), Some("develop")).expect("init");
        let _ = Repository::init(dir.path(), Some("other")).expect("reinit");
        assert_eq!(
            fs::read_to_string(repo.git_dir().join("HEAD")).expect("read head"),
            "ref: refs/heads/develop\n"
        );
    }

    #[test]
    fn rel_path_normalizes_and_rejects_escape() {
        let dir = TempDir::new().expect("tempdir");
        let repo = Repository::init(dir.path(), None).expect("init");
        let file = repo.worktree().join("src").join("main.rs");
        assert_eq!(repo.rel_path(&file).expect("rel_path"), "src/main.rs");
        assert!(repo.rel_path(&repo.worktree().join(".git/HEAD")).is_err());
        assert!(repo
            .rel_path(Path::new("/definitely/outside/file"))
            .is_err());
    }

    #[test]
    fn parse_git_config_sections_and_comments() {
        let cfg = r#"
# Top comment
[core]
    repositoryformatversion = 0
    bare = false ; inline comment
[user]
    name = "Ada Lovelace"
    email = ada@example.com
[branch "main"]
    remote = origin
"#;
        let parsed = parse_git_config(cfg);
        assert_eq!(
            parsed
                .get("core.repositoryformatversion")
                .map(String::as_str),
            Some("0")
        );
        assert_eq!(parsed.get("core.bare").map(String::as_str), Some("false"));
        assert_eq!(
            parsed.get("user.name").map(String::as_str),
            Some("Ada Lovelace")
        );
        assert_eq!(
            parsed.get("user.email").map(String::as_str),
            Some("ada@example.com")
        );
        assert_eq!(
            parsed.get("branch.main.remote").map(String::as_str),
            Some("origin")
        );
    }

    #[test]
    fn parse_git_dates() {
        assert_eq!(
            parse_git_date("1700000000 +0000").expect("raw"),
            (1_700_000_000, "+0000".to_string())
        );
        assert_eq!(
            parse_git_date("1700000000 -0530").expect("raw tz"),
            (1_700_000_000, "-0530".to_string())
        );
        assert_eq!(
            parse_git_date("@1700000000").expect("at"),
            (1_700_000_000, "+0000".to_string())
        );
        assert_eq!(
            parse_git_date("2023-11-14T22:13:20Z").expect("iso z"),
            (1_700_000_000, "+0000".to_string())
        );
        assert_eq!(
            parse_git_date("2023-11-14T23:13:20+01:00").expect("iso offset"),
            (1_700_000_000, "+0100".to_string())
        );
        assert!(parse_git_date("not-a-date").is_err());
    }

    #[test]
    fn signature_round_trip_with_spaces() {
        let sig = Signature {
            name: "Grace Brewster Hopper".to_string(),
            email: "grace@example.com".to_string(),
            timestamp: 1_700_000_000,
            tz_offset: "+0200".to_string(),
        };
        let formatted = sig.format_value();
        assert_eq!(
            formatted,
            "Grace Brewster Hopper <grace@example.com> 1700000000 +0200"
        );
        assert_eq!(Signature::parse_value(&formatted).expect("parse"), sig);
    }

    #[test]
    fn branch_name_validation() {
        assert!(validate_branch_name("main").is_ok());
        assert!(validate_branch_name("feature/my-branch").is_ok());
        assert!(validate_branch_name("").is_err());
        assert!(validate_branch_name("../escape").is_err());
        assert!(validate_branch_name("foo.lock").is_err());
        assert!(validate_branch_name("a b").is_err());
        assert!(validate_branch_name("HEAD").is_err());
    }
}
