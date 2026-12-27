use assert_cmd::Command as MiniGitCmd;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

const GIT_ENV: &[(&str, &str)] = &[
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_AUTHOR_NAME", "R5 User"),
    ("GIT_AUTHOR_EMAIL", "r5@example.com"),
    ("GIT_COMMITTER_NAME", "R5 User"),
    ("GIT_COMMITTER_EMAIL", "r5@example.com"),
];

fn mini_out(dir: &Path, ts: &str, args: &[&str]) -> Output {
    let mut cmd = MiniGitCmd::cargo_bin("minigit").expect("bin");
    cmd.current_dir(dir).args(args);
    for (k, v) in GIT_ENV {
        cmd.env(k, v);
    }
    cmd.env("GIT_AUTHOR_DATE", ts).env("GIT_COMMITTER_DATE", ts);
    cmd.output().expect("run minigit")
}

fn mini(dir: &Path, ts: &str, args: &[&str]) -> String {
    let out = mini_out(dir, ts, args);
    assert!(
        out.status.success(),
        "minigit {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn git_out(dir: &Path, ts: &str, args: &[&str], stdin_bytes: Option<&[u8]>) -> Output {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).args(args);
    for (k, v) in GIT_ENV {
        cmd.env(k, v);
    }
    cmd.env("GIT_AUTHOR_DATE", ts).env("GIT_COMMITTER_DATE", ts);
    if let Some(bytes) = stdin_bytes {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("spawn git");
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(bytes).expect("write stdin");
        }
        return child.wait_with_output().expect("wait git");
    }
    cmd.output().expect("run git")
}

fn git(dir: &Path, ts: &str, args: &[&str]) -> String {
    let out = git_out(dir, ts, args, None);
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn strip_xfunc(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b"@@ ") {
            if let Some(idx) = line.windows(3).position(|w| w == b" @@") {
                out.extend_from_slice(&line[..idx + 3]);
                out.push(b'\n');
                continue;
            }
        }
        out.extend_from_slice(line);
    }
    out
}

fn copy_dir_recursive(src: &Path, dst: &Path, skip_root_target: bool) {
    fs::create_dir_all(dst).expect("mkdir dst");
    for entry in fs::read_dir(src).expect("read_dir src") {
        let entry = entry.expect("entry");
        let name = entry.file_name();
        if skip_root_target && name == "target" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        let meta = fs::symlink_metadata(&from).expect("meta");
        if meta.file_type().is_symlink() {
            let link_target = fs::read_link(&from).expect("read_link");
            std::os::unix::fs::symlink(link_target, to).expect("symlink");
        } else if meta.file_type().is_dir() {
            copy_dir_recursive(&from, &to, false);
        } else {
            fs::copy(&from, &to).expect("copy");
        }
    }
}

fn assert_fsck_clean(dir: &Path) {
    let fsck = git_out(
        dir,
        "1700000099 +0000",
        &["fsck", "--full", "--strict"],
        None,
    );
    assert!(
        fsck.status.success(),
        "git fsck failed: {}",
        String::from_utf8_lossy(&fsck.stderr)
    );
    assert!(
        fsck.stderr.is_empty(),
        "git fsck stderr not empty: {}",
        String::from_utf8_lossy(&fsck.stderr)
    );
}

#[test]
fn dogfood_on_minigit_own_repo_copy() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let tmp = TempDir::new().expect("tempdir");
    let copy = tmp.path().join("minigit_copy");
    copy_dir_recursive(manifest_dir, &copy, true);
    let ts = "1700000000 +0000";
    // Ensure the temp copy reflects a clean checkout of HEAD even if the host repo has local edits.
    git(&copy, ts, &["checkout", "--force", "HEAD"]);
    git(&copy, ts, &["clean", "-fd"]);

    assert_eq!(
        mini(&copy, ts, &["status", "--short"]),
        git(&copy, ts, &["status", "--porcelain", "-uall"])
    );
    let long_status = mini(&copy, ts, &["status"]);
    assert!(long_status.contains("On branch "), "{long_status}");

    assert_eq!(
        mini(&copy, ts, &["log", "--oneline"]),
        git(&copy, ts, &["log", "--oneline"])
    );
    let graph = mini(&copy, ts, &["log", "--oneline", "--graph"]);
    assert_eq!(
        graph.lines().count(),
        git(&copy, ts, &["log", "--oneline"]).lines().count()
    );
    assert_eq!(
        mini(&copy, ts, &["cat-file", "-p", "HEAD"]),
        git(&copy, ts, &["cat-file", "-p", "HEAD"])
    );
    assert_eq!(
        mini(&copy, ts, &["ls-tree", "-r", "HEAD"]),
        git(&copy, ts, &["ls-tree", "-r", "HEAD"])
    );

    // Run `gc --aggressive-delta --prune-refs` and verify pack + fsck + status + log.
    mini(&copy, ts, &["gc", "--aggressive-delta", "--prune-refs"]);
    let pack_dir = copy.join(".git/objects/pack");
    for entry in fs::read_dir(&pack_dir).expect("pack dir") {
        let path = entry.expect("entry").path();
        if path.extension().and_then(|s| s.to_str()) == Some("idx") {
            let p_str = path.to_str().expect("utf8");
            assert_eq!(
                mini(&copy, ts, &["verify-pack", "-v", p_str]),
                git(&copy, ts, &["verify-pack", "-v", p_str])
            );
        }
    }
    assert_fsck_clean(&copy);
    assert_eq!(git(&copy, ts, &["status", "--porcelain"]), "");
    assert_eq!(
        mini(&copy, ts, &["log", "--oneline"]),
        git(&copy, ts, &["log", "--oneline"])
    );

    // Verify `minigit diff HEAD~10 HEAD` applies cleanly onto `HEAD~10` and reproduces `HEAD^{tree}`.
    let patch = mini_out(&copy, ts, &["diff", "HEAD~10", "HEAD"]);
    assert!(patch.status.success());
    let head_tree = git(&copy, ts, &["rev-parse", "HEAD^{tree}"])
        .trim()
        .to_string();
    git(&copy, ts, &["checkout", "--quiet", "HEAD~10"]);
    let applied = git_out(&copy, ts, &["apply", "--index"], Some(&patch.stdout));
    assert!(
        applied.status.success(),
        "git apply failed: {}",
        String::from_utf8_lossy(&applied.stderr)
    );
    assert_eq!(git(&copy, ts, &["write-tree"]).trim(), head_tree);
}

