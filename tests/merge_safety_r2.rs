use assert_cmd::Command as MiniGitCmd;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;
use walkdir::WalkDir;

const GIT_ENV: &[(&str, &str)] = &[
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_AUTHOR_NAME", "R2 User"),
    ("GIT_AUTHOR_EMAIL", "r2@example.com"),
    ("GIT_COMMITTER_NAME", "R2 User"),
    ("GIT_COMMITTER_EMAIL", "r2@example.com"),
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

fn git_out(dir: &Path, ts: &str, args: &[&str]) -> Output {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).args(args);
    for (k, v) in GIT_ENV {
        cmd.env(k, v);
    }
    cmd.env("GIT_AUTHOR_DATE", ts).env("GIT_COMMITTER_DATE", ts);
    cmd.output().expect("run git")
}

fn git(dir: &Path, ts: &str, args: &[&str]) -> String {
    let out = git_out(dir, ts, args);
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn assert_fsck_clean(dir: &Path) {
    let fsck = git_out(dir, "1700000099 +0000", &["fsck", "--full", "--strict"]);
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

fn assert_no_lockfiles(dir: &Path) {
    let git_dir = dir.join(".git");
    if !git_dir.is_dir() {
        return;
    }
    for entry in WalkDir::new(&git_dir).follow_links(false) {
        let entry = entry.expect("walk .git");
        let name = entry.file_name().to_string_lossy();
        assert!(
            !name.ends_with(".lock"),
            "leaked lockfile found: {}",
            entry.path().display()
        );
    }
}

fn write_file(dir: &Path, rel: &str, content: &[u8], exec: bool) {
    let full = dir.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }
    fs::write(&full, content).expect("write");
    if exec {
        let mut perms = fs::metadata(&full).expect("meta").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&full, perms).expect("chmod");
    }
}

fn twin_merge_case<F1, F2>(
    label: &str,
    base_files: &[(&str, &[u8], Option<bool>)], // None => symlink
    ours_ops: F1,
    theirs_ops: F2,
    expect_match_status: bool,
) -> (TempDir, TempDir, Output, Output)
where
    F1: Fn(&Path),
    F2: Fn(&Path),
{
    let m_dir = TempDir::new().expect("m");
    let g_dir = TempDir::new().expect("g");
    let m = m_dir.path();
    let g = g_dir.path();

    mini(m, "1700000001 +0000", &["init", "-b", "main"]);
    git(g, "1700000001 +0000", &["init", "-b", "main"]);
    for d in [m, g] {
        for (rel, bytes, kind) in base_files {
            match kind {
                None => {
                    let full = d.join(rel);
                    if let Some(parent) = full.parent() {
                        fs::create_dir_all(parent).expect("mkdir");
                    }
                    let target = std::str::from_utf8(bytes).expect("utf8 target");
                    std::os::unix::fs::symlink(target, full).expect("symlink");
                }
                Some(exec) => write_file(d, rel, bytes, *exec),
            }
        }
    }
    mini(m, "1700000001 +0000", &["add", "."]);
    git(g, "1700000001 +0000", &["add", "."]);
    mini(m, "1700000001 +0000", &["commit", "-m", "base"]);
    git(g, "1700000001 +0000", &["commit", "-m", "base"]);

    mini(m, "1700000002 +0000", &["checkout", "-b", "side"]);
    git(g, "1700000002 +0000", &["checkout", "-b", "side"]);
    for d in [m, g] {
        theirs_ops(d);
    }
    mini(m, "1700000002 +0000", &["add", "."]);
    git(g, "1700000002 +0000", &["add", "."]);
    mini(m, "1700000002 +0000", &["commit", "-m", "theirs"]);
    git(g, "1700000002 +0000", &["commit", "-m", "theirs"]);

    mini(m, "1700000003 +0000", &["checkout", "main"]);
    git(g, "1700000003 +0000", &["checkout", "main"]);
    for d in [m, g] {
        ours_ops(d);
    }
    mini(m, "1700000003 +0000", &["add", "."]);
    git(g, "1700000003 +0000", &["add", "."]);
    mini(m, "1700000003 +0000", &["commit", "-m", "ours"]);
    git(g, "1700000003 +0000", &["commit", "-m", "ours"]);

    let rm = mini_out(m, "1700000004 +0000", &["merge", "side"]);
    let rg = git_out(g, "1700000004 +0000", &["merge", "side"]);
    assert_eq!(
        rm.status.success(),
        rg.status.success(),
        "{label}: exit mismatch mini={} git={}",
        rm.status,
        rg.status
    );
    assert_no_lockfiles(m);
    if expect_match_status {
        assert_eq!(
            git(m, "1700000004 +0000", &["status", "--porcelain"]),
            git(g, "1700000004 +0000", &["status", "--porcelain"]),
            "{label}: status mismatch"
        );
        assert_eq!(
            git(m, "1700000004 +0000", &["ls-files", "-u"]),
            git(g, "1700000004 +0000", &["ls-files", "-u"]),
            "{label}: unmerged stage mismatch"
        );
    }
    (m_dir, g_dir, rm, rg)
}

