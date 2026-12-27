use assert_cmd::Command as MiniGitCmd;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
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
fn checkout_guards_modes_symlinks_and_pruning() {
    let dir = TempDir::new().expect("tempdir");
    minigit(dir.path()).args(["init"]).assert().success();
    fs::write(dir.path().join("base.txt"), "base\n").expect("w");
    minigit(dir.path()).args(["add", "."]).assert().success();
    minigit(dir.path())
        .args(["commit", "-m", "base"])
        .assert()
        .success();

    minigit(dir.path())
        .args(["checkout", "-b", "feature"])
        .assert()
        .success();
    fs::create_dir_all(dir.path().join("deep/dir")).expect("mkdir");
    let exe = dir.path().join("deep/dir/tool.sh");
    fs::write(&exe, "#!/bin/sh\necho ok\n").expect("exe");
    let mut perms = fs::metadata(&exe).expect("meta").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&exe, perms).expect("chmod");
    std::os::unix::fs::symlink("base.txt", dir.path().join("sym")).expect("sym");
    fs::write(dir.path().join("base.txt"), "feature\n").expect("w");
    minigit(dir.path()).args(["add", "."]).assert().success();
    minigit(dir.path())
        .args(["commit", "-m", "feature commit"])
        .assert()
        .success();

    // Dirty tree must block checkout and leave disk untouched.
    fs::write(dir.path().join("base.txt"), "dirty\n").expect("dirty");
    minigit(dir.path())
        .args(["checkout", "main"])
        .assert()
        .failure();
    assert_eq!(
        fs::read_to_string(dir.path().join("base.txt")).expect("r"),
        "dirty\n"
    );
    fs::write(dir.path().join("base.txt"), "feature\n").expect("restore");

    // Switching to main removes deep/dir/tool.sh, prunes empty deep/, removes sym.
    minigit(dir.path())
        .args(["checkout", "main"])
        .assert()
        .success();
    assert!(!dir.path().join("deep").exists());
    assert!(!dir.path().join("sym").exists());
    assert_eq!(
        fs::read_to_string(dir.path().join("base.txt")).expect("r"),
        "base\n"
    );
    assert_eq!(git(dir.path(), &["status", "--porcelain"]), "");

    // Untracked collision must block checkout back to feature and leave disk untouched.
    fs::write(dir.path().join("sym"), "untracked blocker\n").expect("blocker");
    minigit(dir.path())
        .args(["checkout", "feature"])
        .assert()
        .failure();
    assert_eq!(
        fs::read_to_string(dir.path().join("sym")).expect("r"),
        "untracked blocker\n"
    );
    fs::remove_file(dir.path().join("sym")).expect("rm blocker");

    // Switching back to feature restores 0o755 executable and symlink.
    minigit(dir.path())
        .args(["checkout", "feature"])
        .assert()
        .success();
    assert_eq!(
        fs::symlink_metadata(&exe).expect("meta").mode() & 0o111,
        0o111
    );
    assert!(fs::symlink_metadata(dir.path().join("sym"))
        .expect("sym")
        .file_type()
        .is_symlink());
    assert_eq!(git(dir.path(), &["status", "--porcelain"]), "");

    // Detached HEAD checkout.
    minigit(dir.path())
        .args(["checkout", "HEAD~1"])
        .assert()
        .success();
    assert_eq!(
        fs::read_to_string(dir.path().join("base.txt")).expect("r"),
        "base\n"
    );
    assert_eq!(git(dir.path(), &["status", "--porcelain"]), "");
    let fsck = git(dir.path(), &["fsck", "--full", "--strict"]);
    assert!(!fsck.contains("error"));
}
