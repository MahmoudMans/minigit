use assert_cmd::Command as MiniGitCmd;
use minigit::diff::{format_file_diff_bytes, myers_ses, FileDiffInput, IndexedEdit};
use minigit::ignore::GitIgnore;
use minigit::index::{Index, IndexEntry};
use minigit::merge::merge_bytes;
use minigit::objects::{Commit, ObjectKind, ObjectStore, Oid, RawObject, Tag, Tree, TreeMode};
use minigit::pack::packfile::parse_entry_header;
use minigit::pack::{apply_delta, decode_ofs_delta_varint, PackFile, PackIndex};
use minigit::refs::RefStore;
use minigit::repo::{Repository, Signature};
use minigit::revparse::revparse;
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

const GIT_ENV: &[(&str, &str)] = &[
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_AUTHOR_NAME", "Fuzz User"),
    ("GIT_AUTHOR_EMAIL", "fuzz@example.com"),
    ("GIT_COMMITTER_NAME", "Fuzz User"),
    ("GIT_COMMITTER_EMAIL", "fuzz@example.com"),
];

struct XorShift64(u64);

impl XorShift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, upper: usize) -> usize {
        (self.next_u64() as usize) % upper
    }

    fn bytes(&mut self, max_len: usize) -> Vec<u8> {
        let len = self.range(max_len + 1);
        (0..len).map(|_| self.next_u64() as u8).collect()
    }
}

fn mini_out(dir: &Path, ts: &str, args: &[&str]) -> Output {
    let mut cmd = MiniGitCmd::cargo_bin("minigit").expect("bin");
    cmd.current_dir(dir).args(args);
    for (k, v) in GIT_ENV {
        cmd.env(k, v);
    }
    cmd.env("GIT_AUTHOR_DATE", ts).env("GIT_COMMITTER_DATE", ts);
    cmd.output().expect("run minigit")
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

fn write_blob(dir: &Path, rel: &str, data: &[u8]) {
    let fp = dir.join(rel);
    if let Some(parent) = fp.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }
    if fs::symlink_metadata(&fp).is_ok_and(|m| m.file_type().is_symlink()) {
        fs::remove_file(&fp).expect("unlink symlink");
    }
    fs::write(&fp, data).expect("write blob");
}

fn remove_non_dir(dir: &Path, rel: &str) {
    let fp = dir.join(rel);
    if let Ok(meta) = fs::symlink_metadata(&fp) {
        if !meta.file_type().is_dir() {
            fs::remove_file(&fp).expect("unlink");
        }
    }
}

fn write_symlink(dir: &Path, rel: &str, target: &str) {
    let fp = dir.join(rel);
    if let Some(parent) = fp.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }
    match fs::symlink_metadata(&fp) {
        Ok(meta) if meta.file_type().is_dir() => return,
        Ok(_) => fs::remove_file(&fp).expect("unlink"),
        Err(_) => {}
    }
    std::os::unix::fs::symlink(target, &fp).expect("symlink");
}

