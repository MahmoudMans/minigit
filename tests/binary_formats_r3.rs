use assert_cmd::Command as MiniGitCmd;
use flate2::write::ZlibEncoder;
use flate2::{Compression, Crc};
use minigit::error::MiniGitError;
use minigit::index::{Index, IndexEntry};
use minigit::objects::{ObjectKind, ObjectStore, Oid, Tree, TreeEntry, TreeMode};
use minigit::pack::writer::encode_entry_header;
use minigit::pack::{
    apply_delta, create_delta, encode_ofs_delta_varint, PackFile, PackIndex, PackSet,
    MAX_DELTA_DEPTH,
};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

const GIT_ENV: &[(&str, &str)] = &[
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_AUTHOR_NAME", "R3 User"),
    ("GIT_AUTHOR_EMAIL", "r3@example.com"),
    ("GIT_COMMITTER_NAME", "R3 User"),
    ("GIT_COMMITTER_EMAIL", "r3@example.com"),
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
            stdin.write_all(bytes).expect("write git stdin");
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

fn zlib(bytes: &[u8]) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(bytes).expect("write zlib");
    enc.finish().expect("finish zlib")
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut c = Crc::new();
    c.update(bytes);
    c.sum()
}

fn le_varint(mut n: u64, out: &mut Vec<u8>) {
    loop {
        let mut b = (n & 0x7F) as u8;
        n >>= 7;
        if n != 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            break;
        }
    }
}

fn seal_pack(count: u32, body: &[u8]) -> (Vec<u8>, Oid) {
    let mut pack = Vec::new();
    pack.extend_from_slice(b"PACK");
    pack.extend_from_slice(&2u32.to_be_bytes());
    pack.extend_from_slice(&count.to_be_bytes());
    pack.extend_from_slice(body);
    let sha = Oid::hash_bytes(&pack);
    pack.extend_from_slice(sha.as_bytes());
    (pack, sha)
}

fn seal_idx_v2(entries: &[(Oid, u32, u64)], pack_sha: Oid, extra_ext64: &[u64]) -> Vec<u8> {
    let mut sorted = entries.to_vec();
    sorted.sort_by_key(|e| e.0);
    let mut out = Vec::new();
    out.extend_from_slice(b"\xfftOc");
    out.extend_from_slice(&2u32.to_be_bytes());
    let mut fanout = [0u32; 256];
    for (oid, _, _) in &sorted {
        for slot in fanout.iter_mut().skip(usize::from(oid.as_bytes()[0])) {
            *slot += 1;
        }
    }
    for v in fanout {
        out.extend_from_slice(&v.to_be_bytes());
    }
    for (oid, _, _) in &sorted {
        out.extend_from_slice(oid.as_bytes());
    }
    for (_, crc, _) in &sorted {
        out.extend_from_slice(&crc.to_be_bytes());
    }
    let mut ext64 = Vec::new();
    for (_, _, off) in &sorted {
        if *off >= 0x8000_0000u64 {
            let idx = ext64.len() as u32;
            ext64.push(*off);
            out.extend_from_slice(&(0x8000_0000u32 | idx).to_be_bytes());
        } else {
            out.extend_from_slice(&(*off as u32).to_be_bytes());
        }
    }
    for big in ext64 {
        out.extend_from_slice(&big.to_be_bytes());
    }
    for big in extra_ext64 {
        out.extend_from_slice(&big.to_be_bytes());
    }
    out.extend_from_slice(pack_sha.as_bytes());
    let idx_sha = Oid::hash_bytes(&out);
    out.extend_from_slice(idx_sha.as_bytes());
    out
}

fn write_pack_pair(pack_dir: &Path, pack_bytes: &[u8], idx_bytes: &[u8], pack_sha: Oid) {
    fs::create_dir_all(pack_dir).expect("mkdir pack");
    let stem = format!("pack-{}", pack_sha.to_hex());
    fs::write(pack_dir.join(format!("{stem}.pack")), pack_bytes).expect("write pack");
    fs::write(pack_dir.join(format!("{stem}.idx")), idx_bytes).expect("write idx");
}

