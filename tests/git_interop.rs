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
    ("GIT_COMMITTER_NAME", "Test Committer"),
    ("GIT_COMMITTER_EMAIL", "committer@example.com"),
];

fn minigit(dir: &std::path::Path, ts: &str, args: &[&str]) -> String {
    let mut cmd = MiniGitCmd::cargo_bin("minigit").expect("bin");
    cmd.current_dir(dir).args(args);
    for (k, v) in GIT_ENV {
        cmd.env(k, v);
    }
    cmd.env("GIT_AUTHOR_DATE", ts);
    cmd.env("GIT_COMMITTER_DATE", ts);
    let out = cmd.output().expect("run minigit");
    assert!(
        out.status.success(),
        "minigit {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn minigit_expect_fail(dir: &std::path::Path, ts: &str, args: &[&str]) {
    let mut cmd = MiniGitCmd::cargo_bin("minigit").expect("bin");
    cmd.current_dir(dir).args(args);
    for (k, v) in GIT_ENV {
        cmd.env(k, v);
    }
    cmd.env("GIT_AUTHOR_DATE", ts);
    cmd.env("GIT_COMMITTER_DATE", ts);
    let out = cmd.output().expect("run minigit");
    assert!(
        !out.status.success(),
        "expected minigit {:?} to fail, but it succeeded",
        args
    );
}

fn git_strict(dir: &std::path::Path, ts: &str, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).args(args);
    for (k, v) in GIT_ENV {
        cmd.env(k, v);
    }
    cmd.env("GIT_AUTHOR_DATE", ts);
    cmd.env("GIT_COMMITTER_DATE", ts);
    let out = cmd.output().expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "git {:?} emitted unexpected stderr: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn find_single_idx(repo_dir: &std::path::Path) -> std::path::PathBuf {
    let pack_dir = repo_dir.join(".git/objects/pack");
    let found: Vec<_> = fs::read_dir(&pack_dir)
        .expect("read pack dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("idx"))
        .collect();
    assert_eq!(
        found.len(),
        1,
        "expected exactly 1 .idx file, got {found:?}"
    );
    found.into_iter().next().expect("idx")
}

fn strip_xfuncname(diff: &str) -> String {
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
fn forward_interop_minigit_to_git() {
    let dir = TempDir::new().expect("tempdir");
    minigit(dir.path(), "1700000001 +0000", &["init"]);

    fs::write(dir.path().join(".gitignore"), "*.log\n").expect("gi");
    fs::write(dir.path().join("ignored.log"), "ignored\n").expect("log");
    fs::write(
        dir.path().join("notes.txt"),
        "line1\nline2\nline3\nline4\nline5\n",
    )
    .expect("notes");
    fs::create_dir_all(dir.path().join("bin")).expect("mkdir");
    let script = dir.path().join("bin/run.sh");
    fs::write(&script, "#!/bin/sh\necho ok\n").expect("script");
    let mut perms = fs::metadata(&script).expect("meta").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).expect("chmod");
    std::os::unix::fs::symlink("notes.txt", dir.path().join("notes.link")).expect("sym");
    fs::write(dir.path().join("temp.txt"), "remove me\n").expect("tmp");

    minigit(dir.path(), "1700000001 +0000", &["add", "."]);
    minigit(
        dir.path(),
        "1700000001 +0000",
        &["commit", "-m", "initial commit"],
    );
    minigit(dir.path(), "1700000002 +0000", &["rm", "temp.txt"]);
    minigit(
        dir.path(),
        "1700000002 +0000",
        &["commit", "-m", "remove temp"],
    );
    minigit(dir.path(), "1700000002 +0000", &["tag", "v0.1"]);

    // Clean 3-way merge.
    minigit(dir.path(), "1700000003 +0000", &["checkout", "-b", "clean"]);
    fs::write(
        dir.path().join("notes.txt"),
        "line1\nline2\nline3\nline4\nLINE5\n",
    )
    .expect("w");
    minigit(dir.path(), "1700000003 +0000", &["add", "notes.txt"]);
    minigit(
        dir.path(),
        "1700000003 +0000",
        &["commit", "-m", "clean side"],
    );
    minigit(dir.path(), "1700000004 +0000", &["checkout", "main"]);
    fs::write(
        dir.path().join("notes.txt"),
        "LINE1\nline2\nline3\nline4\nline5\n",
    )
    .expect("w");
    minigit(dir.path(), "1700000004 +0000", &["add", "notes.txt"]);
    minigit(
        dir.path(),
        "1700000004 +0000",
        &["commit", "-m", "main side"],
    );
    minigit(dir.path(), "1700000005 +0000", &["merge", "clean"]);

    // Conflicted merge -> inspect via real git -> resolve -> commit.
    minigit(
        dir.path(),
        "1700000006 +0000",
        &["checkout", "-b", "conflict"],
    );
    fs::write(
        dir.path().join("notes.txt"),
        "LINE1\nline2\nTHEIRS\nline4\nLINE5\n",
    )
    .expect("w");
    minigit(dir.path(), "1700000006 +0000", &["add", "notes.txt"]);
    minigit(
        dir.path(),
        "1700000006 +0000",
        &["commit", "-m", "conflict side"],
    );
    minigit(dir.path(), "1700000007 +0000", &["checkout", "main"]);
    fs::write(
        dir.path().join("notes.txt"),
        "LINE1\nline2\nOURS\nline4\nLINE5\n",
    )
    .expect("w");
    minigit(dir.path(), "1700000007 +0000", &["add", "notes.txt"]);
    minigit(
        dir.path(),
        "1700000007 +0000",
        &["commit", "-m", "main conflict"],
    );
    minigit_expect_fail(dir.path(), "1700000008 +0000", &["merge", "conflict"]);

    let status_during = git_strict(dir.path(), "1700000008 +0000", &["status", "--porcelain"]);
    assert!(status_during.contains("UU notes.txt"), "{status_during}");
    let stage_during = git_strict(dir.path(), "1700000008 +0000", &["ls-files", "--stage"]);
    assert!(stage_during.contains(" 1\tnotes.txt"));
    assert!(stage_during.contains(" 2\tnotes.txt"));
    assert!(stage_during.contains(" 3\tnotes.txt"));

    fs::write(
        dir.path().join("notes.txt"),
        "LINE1\nline2\nMERGED\nline4\nLINE5\n",
    )
    .expect("w");
    minigit(dir.path(), "1700000009 +0000", &["add", "notes.txt"]);
    minigit(dir.path(), "1700000009 +0000", &["commit"]);
    minigit(
        dir.path(),
        "1700000009 +0000",
        &["tag", "-a", "v1.0", "-m", "release v1.0"],
    );

    // Add several revisions of a larger file so OFS_DELTA triggers during gc --aggressive-delta.
    let big_base: String = (0..180)
        .map(|i| format!("payload {i:04}: forward interop packfile delta compression line\n"))
        .collect();
    for rev in 1..=4 {
        let mut content = format!("{big_base}rev {rev}\n");
        content.truncate(content.len() - rev * 10);
        fs::write(dir.path().join("payload.txt"), content).expect("w");
        minigit(
            dir.path(),
            &format!("170000001{rev} +0000"),
            &["add", "payload.txt"],
        );
        minigit(
            dir.path(),
            &format!("170000001{rev} +0000"),
            &["commit", "-m", &format!("payload rev {rev}")],
        );
    }

    // Plain `minigit gc`.
    minigit(dir.path(), "1700000020 +0000", &["gc"]);
    let idx1 = find_single_idx(dir.path());
    git_strict(
        dir.path(),
        "1700000020 +0000",
        &["verify-pack", "-v", idx1.to_str().expect("s")],
    );
    git_strict(
        dir.path(),
        "1700000020 +0000",
        &["fsck", "--full", "--strict"],
    );
    assert_eq!(
        git_strict(dir.path(), "1700000020 +0000", &["status", "--porcelain"]),
        ""
    );
    let log1 = git_strict(
        dir.path(),
        "1700000020 +0000",
        &["log", "--all", "--oneline"],
    );
    assert!(!log1.is_empty());

    // Aggressive delta gc + packed refs.
    minigit(
        dir.path(),
        "1700000021 +0000",
        &["gc", "--aggressive-delta", "--prune-refs"],
    );
    let idx2 = find_single_idx(dir.path());
    let vp2 = git_strict(
        dir.path(),
        "1700000021 +0000",
        &["verify-pack", "-v", idx2.to_str().expect("s")],
    );
    assert!(vp2.contains("chain length = 1:"));
    git_strict(
        dir.path(),
        "1700000021 +0000",
        &["fsck", "--full", "--strict"],
    );
    assert_eq!(
        git_strict(dir.path(), "1700000021 +0000", &["status", "--porcelain"]),
        ""
    );
    let log2 = git_strict(
        dir.path(),
        "1700000021 +0000",
        &["log", "--all", "--oneline"],
    );
    assert_eq!(log1, log2);
    assert_eq!(
        minigit(dir.path(), "1700000021 +0000", &["log", "--oneline"]),
        git_strict(dir.path(), "1700000021 +0000", &["log", "--oneline"])
    );
}

#[test]
fn reverse_interop_git_gc_aggressive_to_minigit() {
    let dir = TempDir::new().expect("tempdir");
    git_strict(dir.path(), "1700000000 +0000", &["init", "-b", "main"]);

    let base: String = (0..250)
        .map(|i| format!("entry {i:04}: reverse interop packfile test data line\n"))
        .collect();
    for rev in 1..=8 {
        let content = format!("{base}step {rev}\n");
        fs::write(dir.path().join("corpus.txt"), content).expect("w");
        fs::write(dir.path().join("bin.dat"), [0u8, rev as u8, 2, 3, 4]).expect("bin");
        let ts = format!("170000000{rev} +0000");
        git_strict(dir.path(), &ts, &["add", "."]);
        git_strict(dir.path(), &ts, &["commit", "-m", &format!("commit {rev}")]);
        if rev == 4 {
            git_strict(dir.path(), &ts, &["branch", "side"]);
            git_strict(dir.path(), &ts, &["tag", "-a", "v1.0", "-m", "v1.0 tag"]);
        }
    }

    // Repack aggressively via real git.
    let gc_out = Command::new("git")
        .current_dir(dir.path())
        .args(["gc", "--aggressive", "--prune=now"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("git gc");
    assert!(gc_out.status.success());

    let idx = find_single_idx(dir.path());
    let vp = minigit(
        dir.path(),
        "1700000020 +0000",
        &["verify-pack", idx.to_str().expect("s"), "-v"],
    );
    assert!(vp.contains("non delta:"));
    assert!(vp.contains("chain length ="));
    assert!(vp.contains(": ok"));

    assert_eq!(
        minigit(dir.path(), "1700000020 +0000", &["status", "--short"]),
        ""
    );
    assert_eq!(
        minigit(dir.path(), "1700000020 +0000", &["log", "--oneline"]),
        git_strict(dir.path(), "1700000020 +0000", &["log", "--oneline"])
    );
    assert_eq!(
        minigit(dir.path(), "1700000020 +0000", &["cat-file", "-p", "HEAD"]),
        git_strict(dir.path(), "1700000020 +0000", &["cat-file", "-p", "HEAD"])
    );
    assert_eq!(
        minigit(dir.path(), "1700000020 +0000", &["cat-file", "-p", "v1.0"]),
        git_strict(dir.path(), "1700000020 +0000", &["cat-file", "-p", "v1.0"])
    );

    let mini_diff = minigit(dir.path(), "1700000020 +0000", &["diff", "HEAD~5", "HEAD"]);
    let git_diff = strip_xfuncname(&git_strict(
        dir.path(),
        "1700000020 +0000",
        &["diff", "--no-ext-diff", "--no-color", "HEAD~5", "HEAD"],
    ));
    assert_eq!(mini_diff, git_diff);

    // Short SHA revparse across packed store.
    let head_hex = git_strict(dir.path(), "1700000020 +0000", &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    assert_eq!(
        minigit(
            dir.path(),
            "1700000020 +0000",
            &["cat-file", "-t", &head_hex[..6]]
        ),
        "commit\n"
    );
    assert_eq!(
        minigit(
            dir.path(),
            "1700000020 +0000",
            &["cat-file", "-p", "v1.0~1"]
        ),
        git_strict(
            dir.path(),
            "1700000020 +0000",
            &["cat-file", "-p", "v1.0~1"]
        )
    );
}

#[test]
fn diff_equivalence_working_staged_and_commits() {
    let dir = TempDir::new().expect("tempdir");
    git_strict(dir.path(), "1700000001 +0000", &["init", "-b", "main"]);
    let lines: Vec<String> = (1..=16).map(|i| format!("row {i}")).collect();
    fs::write(
        dir.path().join("text.txt"),
        format!("{}\n", lines.join("\n")),
    )
    .expect("w");
    fs::write(dir.path().join("eof.txt"), b"no-nl").expect("w");
    fs::write(dir.path().join("raw.bin"), b"\x00\x01\x02").expect("w");
    git_strict(dir.path(), "1700000001 +0000", &["add", "."]);
    git_strict(dir.path(), "1700000001 +0000", &["commit", "-m", "v1"]);

    let mut lines2 = lines;
    lines2[1] = "row 2 changed".into();
    lines2[14] = "row 15 changed".into();
    fs::write(
        dir.path().join("text.txt"),
        format!("{}\n", lines2.join("\n")),
    )
    .expect("w");
    fs::write(dir.path().join("eof.txt"), b"no-nl\nline2").expect("w");
    fs::write(dir.path().join("raw.bin"), b"\x00\x09\x02").expect("w");

    assert_eq!(
        minigit(dir.path(), "1700000002 +0000", &["diff"]),
        strip_xfuncname(&git_strict(
            dir.path(),
            "1700000002 +0000",
            &["diff", "--no-ext-diff", "--no-color"],
        ))
    );

    git_strict(dir.path(), "1700000002 +0000", &["add", "."]);
    assert_eq!(
        minigit(dir.path(), "1700000002 +0000", &["diff", "--staged"]),
        strip_xfuncname(&git_strict(
            dir.path(),
            "1700000002 +0000",
            &["diff", "--staged", "--no-ext-diff", "--no-color"],
        ))
    );

    fs::write(dir.path().join("extra.txt"), "added\n").expect("w");
    fs::remove_file(dir.path().join("eof.txt")).expect("rm");
    git_strict(dir.path(), "1700000002 +0000", &["add", "-A"]);
    git_strict(dir.path(), "1700000002 +0000", &["commit", "-m", "v2"]);
    assert_eq!(
        minigit(dir.path(), "1700000002 +0000", &["diff", "HEAD~1", "HEAD"]),
        strip_xfuncname(&git_strict(
            dir.path(),
            "1700000002 +0000",
            &["diff", "--no-ext-diff", "--no-color", "HEAD~1", "HEAD"],
        ))
    );
}
