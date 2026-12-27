use minigit::objects::{ObjectStore, Oid};
use minigit::refs::RefStore;
use minigit::repo::Repository;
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
fn refs_interop_with_git_pack_refs() {
    let dir = TempDir::new().expect("tempdir");
    git(dir.path(), &["init", "-b", "main"]);
    fs::write(dir.path().join("a.txt"), "hello\n").expect("write");
    git(dir.path(), &["add", "a.txt"]);
    git(dir.path(), &["commit", "-m", "initial"]);
    git(dir.path(), &["branch", "feature/test"]);
    git(dir.path(), &["tag", "-a", "v1.0", "-m", "release 1.0"]);
    git(dir.path(), &["pack-refs", "--all"]);

    let repo = Repository::discover(dir.path()).expect("discover");
    let refs = RefStore::new(repo.git_dir().to_path_buf());
    let store = ObjectStore::new(repo.objects_dir());

    let head = Oid::from_hex(git(dir.path(), &["rev-parse", "HEAD"]).trim()).expect("head");
    let tag_oid =
        Oid::from_hex(git(dir.path(), &["rev-parse", "refs/tags/v1.0"]).trim()).expect("tag");

    assert_eq!(refs.read_ref("refs/heads/main").expect("main"), Some(head));
    assert_eq!(
        refs.read_ref("refs/heads/feature/test").expect("feat"),
        Some(head)
    );
    assert_eq!(refs.read_ref("refs/tags/v1.0").expect("tag"), Some(tag_oid));

    // Add a new loose branch and pack refs with minigit.
    refs.write_ref("refs/heads/minigit-branch", head)
        .expect("write");
    refs.pack_refs(&store).expect("pack");
    assert!(!repo.git_dir().join("refs/heads/minigit-branch").exists());

    let show = git(dir.path(), &["show-ref"]);
    assert!(show.contains("refs/heads/minigit-branch"));
    assert!(show.contains("refs/tags/v1.0"));
    let fsck = git(dir.path(), &["fsck", "--full", "--strict"]);
    assert!(!fsck.contains("error"));
}
