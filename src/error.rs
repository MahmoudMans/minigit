use std::path::PathBuf;
use thiserror::Error;

pub type Result<T> = std::result::Result<T, MiniGitError>;

#[derive(Debug, Error)]
pub enum MiniGitError {
    #[error("not a git repository (or any of the parent directories): .git")]
    NotARepository,

    #[error("invalid path '{path}': {reason}")]
    InvalidPath { path: PathBuf, reason: String },

    #[error("invalid branch name '{0}'")]
    InvalidBranchName(String),

    #[error("missing git identity for {role}: configure user.name/user.email or GIT_{role_upper}_NAME/EMAIL")]
    MissingIdentity { role: String, role_upper: String },

    #[error("invalid git date '{0}'")]
    InvalidDate(String),

    #[error("invalid object id '{0}'")]
    InvalidOid(String),

    #[error("object not found: {0}")]
    ObjectNotFound(String),

    #[error("ambiguous short object id '{prefix}': matches {count} objects")]
    AmbiguousOid { prefix: String, count: usize },

    #[error("corrupt object '{oid}': {reason}")]
    CorruptObject { oid: String, reason: String },

    #[error("corrupt index: {0}")]
    CorruptIndex(String),

    #[error("unable to create '{path}': File exists (another process may be holding the lock)")]
    LockContention { path: PathBuf },

    #[error("index has unmerged entries; resolve conflicts before continuing")]
    UnmergedEntries,

    #[error("invalid reference '{0}'")]
    InvalidRef(String),

    #[error("reference not found: {0}")]
    RefNotFound(String),

    #[error("invalid revision '{0}'")]
    InvalidRevision(String),

    #[error("invalid tree entry: {0}")]
    InvalidTree(String),

    #[error("invalid commit: {0}")]
    InvalidCommit(String),

    #[error("invalid tag: {0}")]
    InvalidTag(String),

    #[error("invalid gitignore pattern '{pattern}': {reason}")]
    InvalidIgnorePattern { pattern: String, reason: String },

    #[error("checkout aborted: {0}")]
    CheckoutAborted(String),

    #[error("branch operation failed: {0}")]
    BranchError(String),

    #[error("tag operation failed: {0}")]
    TagError(String),

    #[error("merge failed: {0}")]
    MergeError(String),

    #[error("merge conflict in: {}", .0.join(", "))]
    MergeConflict(Vec<String>),

    #[error("corrupt pack index: {0}")]
    CorruptPackIndex(String),

    #[error("corrupt packfile: {0}")]
    CorruptPack(String),

    #[error("corrupt delta: {0}")]
    CorruptDelta(String),

    #[error("delta chain depth exceeded maximum of {0}")]
    DeltaDepthExceeded(usize),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}