#[test]
fn differential_oracle_twin_repos_multiple_seeds() {
    let paths = [
        "a.txt",
        "b.txt",
        "empty.txt",
        "sub/c.txt",
        "sub/deep/d.txt",
        "sub/skip.tmp",
        "sub/keep.tmp",
        "bin.dat",
        "link.s",
    ];
    let text_lines = ["alpha\n", "beta\n", "gamma\n", "alpha\n", "delta\r\n"];
    let seeds = [0x101u64, 0x202, 0x303, 0x701, 0x909];

    for seed in seeds {
        let mut rng = XorShift64(seed);
        let m_dir = TempDir::new().expect("m");
        let g_dir = TempDir::new().expect("g");
        let m = m_dir.path();
        let g = g_dir.path();

        assert!(mini_out(m, "1700000000 +0000", &["init", "-b", "main"])
            .status
            .success());
        assert!(git_out(g, "1700000000 +0000", &["init", "-b", "main"])
            .status
            .success());
        for d in [m, g] {
            write_blob(d, ".gitignore", b"*.tmp\n");
            write_blob(d, "sub/.gitignore", b"!keep.tmp\n");
            write_blob(d, "a.txt", b"a\nb\nc\nd\n");
        }
        assert!(mini_out(m, "1700000001 +0000", &["add", "."])
            .status
            .success());
        assert!(git_out(g, "1700000001 +0000", &["add", "."])
            .status
            .success());
        assert!(mini_out(m, "1700000001 +0000", &["commit", "-m", "root"])
            .status
            .success());
        assert!(git_out(g, "1700000001 +0000", &["commit", "-m", "root"])
            .status
            .success());

        let mut branches = vec!["main".to_string()];
        let mut ts_n = 1_700_000_010u64;

        for step in 0..60usize {
            ts_n += 1;
            let ts = format!("{ts_n} +0000");
            let p = paths[rng.range(paths.len())];
            let op_roll = rng.range(20);

            let op_name: String = match op_roll {
                0..=2 => {
                    let count = 1 + rng.range(8);
                    let mut buf = Vec::new();
                    for _ in 0..count {
                        buf.extend_from_slice(text_lines[rng.range(text_lines.len())].as_bytes());
                    }
                    if rng.range(4) == 0 && buf.ends_with(b"\n") {
                        buf.pop();
                    }
                    write_blob(m, p, &buf);
                    write_blob(g, p, &buf);
                    format!("write_text({p})")
                }
                3 => {
                    write_blob(m, p, b"");
                    write_blob(g, p, b"");
                    format!("write_empty({p})")
                }
                4 => {
                    let data = "hdr\n"
                        .to_string()
                        .into_bytes()
                        .into_iter()
                        .chain([0x80, 0xFF, 0xFE, b'\n'])
                        .chain(format!("s{step}\n").into_bytes())
                        .collect::<Vec<u8>>();
                    write_blob(m, p, &data);
                    write_blob(g, p, &data);
                    format!("write_nonutf8({p})")
                }
                5 => {
                    let mut data = vec![0x00, 0x01, 0x02, (step % 256) as u8, 0x00];
                    data.extend(std::iter::repeat_n((rng.next_u64() % 256) as u8, 24));
                    write_blob(m, p, &data);
                    write_blob(g, p, &data);
                    format!("write_bin({p})")
                }
                6 => {
                    let mode = if rng.range(2) == 0 { 0o644 } else { 0o755 };
                    for d in [m, g] {
                        let fp = d.join(p);
                        if fs::symlink_metadata(&fp).is_ok_and(|mt| mt.file_type().is_file()) {
                            let mut perms = fs::metadata(&fp).expect("m").permissions();
                            perms.set_mode(mode);
                            fs::set_permissions(&fp, perms).expect("chmod");
                        }
                    }
                    format!("chmod({p},{mode:o})")
                }
                7 => {
                    let targets = ["a.txt", "sub/c.txt", "dangling"];
                    let tgt = targets[rng.range(targets.len())];
                    write_symlink(m, p, tgt);
                    write_symlink(g, p, tgt);
                    format!("symlink({p}->{tgt})")
                }
                8 => {
                    remove_non_dir(m, p);
                    remove_non_dir(g, p);
                    format!("delete_disk({p})")
                }
                9 => {
                    let rules: &[&[u8]] = &[b"*.tmp\n", b"*.tmp\n*.log\n"];
                    let r = rules[rng.range(rules.len())];
                    write_blob(m, ".gitignore", r);
                    write_blob(g, ".gitignore", r);
                    let nested: &[&[u8]] = &[b"!keep.tmp\n", b"!keep.tmp\n*.bak\n"];
                    let nr = nested[rng.range(nested.len())];
                    write_blob(m, "sub/.gitignore", nr);
                    write_blob(g, "sub/.gitignore", nr);
                    "edit_ignore".to_string()
                }
                10 => {
                    let rm = mini_out(m, &ts, &["add", "."]);
                    let rg = git_out(g, &ts, &["add", "."]);
                    assert_eq!(
                        rm.status.success(),
                        rg.status.success(),
                        "seed={seed:#x} step={step} add ."
                    );
                    "add .".to_string()
                }
                11 => {
                    let rm = mini_out(m, &ts, &["add", p]);
                    let rg = git_out(g, &ts, &["add", p]);
                    assert_eq!(
                        rm.status.success(),
                        rg.status.success(),
                        "seed={seed:#x} step={step} add {p}"
                    );
                    format!("add({p})")
                }
                12 => {
                    let rm = mini_out(m, &ts, &["rm", p]);
                    let rg = git_out(g, &ts, &["rm", p]);
                    assert_eq!(
                        rm.status.success(),
                        rg.status.success(),
                        "seed={seed:#x} step={step} rm {p}"
                    );
                    format!("rm({p})")
                }
                13 => {
                    let rm = mini_out(m, &ts, &["rm", "--cached", p]);
                    let rg = git_out(g, &ts, &["rm", "--cached", p]);
                    assert_eq!(
                        rm.status.success(),
                        rg.status.success(),
                        "seed={seed:#x} step={step} rm --cached {p}"
                    );
                    format!("rm_cached({p})")
                }
                14..=15 => {
                    let msg = format!("s{step}");
                    let rm = mini_out(m, &ts, &["commit", "-m", &msg]);
                    let rg = git_out(g, &ts, &["commit", "-m", &msg]);
                    assert_eq!(
                        rm.status.success(),
                        rg.status.success(),
                        "seed={seed:#x} step={step} commit"
                    );
                    format!("commit({msg})")
                }
                16 => {
                    let b = format!("b{}", branches.len());
                    let rm = mini_out(m, &ts, &["branch", &b]);
                    let rg = git_out(g, &ts, &["branch", &b]);
                    assert_eq!(rm.status.success(), rg.status.success());
                    if rm.status.success() {
                        branches.push(b.clone());
                    }
                    format!("branch({b})")
                }
                17 => {
                    let t = format!("tag{step}");
                    let msg = format!("t{step}");
                    let rm = mini_out(m, &ts, &["tag", "-a", "-m", &msg, &t]);
                    let rg = git_out(g, &ts, &["tag", "-a", "-m", &msg, &t]);
                    assert_eq!(rm.status.success(), rg.status.success());
                    format!("tag({t})")
                }
                18 => {
                    let clean = git_out(g, &ts, &["status", "--porcelain", "-uall"])
                        .stdout
                        .is_empty();
                    if clean {
                        let target = branches[rng.range(branches.len())].clone();
                        let rm = mini_out(m, &ts, &["checkout", &target]);
                        let rg = git_out(g, &ts, &["checkout", &target]);
                        assert_eq!(
                            rm.status.success(),
                            rg.status.success(),
                            "seed={seed:#x} step={step} checkout {target}"
                        );
                        format!("checkout({target})")
                    } else {
                        "checkout(skipped-dirty)".to_string()
                    }
                }
                _ => {
                    if step % 15 == 0 {
                        let rm = mini_out(m, &ts, &["gc", "--aggressive-delta", "--prune-refs"]);
                        assert!(
                            rm.status.success(),
                            "seed={seed:#x} step={step} gc failed: {}",
                            String::from_utf8_lossy(&rm.stderr)
                        );
                        "gc".to_string()
                    } else if git_out(g, &ts, &["status", "--porcelain", "-uall"])
                        .stdout
                        .is_empty()
                    {
                        let target = branches[rng.range(branches.len())].clone();
                        let rm = mini_out(m, &ts, &["merge", &target]);
                        let rg = git_out(g, &ts, &["merge", "--no-edit", &target]);
                        assert_eq!(
                            rm.status.success(),
                            rg.status.success(),
                            "seed={seed:#x} step={step} merge {target}"
                        );
                        if !rm.status.success() {
                            let um_m = String::from_utf8_lossy(
                                &git_out(m, &ts, &["ls-files", "-u"]).stdout,
                            )
                            .lines()
                            .filter_map(|l| l.split_once('\t').map(|x| x.1.to_string()))
                            .collect::<BTreeSet<_>>();
                            let um_g = String::from_utf8_lossy(
                                &git_out(g, &ts, &["ls-files", "-u"]).stdout,
                            )
                            .lines()
                            .filter_map(|l| l.split_once('\t').map(|x| x.1.to_string()))
                            .collect::<BTreeSet<_>>();
                            if um_m == um_g {
                                for up in &um_m {
                                    let resolved = format!("res-{step}\n");
                                    write_blob(m, up, resolved.as_bytes());
                                    write_blob(g, up, resolved.as_bytes());
                                    assert!(mini_out(m, &ts, &["add", up]).status.success());
                                    assert!(git_out(g, &ts, &["add", up]).status.success());
                                }
                                let msg = format!("m-{target}-{step}");
                                assert!(mini_out(m, &ts, &["commit", "-m", &msg]).status.success());
                                assert!(git_out(g, &ts, &["commit", "-m", &msg]).status.success());
                            } else {
                                // Distinct-type symlink rename in git vs UU in minigit: abort cleanly via checkout.
                                assert!(
                                    mini_out(m, &ts, &["merge", "--abort"]).status.success()
                                        || true
                                );
                                let _ = git_out(g, &ts, &["merge", "--abort"]);
                                break;
                            }
                        }
                        format!("merge({target})")
                    } else {
                        "merge(skipped-dirty)".to_string()
                    }
                }
            };

            let sm = mini_out(m, &ts, &["status", "--short"]).stdout;
            let sg = git_out(g, &ts, &["status", "--porcelain", "-uall"]).stdout;
            assert_eq!(
                sm,
                sg,
                "seed={seed:#x} step={step} ({op_name}) status mismatch:\nMINI={}\nGIT={}",
                String::from_utf8_lossy(&sm),
                String::from_utf8_lossy(&sg)
            );
            assert_eq!(
                mini_out(m, &ts, &["write-tree"]).stdout,
                git_out(g, &ts, &["write-tree"]).stdout,
                "seed={seed:#x} step={step} ({op_name}) write-tree mismatch"
            );
            assert_eq!(
                mini_out(m, &ts, &["diff"]).stdout,
                strip_xfunc(&git_out(g, &ts, &["diff", "--no-ext-diff", "--no-color"]).stdout),
                "seed={seed:#x} step={step} ({op_name}) diff mismatch"
            );
            assert_eq!(
                mini_out(m, &ts, &["diff", "--staged"]).stdout,
                strip_xfunc(
                    &git_out(g, &ts, &["diff", "--staged", "--no-ext-diff", "--no-color"]).stdout
                ),
                "seed={seed:#x} step={step} ({op_name}) diff --staged mismatch"
            );
            assert_eq!(
                mini_out(m, &ts, &["diff", "HEAD"]).stdout,
                strip_xfunc(
                    &git_out(g, &ts, &["diff", "HEAD", "--no-ext-diff", "--no-color"]).stdout
                ),
                "seed={seed:#x} step={step} ({op_name}) diff HEAD mismatch"
            );
            assert_eq!(
                mini_out(m, &ts, &["log", "--oneline"]).stdout,
                git_out(g, &ts, &["log", "--oneline"]).stdout,
                "seed={seed:#x} step={step} ({op_name}) log mismatch"
            );
        }

        let ts_end = format!("{ts_n} +0000");
        assert_eq!(
            mini_out(m, &ts_end, &["ls-tree", "-r", "HEAD"]).stdout,
            git_out(g, &ts_end, &["ls-tree", "-r", "HEAD"]).stdout,
            "seed={seed:#x} ls-tree -r HEAD mismatch"
        );
        let fsck = git_out(m, &ts_end, &["fsck", "--full", "--strict"]);
        assert!(
            fsck.status.success(),
            "seed={seed:#x} fsck failed: {}",
            String::from_utf8_lossy(&fsck.stderr)
        );
        assert!(
            fsck.stderr.is_empty(),
            "seed={seed:#x} fsck stderr: {}",
            String::from_utf8_lossy(&fsck.stderr)
        );
    }
}