#[test]
fn scale_1000_files_large_blobs_50_commits_5000_line_diff_and_gc() {
    let tmp = TempDir::new().expect("tempdir");
    let d = tmp.path();
    mini(d, "1700000000 +0000", &["init", "-b", "main"]);
    fs::write(d.join(".gitignore"), "ignored_build/\n").expect("gitignore");

    // 500 ignored files ensure BFS pruning skips ignored directory trees cleanly.
    let ign_dir = d.join("ignored_build");
    fs::create_dir_all(&ign_dir).expect("mkdir ignored");
    for i in 0..500usize {
        fs::write(ign_dir.join(format!("gen_{i:03}.o")), b"ignored").expect("w ign");
    }

    // 1,050 tracked files across 15 nested directories.
    for pkg in 0..15usize {
        let sub = d
            .join(format!("pkg_{pkg:02}"))
            .join(format!("sub_{}", pkg % 5));
        fs::create_dir_all(&sub).expect("mkdir sub");
        for f in 0..70usize {
            fs::write(
                sub.join(format!("file_{f:03}.txt")),
                format!("pkg={pkg} file={f}\n"),
            )
            .expect("w file");
        }
    }

    // 5,000-line text file + 2 MiB text file + 3 MiB binary file.
    let mut lines5k: Vec<String> = (0..5000)
        .map(|i| format!("line {i:05}: deterministic scale diff content payload\n"))
        .collect();
    fs::write(d.join("five_k.txt"), lines5k.join("")).expect("w 5k");

    let big_txt = "scale text row 0123456789abcdef\n"
        .repeat(65_536)
        .into_bytes(); // 2 MiB
    fs::write(d.join("big_text.txt"), &big_txt).expect("w big_txt");

    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut big_bin = vec![0u8; 3 * 1024 * 1024];
    for chunk in big_bin.as_chunks_mut::<8>().0 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        chunk.copy_from_slice(&state.to_le_bytes());
    }
    fs::write(d.join("big_bin.dat"), &big_bin).expect("w big_bin");

    mini(d, "1700000001 +0000", &["add", "."]);
    mini(d, "1700000001 +0000", &["commit", "-m", "scale init"]);
    assert_eq!(mini(d, "1700000001 +0000", &["status", "--short"]), "");
    assert_eq!(git(d, "1700000001 +0000", &["status", "--porcelain"]), "");

    // 50 incremental commits modifying 5,000-line file + edits to 2 MiB text & 3 MiB binary.
    for c_i in 2..=51usize {
        let idx = (c_i * 89) % 5000;
        lines5k[idx] = format!("line {idx:05}: MODIFIED AT COMMIT {c_i}\n");
        let ts = format!("1700000{c_i:03} +0000");
        fs::write(d.join("five_k.txt"), lines5k.join("")).expect("w 5k");
        if c_i == 25 {
            big_bin[2 * 1024 * 1024..2 * 1024 * 1024 + 32]
                .copy_from_slice(b"MODIFIED_BINARY_2MIB_BLOCK_01234");
            fs::write(d.join("big_bin.dat"), &big_bin).expect("w big_bin");
            mini(d, &ts, &["add", "big_bin.dat"]);
        }
        if c_i == 40 {
            let mut big_txt2 = big_txt[..big_txt.len() - 64].to_vec();
            big_txt2.extend_from_slice(b"TRAILING_EDIT_ON_2MIB_TEXT_FILE\n");
            fs::write(d.join("big_text.txt"), &big_txt2).expect("w big_txt2");
            mini(d, &ts, &["add", "big_text.txt"]);
        }
        mini(d, &ts, &["add", "five_k.txt"]);
        mini(d, &ts, &["commit", "-m", &format!("commit {c_i}")]);
    }

    assert_eq!(
        mini_out(d, "1700000090 +0000", &["diff", "HEAD~50", "HEAD"]).stdout,
        strip_xfunc(
            &git_out(
                d,
                "1700000090 +0000",
                &["diff", "HEAD~50", "HEAD", "--no-ext-diff", "--no-color"],
                None,
            )
            .stdout
        )
    );

    mini(d, "1700000091 +0000", &["gc", "--aggressive-delta"]);
    let idx_path = fs::read_dir(d.join(".git/objects/pack"))
        .expect("pack dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.extension().and_then(|s| s.to_str()) == Some("idx"))
        .expect("idx");
    let idx_str = idx_path.to_str().expect("utf8");
    assert_eq!(
        mini(d, "1700000091 +0000", &["verify-pack", "-v", idx_str]),
        git(d, "1700000091 +0000", &["verify-pack", "-v", idx_str])
    );
    assert_fsck_clean(d);
    assert_eq!(git(d, "1700000091 +0000", &["status", "--porcelain"]), "");
}
