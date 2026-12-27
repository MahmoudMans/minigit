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
        /// File to hash (or '-' for stdin)
        file: PathBuf,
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
        /// Files or directories to remove
        paths: Vec<PathBuf>,
    },
    /// Record changes to the repository
    Commit {
        /// Commit message
        #[arg(short = 'm')]
        message: String,
    },
    /// Show the working tree status
    Status {
        /// Give output in short-format
        #[arg(long = "short", short = 's')]
        short: bool,
    },
}

pub fn run(cli: Cli) -> Result<()> {
    let cwd = std::env::current_dir()?;
    match cli.command {
        Command::Init {
            initial_branch,
            path,
        } => {
            let repo = Repository::init(&path, initial_branch.as_deref())?;
            println!(
                "Initialized empty Git repository in {}/",
                repo.git_dir().display()
            );
            Ok(())
        }
        Command::HashObject { write, kind, file } => {
            plumbing::hash_object(&cwd, &file, &kind, write)
        }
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
        Command::Add { paths } => porcelain::cmd_add(&cwd, &paths),
        Command::Rm { cached, paths } => porcelain::cmd_rm(&cwd, cached, &paths),
        Command::Commit { message } => porcelain::cmd_commit(&cwd, &message),
        Command::Status { short } => porcelain::cmd_status(&cwd, short),
    }
}
