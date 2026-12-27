use minigit::index::{Index, IndexEntry};
use minigit::objects::{ObjectKind, ObjectStore, TreeMode};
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
fn index_v2_bidirectional_with_real_git() {
    let dir = TempDir::new().expect("tempdir");
    let repo = Repository::init(dir.path(), None).expect("init");
    let store = ObjectStore::new(repo.objects_dir());

    // Include path_len=1 (pad=1), path_len=2 (pad=8), and nested file.
    for (name, body) in [
        ("a", b"one\n".as_slice()),
        ("ab", b"two\n".as_slice()),
        ("sub/hello.txt", b"three\n".as_slice()),
    ] {
        let p = dir.path().join(name);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::write(&p, body).expect("write");
    }

    let mut idx = Index::new();
    for name in ["a", "ab", "sub/hello.txt"] {
        let p = dir.path().join(name);
        let body = fs::read(&p).expect("read");
        let oid = store.write_object(ObjectKind::Blob, &body).expect("blob");
        let meta = fs::symlink_metadata(&p).expect("meta");
        idx.upsert(IndexEntry::from_metadata(name, oid, &meta, 0));
    }
    idx.write_atomic(&repo.index_path()).expect("write index");

    let stage_out = git(dir.path(), &["ls-files", "--stage"]);
    let lines: Vec<&str> = stage_out.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].ends_with("\ta"));
    assert!(lines[1].ends_with("\tab"));
    assert!(lines[2].ends_with("\tsub/hello.txt"));

    let fsck = git(dir.path(), &["fsck", "--full", "--strict"]);
    assert!(!fsck.contains("error"));

    // Now have real git commit (which writes TREE extension into .git/index).
    git(dir.path(), &["commit", "-m", "via git"]);
    let reloaded = Index::load(&repo.index_path()).expect("parse git index with extensions");
    assert_eq!(reloaded.entries.len(), 3);
    assert_eq!(reloaded.entries[0].path_str().expect("p"), "a");
    assert_eq!(reloaded.entries[1].path_str().expect("p"), "ab");
    assert_eq!(reloaded.entries[2].path_str().expect("p"), "sub/hello.txt");
    assert_eq!(
        reloaded.entries[0].tree_mode().expect("m"),
        TreeMode::Regular
    );
}