#[test]
fn merge_dag_and_conflict_matrix_against_git() {
    // 1. Unborn, unrelated histories, up-to-date, fast-forward, detached FF/3-way, octopus.
    let dag = TempDir::new().expect("dag");
    let d = dag.path();
    mini(d, "1700000001 +0000", &["init", "-b", "main"]);
    assert!(!mini_out(d, "1700000001 +0000", &["merge", "main"])
        .status
        .success());
    assert_no_lockfiles(d);

    write_file(d, "a.txt", b"a\n", false);
    mini(d, "1700000001 +0000", &["add", "."]);
    mini(d, "1700000001 +0000", &["commit", "-m", "c1"]);
    let t1 = mini(d, "1700000001 +0000", &["write-tree"])
        .trim()
        .to_string();
    let orphan = mini(d, "1700000002 +0000", &["commit-tree", &t1, "-m", "orphan"])
        .trim()
        .to_string();
    mini(d, "1700000002 +0000", &["branch", "orphan", &orphan]);
    assert!(!mini_out(d, "1700000002 +0000", &["merge", "orphan"])
        .status
        .success());
    assert_no_lockfiles(d);

    let up_to_date = mini(d, "1700000002 +0000", &["merge", "main"]);
    assert!(up_to_date.contains("Already up to date"), "{up_to_date}");

    // Detached FF + 3-way merge + octopus 3-parent commit.
    mini(d, "1700000003 +0000", &["checkout", "-b", "f1"]);
    write_file(d, "f1.txt", b"f1\n", false);
    mini(d, "1700000003 +0000", &["add", "f1.txt"]);
    mini(d, "1700000003 +0000", &["commit", "-m", "f1"]);

    mini(d, "1700000004 +0000", &["checkout", "-b", "f2", "main"]);
    write_file(d, "f2.txt", b"f2\n", false);
    mini(d, "1700000004 +0000", &["add", "f2.txt"]);
    mini(d, "1700000004 +0000", &["commit", "-m", "f2"]);

    mini(d, "1700000005 +0000", &["checkout", "-b", "f3", "main"]);
    write_file(d, "f3.txt", b"f3\n", false);
    mini(d, "1700000005 +0000", &["add", "f3.txt"]);
    mini(d, "1700000005 +0000", &["commit", "-m", "f3"]);

    mini(d, "1700000005 +0000", &["checkout", "main~0"]);
    let ff = mini(d, "1700000005 +0000", &["merge", "f1"]);
    assert!(ff.contains("Fast-forward"), "{ff}");
    let m3 = mini(d, "1700000006 +0000", &["merge", "f2"]);
    assert!(m3.contains("Merge made"), "{m3}");
    assert_fsck_clean(d);

    let p1 = git(d, "1700000006 +0000", &["rev-parse", "f1"])
        .trim()
        .to_string();
    let p2 = git(d, "1700000006 +0000", &["rev-parse", "f2"])
        .trim()
        .to_string();
    let p3 = git(d, "1700000006 +0000", &["rev-parse", "f3"])
        .trim()
        .to_string();
    let t_oct = mini(d, "1700000007 +0000", &["write-tree"])
        .trim()
        .to_string();
    let oct = mini(
        d,
        "1700000007 +0000",
        &[
            "commit-tree",
            &t_oct,
            "-p",
            &p1,
            "-p",
            &p2,
            "-p",
            &p3,
            "-m",
            "octopus",
        ],
    )
    .trim()
    .to_string();
    mini(d, "1700000007 +0000", &["branch", "oct", &oct]);
    mini(d, "1700000007 +0000", &["checkout", "oct"]);
    mini(d, "1700000007 +0000", &["branch", "-d", "f1", "f2", "f3"]);
    assert_fsck_clean(d);

    // 2. Twin conflict & clean merge matrix against real git.
    // Clean 3-way: EOF no-newline merge, both-delete, mode+content merge, dir->file, file->dir, symlink update.
    twin_merge_case(
        "EOF no-newline clean",
        &[("f.txt", b"line1\nline2\nline3\nline4", Some(false))],
        |d| write_file(d, "f.txt", b"LINE1\nline2\nline3\nline4", false),
        |d| write_file(d, "f.txt", b"line1\nline2\nline3\nline4\nline5", false),
        true,
    );
    twin_merge_case(
        "both delete clean",
        &[
            ("keep.txt", b"k\n", Some(false)),
            ("del.txt", b"d\n", Some(false)),
        ],
        |d| {
            fs::remove_file(d.join("del.txt")).expect("rm");
            write_file(d, "o.txt", b"o\n", false);
        },
        |d| {
            fs::remove_file(d.join("del.txt")).expect("rm");
            write_file(d, "t.txt", b"t\n", false);
        },
        true,
    );
    twin_merge_case(
        "non-overlapping content + exec mode",
        &[("f.txt", b"1\n2\n3\n4\n5\n", Some(false))],
        |d| write_file(d, "f.txt", b"1\n2\n3\n4\nBOT\n", false),
        |d| write_file(d, "f.txt", b"TOP\n2\n3\n4\n5\n", true),
        true,
    );
    twin_merge_case(
        "identical add/add clean",
        &[("base.txt", b"b\n", Some(false))],
        |d| write_file(d, "same.txt", b"same\n", false),
        |d| write_file(d, "same.txt", b"same\n", false),
        true,
    );
    twin_merge_case(
        "clean dir->file",
        &[
            ("sub/child.txt", b"c\n", Some(false)),
            ("other.txt", b"o\n", Some(false)),
        ],
        |d| write_file(d, "other.txt", b"o2\n", false),
        |d| {
            fs::remove_dir_all(d.join("sub")).expect("rm dir");
            write_file(d, "sub", b"file\n", false);
        },
        true,
    );
    twin_merge_case(
        "clean file->dir",
        &[
            ("sub", b"file\n", Some(false)),
            ("other.txt", b"o\n", Some(false)),
        ],
        |d| write_file(d, "other.txt", b"o2\n", false),
        |d| {
            fs::remove_file(d.join("sub")).expect("rm file");
            write_file(d, "sub/child.txt", b"c\n", false);
        },
        true,
    );
    twin_merge_case(
        "clean symlink update",
        &[("lnk", b"t1", None), ("other.txt", b"o\n", Some(false))],
        |d| write_file(d, "other.txt", b"o2\n", false),
        |d| {
            fs::remove_file(d.join("lnk")).expect("rm sym");
            std::os::unix::fs::symlink("t2", d.join("lnk")).expect("sym");
        },
        true,
    );

    // Conflicts: adjacent lines, same-offset pure insertions, missing trailing newline, add/add mode mismatch, binary.
    twin_merge_case(
        "adjacent-line edits",
        &[("f.txt", b"l1\nl2\nl3\nl4\n", Some(false))],
        |d| write_file(d, "f.txt", b"L1\nl2\nl3\nl4\n", false),
        |d| write_file(d, "f.txt", b"l1\nL2\nl3\nl4\n", false),
        true,
    );
    twin_merge_case(
        "same-offset pure insertions",
        &[("f.txt", b"l1\nl2\n", Some(false))],
        |d| write_file(d, "f.txt", b"l1\nOURS\nl2\n", false),
        |d| write_file(d, "f.txt", b"l1\nTHEIRS\nl2\n", false),
        true,
    );
    twin_merge_case(
        "missing trailing newline conflict",
        &[("f.txt", b"a\nb", Some(false))],
        |d| write_file(d, "f.txt", b"a\nours", false),
        |d| write_file(d, "f.txt", b"a\ntheirs", false),
        true,
    );
    twin_merge_case(
        "add/add mode mismatch",
        &[("base.txt", b"b\n", Some(false))],
        |d| write_file(d, "new.sh", b"echo hi\n", false),
        |d| write_file(d, "new.sh", b"echo hi\n", true),
        true,
    );
    twin_merge_case(
        "binary conflict",
        &[("bin.dat", b"\x00base", Some(false))],
        |d| write_file(d, "bin.dat", b"\x00ours", false),
        |d| write_file(d, "bin.dat", b"\x00theirs", false),
        true,
    );

    // Symlink vs regular file and symlink vs symlink (both record stage 1/2/3 conflict, preserve ours symlink).
    let (sym_m, _, _, _) = twin_merge_case(
        "ours symlink vs theirs regular",
        &[("x", b"base\n", Some(false))],
        |d| {
            fs::remove_file(d.join("x")).expect("rm");
            std::os::unix::fs::symlink("ours-t", d.join("x")).expect("sym");
        },
        |d| write_file(d, "x", b"theirs\n", false),
        false,
    );
    assert!(fs::symlink_metadata(sym_m.path().join("x"))
        .expect("meta")
        .file_type()
        .is_symlink());
    assert!(git(sym_m.path(), "1700000004 +0000", &["status", "--porcelain"]).contains("UU x"));

    let (ss_m, _, _, _) = twin_merge_case(
        "symlink vs symlink",
        &[("x", b"base-t", None)],
        |d| {
            fs::remove_file(d.join("x")).expect("rm");
            std::os::unix::fs::symlink("ours-t", d.join("x")).expect("sym");
        },
        |d| {
            fs::remove_file(d.join("x")).expect("rm");
            std::os::unix::fs::symlink("theirs-t", d.join("x")).expect("sym");
        },
        true,
    );
    assert!(fs::symlink_metadata(ss_m.path().join("x"))
        .expect("meta")
        .file_type()
        .is_symlink());

    // Cross-branch D/F conflict refused cleanly with zero disk mutation and zero locks.
    let (df_m, _, _, _) = twin_merge_case(
        "cross-branch D/F conflict",
        &[("base.txt", b"b\n", Some(false))],
        |d| write_file(d, "df", b"file\n", false),
        |d| write_file(d, "df/child.txt", b"child\n", false),
        false,
    );
    assert_eq!(
        git(df_m.path(), "1700000004 +0000", &["status", "--porcelain"]),
        ""
    );
    assert!(!df_m.path().join(".git/MERGE_HEAD").exists());
    assert_eq!(
        fs::read_to_string(df_m.path().join("df")).expect("df"),
        "file\n"
    );

    // 3. Modify/delete (UD + DU) resolved via `minigit rm`, plus UU resolved via `minigit add` + `commit`.
    let (md_m, md_g, _, _) = twin_merge_case(
        "modify/delete both directions + UU",
        &[
            ("a.txt", b"base-a\n", Some(false)),
            ("b.txt", b"base-b\n", Some(false)),
            ("c.txt", b"base-c\n", Some(false)),
        ],
        |d| {
            write_file(d, "a.txt", b"ours-a\n", false);
            fs::remove_file(d.join("b.txt")).expect("rm b");
            write_file(d, "c.txt", b"ours-c\n", false);
        },
        |d| {
            fs::remove_file(d.join("a.txt")).expect("rm a");
            write_file(d, "b.txt", b"theirs-b\n", false);
            write_file(d, "c.txt", b"theirs-c\n", false);
        },
        true,
    );
    let m_path = md_m.path();
    let g_path = md_g.path();
    assert!(m_path.join(".git/MERGE_HEAD").exists());
    assert!(m_path.join(".git/MERGE_MSG").exists());

    // Resolving UD and DU via `minigit rm` (without --cached) MUST succeed and match `git rm`!
    mini(m_path, "1700000005 +0000", &["rm", "a.txt", "b.txt"]);
    git(g_path, "1700000005 +0000", &["rm", "a.txt", "b.txt"]);
    assert!(!m_path.join("a.txt").exists());
    assert!(!m_path.join("b.txt").exists());
    assert_eq!(
        git(m_path, "1700000005 +0000", &["status", "--porcelain"]),
        git(g_path, "1700000005 +0000", &["status", "--porcelain"])
    );

    // Resolve UU via `minigit add` then finalize with `minigit commit` (no -m).
    write_file(m_path, "c.txt", b"resolved-c\n", false);
    write_file(g_path, "c.txt", b"resolved-c\n", false);
    mini(m_path, "1700000005 +0000", &["add", "c.txt"]);
    git(g_path, "1700000005 +0000", &["add", "c.txt"]);
    let theirs_oid = git(m_path, "1700000005 +0000", &["rev-parse", "side"])
        .trim()
        .to_string();
    mini(m_path, "1700000005 +0000", &["commit"]);
    assert!(!m_path.join(".git/MERGE_HEAD").exists());
    assert!(!m_path.join(".git/MERGE_MSG").exists());
    assert_eq!(
        git(m_path, "1700000005 +0000", &["rev-parse", "HEAD^2"]).trim(),
        theirs_oid
    );
    assert_eq!(
        git(m_path, "1700000005 +0000", &["status", "--porcelain"]),
        ""
    );
    assert_fsck_clean(m_path);
    assert_no_lockfiles(m_path);
}

