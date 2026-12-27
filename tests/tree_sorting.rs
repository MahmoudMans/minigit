use minigit::objects::{
    build_tree_from_flat_entries, flatten_tree, ObjectKind, ObjectStore, Tree, TreeMode,
};
use minigit::repo::Repository;
use std::io::Write;
use std::process::{Command, Stdio};
use tempfile::TempDir;

fn git(dir: &std::path::Path, args: &[&str], stdin_data: Option<&[u8]>) -> String {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if stdin_data.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd.spawn().expect("spawn git");
    if let Some(data) = stdin_data {
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(data)
            .expect("write stdin");
    }
    let out = child.wait_with_output().expect("wait git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn tree_sorting_and_modes_match_real_git() {
    let dir = TempDir::new().expect("tempdir");
    let repo = Repository::init(dir.path(), None).expect("init");
    let store = ObjectStore::new(repo.objects_dir());

    let b_regular = store
        .write_object(ObjectKind::Blob, b"regular\n")
        .expect("b1");
    let b_exec = store
        .write_object(ObjectKind::Blob, b"#!/bin/sh\n")
        .expect("b2");
    let b_link = store
        .write_object(ObjectKind::Blob, b"foo-bar")
        .expect("b3");
    let b_nested = store
        .write_object(ObjectKind::Blob, b"nested\n")
        .expect("b4");

    let flat = vec![
        ("foo-bar".into(), TreeMode::Regular, b_regular),
        ("foo.txt".into(), TreeMode::Regular, b_regular),
        ("foo/inner.txt".into(), TreeMode::Regular, b_nested),
        ("foo/nested/run.sh".into(), TreeMode::Executable, b_exec),
        ("foo0".into(), TreeMode::Symlink, b_link),
        ("foo_bar".into(), TreeMode::Regular, b_regular),
    ];

    let root_oid = build_tree_from_flat_entries(&store, &flat).expect("build tree");

    // Verify exact serialized directory mode is "40000" (never "040000").
    let raw_root = store.read_object(root_oid).expect("read root");
    let parsed_root = Tree::parse(&raw_root.body).expect("parse root");
    let names: Vec<(&str, String)> = parsed_root
        .entries
        .iter()
        .map(|e| (e.mode.as_octal_str(), e.name_lossy().into_owned()))
        .collect();
    assert_eq!(
        names,
        vec![
            ("100644", "foo-bar".into()),
            ("100644", "foo.txt".into()),
            ("40000", "foo".into()),
            ("120000", "foo0".into()),
            ("100644", "foo_bar".into()),
        ]
    );
    assert!(raw_root.body.windows(7).all(|w| w != b"040000 "));

    // Verify round-trip flatten.
    let flattened = flatten_tree(&store, root_oid).expect("flatten");
    assert_eq!(flattened.len(), flat.len());
    for (p, m, o) in &flat {
        assert_eq!(flattened.get(p), Some(&(*m, *o)));
    }

    // Build the exact same trees via real `git mktree` and compare OIDs.
    let nested_input = format!("100755 blob {}\trun.sh\n", b_exec.to_hex());
    let git_nested = git(dir.path(), &["mktree"], Some(nested_input.as_bytes()));
    let foo_input = format!(
        "100644 blob {}\tinner.txt\n040000 tree {}\tnested\n",
        b_nested.to_hex(),
        git_nested.trim()
    );
    let git_foo = git(dir.path(), &["mktree"], Some(foo_input.as_bytes()));
    // Feed intentionally unsorted input to `git mktree`.
    let root_input = format!(
        "100644 blob {}\tfoo_bar\n040000 tree {}\tfoo\n120000 blob {}\tfoo0\n100644 blob {}\tfoo.txt\n100644 blob {}\tfoo-bar\n",
        b_regular.to_hex(),
        git_foo.trim(),
        b_link.to_hex(),
        b_regular.to_hex(),
        b_regular.to_hex()
    );
    let git_root = git(dir.path(), &["mktree"], Some(root_input.as_bytes()));
    assert_eq!(root_oid.to_hex(), git_root.trim());

    // Verify real git accepts the tree object strictly with no errors.
    let fsck = Command::new("git")
        .current_dir(dir.path())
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
}

#[test]
fn empty_tree_matches_canonical_git_hash() {
    let dir = TempDir::new().expect("tempdir");
    let repo = Repository::init(dir.path(), None).expect("init");
    let store = ObjectStore::new(repo.objects_dir());
    let oid = build_tree_from_flat_entries(&store, &[]).expect("empty tree");
    assert_eq!(oid.to_hex(), "4b825dc642cb6eb9a060e54bf8d69288fbee4904");
}
