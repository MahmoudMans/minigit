use minigit::error::MiniGitError;
use minigit::objects::{ObjectStore, Oid};
use minigit::repo::Repository;
use minigit::revparse::revparse;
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
fn revparse_matches_real_git_across_dag_and_tags() {
    let dir = TempDir::new().expect("tempdir");
    git(dir.path(), &["init", "-b", "main"]);
    fs::write(dir.path().join("f.txt"), "1\n").expect("w");
    git(dir.path(), &["add", "f.txt"]);
    git(dir.path(), &["commit", "-m", "c1"]);

    git(dir.path(), &["checkout", "-b", "side"]);
    fs::write(dir.path().join("side.txt"), "s\n").expect("w");
    git(dir.path(), &["add", "side.txt"]);
    git(dir.path(), &["commit", "-m", "side1"]);

    git(dir.path(), &["checkout", "main"]);
    fs::write(dir.path().join("f.txt"), "2\n").expect("w");
    git(dir.path(), &["add", "f.txt"]);
    git(dir.path(), &["commit", "-m", "c2"]);
    git(dir.path(), &["merge", "--no-ff", "side", "-m", "merge"]);
    git(dir.path(), &["tag", "-a", "v1.0", "-m", "tag v1.0"]);
    fs::write(dir.path().join("f.txt"), "3\n").expect("w");
    git(dir.path(), &["add", "f.txt"]);
    git(dir.path(), &["commit", "-m", "c3"]);

    let repo = Repository::discover(dir.path()).expect("discover");
    let store = ObjectStore::new(repo.objects_dir());

    for expr in [
        "HEAD",
        "HEAD~1",
        "HEAD~2",
        "HEAD~1^2",
        "main^",
        "side",
        "v1.0",
        "v1.0^0",
        "v1.0~1",
        "v1.0^2",
        "refs/heads/main",
    ] {
        let expected = Oid::from_hex(git(dir.path(), &["rev-parse", expr]).trim()).expect("oid");
        let got = revparse(&repo, &store, expr).expect("revparse");
        assert_eq!(got, expected, "mismatch for {expr}");
    }

    // Short SHA lookup & ambiguity error.
    let head_hex = git(dir.path(), &["rev-parse", "HEAD"]).trim().to_string();
    assert_eq!(
        revparse(&repo, &store, &head_hex[..6]).expect("short"),
        Oid::from_hex(&head_hex).expect("oid")
    );

    // Verify too-short prefix (< 4 hex chars) fails cleanly.
    assert!(matches!(
        revparse(&repo, &store, &head_hex[..3]),
        Err(MiniGitError::InvalidRevision(_))
    ));
}
