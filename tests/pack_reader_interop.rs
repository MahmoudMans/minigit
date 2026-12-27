use minigit::pack::PackFile;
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

fn git(dir: &std::path::Path, args: &[&str], ts: &str) -> String {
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
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn reads_and_verifies_real_git_aggressive_packfile() {
    let dir = TempDir::new().expect("tempdir");
    git(dir.path(), &["init", "-b", "main"], "1700000000 +0000");

    // Create multiple revisions of a large similar file so `git gc --aggressive` generates OFS_DELTA chains.
    let base: String = (0..300)
        .map(|i| format!("line {i:04}: the quick brown fox jumps over the lazy dog\n"))
        .collect();
    for rev in 1..=8 {
        let content = format!("{base}revision {rev} trailing change\n");
        fs::write(dir.path().join("big.txt"), content).expect("write");
        git(
            dir.path(),
            &["add", "big.txt"],
            &format!("170000000{rev} +0000"),
        );
        git(
            dir.path(),
            &["commit", "-m", &format!("rev {rev}")],
            &format!("170000000{rev} +0000"),
        );
    }

    git(
        dir.path(),
        &["gc", "--aggressive", "--prune=now"],
        "1700000010 +0000",
    );

    let pack_dir = dir.path().join(".git/objects/pack");
    let idx_path = fs::read_dir(&pack_dir)
        .expect("read pack dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.extension().and_then(|s| s.to_str()) == Some("idx"))
        .expect("find idx");

    let pack = PackFile::open(&idx_path).expect("open pack");
    let entries = pack.verify().expect("verify pack");
    assert!(!entries.is_empty());
    assert!(
        entries.iter().any(|e| e.depth > 0),
        "expected git gc --aggressive to emit at least one delta object"
    );

    // Confirm transparent ObjectStore fallback and CLI commands work on fully packed repo.
    let minigit_cmd = |args: &[&str]| -> String {
        let mut cmd = assert_cmd::Command::cargo_bin("minigit").expect("bin");
        cmd.current_dir(dir.path()).args(args);
        for (k, v) in GIT_ENV {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("run minigit");
        assert!(
            out.status.success(),
            "minigit {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    let idx_str = idx_path.to_str().expect("idx str");
    let vp_out = minigit_cmd(&["verify-pack", idx_str, "-v"]);
    assert!(vp_out.contains("non delta:"));
    assert!(vp_out.contains("chain length ="));

    let pack_str = idx_path.with_extension("pack");
    assert!(minigit_cmd(&["verify-pack", pack_str.to_str().expect("p"), "-v"]).contains(": ok"));

    assert_eq!(minigit_cmd(&["status", "--short"]), "");
    assert_eq!(
        minigit_cmd(&["log", "--oneline"]),
        git(dir.path(), &["log", "--oneline"], "1700000010 +0000")
    );
    assert_eq!(
        minigit_cmd(&["cat-file", "-p", "HEAD"]),
        git(dir.path(), &["cat-file", "-p", "HEAD"], "1700000010 +0000")
    );

    let head_hex = git(dir.path(), &["rev-parse", "HEAD"], "1700000010 +0000")
        .trim()
        .to_string();
    assert_eq!(minigit_cmd(&["cat-file", "-t", &head_hex[..6]]), "commit\n");

    let mini_diff = minigit_cmd(&["diff", "HEAD~5", "HEAD"]);
    let git_diff = git(
        dir.path(),
        &["diff", "--no-ext-diff", "--no-color", "HEAD~5", "HEAD"],
        "1700000010 +0000",
    );
    // Strip optional xfuncname suffix from git hunk headers.
    let norm_git: String = git_diff
        .lines()
        .map(|l| {
            if l.starts_with("@@ ") {
                if let Some(p) = l.find(" @@") {
                    return &l[..p + 3];
                }
            }
            l
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    assert_eq!(mini_diff, norm_git);
}