#[test]
fn tree_binary_invariants_and_virtual_slash_sorting_parity() {
    let dir = TempDir::new().expect("tempdir");
    let d = dir.path();
    git(d, "1700000001 +0000", &["init", "-b", "main"]);

    // Empty tree canonical hash.
    assert_eq!(
        mini(d, "1700000001 +0000", &["write-tree"]).trim(),
        "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
    );

    let b1 = String::from_utf8(
        git_out(
            d,
            "1700000001 +0000",
            &["hash-object", "-w", "--stdin"],
            Some(b"1\n"),
        )
        .stdout,
    )
    .expect("utf8")
    .trim()
    .to_string();
    let b2 = String::from_utf8(
        git_out(
            d,
            "1700000001 +0000",
            &["hash-object", "-w", "--stdin"],
            Some(b"target"),
        )
        .stdout,
    )
    .expect("utf8")
    .trim()
    .to_string();

    let index_info = [
        format!("100644 {b1}\tfoo-bar"),
        format!("100644 {b1}\tfoo.txt"),
        format!("100644 {b1}\tfoo/a-b"),
        format!("100644 {b1}\tfoo/a.c"),
        format!("100644 {b1}\tfoo/a/deep.txt"),
        format!("100644 {b1}\tfoo/a0"),
        format!("100644 {b1}\tfoo0"),
        format!("100644 {b1}\tfoo_bar"),
        format!("100755 {b1}\texec.sh"),
        format!("120000 {b2}\tsym"),
    ]
    .join("\n")
        + "\n";
    let upd = git_out(
        d,
        "1700000001 +0000",
        &["update-index", "--index-info"],
        Some(index_info.as_bytes()),
    );
    assert!(upd.status.success());

    let mini_tree = mini(d, "1700000001 +0000", &["write-tree"])
        .trim()
        .to_string();
    let git_tree = git(d, "1700000001 +0000", &["write-tree"])
        .trim()
        .to_string();
    assert_eq!(mini_tree, git_tree);

    let store = ObjectStore::new(d.join(".git/objects"));
    let tree_oid = Oid::from_hex(&mini_tree).expect("oid");
    let raw = store.read_object(tree_oid).expect("read tree");
    assert!(raw.body.windows(10).any(|w| w == b"40000 foo\0"));
    assert!(!raw.body.windows(6).any(|w| w == b"040000"));

    // Verify `Tree` API also enforces `foo` (file) < `foo-bar` < `foo.txt` < `foo/` (dir) < `foo0` < `foo_bar`.
    let tree = Tree::new(vec![
        TreeEntry::new(TreeMode::Regular, "foo_bar", Oid::ZERO),
        TreeEntry::new(TreeMode::Regular, "foo0", Oid::ZERO),
        TreeEntry::new(TreeMode::Directory, "foo", Oid::ZERO),
        TreeEntry::new(TreeMode::Regular, "foo.txt", Oid::ZERO),
        TreeEntry::new(TreeMode::Regular, "foo-bar", Oid::ZERO),
        TreeEntry::new(TreeMode::Executable, "exec.sh", Oid::ZERO),
        TreeEntry::new(TreeMode::Symlink, "sym", Oid::ZERO),
    ]);
    let bytes = tree.serialize();
    assert!(bytes.windows(10).any(|w| w == b"40000 foo\0"));
    assert!(!bytes.windows(6).any(|w| w == b"040000"));
    assert_eq!(Tree::parse(&bytes).expect("reparse"), tree);

    let c_oid = mini(
        d,
        "1700000001 +0000",
        &["commit-tree", &mini_tree, "-m", "t"],
    )
    .trim()
    .to_string();
    fs::write(d.join(".git/refs/heads/main"), format!("{c_oid}\n")).expect("ref");
    assert_fsck_clean(d);
}

