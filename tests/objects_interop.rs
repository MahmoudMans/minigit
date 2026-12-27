use minigit::objects::{Commit, ObjectKind, ObjectStore, Oid, Tag};
use minigit::repo::{Repository, Signature};
use std::process::Command;
use tempfile::TempDir;

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn loose_blob_commit_tag_interop_with_git() {
    let dir = TempDir::new().expect("tempdir");
    let repo = Repository::init(dir.path(), None).expect("init");
    let store = ObjectStore::new(repo.objects_dir());

    let blob_oid = store
        .write_object(ObjectKind::Blob, b"hello minigit\n")
        .expect("write blob");
    let empty_tree_oid = store
        .write_object(ObjectKind::Tree, b"")
        .expect("write empty tree");

    let sig = Signature {
        name: "Test Author".into(),
        email: "author@example.com".into(),
        timestamp: 1_700_000_000,
        tz_offset: "+0000".into(),
    };
    let commit = Commit::new(
        empty_tree_oid,
        vec![],
        sig.clone(),
        sig.clone(),
        "Initial commit\n".into(),
    );
    let commit_oid = store.write_raw(&commit.to_raw()).expect("write commit");

    let tag = Tag::new(
        commit_oid,
        ObjectKind::Commit,
        "v0.1".into(),
        Some(sig),
        "First tag\n".into(),
    );
    let tag_oid = store.write_raw(&tag.to_raw()).expect("write tag");

    assert_eq!(
        git(dir.path(), &["cat-file", "-t", &blob_oid.to_hex()]).trim(),
        "blob"
    );
    assert_eq!(
        git(dir.path(), &["cat-file", "-s", &blob_oid.to_hex()]).trim(),
        "14"
    );
    assert_eq!(
        git(dir.path(), &["cat-file", "-p", &blob_oid.to_hex()]),
        "hello minigit\n"
    );
    assert_eq!(
        git(dir.path(), &["cat-file", "-t", &commit_oid.to_hex()]).trim(),
        "commit"
    );
    assert_eq!(
        git(dir.path(), &["cat-file", "-t", &tag_oid.to_hex()]).trim(),
        "tag"
    );
    assert_eq!(
        git(dir.path(), &["cat-file", "-p", &tag_oid.to_hex()]),
        String::from_utf8_lossy(&tag.serialize())
    );

    // Confirm git fsck passes cleanly (unreachable objects are ok with --full --strict).
    let fsck = git(dir.path(), &["fsck", "--full", "--strict"]);
    assert!(
        fsck.contains("dangling tag") || fsck.contains("dangling blob") || !fsck.contains("error")
    );

    // Read back objects written by real git.
    let git_blob = Oid::from_hex(git(dir.path(), &["hash-object", "-w", "--stdin"]).trim())
        .expect("valid git oid");
    let empty_blob = Oid::hash_object(ObjectKind::Blob, b"");
    assert_eq!(git_blob, empty_blob);
    let read_back = store
        .read_object(empty_blob)
        .expect("read git-written empty blob");
    assert_eq!(read_back.kind, ObjectKind::Blob);
    assert!(read_back.body.is_empty());
}
