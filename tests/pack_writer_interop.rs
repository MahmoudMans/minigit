use minigit::objects::{Commit, ObjectKind, RawObject, Tree, TreeEntry, TreeMode};
use minigit::pack::{PackFile, PackWriter};
use minigit::refs::RefStore;
use minigit::repo::{Repository, Signature};
use std::process::Command;
use tempfile::TempDir;

fn git_verify_pack(dir: &std::path::Path, idx_path: &std::path::Path) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(["verify-pack", "-v", idx_path.to_str().expect("idx str")])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("git verify-pack");
    assert!(
        out.status.success(),
        "git verify-pack failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "unexpected stderr from git verify-pack: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn writer_plain_and_ofs_delta_packs_pass_real_git_verify_pack() {
    let dir = TempDir::new().expect("tempdir");
    let repo = Repository::init(dir.path(), None).expect("init");
    let pack_dir = repo.objects_dir().join("pack");

    let base_text: String = (0..200)
        .map(|i| format!("row {i:04}: deterministic packfile delta test payload line\n"))
        .collect();
    let mut objects = Vec::new();
    for rev in 0..6 {
        let mut body = base_text.clone();
        body.push_str(&format!("unique suffix revision {rev}\n"));
        // Make successive versions slightly smaller/different to exercise backward OFS_DELTA.
        if rev > 0 {
            body.truncate(body.len() - rev * 12);
        }
        let raw = RawObject::new(ObjectKind::Blob, body.into_bytes());
        objects.push((raw.oid(), raw));
    }

    // 1. Plain pack (no delta).
    let plain = PackWriter::write_pack(&pack_dir, &objects, false).expect("plain pack");
    assert_eq!(plain.object_count, 6);
    assert_eq!(plain.delta_count, 0);
    let vp_plain = git_verify_pack(dir.path(), &plain.idx_path);
    assert!(vp_plain.contains("non delta: 6 objects"));
    assert_eq!(
        PackFile::open(&plain.idx_path)
            .expect("open")
            .verify()
            .expect("v")
            .len(),
        6
    );

    // 2. Delta pack with OFS_DELTA encoding, plus tree/commit & branch ref so git fsck stderr is empty.
    let dir2 = TempDir::new().expect("tempdir2");
    let repo2 = Repository::init(dir2.path(), None).expect("init2");
    let pack_dir2 = repo2.objects_dir().join("pack");
    let entries: Vec<TreeEntry> = objects
        .iter()
        .enumerate()
        .map(|(i, (oid, _))| TreeEntry::new(TreeMode::Regular, format!("f{i}.txt"), *oid))
        .collect();
    let tree_raw = Tree::new(entries).to_raw();
    let tree_oid = tree_raw.oid();
    let sig = Signature {
        name: "Test Author".into(),
        email: "author@example.com".into(),
        timestamp: 1_700_000_000,
        tz_offset: "+0000".into(),
    };
    let commit_raw =
        Commit::new(tree_oid, vec![], sig.clone(), sig, "packed commit\n".into()).to_raw();
    let commit_oid = commit_raw.oid();
    let mut all_objects = objects.clone();
    all_objects.push((tree_oid, tree_raw));
    all_objects.push((commit_oid, commit_raw));

    let delta_pack = PackWriter::write_pack(&pack_dir2, &all_objects, true).expect("delta pack");
    assert_eq!(delta_pack.object_count, 8);
    assert!(
        delta_pack.delta_count > 0,
        "expected aggressive_delta to produce at least one OFS_DELTA object"
    );
    RefStore::new(repo2.git_dir().to_path_buf())
        .write_ref("refs/heads/main", commit_oid)
        .expect("write main ref");

    let vp_delta = git_verify_pack(dir2.path(), &delta_pack.idx_path);
    assert!(vp_delta.contains("chain length = 1:"));
    let verified = PackFile::open(&delta_pack.idx_path)
        .expect("open delta")
        .verify()
        .expect("verify delta");
    assert_eq!(verified.len(), 8);
    assert!(verified.iter().any(|e| e.depth > 0));

    // Confirm git fsck passes cleanly with empty stderr.
    let fsck = Command::new("git")
        .current_dir(dir2.path())
        .args(["fsck", "--full", "--strict"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("git fsck");
    assert!(
        fsck.status.success(),
        "git fsck failed: {}",
        String::from_utf8_lossy(&fsck.stderr)
    );
    assert!(
        fsck.stderr.is_empty(),
        "unexpected git fsck stderr: {}",
        String::from_utf8_lossy(&fsck.stderr)
    );
}