#[test]
fn index_v2_padding_long_paths_extensions_and_racy_git() {
    // 1. Paths covering all 1..=8 NUL padding lengths.
    let p_dir = TempDir::new().expect("pad dir");
    let pd = p_dir.path();
    mini(pd, "1700000001 +0000", &["init", "-b", "main"]);
    for plen in 1..=16usize {
        fs::write(pd.join("p".repeat(plen)), format!("len={plen}\n")).expect("w");
    }
    mini(pd, "1700000001 +0000", &["add", "."]);
    let raw_idx = fs::read(pd.join(".git/index")).expect("read index");
    let mut pos = 12usize;
    let mut seen_pads = [false; 9];
    for _ in 0..16 {
        let after_fixed = &raw_idx[pos + 62..raw_idx.len() - 20];
        let path_len = after_fixed.iter().position(|&b| b == 0).expect("nul");
        let pad = 8 - ((62 + path_len) % 8);
        assert!((1..=8).contains(&pad));
        seen_pads[pad] = true;
        assert!(after_fixed[path_len..path_len + pad]
            .iter()
            .all(|&b| b == 0));
        pos += 62 + path_len + pad;
    }
    assert!(seen_pads[1..=8].iter().all(|&s| s), "{seen_pads:?}");
    assert_eq!(
        mini(pd, "1700000001 +0000", &["status", "--short"]),
        git(pd, "1700000001 +0000", &["status", "--porcelain"])
    );
    mini(pd, "1700000001 +0000", &["commit", "-m", "pads"]);
    assert_eq!(git(pd, "1700000001 +0000", &["status", "--porcelain"]), "");
    assert_fsck_clean(pd);

    // 2. Bidirectional >= 4096-byte path (`0x0FFF` flag clamp).
    let l_dir = TempDir::new().expect("long dir");
    let ld = l_dir.path();
    git(ld, "1700000001 +0000", &["init", "-b", "main"]);
    let blob_hex = String::from_utf8(
        git_out(
            ld,
            "1700000001 +0000",
            &["hash-object", "-w", "--stdin"],
            Some(b"long path payload\n"),
        )
        .stdout,
    )
    .expect("utf8")
    .trim()
    .to_string();
    let long_path = format!("{}/leaf.txt", vec!["d".repeat(100); 41].join("/"));
    assert!(long_path.len() >= 4096);
    let upd = git_out(
        ld,
        "1700000001 +0000",
        &["update-index", "--index-info"],
        Some(format!("100644 {blob_hex}\t{long_path}\n").as_bytes()),
    );
    assert!(upd.status.success());

    let parsed_idx = Index::load(&ld.join(".git/index")).expect("load long index");
    assert_eq!(parsed_idx.entries.len(), 1);
    assert_eq!(parsed_idx.entries[0].flags & 0x0FFF, 0x0FFF);
    let git_tree_long = git(ld, "1700000001 +0000", &["write-tree"])
        .trim()
        .to_string();
    assert_eq!(
        mini(ld, "1700000001 +0000", &["write-tree"]).trim(),
        git_tree_long
    );

    // Reverse direction: minigit writes the >= 4096-byte index entry, real git reads it cleanly.
    let l2_dir = TempDir::new().expect("long dir 2");
    let l2d = l2_dir.path();
    git(l2d, "1700000001 +0000", &["init", "-b", "main"]);
    let store2 = ObjectStore::new(l2d.join(".git/objects"));
    let blob_oid = store2
        .write_object(ObjectKind::Blob, b"long path payload\n")
        .expect("write blob");
    let mut mini_idx = Index::new();
    mini_idx.upsert(IndexEntry::from_tree_entry(
        &long_path,
        TreeMode::Regular,
        blob_oid,
        0,
    ));
    mini_idx
        .write_atomic(&l2d.join(".git/index"))
        .expect("write long index");
    let stage = git(l2d, "1700000001 +0000", &["ls-files", "--stage"]);
    assert!(stage.contains(&long_path));
    assert_eq!(
        git(l2d, "1700000001 +0000", &["write-tree"]).trim(),
        git_tree_long
    );

    // 3. Real git index with TREE, REUC, UNTR, and EOIE extensions.
    let e_dir = TempDir::new().expect("ext dir");
    let ed = e_dir.path();
    git(ed, "1700000001 +0000", &["init", "-b", "main"]);
    git(
        ed,
        "1700000001 +0000",
        &["config", "core.untrackedCache", "true"],
    );
    git(
        ed,
        "1700000001 +0000",
        &["config", "index.recordEndOfIndexEntries", "true"],
    );
    fs::write(ed.join("a.txt"), "base\n").expect("w");
    git(ed, "1700000001 +0000", &["add", "."]);
    git(ed, "1700000001 +0000", &["commit", "-m", "base"]);
    git(ed, "1700000002 +0000", &["checkout", "-b", "side"]);
    fs::write(ed.join("a.txt"), "theirs\n").expect("w");
    git(ed, "1700000002 +0000", &["add", "."]);
    git(ed, "1700000002 +0000", &["commit", "-m", "theirs"]);
    git(ed, "1700000003 +0000", &["checkout", "main"]);
    fs::write(ed.join("a.txt"), "ours\n").expect("w");
    git(ed, "1700000003 +0000", &["add", "."]);
    git(ed, "1700000003 +0000", &["commit", "-m", "ours"]);
    let _ = git_out(ed, "1700000004 +0000", &["merge", "side"], None);
    fs::write(ed.join("a.txt"), "resolved\n").expect("w");
    git(ed, "1700000004 +0000", &["add", "a.txt"]);
    git(ed, "1700000004 +0000", &["status"]);
    let ext_bytes = fs::read(ed.join(".git/index")).expect("read ext idx");
    for sig in [b"TREE", b"REUC", b"UNTR", b"EOIE"] {
        assert!(
            ext_bytes.windows(4).any(|w| w == sig),
            "expected extension {:?} in git index",
            std::str::from_utf8(sig).unwrap_or("?")
        );
    }
    assert_eq!(
        mini(ed, "1700000004 +0000", &["status", "--short"]),
        git(ed, "1700000004 +0000", &["status", "--porcelain"])
    );
    assert_eq!(
        mini(ed, "1700000004 +0000", &["write-tree"]),
        git(ed, "1700000004 +0000", &["write-tree"])
    );

    // 4. Racy-git same-second edit + symlink `matches_stat` file_size check.
    let r_dir = TempDir::new().expect("racy dir");
    let rd = r_dir.path();
    mini(rd, "1700000001 +0000", &["init", "-b", "main"]);
    fs::write(rd.join("r.txt"), "aaaa\n").expect("w");
    let sym = rd.join("lnk");
    std::os::unix::fs::symlink("aaaa", &sym).expect("sym");
    mini(rd, "1700000001 +0000", &["add", "."]);
    mini(rd, "1700000001 +0000", &["commit", "-m", "r1"]);
    fs::write(rd.join("r.txt"), "bbbb\n").expect("w2");
    assert_eq!(
        mini(rd, "1700000001 +0000", &["status", "--short"]),
        " M r.txt\n"
    );

    let sym_meta = fs::symlink_metadata(&sym).expect("sym meta");
    let mut sym_entry = IndexEntry::from_metadata("lnk", Oid::ZERO, &sym_meta, 0);
    assert!(sym_entry.matches_stat(&sym_meta));
    sym_entry.file_size = sym_entry.file_size.wrapping_add(10);
    assert!(
        !sym_entry.matches_stat(&sym_meta),
        "symlink matches_stat must compare file_size"
    );
}

