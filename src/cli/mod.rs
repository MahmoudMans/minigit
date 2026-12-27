pub mod plumbing;
pub mod porcelain;

use crate::error::Result;
use crate::repo::Repository;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "minigit",
    version,
    about = "A 100% FOSS, offline Git implementation in Rust"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create an empty Git repository or reinitialize an existing one
    Init {
        /// Use the specified name for the initial branch
        #[arg(long = "initial-branch", short = 'b')]
        initial_branch: Option<String>,
        /// Directory to initialize (defaults to current directory)
        #[arg(default_value = ".")]
        path: PathBuf,
    },
    /// Compute object ID and optionally create a blob/object from a file
    #[command(name = "hash-object")]
    HashObject {
        /// Actually write the object into the object database
        #[arg(short = 'w')]
        write: bool,
        /// Specify the object type (blob, tree, commit, tag)
        #[arg(short = 't', default_value = "blob")]
        kind: String,
        /// Read object from stdin
        #[arg(long = "stdin")]
        stdin: bool,
        /// File to hash (or '-' for stdin)
        file: Option<PathBuf>,
    },
    /// Provide content or type and size information for repository objects
    #[command(name = "cat-file")]
    CatFile {
        /// Pretty-print the contents of <object>
        #[arg(short = 'p', conflicts_with_all = ["show_type", "show_size"])]
        pretty: bool,
        /// Show object type
        #[arg(short = 't', conflicts_with_all = ["pretty", "show_size"])]
        show_type: bool,
        /// Show object size in bytes
        #[arg(short = 's', conflicts_with_all = ["pretty", "show_type"])]
        show_size: bool,
        /// Object identifier or revision
        rev: String,
    },
    /// List the contents of a tree object
    #[command(name = "ls-tree")]
    LsTree {
        /// Recurse into sub-trees
        #[arg(short = 'r')]
        recursive: bool,
        /// Tree or commit revision
        rev: String,
    },
    /// Create a tree object from the current index
    #[command(name = "write-tree")]
    WriteTree,
    /// Create a new commit object
    #[command(name = "commit-tree")]
    CommitTree {
        /// Root tree object ID
        tree: String,
        /// Parent commit object ID(s)
        #[arg(short = 'p')]
        parents: Vec<String>,
        /// Commit log message
        #[arg(short = 'm')]
        message: String,
    },
    /// Validate packed Git archive files
    #[command(name = "verify-pack")]
    VerifyPack {
        /// Show the list of objects contained in the pack
        #[arg(short = 'v')]
        verbose: bool,
        /// Path to .idx or .pack file
        path: PathBuf,
    },
    /// Add file contents to the index
    Add {
        /// Files or directories to stage
        paths: Vec<PathBuf>,
    },
    /// Remove files from the working tree and from the index
    Rm {
        /// Only remove from the index
        #[arg(long = "cached")]
        cached: bool,
        /// Allow recursive removal when a leading directory name is given
        #[arg(short = 'r')]
        recursive: bool,
        /// Files or directories to remove
        paths: Vec<PathBuf>,
    },
    /// Record changes to the repository
    Commit {
        /// Commit message (optional when finalizing a merge with .git/MERGE_MSG)
        #[arg(short = 'm')]
        message: Option<String>,
    },
    /// Show the working tree status
    Status {
        /// Give output in short-format
        #[arg(long = "short", short = 's')]
        short: bool,
    },
    /// Show commit logs
    Log {
        /// Limit the number of commits to output
        #[arg(short = 'n', long = "max-count")]
        max_count: Option<usize>,
        /// Shorthand for compact single-line format
        #[arg(long = "oneline")]
        oneline: bool,
        /// Draw a text-based graphical representation of the commit history
        #[arg(long = "graph")]
        graph: bool,
        /// Starting revision (defaults to HEAD)
        rev: Option<String>,
    },
    /// List, create, or delete branches
    Branch {
        /// Delete a branch if fully merged into HEAD
        #[arg(short = 'd', conflicts_with = "force_delete")]
        delete: bool,
        /// Force delete a branch regardless of merge status
        #[arg(short = 'D', conflicts_with = "delete")]
        force_delete: bool,
        /// Branch name(s) to create or delete, and optional start point when creating
        args: Vec<String>,
    },
    /// Create or list tags
    Tag {
        /// Create an annotated tag object
        #[arg(short = 'a')]
        annotated: bool,
        /// Tag message (required with -a)
        #[arg(short = 'm')]
        message: Option<String>,
        /// Tag name
        name: Option<String>,
        /// Target revision (defaults to HEAD)
        target: Option<String>,
    },
    /// Switch branches or restore working tree to a commit
    Checkout {
        /// Create a new branch and switch to it
        #[arg(short = 'b')]
        new_branch: Option<String>,
        /// Target branch, tag, or commit
        target: Option<String>,
    },
    /// Show changes between commits, commit and working tree, etc.
    Diff {
        /// Compare staged changes (index) against HEAD
        #[arg(long = "staged", alias = "cached")]
        staged: bool,
        /// Optional revisions (0, 1, or 2)
        revs: Vec<String>,
    },
    /// Join two development histories together
    Merge {
        /// Branch or commit to merge into HEAD
        branch: String,
    },
    /// Pack reachable objects, prune loose objects, and optionally pack refs
    Gc {
        /// Enable OFS_DELTA sliding-window compression
        #[arg(long = "aggressive-delta")]
        aggressive_delta: bool,
        /// Pack loose refs into .git/packed-refs and prune loose ref files
        #[arg(long = "prune-refs")]
        prune_refs: bool,
    },
}

