use minigit::ignore::{walk_worktree_files, GitIgnore};
use minigit::repo::Repository;
use std::fs;
use std::process::Command;
use tempfile::TempDir;

#[test]
fn gitignore_matches_real_git_status_untracked() {
    let dir = TempDir::new().expect("tempdir");
    Repository::init(dir.path(), None).expect("init");

    fs::write(
        dir.path().join(".gitignore"),
        "*.log\n!keep.log\n/only-root.txt\nbuild/\n",
    )
    .expect("root gi");
    fs::create_dir_all(dir.path().join("build")).expect("mkdir build");
    fs::create_dir_all(dir.path().join("sub/nested")).expect("mkdir sub");
    fs::write(dir.path().join("sub/.gitignore"), "*.tmp\n!keep.tmp\n").expect("sub gi");

    for (rel, body) in [
        ("app.log", "ignored"),
        ("keep.log", "kept"),
        ("only-root.txt", "ignored"),
        ("sub/only-root.txt", "kept"),
        ("build/artifact", "ignored"),
        ("sub/a.tmp", "ignored"),
        ("sub/keep.tmp", "kept"),
        ("sub/nested/b.tmp", "ignored"),
        ("main.rs", "kept"),
    ] {
        fs::write(dir.path().join(rel), body).expect("write");
    }

    let gi = GitIgnore::load_from_worktree(dir.path()).expect("load gi");
    let got = walk_worktree_files(dir.path(), &gi).expect("walk");

    let out = Command::new("git")
        .current_dir(dir.path())
        .args(["status", "--porcelain", "-uall"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("git status");
    assert!(out.status.success());
    let mut expected: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("?? ").map(str::to_string))
        .collect();
    expected.sort();

    assert_eq!(got, expected);
}
