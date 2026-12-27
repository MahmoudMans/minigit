use assert_cmd::Command as MiniGitCmd;
use std::fs;
use std::process::Command;
use tempfile::TempDir;

const GIT_ENV: &[(&str, &str)] = &[
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_AUTHOR_NAME", "Test Author"),
    ("GIT_AUTHOR_EMAIL", "author@example.com"),
    ("GIT_AUTHOR_DATE", "1700000000 +0000"),
    ("GIT_COMMITTER_NAME", "Test Committer"),
    ("GIT_COMMITTER_EMAIL", "committer@example.com"),
    ("GIT_COMMITTER_DATE", "1700000000 +0000"),
];

fn minigit(dir: &std::path::Path) -> MiniGitCmd {
    let mut cmd = MiniGitCmd::cargo_bin("minigit").expect("bin");
    cmd.current_dir(dir);
    for (k, v) in GIT_ENV {
        cmd.env(k, v);
    }
    cmd
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).args(args);
    for (k, v) in GIT_ENV {
        cmd.env(k, v);
    }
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
fn merge_ff_clean_and_conflicts_interop_with_git() {
    let dir = TempDir::new().expect("tempdir");
    minigit(dir.path()).args(["init"]).assert().success();
    fs::write(dir.path().join("shared.txt"), "1\n2\n3\n4\n5\n").expect("w");
    fs::write(dir.path().join("moddel.txt"), "keep\n").expect("w");
    minigit(dir.path()).args(["add", "."]).assert().success();
    minigit(dir.path())
        .args(["commit", "-m", "base"])
        .assert()
        .success();

    // Fast-forward merge.
    minigit(dir.path())
        .args(["checkout", "-b", "ff"])
        .assert()
        .success();
    fs::write(dir.path().join("ff.txt"), "ff\n").expect("w");
    minigit(dir.path()).args(["add", "."]).assert().success();
    minigit(dir.path())
        .args(["commit", "-m", "ff commit"])
        .assert()
        .success();
    minigit(dir.path())
        .args(["checkout", "main"])
        .assert()
        .success();
    minigit(dir.path()).args(["merge", "ff"]).assert().success();
    assert!(dir.path().join("ff.txt").exists());
    minigit(dir.path())
        .args(["merge", "ff"])
        .assert()
        .success()
        .stdout(predicates::str::contains("Already up to date."));

    // Clean 3-way auto-merge.
    minigit(dir.path())
        .args(["checkout", "-b", "clean"])
        .assert()
        .success();
    fs::write(dir.path().join("shared.txt"), "1\n2\n3\n4\nFIVE\n").expect("w");
    minigit(dir.path()).args(["add", "."]).assert().success();
    minigit(dir.path())
        .args(["commit", "-m", "clean side"])
        .assert()
        .success();
    minigit(dir.path())
        .args(["checkout", "main"])
        .assert()
        .success();
    fs::write(dir.path().join("shared.txt"), "ONE\n2\n3\n4\n5\n").expect("w");
    minigit(dir.path()).args(["add", "."]).assert().success();
    minigit(dir.path())
        .args(["commit", "-m", "main side"])
        .assert()
        .success();
    minigit(dir.path())
        .args(["merge", "clean"])
        .assert()
        .success();
    assert_eq!(
        fs::read_to_string(dir.path().join("shared.txt")).expect("r"),
        "ONE\n2\n3\n4\nFIVE\n"
    );
    assert_eq!(git(dir.path(), &["status", "--porcelain"]), "");

    // Content + add/add + modify/delete conflicts.
    minigit(dir.path())
        .args(["checkout", "-b", "conflict"])
        .assert()
        .success();
    fs::write(dir.path().join("shared.txt"), "ONE\n2\nTHEIRS\n4\nFIVE\n").expect("w");
    fs::write(dir.path().join("both.txt"), "theirs add\n").expect("w");
    fs::write(dir.path().join("moddel.txt"), "theirs modified\n").expect("w");
    minigit(dir.path()).args(["add", "."]).assert().success();
    minigit(dir.path())
        .args(["commit", "-m", "conflict side"])
        .assert()
        .success();

    minigit(dir.path())
        .args(["checkout", "main"])
        .assert()
        .success();
    fs::write(dir.path().join("shared.txt"), "ONE\n2\nOURS\n4\nFIVE\n").expect("w");
    fs::write(dir.path().join("both.txt"), "ours add\n").expect("w");
    minigit(dir.path())
        .args(["rm", "moddel.txt"])
        .assert()
        .success();
    minigit(dir.path()).args(["add", "."]).assert().success();
    minigit(dir.path())
        .args(["commit", "-m", "main conflict side"])
        .assert()
        .success();

    minigit(dir.path())
        .args(["merge", "conflict"])
        .assert()
        .failure();
    assert!(dir.path().join(".git/MERGE_HEAD").is_file());
    assert!(dir.path().join(".git/MERGE_MSG").is_file());

    let shared = fs::read_to_string(dir.path().join("shared.txt")).expect("shared");
    assert!(shared.contains("<<<<<<< HEAD\nOURS\n=======\nTHEIRS\n>>>>>>> conflict\n"));

    let git_status = git(dir.path(), &["status", "--porcelain"]);
    assert!(git_status.contains("AA both.txt"), "{git_status}");
    assert!(git_status.contains("DU moddel.txt"), "{git_status}");
    assert!(git_status.contains("UU shared.txt"), "{git_status}");

    let stage_out = git(dir.path(), &["ls-files", "--stage"]);
    assert!(stage_out.contains(" 1\tshared.txt"));
    assert!(stage_out.contains(" 2\tshared.txt"));
    assert!(stage_out.contains(" 3\tshared.txt"));

    // Committing while unresolved must fail.
    minigit(dir.path()).args(["commit"]).assert().failure();

    // Resolve all conflicts and commit using MERGE_MSG.
    fs::write(dir.path().join("shared.txt"), "RESOLVED\n").expect("w");
    fs::write(dir.path().join("both.txt"), "BOTH\n").expect("w");
    fs::write(dir.path().join("moddel.txt"), "KEPT\n").expect("w");
    minigit(dir.path()).args(["add", "."]).assert().success();
    minigit(dir.path()).args(["commit"]).assert().success();

    assert!(!dir.path().join(".git/MERGE_HEAD").exists());
    assert!(!dir.path().join(".git/MERGE_MSG").exists());
    assert_eq!(git(dir.path(), &["status", "--porcelain"]), "");

    // Verify merge commit has 2 parents and git fsck passes cleanly.
    let parents = git(dir.path(), &["log", "-n", "1", "--format=%P"]);
    assert_eq!(parents.split_whitespace().count(), 2);
    let fsck = git(dir.path(), &["fsck", "--full", "--strict"]);
    assert!(!fsck.contains("error"));
}
