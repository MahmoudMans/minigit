use assert_cmd::Command as MiniGitCmd;
use std::fs;
use std::os::unix::fs::PermissionsExt;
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
fn add_rm_commit_status_interop_with_git() {
    let dir = TempDir::new().expect("tempdir");
    minigit(dir.path()).args(["init"]).assert().success();

    fs::write(dir.path().join(".gitignore"), "*.log\n").expect("gi");
    fs::write(dir.path().join("ignored.log"), "skip\n").expect("log");
    fs::write(dir.path().join("README.md"), "hello\n").expect("readme");
    fs::create_dir_all(dir.path().join("scripts")).expect("mkdir");
    let script = dir.path().join("scripts/run.sh");
    fs::write(&script, "#!/bin/sh\necho hi\n").expect("script");
    let mut perms = fs::metadata(&script).expect("meta").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).expect("chmod");
    std::os::unix::fs::symlink("README.md", dir.path().join("link.md")).expect("symlink");

    // Stage all non-ignored files.
    minigit(dir.path()).args(["add", "."]).assert().success();

    let mini_short = minigit(dir.path())
        .args(["status", "--short"])
        .output()
        .expect("status");
    assert!(mini_short.status.success());
    assert_eq!(
        String::from_utf8_lossy(&mini_short.stdout),
        git(dir.path(), &["status", "--porcelain"])
    );

    // Commit.
    minigit(dir.path())
        .args(["commit", "-m", "initial commit"])
        .assert()
        .success();

    assert_eq!(git(dir.path(), &["status", "--porcelain"]), "");
    assert_eq!(
        String::from_utf8_lossy(
            &minigit(dir.path())
                .args(["status", "--short"])
                .output()
                .expect("s")
                .stdout
        ),
        ""
    );

    // Modify, add untracked, rm --cached, rm.
    fs::write(dir.path().join("README.md"), "hello world\n").expect("modify");
    fs::write(dir.path().join("untracked.txt"), "new\n").expect("untracked");
    minigit(dir.path())
        .args(["rm", "--cached", "link.md"])
        .assert()
        .success();
    minigit(dir.path())
        .args(["rm", "scripts/run.sh"])
        .assert()
        .success();
    assert!(!dir.path().join("scripts").exists());

    let mini_s2 = String::from_utf8_lossy(
        &minigit(dir.path())
            .args(["status", "--short"])
            .output()
            .expect("s2")
            .stdout,
    )
    .into_owned();
    let git_s2 = git(dir.path(), &["status", "--porcelain"]);
    assert_eq!(mini_s2, git_s2);

    // Stage README and commit; check fsck and git log.
    minigit(dir.path())
        .args(["add", "README.md"])
        .assert()
        .success();
    minigit(dir.path())
        .args(["commit", "-m", "second commit"])
        .assert()
        .success();

    let log_out = git(dir.path(), &["log", "--format=%s"]);
    assert_eq!(log_out, "second commit\ninitial commit\n");
    let fsck = git(dir.path(), &["fsck", "--full", "--strict"]);
    assert!(!fsck.contains("error"));
}
