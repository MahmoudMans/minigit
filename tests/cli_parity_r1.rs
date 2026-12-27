use assert_cmd::Command as MiniGitCmd;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const GIT_ENV: &[(&str, &str)] = &[
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_AUTHOR_NAME", "Round1 User"),
    ("GIT_AUTHOR_EMAIL", "r1@example.com"),
    ("GIT_AUTHOR_DATE", "1700000000 +0000"),
    ("GIT_COMMITTER_NAME", "Round1 User"),
    ("GIT_COMMITTER_EMAIL", "r1@example.com"),
    ("GIT_COMMITTER_DATE", "1700000000 +0000"),
];

fn mini_out(dir: &Path, args: &[&str], stdin_bytes: Option<&[u8]>) -> Output {
    let mut cmd = MiniGitCmd::cargo_bin("minigit").expect("bin");
    cmd.current_dir(dir).args(args);
    for (k, v) in GIT_ENV {
        cmd.env(k, v);
    }
    if let Some(bytes) = stdin_bytes {
        cmd.write_stdin(bytes);
    }
    cmd.output().expect("run minigit")
}

fn mini(dir: &Path, args: &[&str]) -> String {
    let out = mini_out(dir, args, None);
    assert!(
        out.status.success(),
        "minigit {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn git_out(dir: &Path, args: &[&str], stdin_bytes: Option<&[u8]>) -> Output {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).args(args);
    for (k, v) in GIT_ENV {
        cmd.env(k, v);
    }
    if let Some(bytes) = stdin_bytes {
        use std::io::Write;
        cmd.stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = cmd.spawn().expect("spawn git");
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(bytes).expect("write git stdin");
        }
        return child.wait_with_output().expect("wait git");
    }
    cmd.output().expect("run git")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_out(dir, args, None);
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn assert_fsck_clean(dir: &Path) {
    let fsck = git_out(dir, &["fsck", "--full", "--strict"], None);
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

fn twin_dirs() -> (TempDir, TempDir) {
    (
        TempDir::new().expect("mini tempdir"),
        TempDir::new().expect("git tempdir"),
    )
}

#[test]
fn plumbing_black_box_parity() {
    let (m_dir, g_dir) = twin_dirs();
    let m = m_dir.path();
    let g = g_dir.path();

    // init --initial-branch and re-init preserving HEAD.
    let init_m = mini(m, &["init", "--initial-branch", "trunk"]);
    assert!(
        init_m.contains("Initialized empty Git repository"),
        "{init_m}"
    );
    git(g, &["init", "--initial-branch", "trunk"]);

    let reinit_m = mini(m, &["init"]);
    assert!(
        reinit_m.contains("Reinitialized existing Git repository"),
        "expected reinit message, got: {reinit_m}"
    );
    assert_eq!(
        fs::read_to_string(m.join(".git/HEAD")).expect("m HEAD"),
        fs::read_to_string(g.join(".git/HEAD")).expect("g HEAD")
    );

    // Invalid initial branch names rejected.
    let bad_dir = TempDir::new().expect("bad");
    assert!(
        !mini_out(bad_dir.path(), &["init", "-b", "../evil", "r1"], None)
            .status
            .success()
    );
    assert!(
        !mini_out(bad_dir.path(), &["init", "-b", "HEAD", "r2"], None)
            .status
            .success()
    );

    // hash-object outside repo (without -w succeeds, with -w fails).
    let outside = TempDir::new().expect("outside");
    let ext_file = outside.path().join("x.txt");
    fs::write(&ext_file, b"hello outside\n").expect("write");
    assert_eq!(
        mini(outside.path(), &["hash-object", "x.txt"]),
        git(outside.path(), &["hash-object", "x.txt"])
    );
    assert!(
        !mini_out(outside.path(), &["hash-object", "-w", "x.txt"], None)
            .status
            .success()
    );

    // hash-object --stdin, -, conflicting args, missing input.
    let stdin_payload = b"stream payload\n";
    assert_eq!(
        mini_out(m, &["hash-object", "--stdin"], Some(stdin_payload)).stdout,
        git_out(g, &["hash-object", "--stdin"], Some(stdin_payload)).stdout
    );
    assert_eq!(
        mini_out(m, &["hash-object", "-"], Some(stdin_payload)).stdout,
        git_out(g, &["hash-object", "--stdin"], Some(stdin_payload)).stdout
    );
    assert!(
        !mini_out(m, &["hash-object", "--stdin", "x.txt"], Some(stdin_payload))
            .status
            .success()
    );
    assert!(!mini_out(m, &["hash-object"], None).status.success());

    // Write objects via hash-object -w and unborn write-tree.
    assert_eq!(mini(m, &["write-tree"]), git(g, &["write-tree"]));
    assert_eq!(
        mini(m, &["write-tree"]).trim(),
        "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
    );

    for d in [m, g] {
        fs::create_dir_all(d.join("sub")).expect("mkdir");
        fs::write(d.join("a.txt"), b"alpha\n").expect("w");
        fs::write(d.join("sub/b.txt"), b"beta\n").expect("w");
    }
    let blob_m = mini(m, &["hash-object", "-w", "a.txt"]).trim().to_string();
    let blob_g = git(g, &["hash-object", "-w", "a.txt"]).trim().to_string();
    assert_eq!(blob_m, blob_g);

    // Populated write-tree parity.
    mini(m, &["add", "."]);
    git(g, &["add", "."]);
    let tree_m = mini(m, &["write-tree"]).trim().to_string();
    let tree_g = git(g, &["write-tree"]).trim().to_string();
    assert_eq!(tree_m, tree_g);

    // commit-tree: root, single parent, 2 parents, empty message, blob-as-tree fails.
    let c1_m = mini(m, &["commit-tree", &tree_m, "-m", "c1"])
        .trim()
        .to_string();
    let c1_g = git(g, &["commit-tree", &tree_g, "-m", "c1"])
        .trim()
        .to_string();
    assert_eq!(c1_m, c1_g);

    let c2_m = mini(m, &["commit-tree", &tree_m, "-p", &c1_m, "-m", "c2"])
        .trim()
        .to_string();
    let c2_g = git(g, &["commit-tree", &tree_g, "-p", &c1_g, "-m", "c2"])
        .trim()
        .to_string();
    assert_eq!(c2_m, c2_g);

    let c3_m = mini(
        m,
        &[
            "commit-tree",
            &tree_m,
            "-p",
            &c2_m,
            "-p",
            &c1_m,
            "-m",
            "merge",
        ],
    )
    .trim()
    .to_string();
    let c3_g = git(
        g,
        &[
            "commit-tree",
            &tree_g,
            "-p",
            &c2_g,
            "-p",
            &c1_g,
            "-m",
            "merge",
        ],
    )
    .trim()
    .to_string();
    assert_eq!(c3_m, c3_g);

    let c_empty_m = mini(m, &["commit-tree", &tree_m, "-m", ""])
        .trim()
        .to_string();
    let c_empty_g = git(g, &["commit-tree", &tree_g, "-m", ""])
        .trim()
        .to_string();
    assert_eq!(c_empty_m, c_empty_g);
    assert!(!mini_out(m, &["commit-tree", &blob_m, "-m", "bad"], None)
        .status
        .success());

    // hash-object -t commit matches real git.
    let raw_commit = git_out(g, &["cat-file", "commit", &c3_g], None).stdout;
    assert_eq!(
        mini_out(
            m,
            &["hash-object", "-t", "commit", "--stdin"],
            Some(&raw_commit)
        )
        .stdout,
        git_out(
            g,
            &["hash-object", "-t", "commit", "--stdin"],
            Some(&raw_commit)
        )
        .stdout
    );

    // Update trunk ref so tag/ls-tree/cat-file/gc can operate cleanly.
    fs::write(m.join(".git/refs/heads/trunk"), format!("{c3_m}\n")).expect("ref");
    fs::write(g.join(".git/refs/heads/trunk"), format!("{c3_g}\n")).expect("ref");
    mini(m, &["tag", "-a", "-m", "release v1", "v1", &c3_m]);
    git(g, &["tag", "-a", "-m", "release v1", "v1", &c3_g]);

    // cat-file -p/-t/-s across blob, tree, commit, tag + error cases.
    for obj in [blob_m.as_str(), tree_m.as_str(), c3_m.as_str(), "v1"] {
        for flag in ["-t", "-s", "-p"] {
            assert_eq!(
                mini_out(m, &["cat-file", flag, obj], None).stdout,
                git_out(g, &["cat-file", flag, obj], None).stdout,
                "cat-file {flag} {obj}"
            );
        }
    }
    assert!(!mini_out(m, &["cat-file", "HEAD"], None).status.success());
    assert!(!mini_out(m, &["cat-file", "-p", "deadbeef"], None)
        .status
        .success());

    // ls-tree and ls-tree -r on tree, commit, tag; blob fails.
    for obj in [tree_m.as_str(), c3_m.as_str(), "v1"] {
        assert_eq!(mini(m, &["ls-tree", obj]), git(g, &["ls-tree", obj]));
        assert_eq!(
            mini(m, &["ls-tree", "-r", obj]),
            git(g, &["ls-tree", "-r", obj])
        );
    }
    assert!(!mini_out(m, &["ls-tree", &blob_m], None).status.success());

    // verify-pack and verify-pack -v on both .idx and .pack, plus missing file.
    git(g, &["gc", "--aggressive", "--prune=now"]);
    let pack_dir = g.join(".git/objects/pack");
    let idx_path = fs::read_dir(&pack_dir)
        .expect("read pack dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.extension().and_then(|s| s.to_str()) == Some("idx"))
        .expect("idx");
    let pack_path = idx_path.with_extension("pack");
    for path in [&idx_path, &pack_path] {
        let p_str = path.to_str().expect("utf8");
        assert_eq!(
            mini(g, &["verify-pack", p_str]),
            git(g, &["verify-pack", p_str])
        );
        assert_eq!(
            mini(g, &["verify-pack", "-v", p_str]),
            git(g, &["verify-pack", "-v", p_str])
        );
    }
    assert!(!mini_out(g, &["verify-pack", "nonexistent.idx"], None)
        .status
        .success());

    assert_fsck_clean(m);
}

#[test]
fn porcelain_add_rm_commit_status_diff_parity() {
    let (m_dir, g_dir) = twin_dirs();
    let m = m_dir.path();
    let g = g_dir.path();

    mini(m, &["init", "-b", "main"]);
    git(g, &["init", "-b", "main"]);

    for d in [m, g] {
        fs::create_dir_all(d.join("sub/deep")).expect("mkdir");
        fs::create_dir_all(d.join("build")).expect("mkdir");
        fs::write(d.join(".gitignore"), "*.log\nbuild/\n").expect("gi");
        fs::write(d.join("ignored.log"), "skip\n").expect("w");
        fs::write(d.join("build/out.txt"), "skip\n").expect("w");
        fs::write(d.join("a.txt"), "line1\nline2\n").expect("w");
        fs::write(d.join("empty.txt"), "").expect("w");
        fs::write(d.join("sub/deep/f.txt"), "deep\n").expect("w");
        fs::write(d.join("gone.txt"), "gone\n").expect("w");
        std::os::unix::fs::symlink("a.txt", d.join("link_a")).expect("sym");
    }

    // Explicitly adding ignored file or file inside ignored dir must fail.
    assert!(!mini_out(m, &["add", "ignored.log"], None).status.success());
    assert!(!mini_out(m, &["add", "build/out.txt"], None)
        .status
        .success());

    mini(m, &["add", "."]);
    git(g, &["add", "."]);

    // Empty / whitespace-only commit messages rejected.
    assert!(!mini_out(m, &["commit", "-m", ""], None).status.success());
    assert!(!mini_out(m, &["commit", "-m", "   "], None).status.success());

    assert_eq!(
        mini(m, &["diff", "--staged"]),
        git(g, &["diff", "--staged", "--no-ext-diff", "--no-color"])
    );
    mini(m, &["commit", "-m", "initial"]);
    git(g, &["commit", "-m", "initial"]);
    assert_eq!(
        mini(m, &["log", "--oneline"]),
        git(g, &["log", "--oneline"])
    );

    // Typechange (regular <-> symlink), empty delete, mode+content change.
    for d in [m, g] {
        fs::remove_file(d.join("a.txt")).expect("rm");
        std::os::unix::fs::symlink("sub/deep/f.txt", d.join("a.txt")).expect("sym");
        fs::remove_file(d.join("empty.txt")).expect("rm");
        let f = d.join("sub/deep/f.txt");
        fs::write(&f, "deep modified\n").expect("w");
        let mut perms = fs::metadata(&f).expect("m").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&f, perms).expect("chmod");
    }
    assert_eq!(
        mini(m, &["diff"]),
        git(g, &["diff", "--no-ext-diff", "--no-color"])
    );
    assert_eq!(
        mini(m, &["status", "--short"]),
        git(g, &["status", "--porcelain"])
    );

    // Stage typechange and verify `T ` in short status.
    mini(m, &["add", "a.txt"]);
    git(g, &["add", "a.txt"]);
    assert_eq!(
        mini(m, &["status", "--short"]),
        git(g, &["status", "--porcelain"])
    );
    assert_eq!(
        mini(m, &["diff", "--staged"]),
        git(g, &["diff", "--staged", "--no-ext-diff", "--no-color"])
    );

    // Delete `sub/` on disk and run `add sub` (must stage deletions under `sub/`).
    for d in [m, g] {
        fs::remove_dir_all(d.join("sub")).expect("rm sub");
    }
    mini(m, &["add", "sub"]);
    git(g, &["add", "sub"]);
    assert_eq!(
        mini(m, &["status", "--short"]),
        git(g, &["status", "--porcelain"])
    );

    mini(m, &["add", "."]);
    git(g, &["add", "."]);
    mini(m, &["commit", "-m", "c2"]);
    git(g, &["commit", "-m", "c2"]);

    // Detached HEAD long status starts with `HEAD detached at <short7>`.
    mini(m, &["checkout", "HEAD~1"]);
    git(g, &["checkout", "HEAD~1"]);
    let mini_det = mini(m, &["status"]);
    assert!(
        mini_det.starts_with("HEAD detached at "),
        "bad detached status: {mini_det}"
    );
    mini(m, &["checkout", "main"]);
    git(g, &["checkout", "main"]);

    // diff --staged <rev>
    assert_eq!(
        mini(m, &["diff", "--staged", "HEAD~1"]),
        git(
            g,
            &["diff", "--staged", "HEAD~1", "--no-ext-diff", "--no-color"]
        )
    );
    // diff <revA> <revB>
    assert_eq!(
        mini(m, &["diff", "HEAD~1", "HEAD"]),
        git(
            g,
            &["diff", "HEAD~1", "HEAD", "--no-ext-diff", "--no-color"]
        )
    );

    // rm, rm --cached, rm -r, and single-rev diff after rm --cached + untracked file.
    mini(m, &["rm", "gone.txt"]);
    git(g, &["rm", "gone.txt"]);
    mini(m, &["commit", "-m", "rm gone"]);
    git(g, &["commit", "-m", "rm gone"]);
    for d in [m, g] {
        fs::write(d.join("gone.txt"), "untracked-gone\n").expect("w");
        fs::create_dir_all(d.join("dir")).expect("mkdir");
        fs::write(d.join("dir/x.txt"), "x\n").expect("w");
    }
    assert_eq!(
        mini(m, &["diff", "HEAD~1"]),
        git(g, &["diff", "HEAD~1", "--no-ext-diff", "--no-color"])
    );
    mini(m, &["rm", "--cached", "a.txt"]);
    git(g, &["rm", "--cached", "a.txt"]);
    assert_eq!(
        mini(m, &["diff", "HEAD"]),
        git(g, &["diff", "HEAD", "--no-ext-diff", "--no-color"])
    );
    assert_eq!(
        mini(m, &["diff", "--staged"]),
        git(g, &["diff", "--staged", "--no-ext-diff", "--no-color"])
    );

    for d in [m, g] {
        fs::write(d.join("mm.txt"), "base\n").expect("w");
    }
    mini(m, &["add", "dir/x.txt", "mm.txt"]);
    git(g, &["add", "dir/x.txt", "mm.txt"]);
    mini(m, &["commit", "-m", "add dir"]);
    git(g, &["commit", "-m", "add dir"]);
    mini(m, &["rm", "-r", "dir"]);
    git(g, &["rm", "-r", "dir"]);
    assert_eq!(
        mini(m, &["status", "--short"]),
        git(g, &["status", "--porcelain"])
    );

    // AM, AD, MM combos.
    for d in [m, g] {
        fs::remove_file(d.join("gone.txt")).expect("rm");
        fs::write(d.join("am.txt"), "v1\n").expect("w");
        fs::write(d.join("ad.txt"), "v1\n").expect("w");
        fs::write(d.join("mm.txt"), "v1\n").expect("w");
    }
    mini(m, &["add", "am.txt", "ad.txt", "mm.txt"]);
    git(g, &["add", "am.txt", "ad.txt", "mm.txt"]);
    for d in [m, g] {
        fs::write(d.join("am.txt"), "v2\n").expect("w");
        fs::remove_file(d.join("ad.txt")).expect("rm");
        fs::write(d.join("mm.txt"), "v2\n").expect("w");
    }
    assert_eq!(
        mini(m, &["status", "--short"]),
        git(g, &["status", "--porcelain"])
    );

    assert_fsck_clean(m);
}

#[test]
fn porcelain_branch_tag_checkout_log_gc_parity() {
    let (m_dir, g_dir) = twin_dirs();
    let m = m_dir.path();
    let g = g_dir.path();

    mini(m, &["init", "-b", "main"]);
    git(g, &["init", "-b", "main"]);

    // Unborn gc succeeds cleanly.
    mini(m, &["gc"]);

    for d in [m, g] {
        fs::create_dir_all(d.join("sub")).expect("mkdir");
        fs::write(d.join("f.txt"), "one\n").expect("w");
        fs::write(d.join("sub/s.txt"), "s1\n").expect("w");
    }
    mini(m, &["add", "."]);
    git(g, &["add", "."]);
    mini(m, &["commit", "-m", "c1"]);
    git(g, &["commit", "-m", "c1"]);

    for d in [m, g] {
        fs::write(d.join("f.txt"), "two\n").expect("w");
    }
    mini(m, &["add", "f.txt"]);
    git(g, &["add", "f.txt"]);
    mini(m, &["commit", "-m", "c2"]);
    git(g, &["commit", "-m", "c2"]);

    // branch rejects HEAD and >2 positional args.
    assert!(!mini_out(m, &["branch", "HEAD"], None).status.success());
    assert!(!mini_out(m, &["branch", "x", "HEAD", "extra"], None)
        .status
        .success());

    // branch -d b1 b2 and -D b3 b4 delete all listed branches.
    for b in ["b1", "b2"] {
        mini(m, &["branch", b]);
        git(g, &["branch", b]);
    }
    assert_eq!(
        mini(m, &["branch", "-d", "b1", "b2"]),
        git(g, &["branch", "-d", "b1", "b2"])
    );
    assert_eq!(mini(m, &["branch"]), git(g, &["branch"]));
    assert!(!mini_out(m, &["branch", "-d", "main"], None)
        .status
        .success());

    // Unmerged branch refuses -d, succeeds with -D.
    mini(m, &["checkout", "-b", "unmerged", "HEAD~1"]);
    git(g, &["checkout", "-b", "unmerged", "HEAD~1"]);
    for d in [m, g] {
        fs::write(d.join("u.txt"), "u\n").expect("w");
    }
    mini(m, &["add", "u.txt"]);
    git(g, &["add", "u.txt"]);
    mini(m, &["commit", "-m", "unmerged"]);
    git(g, &["commit", "-m", "unmerged"]);
    mini(m, &["branch", "unmerged2"]);
    git(g, &["branch", "unmerged2"]);
    mini(m, &["checkout", "main"]);
    git(g, &["checkout", "main"]);
    assert!(!mini_out(m, &["branch", "-d", "unmerged"], None)
        .status
        .success());
    mini(m, &["branch", "-D", "unmerged", "unmerged2"]);
    git(g, &["branch", "-D", "unmerged", "unmerged2"]);
    assert_eq!(mini(m, &["branch"]), git(g, &["branch"]));

    // tag rejects -a/-m without tag name and -a without -m.
    assert!(!mini_out(m, &["tag", "-a", "-m", "msg"], None)
        .status
        .success());
    assert!(!mini_out(m, &["tag", "-m", "msg"], None).status.success());
    assert!(!mini_out(m, &["tag", "-a", "v0"], None).status.success());
    mini(m, &["tag", "lw", "HEAD~1"]);
    git(g, &["tag", "lw", "HEAD~1"]);
    mini(m, &["tag", "-a", "-m", "rel 1", "v1"]);
    git(g, &["tag", "-a", "-m", "rel 1", "v1"]);
    assert_eq!(mini(m, &["tag"]), git(g, &["tag"]));
    assert_eq!(
        mini(m, &["cat-file", "-p", "v1"]),
        git(g, &["cat-file", "-p", "v1"])
    );

    // checkout HEAD on branch `main` MUST keep HEAD symbolic.
    mini(m, &["checkout", "HEAD"]);
    git(g, &["checkout", "HEAD"]);
    assert_eq!(
        fs::read_to_string(m.join(".git/HEAD")).expect("m HEAD"),
        fs::read_to_string(g.join(".git/HEAD")).expect("g HEAD")
    );
    assert_eq!(
        fs::read_to_string(m.join(".git/HEAD"))
            .expect("m HEAD")
            .trim(),
        "ref: refs/heads/main"
    );

    // Detached HEAD via commit matches git branch byte-for-byte.
    mini(m, &["checkout", "HEAD~1"]);
    git(g, &["checkout", "HEAD~1"]);
    assert_eq!(mini(m, &["branch"]), git(g, &["branch"]));
    mini(m, &["checkout", "main"]);
    git(g, &["checkout", "main"]);

    // Detached HEAD via tag detaches to exact same OID and lists short7 (no reflog).
    mini(m, &["checkout", "lw"]);
    git(g, &["checkout", "lw"]);
    let m_head = fs::read_to_string(m.join(".git/HEAD")).expect("m HEAD");
    let g_head = fs::read_to_string(g.join(".git/HEAD")).expect("g HEAD");
    assert_eq!(m_head, g_head);
    assert_eq!(
        mini(m, &["branch"]),
        format!("* (HEAD detached at {})\n  main\n", &m_head.trim()[..7])
    );
    mini(m, &["checkout", "main"]);
    git(g, &["checkout", "main"]);

    // Invalid checkout targets fail.
    let blob_oid = mini(m, &["hash-object", "f.txt"]).trim().to_string();
    assert!(!mini_out(m, &["checkout", &blob_oid], None).status.success());
    assert!(!mini_out(m, &["checkout", "does-not-exist"], None)
        .status
        .success());

    // log flags from root and subdir.
    assert_eq!(mini(m, &["log", "-n", "0"]), git(g, &["log", "-n", "0"]));
    assert_eq!(
        mini(m, &["log", "-n", "1", "--oneline"]),
        git(g, &["log", "-n", "1", "--oneline"])
    );
    assert_eq!(
        mini(&m.join("sub"), &["log", "--oneline"]),
        git(&g.join("sub"), &["log", "--oneline"])
    );
    assert_eq!(
        mini(m, &["log", "--oneline", "v1"]),
        git(g, &["log", "--oneline", "v1"])
    );
    let graph = mini(m, &["log", "--oneline", "--graph"]);
    assert!(
        graph.contains("* ") && graph.lines().count() == 2,
        "{graph}"
    );

    // gc, double gc with --aggressive-delta --prune-refs, final fsck/status/log parity.
    mini(m, &["gc"]);
    mini(m, &["gc", "--aggressive-delta", "--prune-refs"]);
    assert_fsck_clean(m);
    assert_eq!(git(m, &["status", "--porcelain"]), "");
    assert_eq!(
        git(m, &["log", "--all", "--oneline"]),
        git(g, &["log", "--all", "--oneline"])
    );
}