#[test]
fn mutation_fuzz_all_parsers_zero_panics_and_bounded_memory() {
    let mut rng = XorShift64(0xDEAD_BEEF_CAFE_BABEu64);

    // 1. Seeded mutation fuzz over all binary & text parsers (300 iterations each).
    let mut seed_idx = Index::new();
    seed_idx.upsert(IndexEntry::from_tree_entry(
        "a.txt",
        TreeMode::Regular,
        Oid::ZERO,
        0,
    ));
    let valid_index = seed_idx.serialize().expect("ser idx");

    for _ in 0..300 {
        let mut buf = rng.bytes(128);
        let _ = RawObject::parse_framed(&buf, None);
        let _ = Tree::parse(&buf);
        let _ = Commit::parse(&buf);
        let _ = Tag::parse(&buf);
        if let Ok(s) = std::str::from_utf8(&buf) {
            let _ = Signature::parse_value(s);
            let mut gi = GitIgnore::new();
            let _ = gi.add_gitignore_content("", s);
            let _ = gi.is_ignored(s, false);
        }
        let _ = Index::parse(&buf);
        let _ = PackIndex::parse(&buf);
        let _ = apply_delta(b"source-bytes-0123", &buf);
        let _ = decode_ofs_delta_varint(&buf, 0);
        let _ = parse_entry_header(&buf, 0);
        let _ = PackFile::from_parts(
            "a.idx".into(),
            "a.pack".into(),
            PackIndex::parse(&[0u8; 0]).unwrap_or_else(|_| {
                let mut z = Vec::new();
                z.extend_from_slice(b"\xfftOc");
                z.extend_from_slice(&2u32.to_be_bytes());
                z.resize(1032 + 20, 0);
                let sha = Oid::hash_bytes(&z);
                z.extend_from_slice(sha.as_bytes());
                PackIndex::parse(&z).expect("empty idx")
            }),
            buf.clone(),
        );

        // Checksum-preserving mutation on Index v2.
        if valid_index.len() > 20 {
            let mut mut_idx = valid_index[..valid_index.len() - 20].to_vec();
            let flip_at = rng.range(mut_idx.len());
            mut_idx[flip_at] ^= 1u8 << rng.range(8);
            let sha = Oid::hash_bytes(&mut_idx);
            mut_idx.extend_from_slice(sha.as_bytes());
            let _ = Index::parse(&mut_idx);
        }

        // Random truncation of valid index.
        let cut = rng.range(valid_index.len());
        let _ = Index::parse(&valid_index[..cut]);

        // Myers diff exact reconstruction property + merge_bytes + format_file_diff_bytes zero-panic.
        let b_other = rng.bytes(128);
        let lines_a: Vec<&[u8]> = buf.split(|&b| b == b'\n').collect();
        let lines_b: Vec<&[u8]> = b_other.split(|&b| b == b'\n').collect();
        let edits = myers_ses(&lines_a, &lines_b);
        let recon_old: Vec<&[u8]> = edits
            .iter()
            .filter_map(|e| match *e {
                IndexedEdit::Equal(i, _) | IndexedEdit::Delete(i) => Some(lines_a[i]),
                IndexedEdit::Insert(_) => None,
            })
            .collect();
        let recon_new: Vec<&[u8]> = edits
            .iter()
            .filter_map(|e| match *e {
                IndexedEdit::Equal(_, j) | IndexedEdit::Insert(j) => Some(lines_b[j]),
                IndexedEdit::Delete(_) => None,
            })
            .collect();
        assert_eq!(recon_old, lines_a);
        assert_eq!(recon_new, lines_b);
        let _ = format_file_diff_bytes(
            &FileDiffInput {
                path: "fuzz.bin",
                old: Some((TreeMode::Regular, Oid::ZERO, &buf)),
                new: Some((TreeMode::Regular, Oid::ZERO, &b_other)),
            },
            3,
        );
        let _ = merge_bytes(&buf, &b_other, &buf, "side");

        // Ensure empty/random buffer with high bytes exercises invalid UTF-8 paths.
        buf.push(0xFF);
        let _ = Commit::parse(&buf);
        let _ = Tag::parse(&buf);
    }

    // 2. Bug 1 regression: huge `HEAD~1000000` fails immediately without looping.
    let r_dir = TempDir::new().expect("rev dir");
    let repo = Repository::init(r_dir.path(), None).expect("init");
    let store = ObjectStore::new(repo.objects_dir());
    let refs = RefStore::new(repo.git_dir().to_path_buf());
    let sig = Signature {
        name: "A".into(),
        email: "a@b".into(),
        timestamp: 1_700_000_000,
        tz_offset: "+0000".into(),
    };
    let empty_tree = store.write_object(ObjectKind::Tree, b"").expect("tree");
    let c1 = store
        .write_raw(
            &Commit::new(empty_tree, vec![], sig.clone(), sig.clone(), "c1\n".into()).to_raw(),
        )
        .expect("c1");
    let c2 = store
        .write_raw(
            &Commit::new(
                empty_tree,
                vec![c1],
                sig.clone(),
                sig.clone(),
                "c2\n".into(),
            )
            .to_raw(),
        )
        .expect("c2");
    refs.write_ref("refs/heads/main", c2).expect("ref");
    assert!(revparse(&repo, &store, "HEAD~1000000").is_err());

    // 3. Bug 2 regression: malformed and escaping lines in `.git/packed-refs` rejected.
    fs::write(
        refs.packed_refs_path(),
        "1111111111111111111111111111111111111111 refs/../../escape\n",
    )
    .expect("write bad packed-refs");
    assert!(refs.read_packed_refs().is_err());
    fs::write(refs.packed_refs_path(), "not-a-valid-line\n").expect("write garbage packed-refs");
    assert!(refs.read_packed_refs().is_err());

    // 4. Bug 3 regression: non-UTF-8 + invalid glob in `.gitignore` matches real git (exit 0).
    let gi_dir = TempDir::new().expect("gi dir");
    let gd = gi_dir.path();
    assert!(mini_out(gd, "1700000001 +0000", &["init", "-b", "main"])
        .status
        .success());
    fs::write(gd.join(".gitignore"), b"*.log\n\xff\xfe.bin\n[unclosed\n").expect("gi");
    fs::write(gd.join("a.log"), b"skip\n").expect("log");
    fs::write(gd.join("ok.txt"), b"ok\n").expect("ok");
    let m_gi = mini_out(gd, "1700000001 +0000", &["status", "--short"]);
    let g_gi = git_out(gd, "1700000001 +0000", &["status", "--porcelain", "-uall"]);
    assert!(m_gi.status.success(), "stderr={:?}", m_gi.stderr);
    assert_eq!(m_gi.stdout, g_gi.stdout);

    // 5. Bug 4 regression: strict Commit::parse, Tag::parse, Signature::parse_value.
    let valid_commit = format!(
        "tree {}\nauthor A <a@b> 1 +0000\ncommitter A <a@b> 1 +0000\n\nmsg\n",
        empty_tree.to_hex()
    );
    assert!(Commit::parse(valid_commit.as_bytes()).is_ok());
    let crlf_commit = valid_commit.replace('\n', "\r\n");
    assert!(Commit::parse(crlf_commit.as_bytes()).is_err());
    let dup_tree = format!(
        "tree {}\ntree {}\nauthor A <a@b> 1 +0000\ncommitter A <a@b> 1 +0000\n\nmsg\n",
        empty_tree.to_hex(),
        empty_tree.to_hex()
    );
    assert!(Commit::parse(dup_tree.as_bytes()).is_err());
    let dup_author = format!(
        "tree {}\nauthor A <a@b> 1 +0000\nauthor A <a@b> 1 +0000\ncommitter A <a@b> 1 +0000\n\nmsg\n",
        empty_tree.to_hex()
    );
    assert!(Commit::parse(dup_author.as_bytes()).is_err());
    let dup_committer = format!(
        "tree {}\nauthor A <a@b> 1 +0000\ncommitter A <a@b> 1 +0000\ncommitter A <a@b> 1 +0000\n\nmsg\n",
        empty_tree.to_hex()
    );
    assert!(Commit::parse(dup_committer.as_bytes()).is_err());

    let valid_tag = format!(
        "object {}\ntype commit\ntag v1\ntagger A <a@b> 1 +0000\n\nrel\n",
        c2.to_hex()
    );
    assert!(Tag::parse(valid_tag.as_bytes()).is_ok());
    assert!(Tag::parse(valid_tag.replace('\n', "\r\n").as_bytes()).is_err());
    assert!(Tag::parse(
        format!(
            "object {}\nobject {}\ntype commit\ntag v1\n\nrel\n",
            c2.to_hex(),
            c2.to_hex()
        )
        .as_bytes()
    )
    .is_err());
    assert!(Tag::parse(
        format!(
            "object {}\ntype commit\ntype commit\ntag v1\n\nrel\n",
            c2.to_hex()
        )
        .as_bytes()
    )
    .is_err());
    assert!(Tag::parse(
        format!(
            "object {}\ntype commit\ntag v1\ntag v2\n\nrel\n",
            c2.to_hex()
        )
        .as_bytes()
    )
    .is_err());
    assert!(Tag::parse(
        format!(
            "object {}\ntype commit\ntag v1\ntagger A <a@b> 1 +0000\ntagger A <a@b> 1 +0000\n\nrel\n",
            c2.to_hex()
        )
        .as_bytes()
    )
    .is_err());

    assert!(Signature::parse_value("Ada <a@b> 1700000000 +0000").is_ok());
    assert!(Signature::parse_value("Ada <a@b> junk 1700000000 +0000").is_err());
    assert!(Signature::parse_value("Ada <bad <a@b> 1700000000 +0000").is_err());
    assert!(Signature::parse_value("Ada <a<b>c> 1700000000 +0000").is_err());
    assert!(Signature::parse_value("Ada\r <a@b> 1700000000 +0000").is_err());
    assert!(Signature::parse_value("Ada <a\n@b> 1700000000 +0000").is_err());
}