#[test]
fn dirty_tree_untracked_empty_dir_and_ignored_guards() {
    // 1. Checkout guards: dirty, staged, untracked file, untracked non-empty dir,
    //    sub/untracked_empty inside dir->file switch, standalone empty dir at target file, ignored file.
    let dir = TempDir::new().expect("tempdir");
    let d = dir.path();
    mini(d, "1700000001 +0000", &["init", "-b", "main"]);
    write_file(d, ".gitignore", b"*.log\n", false);
    write_file(d, "sub/tracked.txt", b"tracked\n", false);
    write_file(d, "keep.txt", b"keep\n", false);
    mini(d, "1700000001 +0000", &["add", "."]);
    mini(d, "1700000001 +0000", &["commit", "-m", "c1"]);

    mini(d, "1700000002 +0000", &["checkout", "-b", "target"]);
    mini(d, "1700000002 +0000", &["rm", "sub/tracked.txt"]);
    write_file(d, "sub", b"now file\n", false);
    write_file(d, "added.txt", b"added\n", false);
    write_file(d, ".gitignore", b"# none\n", false);
    write_file(d, "secret.log", b"tracked-log\n", false);
    mini(d, "1700000002 +0000", &["add", "."]);
    mini(d, "1700000002 +0000", &["commit", "-m", "c2"]);
    mini(d, "1700000002 +0000", &["checkout", "main"]);

    // 1a. Dirty unstaged file blocks checkout.
    write_file(d, "keep.txt", b"dirty\n", false);
    assert!(!mini_out(d, "1700000003 +0000", &["checkout", "target"])
        .status
        .success());
    assert!(d.join("sub/tracked.txt").exists());
    assert_no_lockfiles(d);
    write_file(d, "keep.txt", b"keep\n", false);

    // 1b. Staged change blocks checkout.
    write_file(d, "staged.txt", b"s\n", false);
    mini(d, "1700000003 +0000", &["add", "staged.txt"]);
    assert!(!mini_out(d, "1700000003 +0000", &["checkout", "target"])
        .status
        .success());
    assert!(d.join("sub/tracked.txt").exists());
    assert_no_lockfiles(d);
    mini(d, "1700000003 +0000", &["rm", "--cached", "staged.txt"]);
    fs::remove_file(d.join("staged.txt")).expect("rm");

    // 1c. Untracked file blocks checkout.
    write_file(d, "added.txt", b"untracked\n", false);
    assert!(!mini_out(d, "1700000003 +0000", &["checkout", "target"])
        .status
        .success());
    assert!(d.join("sub/tracked.txt").exists());
    assert_eq!(
        fs::read_to_string(d.join("added.txt")).expect("r"),
        "untracked\n"
    );
    assert_no_lockfiles(d);
    fs::remove_file(d.join("added.txt")).expect("rm");

    // 1d. Untracked empty subdir inside tracked dir being replaced by file MUST abort BEFORE deleting sub/tracked.txt!
    fs::create_dir_all(d.join("sub/untracked_empty")).expect("mkdir");
    assert!(!mini_out(d, "1700000003 +0000", &["checkout", "target"])
        .status
        .success());
    assert!(
        d.join("sub/tracked.txt").exists(),
        "checkout deleted tracked file before aborting on sub/untracked_empty"
    );
    assert!(d.join("sub/untracked_empty").is_dir());
    assert_eq!(git(d, "1700000003 +0000", &["status", "--porcelain"]), "");
    assert_no_lockfiles(d);
    fs::remove_dir(d.join("sub/untracked_empty")).expect("rmdir");

    // 1e. Standalone untracked empty dir at `added.txt/` MUST abort BEFORE deleting sub/tracked.txt!
    fs::create_dir_all(d.join("added.txt")).expect("mkdir");
    assert!(!mini_out(d, "1700000003 +0000", &["checkout", "target"])
        .status
        .success());
    assert!(
        d.join("sub/tracked.txt").exists(),
        "checkout deleted tracked file before aborting on empty dir added.txt/"
    );
    assert!(d.join("added.txt").is_dir());
    assert_eq!(git(d, "1700000003 +0000", &["status", "--porcelain"]), "");
    assert_no_lockfiles(d);
    fs::remove_dir(d.join("added.txt")).expect("rmdir");

    // 1f. Ignored file blocks checkout and merge without clobbering.
    write_file(d, "secret.log", b"local-ignored\n", false);
    assert!(!mini_out(d, "1700000003 +0000", &["checkout", "target"])
        .status
        .success());
    assert!(!mini_out(d, "1700000003 +0000", &["merge", "target"])
        .status
        .success());
    assert_eq!(
        fs::read_to_string(d.join("secret.log")).expect("r"),
        "local-ignored\n"
    );
    assert!(d.join("sub/tracked.txt").exists());
    assert_no_lockfiles(d);
    fs::remove_file(d.join("secret.log")).expect("rm");

    // 2. 3-way merge guard: standalone empty dir at incoming file MUST abort BEFORE deleting `del_by_theirs.txt`.
    let mdir = TempDir::new().expect("mdir");
    let md = mdir.path();
    mini(md, "1700000001 +0000", &["init", "-b", "main"]);
    write_file(md, "base.txt", b"b\n", false);
    write_file(md, "del_by_theirs.txt", b"keep-until-safe\n", false);
    mini(md, "1700000001 +0000", &["add", "."]);
    mini(md, "1700000001 +0000", &["commit", "-m", "base"]);

    mini(md, "1700000002 +0000", &["checkout", "-b", "side"]);
    mini(md, "1700000002 +0000", &["rm", "del_by_theirs.txt"]);
    write_file(md, "incoming", b"theirs\n", false);
    mini(md, "1700000002 +0000", &["add", "."]);
    mini(md, "1700000002 +0000", &["commit", "-m", "side"]);

    mini(md, "1700000003 +0000", &["checkout", "main"]);
    write_file(md, "ours.txt", b"ours\n", false);
    mini(md, "1700000003 +0000", &["add", "."]);
    mini(md, "1700000003 +0000", &["commit", "-m", "ours"]);

    fs::create_dir_all(md.join("incoming")).expect("mkdir");
    assert!(!mini_out(md, "1700000004 +0000", &["merge", "side"])
        .status
        .success());
    assert!(
        md.join("del_by_theirs.txt").exists(),
        "3-way merge deleted del_by_theirs.txt before aborting on empty dir incoming/"
    );
    assert!(md.join("incoming").is_dir());
    assert_eq!(git(md, "1700000004 +0000", &["status", "--porcelain"]), "");
    assert_no_lockfiles(md);
    fs::remove_dir(md.join("incoming")).expect("rmdir");

    // 3. Checkout after resolving a merge conflict back to HEAD clears MERGE_HEAD and MERGE_MSG.
    let cdir = TempDir::new().expect("cdir");
    let cd = cdir.path();
    mini(cd, "1700000001 +0000", &["init", "-b", "main"]);
    write_file(cd, "x.txt", b"base\n", false);
    mini(cd, "1700000001 +0000", &["add", "."]);
    mini(cd, "1700000001 +0000", &["commit", "-m", "base"]);
    mini(cd, "1700000002 +0000", &["checkout", "-b", "side"]);
    write_file(cd, "x.txt", b"theirs\n", false);
    mini(cd, "1700000002 +0000", &["add", "."]);
    mini(cd, "1700000002 +0000", &["commit", "-m", "side"]);
    mini(cd, "1700000003 +0000", &["checkout", "main"]);
    write_file(cd, "x.txt", b"ours\n", false);
    mini(cd, "1700000003 +0000", &["add", "."]);
    mini(cd, "1700000003 +0000", &["commit", "-m", "ours"]);
    assert!(!mini_out(cd, "1700000004 +0000", &["merge", "side"])
        .status
        .success());
    assert!(cd.join(".git/MERGE_HEAD").exists());
    write_file(cd, "x.txt", b"ours\n", false);
    mini(cd, "1700000004 +0000", &["add", "x.txt"]);
    mini(cd, "1700000005 +0000", &["checkout", "side"]);
    assert!(
        !cd.join(".git/MERGE_HEAD").exists(),
        "stale MERGE_HEAD remained after checkout"
    );
    assert!(
        !cd.join(".git/MERGE_MSG").exists(),
        "stale MERGE_MSG remained after checkout"
    );
    assert_no_lockfiles(cd);
}

