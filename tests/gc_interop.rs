use assert_cmd::Command as MiniGitCmd;
use std::fs;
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

fn git_strict(dir: &std::path::Path, args: &[&str]) -> String {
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
    assert!(
        out.stderr.is_empty(),
        "git {:?} emitted stderr: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn gc_aggressive_delta_and_prune_refs_pass_real_git() {
    let dir = TempDir::new().expect("tempdir");
    minigit(dir.path(), "1700000000 +0000", &["init"]);

    let base: String = (0..180)
        .map(|i| format!("record {i:04}: repeated content suitable for OFS_DELTA compression\n"))
        .collect();
    for rev in 1..=5 {
        let mut body = base.clone();
        body.push_str(&format!("version {rev}\n"));
        if rev > 1 {
            body.truncate(body.len() - rev * 10);
        }
        fs::write(dir.path().join("data.txt"), body).expect("write");
        minigit(dir.path(), &format!("170000000{rev} +0000"), &["add", "."]);
        minigit(
            dir.path(),
            &format!("170000000{rev} +0000"),
            &["commit", "-m", &format!("commit {rev}")],
        );
    }
    minigit(dir.path(), "1700000006 +0000", &["branch", "release"]);
    minigit(
        dir.path(),
        "1700000006 +0000",
        &["tag", "-a", "v1.0", "-m", "release v1.0"],
    );

    // 1. Plain gc
    minigit(dir.path(), "1700000007 +0000", &["gc"]);
    let pack_dir = dir.path().join(".git/objects/pack");
    let find_idx = || {
        fs::read_dir(&pack_dir)
            .expect("pack dir")
            .filter_map(|e| e.ok().map(|e| e.path()))
            .find(|p| p.extension().and_then(|s| s.to_str()) == Some("idx"))
            .expect("find idx")
    };
    git_strict(
        dir.path(),
        &["verify-pack", "-v", find_idx().to_str().expect("s")],
    );
    git_strict(dir.path(), &["fsck", "--full", "--strict"]);
    assert_eq!(git_strict(dir.path(), &["status", "--porcelain"]), "");

    // 2. gc --aggressive-delta --prune-refs
    let gc_out = minigit(
        dir.path(),
        "1700000008 +0000",
        &["gc", "--aggressive-delta", "--prune-refs"],
    );
    assert!(gc_out.contains("Packed "));
    assert!(dir.path().join(".git/packed-refs").is_file());
    assert!(!dir.path().join(".git/refs/heads/main").exists());
    assert!(!dir.path().join(".git/refs/tags/v1.0").exists());

    let idx2 = find_idx();
    let vp = git_strict(
        dir.path(),
        &["verify-pack", "-v", idx2.to_str().expect("s")],
    );
    assert!(vp.contains("chain length = 1:"));
    git_strict(dir.path(), &["fsck", "--full", "--strict"]);
    assert_eq!(git_strict(dir.path(), &["status", "--porcelain"]), "");
    let log_all = git_strict(dir.path(), &["log", "--all", "--oneline"]);
    assert_eq!(log_all.lines().count(), 5);
    assert_eq!(
        minigit(dir.path(), "1700000009 +0000", &["log", "--oneline"]),
        git_strict(dir.path(), &["log", "--oneline"])
    );
}
