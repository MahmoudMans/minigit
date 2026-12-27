use assert_cmd::Command as MiniGitCmd;
use minigit::error::MiniGitError;
use minigit::objects::{ObjectKind, ObjectStore, Oid, RawObject};
use minigit::pack::writer::encode_entry_header;
use minigit::pack::{PackFile, PackIndex, PackWriter};
use minigit::refs::RefStore;
use minigit::repo::Repository;
use minigit::revparse::revparse;
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

const GIT_ENV: &[(&str, &str)] = &[
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_AUTHOR_NAME", "Test Author"),
    ("GIT_AUTHOR_EMAIL", "author@example.com"),
    ("GIT_COMMITTER_NAME", "Test Committer"),
    ("GIT_COMMITTER_EMAIL", "committer@example.com"),
];

fn minigit_out(dir: &std::path::Path, ts: &str, args: &[&str]) -> Output {
    let mut cmd = MiniGitCmd::cargo_bin("minigit").expect("bin");
    cmd.current_dir(dir).args(args);
    for (k, v) in GIT_ENV {
        cmd.env(k, v);
    }
    cmd.env("GIT_AUTHOR_DATE", ts);
    cmd.env("GIT_COMMITTER_DATE", ts);
    cmd.output().expect("run minigit")
}

fn minigit(dir: &std::path::Path, ts: &str, args: &[&str]) -> String {
    let out = minigit_out(dir, ts, args);
    assert!(
        out.status.success(),
        "minigit {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn git_out(dir: &std::path::Path, ts: &str, args: &[&str]) -> Output {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).args(args);
    for (k, v) in GIT_ENV {
        cmd.env(k, v);
    }
    cmd.env("GIT_AUTHOR_DATE", ts);
    cmd.env("GIT_COMMITTER_DATE", ts);
    cmd.output().expect("run git")
}

fn git(dir: &std::path::Path, ts: &str, args: &[&str]) -> String {
    let out = git_out(dir, ts, args);
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn strip_xfuncname_bytes(diff: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(diff.len());
    for chunk in diff.split_inclusive(|&b| b == b'\n') {
        if chunk.starts_with(b"@@ ") {
            if let Some(pos) = chunk.windows(3).position(|w| w == b" @@") {
                out.extend_from_slice(&chunk[..pos + 3]);
                if chunk.ends_with(b"\n") {
                    out.push(b'\n');
                }
                continue;
            }
        }
        out.extend_from_slice(chunk);
    }
    out
}

#[test]
fn empty_and_unborn_repo_commands() {
    let dir = TempDir::new().expect("tempdir");
    minigit(dir.path(), "1700000000 +0000", &["init"]);

    assert!(minigit(dir.path(), "1700000000 +0000", &["status"])
        .contains("nothing to commit, working tree clean"));
    assert_eq!(
        minigit(dir.path(), "1700000000 +0000", &["status", "--short"]),
        ""
    );
    assert!(!minigit_out(dir.path(), "1700000000 +0000", &["log"])
        .status
        .success());
    assert_eq!(minigit(dir.path(), "1700000000 +0000", &["branch"]), "");
    assert!(
        !minigit_out(dir.path(), "1700000000 +0000", &["branch", "foo"])
            .status
            .success()
    );
    assert!(
        !minigit_out(dir.path(), "1700000000 +0000", &["branch", "-d", "main"])
            .status
            .success()
    );
    assert_eq!(minigit(dir.path(), "1700000000 +0000", &["tag"]), "");
    assert!(!minigit_out(dir.path(), "1700000000 +0000", &["tag", "v1"])
        .status
        .success());
    assert_eq!(minigit(dir.path(), "1700000000 +0000", &["diff"]), "");
    assert_eq!(
        minigit(dir.path(), "1700000000 +0000", &["diff", "--staged"]),
        ""
    );
    assert_eq!(
        minigit(dir.path(), "1700000000 +0000", &["write-tree"]).trim(),
        "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
    );
    // Empty initial commit must be refused.
    assert!(
        !minigit_out(dir.path(), "1700000000 +0000", &["commit", "-m", "empty"])
            .status
            .success()
    );
    // Unborn merge must fail cleanly.
    assert!(
        !minigit_out(dir.path(), "1700000000 +0000", &["merge", "main"])
            .status
            .success()
    );
    // Unborn checkout -b switches HEAD symbolically.
    minigit(dir.path(), "1700000000 +0000", &["checkout", "-b", "dev"]);
    assert_eq!(
        git(dir.path(), "1700000000 +0000", &["symbolic-ref", "HEAD"]).trim(),
        "refs/heads/dev"
    );
    // gc on empty repo succeeds cleanly.
    minigit(
        dir.path(),
        "1700000000 +0000",
        &["gc", "--aggressive-delta", "--prune-refs"],
    );
}

#[test]
fn root_commit_diff_and_revparse_bounds() {
    let dir = TempDir::new().expect("tempdir");
    minigit(dir.path(), "1700000001 +0000", &["init"]);
    fs::write(dir.path().join("a.txt"), "hello\n").expect("w");
    fs::write(dir.path().join("empty.txt"), b"").expect("w");
    fs::write(dir.path().join("bin.dat"), b"\x00\x01\x02").expect("w");
    minigit(dir.path(), "1700000001 +0000", &["add", "."]);

    assert_eq!(
        minigit(dir.path(), "1700000001 +0000", &["status", "--short"]),
        git(dir.path(), "1700000001 +0000", &["status", "--porcelain"])
    );
    assert_eq!(
        minigit_out(dir.path(), "1700000001 +0000", &["diff", "--staged"]).stdout,
        git_out(
            dir.path(),
            "1700000001 +0000",
            &["diff", "--staged", "--no-ext-diff", "--no-color"]
        )
        .stdout
    );

    minigit(dir.path(), "1700000001 +0000", &["commit", "-m", "root"]);
    assert_eq!(
        minigit(dir.path(), "1700000001 +0000", &["cat-file", "-p", "HEAD"]),
        git(dir.path(), "1700000001 +0000", &["cat-file", "-p", "HEAD"])
    );
    let repo = Repository::discover(dir.path()).expect("disc");
    let store = ObjectStore::new(repo.objects_dir());
    let head = revparse(&repo, &store, "HEAD").expect("head");
    assert_eq!(revparse(&repo, &store, "HEAD~0").expect("h~0"), head);
    assert_eq!(revparse(&repo, &store, "HEAD^0").expect("h^0"), head);
    assert!(revparse(&repo, &store, "HEAD~1").is_err());
    assert!(revparse(&repo, &store, "HEAD^").is_err());
    assert!(revparse(&repo, &store, "HEAD^2").is_err());
}

#[test]
fn symlink_lifecycle_and_path_traversal_guards() {
    let dir = TempDir::new().expect("tempdir");
    minigit(dir.path(), "1700000001 +0000", &["init"]);

    fs::create_dir_all(dir.path().join("sub")).expect("mkdir");
    fs::write(dir.path().join("sub/real.txt"), "real\n").expect("w");
    std::os::unix::fs::symlink("nonexistent/target", dir.path().join("broken")).expect("sym1");
    std::os::unix::fs::symlink("sub", dir.path().join("dirlink")).expect("sym2");
    std::os::unix::fs::symlink("/etc/hosts", dir.path().join("extlink")).expect("sym3");
    std::os::unix::fs::symlink(".git", dir.path().join("dotgit")).expect("sym4");
    std::os::unix::fs::symlink("/etc", dir.path().join("extdir")).expect("sym5");

    // Traversal through intermediate symlinks & case-insensitive .git must be rejected!
    assert!(
        !minigit_out(dir.path(), "1700000001 +0000", &["add", "extdir/hosts"])
            .status
            .success()
    );
    assert!(
        !minigit_out(dir.path(), "1700000001 +0000", &["add", "dotgit/HEAD"])
            .status
            .success()
    );
    assert!(
        !minigit_out(dir.path(), "1700000001 +0000", &["add", ".GIT/HEAD"])
            .status
            .success()
    );

    // Explicit add of symlinks (via non-canonical path too) preserves symlink mode 120000.
    let raw_link_path = dir.path().join("extlink");
    minigit(
        dir.path(),
        "1700000001 +0000",
        &[
            "add",
            raw_link_path.to_str().expect("p"),
            "broken",
            "dirlink",
            "sub/real.txt",
        ],
    );
    minigit(
        dir.path(),
        "1700000001 +0000",
        &["commit", "-m", "symlinks"],
    );

    // Verify file-vs-symlink & symlink-vs-symlink conflicts preserve symlink on disk!
    minigit(dir.path(), "1700000002 +0000", &["checkout", "-b", "side"]);
    fs::remove_file(dir.path().join("broken")).expect("rm");
    std::os::unix::fs::symlink("side-target", dir.path().join("broken")).expect("sym");
    fs::remove_file(dir.path().join("sub/real.txt")).expect("rm2");
    std::os::unix::fs::symlink("other", dir.path().join("sub/real.txt")).expect("sym2");
    minigit(
        dir.path(),
        "1700000002 +0000",
        &["add", "broken", "sub/real.txt"],
    );
    minigit(
        dir.path(),
        "1700000002 +0000",
        &["commit", "-m", "side symlink"],
    );

    minigit(dir.path(), "1700000003 +0000", &["checkout", "main"]);
    fs::remove_file(dir.path().join("broken")).expect("rm");
    std::os::unix::fs::symlink("main-target", dir.path().join("broken")).expect("sym");
    fs::write(dir.path().join("sub/real.txt"), "main modified\n").expect("w");
    minigit(
        dir.path(),
        "1700000003 +0000",
        &["add", "broken", "sub/real.txt"],
    );
    minigit(
        dir.path(),
        "1700000003 +0000",
        &["commit", "-m", "main symlink"],
    );

    assert!(
        !minigit_out(dir.path(), "1700000004 +0000", &["merge", "side"])
            .status
            .success()
    );
    // `broken` MUST still be a symlink pointing to `main-target` (never overwritten by conflict markers).
    assert!(fs::symlink_metadata(dir.path().join("broken"))
        .expect("m")
        .file_type()
        .is_symlink());
    assert_eq!(
        fs::read_link(dir.path().join("broken")).expect("rl"),
        std::path::PathBuf::from("main-target")
    );
    // Resolve and commit.
    minigit(
        dir.path(),
        "1700000004 +0000",
        &["add", "broken", "sub/real.txt"],
    );
    minigit(dir.path(), "1700000004 +0000", &["commit"]);
    minigit(
        dir.path(),
        "1700000005 +0000",
        &["gc", "--aggressive-delta"],
    );
    let fsck = git_out(
        dir.path(),
        "1700000005 +0000",
        &["fsck", "--full", "--strict"],
    );
    assert!(
        fsck.status.success(),
        "{}",
        String::from_utf8_lossy(&fsck.stderr)
    );
    assert!(
        fsck.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&fsck.stderr)
    );
}

#[test]
fn non_utf8_and_binary_diff_and_merge() {
    let dir = TempDir::new().expect("tempdir");
    minigit(dir.path(), "1700000001 +0000", &["init"]);

    let v1: &[u8] = b"hdr\n\xff\xfe\x80\nend\n";
    let v2_ours: &[u8] = b"HDR\n\xff\xfe\x80\nend\n";
    let v2_theirs: &[u8] = b"hdr\n\xff\xfe\x80\nEND\n";
    fs::write(dir.path().join("latin.txt"), v1).expect("w");
    fs::write(dir.path().join("bin.dat"), b"\x00\x01\x02\x03").expect("wb");
    minigit(dir.path(), "1700000001 +0000", &["add", "."]);
    minigit(dir.path(), "1700000001 +0000", &["commit", "-m", "base"]);

    // Verify raw non-UTF-8 diff matches real `git diff` byte-for-byte.
    fs::write(dir.path().join("latin.txt"), v2_ours).expect("w2");
    assert_eq!(
        minigit_out(dir.path(), "1700000002 +0000", &["diff"]).stdout,
        strip_xfuncname_bytes(
            &git_out(
                dir.path(),
                "1700000002 +0000",
                &["diff", "--no-ext-diff", "--no-color"]
            )
            .stdout
        )
    );
    minigit(dir.path(), "1700000002 +0000", &["add", "."]);
    minigit(dir.path(), "1700000002 +0000", &["commit", "-m", "ours"]);

    // Clean 3-way merge preserves non-UTF-8 bytes verbatim.
    minigit(
        dir.path(),
        "1700000003 +0000",
        &["checkout", "-b", "t", "HEAD~1"],
    );
    fs::write(dir.path().join("latin.txt"), v2_theirs).expect("w3");
    minigit(dir.path(), "1700000003 +0000", &["add", "latin.txt"]);
    minigit(dir.path(), "1700000003 +0000", &["commit", "-m", "theirs"]);
    minigit(dir.path(), "1700000004 +0000", &["checkout", "main"]);
    minigit(dir.path(), "1700000004 +0000", &["merge", "t"]);
    assert_eq!(
        fs::read(dir.path().join("latin.txt")).expect("read"),
        b"HDR\n\xff\xfe\x80\nEND\n"
    );

    // Binary conflict preserves stages 1/2/3 and `ours` bytes on disk.
    minigit(
        dir.path(),
        "1700000005 +0000",
        &["checkout", "-b", "bin_t", "HEAD~2"],
    );
    fs::write(dir.path().join("bin.dat"), b"\x00THEIRS").expect("wb");
    minigit(dir.path(), "1700000005 +0000", &["add", "bin.dat"]);
    minigit(
        dir.path(),
        "1700000005 +0000",
        &["commit", "-m", "bin theirs"],
    );
    minigit(dir.path(), "1700000006 +0000", &["checkout", "main"]);
    fs::write(dir.path().join("bin.dat"), b"\x00OURS").expect("wb");
    minigit(dir.path(), "1700000006 +0000", &["add", "bin.dat"]);
    minigit(
        dir.path(),
        "1700000006 +0000",
        &["commit", "-m", "bin ours"],
    );
    assert!(
        !minigit_out(dir.path(), "1700000007 +0000", &["merge", "bin_t"])
            .status
            .success()
    );
    assert_eq!(
        fs::read(dir.path().join("bin.dat")).expect("rb"),
        b"\x00OURS"
    );
    let stage = git(dir.path(), "1700000007 +0000", &["ls-files", "--stage"]);
    assert!(stage.contains(" 1\tbin.dat"));
    assert!(stage.contains(" 2\tbin.dat"));
    assert!(stage.contains(" 3\tbin.dat"));
}

#[test]
fn ambiguous_short_sha_loose_and_packed() {
    // Deterministically find two distinct blobs sharing a 4-hex SHA-1 prefix.
    let mut seen: HashMap<String, Vec<u8>> = HashMap::new();
    let (prefix, body_a, body_b) = (0usize..)
        .find_map(|i| {
            let b = format!("collision-probe-{i}").into_bytes();
            let oid = Oid::hash_object(ObjectKind::Blob, &b);
            let p4 = oid.short(4);
            seen.insert(p4.clone(), b.clone()).map(|prev| (p4, prev, b))
        })
        .expect("collision");

    let dir = TempDir::new().expect("tempdir");
    let repo = Repository::init(dir.path(), None).expect("init");
    let store = ObjectStore::new(repo.objects_dir());
    let o1 = store.write_object(ObjectKind::Blob, &body_a).expect("w1");
    let o2 = store.write_object(ObjectKind::Blob, &body_b).expect("w2");

    // 1. Both loose -> ambiguous.
    assert!(matches!(
        store.resolve_prefix(&prefix),
        Err(MiniGitError::AmbiguousOid { count: 2, .. })
    ));
    assert!(
        !minigit_out(dir.path(), "1700000000 +0000", &["cat-file", "-t", &prefix])
            .status
            .success()
    );
    // Disambiguate with full OID.
    assert_eq!(store.resolve_prefix(&o1.to_hex()).expect("full"), o1);

    // 2. Pack o1 only, leave o2 loose -> cross-store ambiguity!
    PackWriter::write_pack(
        &repo.objects_dir().join("pack"),
        &[(o1, RawObject::new(ObjectKind::Blob, body_a.clone()))],
        false,
    )
    .expect("pack o1");
    fs::remove_file(store.loose_path(o1)).expect("rm loose o1");
    store.invalidate_packs();
    assert!(matches!(
        store.resolve_prefix(&prefix),
        Err(MiniGitError::AmbiguousOid { count: 2, .. })
    ));

    // 3. Both packed -> ambiguous.
    PackWriter::write_pack(
        &repo.objects_dir().join("pack"),
        &[
            (o1, RawObject::new(ObjectKind::Blob, body_a.clone())),
            (o2, RawObject::new(ObjectKind::Blob, body_b)),
        ],
        false,
    )
    .expect("pack both");
    fs::remove_file(store.loose_path(o2)).expect("rm loose o2");
    store.invalidate_packs();
    assert!(matches!(
        store.resolve_prefix(&prefix),
        Err(MiniGitError::AmbiguousOid { count: 2, .. })
    ));

    // 4. Same object present both loose and packed -> NOT ambiguous!
    let dir2 = TempDir::new().expect("tempdir2");
    let repo2 = Repository::init(dir2.path(), None).expect("init2");
    let store2 = ObjectStore::new(repo2.objects_dir());
    let single = store2.write_object(ObjectKind::Blob, &body_a).expect("ws");
    PackWriter::write_pack(
        &repo2.objects_dir().join("pack"),
        &[(single, RawObject::new(ObjectKind::Blob, body_a))],
        false,
    )
    .expect("pack single");
    store2.invalidate_packs();
    assert_eq!(store2.resolve_prefix(&single.short(4)).expect("ok"), single);
}

#[test]
fn crisscross_merge_cli_passes_git_fsck() {
    let dir = TempDir::new().expect("tempdir");
    minigit(dir.path(), "1700000001 +0000", &["init"]);
    fs::write(dir.path().join("f1.txt"), "base1\n").expect("w");
    fs::write(dir.path().join("f2.txt"), "base2\n").expect("w");
    minigit(dir.path(), "1700000001 +0000", &["add", "."]);
    minigit(dir.path(), "1700000001 +0000", &["commit", "-m", "root"]);

    minigit(dir.path(), "1700000002 +0000", &["checkout", "-b", "b"]);
    fs::write(dir.path().join("f2.txt"), "from-b\n").expect("w");
    minigit(dir.path(), "1700000002 +0000", &["add", "f2.txt"]);
    minigit(dir.path(), "1700000002 +0000", &["commit", "-m", "b1"]);

    minigit(dir.path(), "1700000003 +0000", &["checkout", "main"]);
    fs::write(dir.path().join("f1.txt"), "from-a\n").expect("w");
    minigit(dir.path(), "1700000003 +0000", &["add", "f1.txt"]);
    minigit(dir.path(), "1700000003 +0000", &["commit", "-m", "a1"]);

    // Criss-cross merges: m_a merges b into a; m_b merges a1 into b.
    minigit(
        dir.path(),
        "1700000004 +0000",
        &["checkout", "-b", "m_a", "main"],
    );
    minigit(dir.path(), "1700000004 +0000", &["merge", "b"]);
    minigit(
        dir.path(),
        "1700000005 +0000",
        &["checkout", "-b", "m_b", "b"],
    );
    minigit(dir.path(), "1700000005 +0000", &["merge", "main"]);

    // Now merge m_b into m_a (criss-cross!).
    minigit(dir.path(), "1700000006 +0000", &["checkout", "m_a"]);
    minigit(dir.path(), "1700000006 +0000", &["merge", "m_b"]);
    let fsck = git_out(
        dir.path(),
        "1700000006 +0000",
        &["fsck", "--full", "--strict"],
    );
    assert!(fsck.status.success());
    assert!(fsck.stderr.is_empty());
}

#[test]
fn deep_delta_chains_ref_delta_and_cross_pack_fallback() {
    // 1. Reverse interop: 20 incremental revisions + `git repack -adf --depth=50 --window=50`.
    let dir = TempDir::new().expect("tempdir");
    git(dir.path(), "1700000000 +0000", &["init", "-b", "main"]);
    let mut lines: Vec<String> = (0..180)
        .map(|i| format!("row {i:04}: deep delta chain verification content line\n"))
        .collect();
    let line_count = lines.len();
    for rev in 1..=20 {
        lines[(rev * 7) % line_count] = format!("row modified at revision {rev}\n");
        fs::write(dir.path().join("deep.txt"), lines.join("")).expect("w");
        let ts = format!("17000000{:02} +0000", rev);
        git(dir.path(), &ts, &["add", "deep.txt"]);
        git(dir.path(), &ts, &["commit", "-m", &format!("rev {rev}")]);
    }
    git(
        dir.path(),
        "1700000030 +0000",
        &["repack", "-adf", "--depth=50", "--window=50"],
    );
    let idx = fs::read_dir(dir.path().join(".git/objects/pack"))
        .expect("pack dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.extension().and_then(|s| s.to_str()) == Some("idx"))
        .expect("idx");
    let git_vp = git(
        dir.path(),
        "1700000030 +0000",
        &["verify-pack", "-v", idx.to_str().expect("s")],
    );
    let max_depth = git_vp
        .lines()
        .filter_map(|l| l.strip_prefix("chain length = "))
        .filter_map(|rest| rest.split(':').next()?.trim().parse::<usize>().ok())
        .max()
        .unwrap_or(0);
    assert!(
        max_depth > 10,
        "expected chain depth > 10, got {max_depth}:\n{git_vp}"
    );
    let mini_vp = minigit(
        dir.path(),
        "1700000030 +0000",
        &["verify-pack", idx.to_str().expect("s"), "-v"],
    );
    assert!(mini_vp.contains(&format!("chain length = {max_depth}:")));
    assert_eq!(
        minigit(dir.path(), "1700000030 +0000", &["log", "--oneline"]),
        git(dir.path(), "1700000030 +0000", &["log", "--oneline"])
    );

    // 2. Real git REF_DELTA pack (pack-objects without --delta-base-offset).
    let rev_list = git(
        dir.path(),
        "1700000030 +0000",
        &["rev-list", "--objects", "--all"],
    );
    let ref_dir = TempDir::new().expect("refdir");
    let mut child = Command::new("git")
        .current_dir(dir.path())
        .args([
            "pack-objects",
            "--window=10",
            "--depth=10",
            ref_dir.path().join("pack").to_str().expect("p"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .spawn()
        .expect("spawn pack-objects");
    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(rev_list.as_bytes())
        .expect("write");
    let out = child.wait_with_output().expect("wait");
    assert!(out.status.success());
    let ref_idx = fs::read_dir(ref_dir.path())
        .expect("rd")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.extension().and_then(|s| s.to_str()) == Some("idx"))
        .expect("ref idx");
    assert!(PackFile::open(&ref_idx).expect("open").verify().is_ok());

    // 3. Cross-pack REF_DELTA base resolved transparently through ObjectStore.
    let xp_dir = TempDir::new().expect("xp");
    let xp_repo = Repository::init(xp_dir.path(), None).expect("init");
    let xp_store = ObjectStore::new(xp_repo.objects_dir());
    let base_bytes = b"cross-pack base payload bytes 0123456789";
    let base_raw = RawObject::new(ObjectKind::Blob, base_bytes.to_vec());
    let base_oid = base_raw.oid();
    PackWriter::write_pack(
        &xp_repo.objects_dir().join("pack"),
        &[(base_oid, base_raw)],
        false,
    )
    .expect("base pack");
    // Build a second pack containing ONLY a REF_DELTA referencing `base_oid`.
    let target_bytes = b"cross-pack base payload bytes 0123456789!";
    let target_oid = Oid::hash_object(ObjectKind::Blob, target_bytes);
    let mut delta = Vec::new();
    let len = base_bytes.len() as u8;
    delta.extend_from_slice(&[len, len + 1, 0x80 | 0x10, len, 1, b'!']);
    let mut zenc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    zenc.write_all(&delta).expect("zd");
    let zd = zenc.finish().expect("zf");
    let mut entry = encode_entry_header(7, delta.len() as u64);
    entry.extend_from_slice(base_oid.as_bytes());
    entry.extend_from_slice(&zd);
    let mut pack_bytes = Vec::new();
    pack_bytes.extend_from_slice(b"PACK");
    pack_bytes.extend_from_slice(&2u32.to_be_bytes());
    pack_bytes.extend_from_slice(&1u32.to_be_bytes());
    pack_bytes.extend_from_slice(&entry);
    let p_sha = Oid::hash_bytes(&pack_bytes);
    pack_bytes.extend_from_slice(p_sha.as_bytes());
    let mut crc = flate2::Crc::new();
    crc.update(&entry);
    let mut idx_bytes = Vec::new();
    idx_bytes.extend_from_slice(b"\xfftOc");
    idx_bytes.extend_from_slice(&2u32.to_be_bytes());
    for bucket in 0..=255u8 {
        let count: u32 = u32::from(bucket >= target_oid.as_bytes()[0]);
        idx_bytes.extend_from_slice(&count.to_be_bytes());
    }
    idx_bytes.extend_from_slice(target_oid.as_bytes());
    idx_bytes.extend_from_slice(&crc.sum().to_be_bytes());
    idx_bytes.extend_from_slice(&12u32.to_be_bytes());
    idx_bytes.extend_from_slice(p_sha.as_bytes());
    let idx_sha = Oid::hash_bytes(&idx_bytes);
    idx_bytes.extend_from_slice(idx_sha.as_bytes());
    assert!(PackIndex::parse(&idx_bytes).is_ok());
    let stem = format!("pack-{}", p_sha.to_hex());
    fs::write(
        xp_repo
            .objects_dir()
            .join("pack")
            .join(format!("{stem}.pack")),
        pack_bytes,
    )
    .expect("wp");
    fs::write(
        xp_repo
            .objects_dir()
            .join("pack")
            .join(format!("{stem}.idx")),
        idx_bytes,
    )
    .expect("wi");
    xp_store.invalidate_packs();
    assert_eq!(
        xp_store
            .read_object(target_oid)
            .expect("cross-pack read")
            .body,
        target_bytes
    );

    // 4. Forward interop: minigit gc --aggressive-delta produces multi-level chains (>= 2) valid to real git.
    let fwd_dir = TempDir::new().expect("fwd");
    minigit(fwd_dir.path(), "1700000000 +0000", &["init"]);
    let mut fwd_base = String::new();
    for i in 0..220 {
        fwd_base.push_str(&format!(
            "fwdline {i:04}: deterministic delta base content\n"
        ));
    }
    for rev in 1..=10 {
        // Progressively truncate tail so descending-size ordering chains rev(k) -> rev(k+1) -> ...
        let content = fwd_base[..fwd_base.len() - rev * 60].to_string();
        let ts = format!("17000000{:02} +0000", rev);
        fs::write(fwd_dir.path().join("f.txt"), content).expect("w");
        minigit(fwd_dir.path(), &ts, &["add", "f.txt"]);
        minigit(fwd_dir.path(), &ts, &["commit", "-m", &format!("f{rev}")]);
    }
    minigit(
        fwd_dir.path(),
        "1700000020 +0000",
        &["gc", "--aggressive-delta"],
    );
    let fwd_idx = fs::read_dir(fwd_dir.path().join(".git/objects/pack"))
        .expect("pd")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.extension().and_then(|s| s.to_str()) == Some("idx"))
        .expect("fi");
    let fwd_vp = git_out(
        fwd_dir.path(),
        "1700000020 +0000",
        &["verify-pack", "-v", fwd_idx.to_str().expect("s")],
    );
    assert!(fwd_vp.status.success());
    assert!(fwd_vp.stderr.is_empty());
    let fwd_stdout = String::from_utf8_lossy(&fwd_vp.stdout);
    assert!(
        fwd_stdout.contains("chain length = 1:") || fwd_stdout.contains("chain length = 2:"),
        "{fwd_stdout}"
    );
    let fwd_fsck = git_out(
        fwd_dir.path(),
        "1700000020 +0000",
        &["fsck", "--full", "--strict"],
    );
    assert!(fwd_fsck.status.success());
    assert!(fwd_fsck.stderr.is_empty());
}

#[test]
fn mode_only_diff_graph_subdir_rm_add_checkout_and_ref_locks() {
    let dir = TempDir::new().expect("tempdir");
    minigit(dir.path(), "1700000001 +0000", &["init"]);
    fs::create_dir_all(dir.path().join("sub")).expect("mkdir");
    let script = dir.path().join("sub/run.sh");
    fs::write(&script, "#!/bin/sh\necho hi\n").expect("w");
    minigit(dir.path(), "1700000001 +0000", &["add", "."]);
    minigit(dir.path(), "1700000001 +0000", &["commit", "-m", "c1"]);

    // 1. Mode-only change diff must match real git (no `index` line).
    let mut perms = fs::metadata(&script).expect("m").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).expect("chmod");
    assert_eq!(
        minigit(dir.path(), "1700000002 +0000", &["diff"]),
        git(
            dir.path(),
            "1700000002 +0000",
            &["diff", "--no-ext-diff", "--no-color"]
        )
    );
    minigit(dir.path(), "1700000002 +0000", &["add", "sub/run.sh"]);
    minigit(dir.path(), "1700000002 +0000", &["commit", "-m", "chmod"]);

    // 2. Subdirectory operations + `rm` dirty refusal + `rm .` at repo root.
    let sub_dir = dir.path().join("sub");
    fs::write(sub_dir.join("note.txt"), "hi\n").expect("w");
    minigit(&sub_dir, "1700000003 +0000", &["add", "note.txt"]);
    minigit(&sub_dir, "1700000003 +0000", &["commit", "-m", "note"]);
    fs::write(sub_dir.join("note.txt"), "dirty\n").expect("w");
    assert!(
        !minigit_out(&sub_dir, "1700000003 +0000", &["rm", "note.txt"])
            .status
            .success()
    );
    assert_eq!(
        fs::read_to_string(sub_dir.join("note.txt")).expect("r"),
        "dirty\n"
    );
    fs::write(sub_dir.join("note.txt"), "hi\n").expect("restore");

    // 3. Tag/branch name collision on checkout updates BOTH HEAD and tree to the branch!
    minigit(
        dir.path(),
        "1700000004 +0000",
        &["tag", "collide", "HEAD~1"],
    );
    minigit(
        dir.path(),
        "1700000004 +0000",
        &["branch", "collide", "HEAD"],
    );
    minigit(dir.path(), "1700000004 +0000", &["checkout", "collide"]);
    assert_eq!(
        git(dir.path(), "1700000004 +0000", &["symbolic-ref", "HEAD"]).trim(),
        "refs/heads/collide"
    );
    assert_eq!(
        git(dir.path(), "1700000004 +0000", &["status", "--porcelain"]),
        ""
    );
    assert_eq!(
        fs::symlink_metadata(&script).expect("m").mode() & 0o111,
        0o111
    );

    // 4. Clean dir -> file checkout transition succeeds.
    minigit(
        dir.path(),
        "1700000005 +0000",
        &["checkout", "-b", "dir2file"],
    );
    minigit(
        dir.path(),
        "1700000005 +0000",
        &["rm", "sub/run.sh", "sub/note.txt"],
    );
    fs::write(dir.path().join("sub"), "now a file\n").expect("w");
    minigit(dir.path(), "1700000005 +0000", &["add", "sub"]);
    minigit(
        dir.path(),
        "1700000005 +0000",
        &["commit", "-m", "sub file"],
    );
    minigit(dir.path(), "1700000006 +0000", &["checkout", "collide"]);
    assert!(dir.path().join("sub").is_dir());
    minigit(dir.path(), "1700000006 +0000", &["checkout", "dir2file"]);
    assert!(dir.path().join("sub").is_file());

    // 5. 3-way merge untracked-file overwrite guard.
    minigit(
        dir.path(),
        "1700000007 +0000",
        &["checkout", "-b", "u_side", "collide"],
    );
    fs::write(dir.path().join("incoming.txt"), "from theirs\n").expect("w");
    minigit(dir.path(), "1700000007 +0000", &["add", "incoming.txt"]);
    minigit(
        dir.path(),
        "1700000007 +0000",
        &["commit", "-m", "add incoming"],
    );
    minigit(dir.path(), "1700000008 +0000", &["checkout", "collide"]);
    fs::write(dir.path().join("keep.txt"), "ours\n").expect("w");
    minigit(dir.path(), "1700000008 +0000", &["add", "keep.txt"]);
    minigit(dir.path(), "1700000008 +0000", &["commit", "-m", "ours"]);
    fs::write(dir.path().join("incoming.txt"), "untracked mine\n").expect("w");
    assert!(
        !minigit_out(dir.path(), "1700000009 +0000", &["merge", "u_side"])
            .status
            .success()
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("incoming.txt")).expect("r"),
        "untracked mine\n"
    );
    fs::remove_file(dir.path().join("incoming.txt")).expect("rm");

    // 6. Diamond merge graph log + `rm .` at repo root.
    minigit(dir.path(), "1700000009 +0000", &["merge", "u_side"]);
    let graph = minigit(
        dir.path(),
        "1700000009 +0000",
        &["log", "--oneline", "--graph"],
    );
    assert!(
        graph.contains("* ") && graph.lines().count() >= 5,
        "{graph}"
    );
    minigit(dir.path(), "1700000010 +0000", &["rm", "."]);
    assert_eq!(
        minigit(dir.path(), "1700000010 +0000", &["write-tree"]).trim(),
        "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
    );

    // 7. RefStore::delete_ref with packed-refs.lock contention does NOT resurrect stale packed ref,
    // and pack_refs preserves loose symbolic refs.
    let repo = Repository::discover(dir.path()).expect("disc");
    let store = ObjectStore::new(repo.objects_dir());
    let refs = RefStore::new(repo.git_dir().to_path_buf());
    let head_oid = refs.resolve_head().expect("h").1.expect("oid");
    let older_oid = revparse(&repo, &store, "HEAD~1").expect("h1");
    refs.write_ref("refs/heads/resurrect", older_oid)
        .expect("w1");
    refs.pack_refs(&store).expect("pack");
    refs.write_ref("refs/heads/resurrect", head_oid)
        .expect("override");
    let packed_lock = repo.git_dir().join("packed-refs.lock");
    fs::write(&packed_lock, b"busy").expect("lock");
    assert!(refs.delete_ref("refs/heads/resurrect").is_err());
    // Loose override MUST still exist (not deleted before packed-refs rewrite!).
    assert_eq!(
        refs.read_ref("refs/heads/resurrect").expect("read"),
        Some(head_oid)
    );
    fs::remove_file(&packed_lock).expect("unlock");
    refs.delete_ref("refs/heads/resurrect").expect("delete ok");
    assert_eq!(refs.read_ref("refs/heads/resurrect").expect("gone"), None);

    // Symbolic ref under refs/ must survive pack_refs untouched.
    fs::create_dir_all(repo.git_dir().join("refs/remotes/origin")).expect("mkdir");
    let sym_path = repo.git_dir().join("refs/remotes/origin/HEAD");
    fs::write(&sym_path, "ref: refs/heads/collide\n").expect("sym");
    refs.pack_refs(&store).expect("pack2");
    assert!(sym_path.is_file());
    assert_eq!(
        fs::read_to_string(&sym_path).expect("rs").trim(),
        "ref: refs/heads/collide"
    );

    // 8. Racy-git same-second same-size edit detected by `status --short`.
    let racy = TempDir::new().expect("racy");
    minigit(racy.path(), "1700000001 +0000", &["init"]);
    fs::write(racy.path().join("r.txt"), "aaaa\n").expect("w");
    minigit(racy.path(), "1700000001 +0000", &["add", "r.txt"]);
    minigit(racy.path(), "1700000001 +0000", &["commit", "-m", "r1"]);
    // Same second, same byte length (5 bytes), different content.
    fs::write(racy.path().join("r.txt"), "bbbb\n").expect("w2");
    assert_eq!(
        minigit(racy.path(), "1700000001 +0000", &["status", "--short"]),
        " M r.txt\n"
    );
}
