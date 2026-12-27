use assert_cmd::Command as MiniGitCmd;
use minigit::objects::{build_tree_from_flat_entries, ObjectStore, TreeMode};
use minigit::repo::Repository;
use predicates::prelude::*;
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

fn minigit() -> MiniGitCmd {
    let mut cmd = MiniGitCmd::cargo_bin("minigit").expect("bin");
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
fn plumbing_commands_match_real_git() {
    let dir = TempDir::new().expect("tempdir");

    minigit()
        .current_dir(dir.path())
        .args(["init"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Initialized empty Git repository"));

    let file = dir.path().join("hello.txt");
    fs::write(&file, b"hello plumbing\n").expect("write");

    let out = minigit()
        .current_dir(dir.path())
        .args(["hash-object", "-w", "hello.txt"])
        .output()
        .expect("hash-object");
    assert!(out.status.success());
    let blob_oid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    assert_eq!(
        blob_oid,
        git(dir.path(), &["hash-object", "hello.txt"]).trim()
    );

    // cat-file -t / -s / -p
    minigit()
        .current_dir(dir.path())
        .args(["cat-file", "-t", &blob_oid[..6]])
        .assert()
        .success()
        .stdout("blob\n");
    minigit()
        .current_dir(dir.path())
        .args(["cat-file", "-s", &blob_oid])
        .assert()
        .success()
        .stdout("15\n");
    minigit()
        .current_dir(dir.path())
        .args(["cat-file", "-p", &blob_oid])
        .assert()
        .success()
        .stdout("hello plumbing\n");

    // write-tree (empty before index exists)
    minigit()
        .current_dir(dir.path())
        .args(["write-tree"])
        .assert()
        .success()
        .stdout("4b825dc642cb6eb9a060e54bf8d69288fbee4904\n");

    // Build a nested tree to test ls-tree and commit-tree parity.
    let repo = Repository::discover(dir.path()).expect("discover");
    let store = ObjectStore::new(repo.objects_dir());
    let b1 = minigit::objects::Oid::from_hex(&blob_oid).expect("oid");
    let root_tree = build_tree_from_flat_entries(
        &store,
        &[
            ("a.txt".into(), TreeMode::Regular, b1),
            ("sub/b.txt".into(), TreeMode::Regular, b1),
        ],
    )
    .expect("tree");

    let mini_ls = minigit()
        .current_dir(dir.path())
        .args(["ls-tree", &root_tree.to_hex()])
        .output()
        .expect("ls-tree");
    assert!(mini_ls.status.success());
    assert_eq!(
        String::from_utf8_lossy(&mini_ls.stdout),
        git(dir.path(), &["ls-tree", &root_tree.to_hex()])
    );

    let mini_ls_r = minigit()
        .current_dir(dir.path())
        .args(["ls-tree", "-r", &root_tree.to_hex()])
        .output()
        .expect("ls-tree -r");
    assert!(mini_ls_r.status.success());
    assert_eq!(
        String::from_utf8_lossy(&mini_ls_r.stdout),
        git(dir.path(), &["ls-tree", "-r", &root_tree.to_hex()])
    );

    let mini_commit = minigit()
        .current_dir(dir.path())
        .args(["commit-tree", &root_tree.to_hex(), "-m", "root commit"])
        .output()
        .expect("commit-tree");
    assert!(mini_commit.status.success());
    let mini_commit_oid = String::from_utf8_lossy(&mini_commit.stdout)
        .trim()
        .to_string();
    let git_commit_oid = git(
        dir.path(),
        &["commit-tree", &root_tree.to_hex(), "-m", "root commit"],
    );
    assert_eq!(mini_commit_oid, git_commit_oid.trim());

    // ls-tree accepts commit OID too.
    let mini_ls_commit = minigit()
        .current_dir(dir.path())
        .args(["ls-tree", "-r", &mini_commit_oid])
        .output()
        .expect("ls-tree commit");
    assert!(mini_ls_commit.status.success());
    assert_eq!(
        String::from_utf8_lossy(&mini_ls_commit.stdout),
        git(dir.path(), &["ls-tree", "-r", &mini_commit_oid])
    );

    // cat-file -p on tree matches git cat-file -p.
    let mini_cat_tree = minigit()
        .current_dir(dir.path())
        .args(["cat-file", "-p", &root_tree.to_hex()])
        .output()
        .expect("cat-file tree");
    assert!(mini_cat_tree.status.success());
    assert_eq!(
        String::from_utf8_lossy(&mini_cat_tree.stdout),
        git(dir.path(), &["cat-file", "-p", &root_tree.to_hex()])
    );

    let fsck = git(dir.path(), &["fsck", "--full", "--strict"]);
    assert!(!fsck.contains("error"));
}
