use minigit::repo::Repository;
use std::process::Command;
use tempfile::TempDir;

#[test]
fn minigit_init_passes_git_fsck_and_status() {
    let dir = TempDir::new().expect("tempdir");
    Repository::init(dir.path(), None).expect("init");

    let fsck = Command::new("git")
        .current_dir(dir.path())
        .args(["fsck", "--full", "--strict"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("run git fsck");
    assert!(
        fsck.status.success(),
        "git fsck failed: {}",
        String::from_utf8_lossy(&fsck.stderr)
    );

    let status = Command::new("git")
        .current_dir(dir.path())
        .args(["status", "--porcelain"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("run git status");
    assert!(
        status.status.success(),
        "git status failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(status.stdout.is_empty());

    let head = Command::new("git")
        .current_dir(dir.path())
        .args(["symbolic-ref", "HEAD"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("run git symbolic-ref");
    assert!(head.status.success());
    assert_eq!(
        String::from_utf8_lossy(&head.stdout).trim(),
        "refs/heads/main"
    );
}