#[test]
fn packfile_64kib_copy_large_deltas_deep_chains_and_idx64() {
    // 1. 2 MiB incompressible source mutated at offset 1.5 MiB: delta must be compact (< 4 KiB)
    //    and emit `size == 0` (64 KiB) copy opcodes.
    let mut state: u64 = 0x1234_5678_9ABC_DEF0;
    let mut src = vec![0u8; 2 * 1024 * 1024];
    for chunk in src.as_chunks_mut::<8>().0 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        chunk.copy_from_slice(&state.to_le_bytes());
    }
    let mut tgt = src[..src.len() - 100].to_vec();
    let edit_pos = 1536 * 1024;
    tgt[edit_pos..edit_pos + 16].copy_from_slice(b"0123456789ABCDEF");

    let delta = create_delta(&src, &tgt);
    assert!(
        delta.len() < 4096,
        "expected compact delta (< 4 KiB) for 2 MiB file mutated at 1.5 MiB, got {} bytes",
        delta.len()
    );
    assert_eq!(apply_delta(&src, &delta).expect("apply"), tgt);

    // Check presence of at least one 64 KiB copy opcode (`cmd & 0x80 != 0 && cmd & 0x70 == 0`).
    let mut pos = 0usize;
    for _ in 0..2 {
        while delta[pos] & 0x80 != 0 {
            pos += 1;
        }
        pos += 1;
    }
    let mut saw_64k_copy = false;
    while pos < delta.len() {
        let cmd = delta[pos];
        pos += 1;
        if cmd & 0x80 != 0 {
            if cmd & 0x70 == 0 {
                saw_64k_copy = true;
            }
            let operand_bytes = (cmd & 0x7F).count_ones() as usize;
            pos += operand_bytes;
        } else {
            pos += usize::from(cmd);
        }
    }
    assert!(saw_64k_copy, "expected at least one 64 KiB copy opcode");

    // 2. Forward interop on 300 KiB files with `minigit gc` and `minigit gc --aggressive-delta --prune-refs`.
    let fwd_dir = TempDir::new().expect("fwd");
    let fd = fwd_dir.path();
    mini(fd, "1700000001 +0000", &["init", "-b", "main"]);
    let base300: Vec<u8> = (0..300_000usize)
        .map(|i| ((i * 37 + (i / 256) * 13) % 251 + 1) as u8)
        .collect();
    let mut rev2 = base300.clone();
    rev2[200..210].copy_from_slice(b"MODIFIED01");
    rev2[290_000..290_010].copy_from_slice(b"MODIFIED02");
    let rev3 = rev2[..280_000].to_vec();
    for (idx, payload) in [&base300, &rev2, &rev3].into_iter().enumerate() {
        let ts = format!("170000000{} +0000", idx + 1);
        fs::write(fd.join("big.bin"), payload).expect("w");
        mini(fd, &ts, &["add", "big.bin"]);
        mini(fd, &ts, &["commit", "-m", &format!("big{}", idx + 1)]);
    }
    mini(fd, "1700000010 +0000", &["gc"]);
    mini(
        fd,
        "1700000011 +0000",
        &["gc", "--aggressive-delta", "--prune-refs"],
    );
    let fwd_idx = fs::read_dir(fd.join(".git/objects/pack"))
        .expect("pd")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.extension().and_then(|s| s.to_str()) == Some("idx"))
        .expect("idx");
    let fwd_idx_str = fwd_idx.to_str().expect("s");
    let g_vp = git_out(
        fd,
        "1700000011 +0000",
        &["verify-pack", "-v", fwd_idx_str],
        None,
    );
    assert!(g_vp.status.success());
    assert!(g_vp.stderr.is_empty());
    assert_eq!(
        mini(fd, "1700000011 +0000", &["verify-pack", "-v", fwd_idx_str]),
        String::from_utf8_lossy(&g_vp.stdout)
    );
    assert_fsck_clean(fd);
    git(fd, "1700000011 +0000", &["checkout", "HEAD~2"]);
    assert_eq!(fs::read(fd.join("big.bin")).expect("r"), base300);
    assert_eq!(
        git(fd, "1700000011 +0000", &["log", "--oneline"])
            .lines()
            .count(),
        1
    );

    // 3. Reverse interop with deep chains (`depth > 15`) via `git repack -adf --depth=50 --window=50`.
    let rev_dir = TempDir::new().expect("rev");
    let rd = rev_dir.path();
    git(rd, "1700000000 +0000", &["init", "-b", "main"]);
    let mut lines: Vec<String> = (0..300)
        .map(|i| format!("row {i:04}: reverse deep chain verification payload line\n"))
        .collect();
    let n_lines = lines.len();
    for rev in 1..=25usize {
        lines[(rev * 11) % n_lines] = format!("row mutated at revision {rev:02}\n");
        let ts = format!("17000000{:02} +0000", rev);
        fs::write(rd.join("deep.txt"), lines.join("")).expect("w");
        git(rd, &ts, &["add", "deep.txt"]);
        git(rd, &ts, &["commit", "-m", &format!("rev {rev}")]);
    }
    git(
        rd,
        "1700000040 +0000",
        &["repack", "-adf", "--depth=50", "--window=50"],
    );
    let rev_idx = fs::read_dir(rd.join(".git/objects/pack"))
        .expect("pd")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.extension().and_then(|s| s.to_str()) == Some("idx"))
        .expect("idx");
    let rev_idx_str = rev_idx.to_str().expect("s");
    let rev_g_vp = git(rd, "1700000040 +0000", &["verify-pack", "-v", rev_idx_str]);
    let max_depth = rev_g_vp
        .lines()
        .filter_map(|l| l.strip_prefix("chain length = "))
        .filter_map(|rest| rest.split(':').next()?.trim().parse::<usize>().ok())
        .max()
        .unwrap_or(0);
    assert!(
        max_depth > 15,
        "expected reverse chain depth > 15, got {max_depth}:\n{rev_g_vp}"
    );
    assert_eq!(
        mini(rd, "1700000040 +0000", &["verify-pack", "-v", rev_idx_str]),
        rev_g_vp
    );
    let short_rev = git(
        rd,
        "1700000040 +0000",
        &["rev-parse", "--short=6", "HEAD~10"],
    )
    .trim()
    .to_string();
    assert_eq!(
        mini(rd, "1700000040 +0000", &["cat-file", "-p", &short_rev]),
        git(rd, "1700000040 +0000", &["cat-file", "-p", &short_rev])
    );
    assert_eq!(
        mini(rd, "1700000040 +0000", &["log", "--oneline"]),
        git(rd, "1700000040 +0000", &["log", "--oneline"])
    );
    let strip_xfuncname = |s: &str| -> String {
        let mut out = String::new();
        for line in s.split_inclusive('\n') {
            if line.starts_with("@@ ") {
                if let Some(pos) = line.find(" @@") {
                    out.push_str(&line[..pos + 3]);
                    out.push('\n');
                    continue;
                }
            }
            out.push_str(line);
        }
        out
    };
    assert_eq!(
        mini(rd, "1700000040 +0000", &["diff", "HEAD~5", "HEAD"]),
        strip_xfuncname(&git(
            rd,
            "1700000040 +0000",
            &["diff", "HEAD~5", "HEAD", "--no-ext-diff", "--no-color"]
        ))
    );
    assert_eq!(
        mini(rd, "1700000040 +0000", &["status", "--short"]),
        git(rd, "1700000040 +0000", &["status", "--porcelain"])
    );

    // Also verify after `git gc --aggressive --prune=now`.
    git(
        rd,
        "1700000041 +0000",
        &["gc", "--aggressive", "--prune=now"],
    );
    assert_eq!(
        mini(rd, "1700000041 +0000", &["log", "--oneline"]),
        git(rd, "1700000041 +0000", &["log", "--oneline"])
    );

    // 4. Cross-pack REF_DELTA depth boundary (64 ok, 65 rejected even with depth-64 cached) & 2-pack cycle.
    let xp_dir = TempDir::new().expect("xp");
    let pack_dir = xp_dir.path().join("pack");
    let mut prev_body = b"cross-pack-base-0123456789".to_vec();
    let base_oid = Oid::hash_object(ObjectKind::Blob, &prev_body);
    let mut e0 = encode_entry_header(3, prev_body.len() as u64);
    e0.extend_from_slice(&zlib(&prev_body));
    let mut body_b = e0.clone();
    let mut entries_b = vec![(base_oid, crc32(&e0), 12u64)];
    let mut prev_off = 12u64;
    let mut oid_63 = base_oid;
    let mut body_63 = prev_body.clone();
    let mut oid_64 = base_oid;
    let mut body_64 = prev_body.clone();

    for depth in 1..=MAX_DELTA_DEPTH {
        let cur_off = 12 + body_b.len() as u64;
        let dist = cur_off - prev_off;
        let mut next_body = prev_body.clone();
        next_body.push(b'a' + ((depth % 26) as u8));
        let mut d_bytes = Vec::new();
        le_varint(prev_body.len() as u64, &mut d_bytes);
        le_varint(next_body.len() as u64, &mut d_bytes);
        d_bytes.extend_from_slice(&[0x80 | 0x10, prev_body.len() as u8]);
        d_bytes.extend_from_slice(&[1, b'a' + ((depth % 26) as u8)]);
        let mut entry = encode_entry_header(6, d_bytes.len() as u64);
        entry.extend_from_slice(&encode_ofs_delta_varint(dist));
        entry.extend_from_slice(&zlib(&d_bytes));
        let cur_oid = Oid::hash_object(ObjectKind::Blob, &next_body);
        entries_b.push((cur_oid, crc32(&entry), cur_off));
        body_b.extend_from_slice(&entry);
        prev_off = cur_off;
        prev_body = next_body;
        if depth == MAX_DELTA_DEPTH - 1 {
            oid_63 = cur_oid;
            body_63 = prev_body.clone();
        } else if depth == MAX_DELTA_DEPTH {
            oid_64 = cur_oid;
            body_64 = prev_body.clone();
        }
    }
    let (pack_b, sha_b) = seal_pack((MAX_DELTA_DEPTH + 1) as u32, &body_b);
    let idx_b = seal_idx_v2(&entries_b, sha_b, &[]);
    write_pack_pair(&pack_dir, &pack_b, &idx_b, sha_b);

    let make_ref_delta_entry = |base_oid: Oid, src: &[u8], suffix: u8| -> (Oid, Vec<u8>) {
        let mut tgt = src.to_vec();
        tgt.push(suffix);
        let mut d_bytes = Vec::new();
        le_varint(src.len() as u64, &mut d_bytes);
        le_varint(tgt.len() as u64, &mut d_bytes);
        d_bytes.extend_from_slice(&[0x80 | 0x10, src.len() as u8, 1, suffix]);
        let mut e = encode_entry_header(7, d_bytes.len() as u64);
        e.extend_from_slice(base_oid.as_bytes());
        e.extend_from_slice(&zlib(&d_bytes));
        (Oid::hash_object(ObjectKind::Blob, &tgt), e)
    };
    let (ok64_oid, ok64_entry) = make_ref_delta_entry(oid_63, &body_63, b'!');
    let (bad65_oid, bad65_entry) = make_ref_delta_entry(oid_64, &body_64, b'?');
    let mut body_a = ok64_entry.clone();
    let off2 = 12 + ok64_entry.len() as u64;
    body_a.extend_from_slice(&bad65_entry);
    let (pack_a, sha_a) = seal_pack(2, &body_a);
    let idx_a = seal_idx_v2(
        &[
            (ok64_oid, crc32(&ok64_entry), 12),
            (bad65_oid, crc32(&bad65_entry), off2),
        ],
        sha_a,
        &[],
    );
    write_pack_pair(&pack_dir, &pack_a, &idx_a, sha_a);

    let pset = PackSet::load(&pack_dir).expect("load packset");
    // Warm Pack B cache with depth 64 first.
    assert!(pset.read_object(oid_64).expect("d64 ok").is_some());
    let mut expected_ok64 = body_63.clone();
    expected_ok64.push(b'!');
    assert_eq!(
        pset.read_object(ok64_oid)
            .expect("cross-pack depth 64 ok")
            .expect("some")
            .body,
        expected_ok64
    );
    assert!(
        matches!(
            pset.read_object(bad65_oid),
            Err(MiniGitError::DeltaDepthExceeded(MAX_DELTA_DEPTH))
        ),
        "cross-pack depth 65 must fail with DeltaDepthExceeded(64)"
    );

    // 2-pack REF_DELTA cycle: Pack C (A -> B), Pack D (B -> A).
    let cyc_dir = TempDir::new().expect("cyc");
    let cyc_pack_dir = cyc_dir.path().join("pack");
    let o_a = Oid::from_hex("1111111111111111111111111111111111111111").expect("oa");
    let o_b = Oid::from_hex("2222222222222222222222222222222222222222").expect("ob");
    let mut empty_d = Vec::new();
    le_varint(0, &mut empty_d);
    le_varint(0, &mut empty_d);
    let mut e_c = encode_entry_header(7, empty_d.len() as u64);
    e_c.extend_from_slice(o_b.as_bytes());
    e_c.extend_from_slice(&zlib(&empty_d));
    let (p_c, s_c) = seal_pack(1, &e_c);
    write_pack_pair(
        &cyc_pack_dir,
        &p_c,
        &seal_idx_v2(&[(o_a, crc32(&e_c), 12)], s_c, &[]),
        s_c,
    );
    let mut e_d = encode_entry_header(7, empty_d.len() as u64);
    e_d.extend_from_slice(o_a.as_bytes());
    e_d.extend_from_slice(&zlib(&empty_d));
    let (p_d, s_d) = seal_pack(1, &e_d);
    write_pack_pair(
        &cyc_pack_dir,
        &p_d,
        &seal_idx_v2(&[(o_b, crc32(&e_d), 12)], s_d, &[]),
        s_d,
    );
    let cyc_set = PackSet::load(&cyc_pack_dir).expect("load cyc");
    assert!(matches!(
        cyc_set.read_object(o_a),
        Err(MiniGitError::CorruptPack(_))
    ));

    // 5. 64-bit extended `.idx` v2 offset table strictness.
    let o1 = Oid::from_hex("0100000000000000000000000000000000000001").expect("o1");
    let o2 = Oid::from_hex("0200000000000000000000000000000000000002").expect("o2");
    let p_sha = Oid::from_hex("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").expect("ps");
    let big_off = 0x0000_0002_0000_0123u64;
    let valid_idx64 = seal_idx_v2(&[(o1, 1, 12), (o2, 2, big_off)], p_sha, &[]);
    let parsed_idx64 = PackIndex::parse(&valid_idx64).expect("valid idx64");
    assert_eq!(parsed_idx64.lookup(o2).expect("l2").offset, big_off);

    // Extra unreferenced 64-bit offset bytes must be rejected.
    let extra_idx64 = seal_idx_v2(&[(o1, 1, 12)], p_sha, &[0x1_0000_0000u64]);
    assert!(PackIndex::parse(&extra_idx64).is_err());

    // Duplicate ext_idx reference (both entries pointing at ext_idx = 0) must be rejected.
    let mut dup_ext = seal_idx_v2(&[(o1, 1, big_off), (o2, 2, big_off + 8)], p_sha, &[]);
    let body_len = dup_ext.len() - 20;
    let off_table_start = 1032 + 2 * 20 + 2 * 4;
    dup_ext[off_table_start + 4..off_table_start + 8]
        .copy_from_slice(&0x8000_0000u32.to_be_bytes());
    let new_sha = Oid::hash_bytes(&dup_ext[..body_len]);
    dup_ext[body_len..].copy_from_slice(new_sha.as_bytes());
    assert!(PackIndex::parse(&dup_ext).is_err());
    // Ensure PackFile open check remains healthy for valid 32-bit pack.
    let _ = PackFile::open(rev_idx.as_path()).expect("open rev pack");
}
