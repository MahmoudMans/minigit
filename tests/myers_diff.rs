use assert_cmd::Command as MiniGitCmd;
use minigit::diff::{format_file_diff, is_binary, FileDiffInput, DEFAULT_CONTEXT};
use minigit::objects::{ObjectKind, Oid, TreeMode};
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
fn binary_detection_8000_byte_boundary() {
    let mut at_7999 = vec![b'a'; 8_005];
    at_7999[7_999] = 0;
    assert!(is_binary(&at_7999));

    let mut at_8000 = vec![b'a'; 8_005];
    at_8000[8_000] = 0;
    assert!(!is_binary(&at_8000));
}

#[test]
fn formatter_edge_cases() {
    let o1 = Oid::hash_object(ObjectKind::Blob, b"hello");
    let o2 = Oid::hash_object(ObjectKind::Blob, b"hello\n");
    let no_nl = format_file_diff(
        &FileDiffInput {
            path: "a.txt",
            old: Some((TreeMode::Regular, o1, b"hello")),
            new: Some((TreeMode::Regular, o2, b"hello\n")),
        },
        DEFAULT_CONTEXT,
    );
    assert!(no_nl.contains("\\ No newline at end of file"));
    assert!(no_nl.contains("@@ -1 +1 @@"));

    let bin_diff = format_file_diff(
        &FileDiffInput {
            path: "img.bin",
            old: Some((TreeMode::Regular, o1, b"\x00\x01")),
            new: Some((TreeMode::Regular, o2, b"\x00\x02")),
        },
        DEFAULT_CONTEXT,
    );
    assert!(bin_diff.contains("Binary files a/img.bin and b/img.bin differ"));
}

fn strip_hunk_func_context(diff: &str) -> String {
    let mut out = String::with_capacity(diff.len());
    for line in diff.lines() {
        if line.starts_with("@@ ") {
            if let Some(pos) = line.find(" @@") {
                out.push_str(&line[..pos + 3]);
                out.push('\n');
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

#[test]
fn unified_diff_matches_real_git() {
    let dir = TempDir::new().expect("tempdir");
    git(dir.path(), &["init", "-b", "main"]);

    // Build a multi-line file to test split hunks (>= 7 unchanged lines between changes).
    let mut lines_v1: Vec<String> = (1..=20).map(|i| format!("line {i}")).collect();
    let v1_text = format!("{}\n", lines_v1.join("\n"));
    fs::write(dir.path().join("doc.txt"), &v1_text).expect("w1");
    fs::write(dir.path().join("no_nl.txt"), b"alpha").expect("w2");
    fs::write(dir.path().join("bin.dat"), b"abc\x00def").expect("w3");
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-m", "v1"]);

    // Modify lines 2 and 18 (15 unchanged lines between -> 2 hunks), plus no-newline & binary.
    lines_v1[1] = "line 2 MODIFIED".into();
    lines_v1[17] = "line 18 MODIFIED".into();
    fs::write(
        dir.path().join("doc.txt"),
        format!("{}\n", lines_v1.join("\n")),
    )
    .expect("w1b");
    fs::write(dir.path().join("no_nl.txt"), b"alpha\nbeta").expect("w2b");
    fs::write(dir.path().join("bin.dat"), b"abc\x00xyz").expect("w3b");

    // 1. Working tree diff
    let mini_wt = String::from_utf8_lossy(
        &minigit(dir.path())
            .args(["diff"])
            .output()
            .expect("d")
            .stdout,
    )
    .into_owned();
    let git_wt =
        strip_hunk_func_context(&git(dir.path(), &["diff", "--no-ext-diff", "--no-color"]));
    assert_eq!(mini_wt, git_wt);

    // 2. Staged diff
    git(dir.path(), &["add", "."]);
    let mini_staged = String::from_utf8_lossy(
        &minigit(dir.path())
            .args(["diff", "--staged"])
            .output()
            .expect("ds")
            .stdout,
    )
    .into_owned();
    let git_staged = strip_hunk_func_context(&git(
        dir.path(),
        &["diff", "--staged", "--no-ext-diff", "--no-color"],
    ));
    assert_eq!(mini_staged, git_staged);

    // 3. Commit-to-commit diff including added & deleted files.
    fs::write(dir.path().join("added.txt"), "brand new\n").expect("add");
    fs::remove_file(dir.path().join("no_nl.txt")).expect("rm");
    git(dir.path(), &["add", "-A"]);
    git(dir.path(), &["commit", "-m", "v2"]);

    let mini_rev = String::from_utf8_lossy(
        &minigit(dir.path())
            .args(["diff", "HEAD~1", "HEAD"])
            .output()
            .expect("dr")
            .stdout,
    )
    .into_owned();
    let git_rev = strip_hunk_func_context(&git(
        dir.path(),
        &["diff", "--no-ext-diff", "--no-color", "HEAD~1", "HEAD"],
    ));
    assert_eq!(mini_rev, git_rev);
}