pub fn run(cli: Cli) -> Result<()> {
    let cwd = std::env::current_dir()?;
    match cli.command {
        Command::Init {
            initial_branch,
            path,
        } => {
            let existed = path.join(".git").join("HEAD").exists();
            let repo = Repository::init(&path, initial_branch.as_deref())?;
            if existed {
                println!(
                    "Reinitialized existing Git repository in {}/",
                    repo.git_dir().display()
                );
            } else {
                println!(
                    "Initialized empty Git repository in {}/",
                    repo.git_dir().display()
                );
            }
            Ok(())
        }
        Command::HashObject {
            write,
            kind,
            stdin,
            file,
        } => plumbing::hash_object(&cwd, file.as_deref(), stdin, &kind, write),
        Command::CatFile {
            pretty,
            show_type,
            show_size,
            rev,
        } => plumbing::cat_file(&cwd, &rev, pretty, show_type, show_size),
        Command::LsTree { recursive, rev } => plumbing::ls_tree(&cwd, &rev, recursive),
        Command::WriteTree => plumbing::write_tree(&cwd),
        Command::CommitTree {
            tree,
            parents,
            message,
        } => plumbing::commit_tree(&cwd, &tree, &parents, &message),
        Command::VerifyPack { verbose, path } => plumbing::verify_pack(&cwd, &path, verbose),
        Command::Add { paths } => porcelain::cmd_add(&cwd, &paths),
        Command::Rm {
            cached,
            recursive: _,
            paths,
        } => porcelain::cmd_rm(&cwd, cached, &paths),
        Command::Commit { message } => porcelain::cmd_commit(&cwd, message.as_deref()),
        Command::Status { short } => porcelain::cmd_status(&cwd, short),
        Command::Log {
            max_count,
            oneline,
            graph,
            rev,
        } => porcelain::cmd_log(&cwd, max_count, oneline, graph, rev.as_deref()),
        Command::Branch {
            delete,
            force_delete,
            args,
        } => porcelain::cmd_branch(&cwd, delete, force_delete, &args),
        Command::Tag {
            annotated,
            message,
            name,
            target,
        } => porcelain::cmd_tag(
            &cwd,
            annotated,
            message.as_deref(),
            name.as_deref(),
            target.as_deref(),
        ),
        Command::Checkout { new_branch, target } => {
            porcelain::cmd_checkout(&cwd, new_branch.as_deref(), target.as_deref())
        }
        Command::Diff { staged, revs } => porcelain::cmd_diff(&cwd, staged, &revs),
        Command::Merge { branch } => crate::merge::cmd_merge(&cwd, &branch),
        Command::Gc {
            aggressive_delta,
            prune_refs,
        } => porcelain::cmd_gc(&cwd, aggressive_delta, prune_refs),
    }
}