#[test]
fn lockfile_contention_zero_partial_writes_and_no_leaks() {
    let dir = TempDir::new().expect("tempdir");
    let d = dir.path();
    mini(d, "1700000001 +0000", &["init", "-b", "main"]);
    write_file(d, "base.txt", b"base\n", false);
    mini(d, "1700000001 +0000", &["add", "."]);
    mini(d, "1700000001 +0000", &["commit", "-m", "base"]);

    mini(d, "1700000002 +0000", &["checkout", "-b", "side"]);
    write_file(d, "side.txt", b"side\n", false);
    mini(d, "1700000002 +0000", &["add", "."]);
    mini(d, "1700000002 +0000", &["commit", "-m", "side"]);

    mini(d, "1700000003 +0000", &["checkout", "main"]);

    // 1. Pre-planted `.git/index.lock` blocks add, rm, checkout, and FF merge with zero mutation.
    let idx_lock = d.join(".git/index.lock");
    fs::write(&idx_lock, b"busy").expect("lock");
    write_file(d, "new.txt", b"n\n", false);
    assert!(!mini_out(d, "1700000003 +0000", &["add", "new.txt"])
        .status
        .success());
    assert!(!mini_out(d, "1700000003 +0000", &["rm", "base.txt"])
        .status
        .success());
    assert!(!mini_out(d, "1700000003 +0000", &["checkout", "side"])
        .status
        .success());
    assert!(!mini_out(d, "1700000003 +0000", &["merge", "side"])
        .status
        .success());
    assert!(idx_lock.exists());
    assert!(d.join("base.txt").exists());
    assert!(!d.join("side.txt").exists());
    fs::remove_file(d.join("new.txt")).expect("rm");
    fs::remove_file(&idx_lock).expect("rm lock");

    // 2. Pre-planted `.git/HEAD.lock` blocks checkout with ZERO disk/index mutation.
    let head_lock = d.join(".git/HEAD.lock");
    fs::write(&head_lock, b"busy").expect("lock");
    assert!(!mini_out(d, "1700000003 +0000", &["checkout", "side"])
        .status
        .success());
    assert!(
        !d.join("side.txt").exists(),
        "checkout wrote side.txt despite HEAD.lock contention"
    );
    assert_eq!(git(d, "1700000003 +0000", &["status", "--porcelain"]), "");
    assert!(head_lock.exists());
    fs::remove_file(&head_lock).expect("rm lock");

    // 3. Pre-planted `.git/refs/heads/newb.lock` blocks `checkout -b newb side` with zero mutation.
    let newb_lock = d.join(".git/refs/heads/newb.lock");
    fs::write(&newb_lock, b"busy").expect("lock");
    assert!(
        !mini_out(d, "1700000003 +0000", &["checkout", "-b", "newb", "side"])
            .status
            .success()
    );
    assert!(!d.join("side.txt").exists());
    assert_eq!(git(d, "1700000003 +0000", &["status", "--porcelain"]), "");
    fs::remove_file(&newb_lock).expect("rm lock");

    // 4. Branch/directory hierarchy conflict (`refs/heads/feat/sub` exists -> `checkout -b feat side`).
    mini(d, "1700000003 +0000", &["branch", "feat/sub"]);
    assert!(
        !mini_out(d, "1700000003 +0000", &["checkout", "-b", "feat", "side"])
            .status
            .success()
    );
    assert!(
        !d.join("side.txt").exists(),
        "checkout wrote side.txt despite refs/heads/feat directory conflict"
    );
    assert_eq!(git(d, "1700000003 +0000", &["status", "--porcelain"]), "");
    assert_no_lockfiles(d);

    // 5. Pre-planted `.git/refs/heads/main.lock` blocks FF merge with ZERO disk/index mutation.
    let main_lock = d.join(".git/refs/heads/main.lock");
    fs::write(&main_lock, b"busy").expect("lock");
    assert!(!mini_out(d, "1700000004 +0000", &["merge", "side"])
        .status
        .success());
    assert!(
        !d.join("side.txt").exists(),
        "FF merge wrote side.txt despite main.lock contention"
    );
    assert_eq!(git(d, "1700000004 +0000", &["status", "--porcelain"]), "");
    fs::remove_file(&main_lock).expect("rm lock");

    // 6. Diverge `main`, then pre-plant `.git/refs/heads/main.lock` and `.git/index.lock` for 3-way merge.
    write_file(d, "main.txt", b"main\n", false);
    mini(d, "1700000004 +0000", &["add", "."]);
    mini(d, "1700000004 +0000", &["commit", "-m", "main"]);

    fs::write(&idx_lock, b"busy").expect("lock");
    assert!(!mini_out(d, "1700000005 +0000", &["merge", "side"])
        .status
        .success());
    assert!(!d.join("side.txt").exists());
    fs::remove_file(&idx_lock).expect("rm lock");

    fs::write(&main_lock, b"busy").expect("lock");
    assert!(!mini_out(d, "1700000005 +0000", &["merge", "side"])
        .status
        .success());
    assert!(
        !d.join("side.txt").exists(),
        "3-way merge wrote side.txt despite main.lock contention"
    );
    assert_eq!(git(d, "1700000005 +0000", &["status", "--porcelain"]), "");
    fs::remove_file(&main_lock).expect("rm lock");
    assert_no_lockfiles(d);
    assert_fsck_clean(d);
}
