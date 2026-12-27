use assert_cmd::Command as MiniGitCmd;
use std::fs;
use std::process::Command;
use tempfile::TempDir;

const GIT_ENV: &[(&str, &str)] = &[
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_AUTHOR_NAME", "Test Author"),
    ("GIT_AUTHOR_EMAIL", "author@example.com"),
    ("GIT_COMMITTER_NAME", "Test Committer"),
    ("GIT_COMMITTER_EMAIL", "committer@example.com"),
];

fn minigit(dir: &std::path::Path, ts: &str) -> MiniGitCmd {
    let mut cmd = MiniGitCmd::cargo_bin("minigit").expect("bin");
    cmd.current_dir(dir);
    for (k, v) in GIT_ENV {
        cmd.env(k, v);
    }
    cmd.env("GIT_AUTHOR_DATE", ts);
    cmd.env("GIT_COMMITTER_DATE", ts);
    cmd
}

fn git(dir: &std::path::Path, args: &[&str], ts: &str) -> String {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).args(args);
    for (k, v) in GIT_ENV {
        cmd.env(k, v);
    }
    cmd.env("GIT_AUTHOR_DATE", ts);
    cmd.env("GIT_COMMITTER_DATE", ts);
    let out = cmd.output().expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn log_branch_tag_interop_with_real_git() {
    let dir = TempDir::new().expect("tempdir");
    minigit(dir.path(), "1700000001 +0000")
        .args(["init"])
        .assert()
        .success();

    fs::write(dir.path().join("a.txt"), "1\n").expect("w");
    minigit(dir.path(), "1700000001 +0000")
        .args(["add", "a.txt"])
        .assert()
        .success();
    minigit(dir.path(), "1700000001 +0000")
        .args(["commit", "-m", "first"])
        .assert()
        .success();

    minigit(dir.path(), "1700000002 +0000")
        .args(["branch", "topic"])
        .assert()
        .success();
    minigit(dir.path(), "1700000002 +0000")
        .args(["tag", "v0.1"])
        .assert()
        .success();
    minigit(dir.path(), "1700000002 +0000")
        .args(["tag", "-a", "v1.0", "-m", "release 1.0"])
        .assert()
        .success();

    // Advance topic using real git so branch -d refuses unmerged deletion.
    git(dir.path(), &["checkout", "topic"], "1700000003 +0000");
    fs::write(dir.path().join("b.txt"), "topic\n").expect("w");
    git(dir.path(), &["add", "b.txt"], "1700000003 +0000");
    git(
        dir.path(),
        &["commit", "-m", "topic commit"],
        "1700000003 +0000",
    );
    git(dir.path(), &["checkout", "main"], "1700000004 +0000");
    fs::write(dir.path().join("a.txt"), "2\n").expect("w");
    minigit(dir.path(), "1700000004 +0000")
        .args(["add", "a.txt"])
        .assert()
        .success();
    minigit(dir.path(), "1700000004 +0000")
        .args(["commit", "-m", "second"])
        .assert()
        .success();

    // -d must fail on unmerged topic; -D must succeed.
    minigit(dir.path(), "1700000005 +0000")
        .args(["branch", "-d", "topic"])
        .assert()
        .failure();
    minigit(dir.path(), "1700000005 +0000")
        .args(["branch", "-D", "topic"])
        .assert()
        .success();

    // Safe -d on merged branch succeeds.
    minigit(dir.path(), "1700000005 +0000")
        .args(["branch", "merged", "HEAD~1"])
        .assert()
        .success();
    minigit(dir.path(), "1700000005 +0000")
        .args(["branch", "-d", "merged"])
        .assert()
        .success();

    // Compare log --oneline and -n 1 against real git.
    let mini_log = String::from_utf8_lossy(
        &minigit(dir.path(), "1700000005 +0000")
            .args(["log", "--oneline"])
            .output()
            .expect("log")
            .stdout,
    )
    .into_owned();
    let git_log = git(dir.path(), &["log", "--oneline"], "1700000005 +0000");
    assert_eq!(mini_log, git_log);

    let mini_graph = String::from_utf8_lossy(
        &minigit(dir.path(), "1700000005 +0000")
            .args(["log", "--oneline", "--graph", "-n", "1"])
            .output()
            .expect("graph")
            .stdout,
    )
    .into_owned();
    assert!(mini_graph.starts_with("* ") && mini_graph.contains("second"));
    assert_eq!(mini_graph.lines().count(), 1);

    let tags_out = String::from_utf8_lossy(
        &minigit(dir.path(), "1700000005 +0000")
            .args(["tag"])
            .output()
            .expect("tag")
            .stdout,
    )
    .into_owned();
    assert_eq!(tags_out, "v0.1\nv1.0\n");

    let fsck = git(
        dir.path(),
        &["fsck", "--full", "--strict"],
        "1700000005 +0000",
    );
    assert!(!fsck.contains("error"));
}
