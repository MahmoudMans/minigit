use flate2::write::ZlibEncoder;
use flate2::{Compression, Crc};
use minigit::error::MiniGitError;
use minigit::index::{Index, IndexEntry};
use minigit::objects::{ObjectKind, ObjectStore, Oid, RawObject, Tree, TreeMode};
use minigit::pack::packfile::parse_entry_header;
use minigit::pack::writer::encode_entry_header;
use minigit::pack::{
    apply_delta, decode_ofs_delta_varint, encode_ofs_delta_varint, PackFile, PackIndex,
    MAX_DELTA_DEPTH,
};
use minigit::repo::Repository;
use minigit::revparse::revparse;
use std::fs;
use tempfile::TempDir;

fn zlib(bytes: &[u8]) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    use std::io::Write;
    enc.write_all(bytes).expect("write zlib");
    enc.finish().expect("finish zlib")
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

fn seal_idx_v2(entries: &[(Oid, u32, u64)], pack_sha: Oid) -> Vec<u8> {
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
    for (_, _, off) in &sorted {
        out.extend_from_slice(&(*off as u32).to_be_bytes());
    }
    out.extend_from_slice(pack_sha.as_bytes());
    let idx_sha = Oid::hash_bytes(&out);
    out.extend_from_slice(idx_sha.as_bytes());
    out
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut c = Crc::new();
    c.update(bytes);
    c.sum()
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

#[test]
fn index_v2_truncation_and_corruption_never_panic() {
    let mut idx = Index::new();
    idx.upsert(IndexEntry::from_tree_entry(
        "a.txt",
        TreeMode::Regular,
        Oid::ZERO,
        0,
    ));
    idx.upsert(IndexEntry::from_tree_entry(
        "b.txt",
        TreeMode::Regular,
        Oid::ZERO,
        0,
    ));
    let valid = idx.serialize().expect("serialize");
    for len in 0..valid.len() {
        assert!(Index::parse(&valid[..len]).is_err(), "len={len}");
    }

    // Huge entry_count with valid checksum.
    let mut huge = b"DIRC".to_vec();
    huge.extend_from_slice(&2u32.to_be_bytes());
    huge.extend_from_slice(&u32::MAX.to_be_bytes());
    let sha = Oid::hash_bytes(&huge);
    huge.extend_from_slice(sha.as_bytes());
    assert!(Index::parse(&huge).is_err());

    // Mismatched flags path length hint.
    let mut bad_hint = valid[..valid.len() - 20].to_vec();
    bad_hint[12 + 60..12 + 62].copy_from_slice(&99u16.to_be_bytes());
    let sha2 = Oid::hash_bytes(&bad_hint);
    bad_hint.extend_from_slice(sha2.as_bytes());
    assert!(Index::parse(&bad_hint).is_err());

    // Empty path rejected on serialize.
    let mut empty_idx = Index::new();
    empty_idx.entries.push(IndexEntry::from_tree_entry(
        "",
        TreeMode::Regular,
        Oid::ZERO,
        0,
    ));
    assert!(empty_idx.serialize().is_err());

    // Duplicate (path, stage) rejected on serialize.
    let mut dup_idx = Index::new();
    dup_idx.entries.push(IndexEntry::from_tree_entry(
        "dup",
        TreeMode::Regular,
        Oid::ZERO,
        0,
    ));
    dup_idx.entries.push(IndexEntry::from_tree_entry(
        "dup",
        TreeMode::Regular,
        Oid::ZERO,
        0,
    ));
    assert!(dup_idx.serialize().is_err());

    // Unsorted entries rejected on parse.
    let mut unsorted = valid[..valid.len() - 20].to_vec();
    let e_len = 62 + 5 + (8 - ((62 + 5) % 8));
    let first = unsorted[12..12 + e_len].to_vec();
    let second = unsorted[12 + e_len..12 + 2 * e_len].to_vec();
    unsorted[12..12 + e_len].copy_from_slice(&second);
    unsorted[12 + e_len..12 + 2 * e_len].copy_from_slice(&first);
    let sha3 = Oid::hash_bytes(&unsorted);
    unsorted.extend_from_slice(sha3.as_bytes());
    assert!(Index::parse(&unsorted).is_err());
}

#[test]
fn tree_truncation_and_invalid_entries_never_panic() {
    let mut entry = b"100644 hello\0".to_vec();
    entry.extend_from_slice(Oid::ZERO.as_bytes());
    for len in 1..entry.len() {
        assert!(Tree::parse(&entry[..len]).is_err(), "len={len}");
    }
}

#[test]
fn idx_v2_truncation_and_corruption_never_panic() {
    let o1 = Oid::hash_object(ObjectKind::Blob, b"one");
    let o2 = Oid::hash_object(ObjectKind::Blob, b"two");
    let pack_sha = Oid::hash_bytes(b"pack");
    let valid = seal_idx_v2(&[(o1, 1, 12), (o2, 2, 20)], pack_sha);
    for len in 0..valid.len() {
        assert!(PackIndex::parse(&valid[..len]).is_err(), "len={len}");
    }

    // Unsorted OIDs (with recomputed checksum).
    let (lo, hi) = if o1 < o2 { (o1, o2) } else { (o2, o1) };
    let mut bad = valid[..valid.len() - 20].to_vec();
    bad[1032..1052].copy_from_slice(hi.as_bytes());
    bad[1052..1072].copy_from_slice(lo.as_bytes());
    let sha = Oid::hash_bytes(&bad);
    bad.extend_from_slice(sha.as_bytes());
    assert!(PackIndex::parse(&bad).is_err());

    // 64-bit extended offset index out of bounds.
    let mut oob = valid[..valid.len() - 20].to_vec();
    let off_start = 1032 + 2 * 20 + 2 * 4;
    oob[off_start..off_start + 4].copy_from_slice(&0x8000_0005u32.to_be_bytes());
    let sha2 = Oid::hash_bytes(&oob);
    oob.extend_from_slice(sha2.as_bytes());
    assert!(PackIndex::parse(&oob).is_err());
}

#[test]
fn pack_zlib_bomb_and_huge_size_header_do_not_panic_or_oom() {
    // 2 MiB of zeros compresses to ~2 KiB; declaring u64::MAX must return Err (no capacity overflow!).
    let bomb = vec![0u8; 2 * 1024 * 1024];
    let z = zlib(&bomb);
    let mut entry = encode_entry_header(3, u64::MAX);
    entry.extend_from_slice(&z);
    let (pack_bytes, pack_sha) = seal_pack(1, &entry);
    let fake_oid = Oid::hash_object(ObjectKind::Blob, b"fake");
    let idx_bytes = seal_idx_v2(&[(fake_oid, crc32(&entry), 12)], pack_sha);
    let idx = PackIndex::parse(&idx_bytes).expect("idx");
    let pack =
        PackFile::from_parts("a.idx".into(), "a.pack".into(), idx, pack_bytes).expect("open pack");
    assert!(pack.read_object(fake_oid).is_err());

    // Declaring size 0 with a 2 MiB bomb must fail fast inside inflate loop.
    let mut entry2 = encode_entry_header(3, 0);
    entry2.extend_from_slice(&z);
    let (pack_bytes2, pack_sha2) = seal_pack(1, &entry2);
    let idx_bytes2 = seal_idx_v2(&[(fake_oid, crc32(&entry2), 12)], pack_sha2);
    let idx2 = PackIndex::parse(&idx_bytes2).expect("idx2");
    let pack2 = PackFile::from_parts("b.idx".into(), "b.pack".into(), idx2, pack_bytes2)
        .expect("open pack2");
    assert!(pack2.read_object(fake_oid).is_err());
}

#[test]
fn loose_object_zlib_bomb_and_trailing_garbage_rejected() {
    let dir = TempDir::new().expect("tempdir");
    let store = ObjectStore::new(dir.path().join("objects"));

    // Trailing garbage after valid zlib stream.
    let raw = RawObject::new(ObjectKind::Blob, b"hello".to_vec());
    let oid = raw.oid();
    let mut z = zlib(&raw.frame());
    z.extend_from_slice(b"garbage");
    let p = store.loose_path(oid);
    fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    fs::write(&p, z).expect("write");
    assert!(store.read_object(oid).is_err());

    // Header declares 5 bytes, stream actually decompresses to 200 bytes.
    let mut forged = b"blob 5\0".to_vec();
    forged.extend(std::iter::repeat_n(b'A', 200));
    fs::write(&p, zlib(&forged)).expect("write bomb");
    assert!(store.read_object(oid).is_err());

    // Non-canonical lengths rejected by parse_framed.
    assert!(RawObject::parse_framed(b"blob +5\0hello", None).is_err());
    assert!(RawObject::parse_framed(b"blob 005\0hello", None).is_err());
}

#[test]
fn delta_depth_65_rejected_even_when_depth_64_cached() {
    let base_body = b"base-payload-0123456789".to_vec();
    let base_raw = RawObject::new(ObjectKind::Blob, base_body.clone());
    let base_oid = base_raw.oid();

    let mut body = Vec::new();
    let mut idx_entries = Vec::new();
    let mut prev_offset = 12u64;
    let mut prev_body = base_body;

    // Entry 0: base object (depth 0).
    let mut e0 = encode_entry_header(3, prev_body.len() as u64);
    e0.extend_from_slice(&zlib(&prev_body));
    idx_entries.push((base_oid, crc32(&e0), prev_offset));
    body.extend_from_slice(&e0);

    let mut oid_64 = base_oid;
    let mut oid_65 = base_oid;

    // Entries 1..=65: chain of identity-copy OFS_DELTA entries of depth 1..=65.
    for depth in 1..=(MAX_DELTA_DEPTH + 1) {
        let cur_offset = 12 + body.len() as u64;
        let dist = cur_offset - prev_offset;
        let mut next_body = prev_body.clone();
        next_body.push(b'a' + ((depth % 26) as u8));
        let mut real_delta = Vec::new();
        le_varint(prev_body.len() as u64, &mut real_delta);
        le_varint(next_body.len() as u64, &mut real_delta);
        real_delta.extend_from_slice(&[0x80 | 0x10, prev_body.len() as u8]);
        real_delta.extend_from_slice(&[1, b'a' + ((depth % 26) as u8)]);
        let mut real_entry = encode_entry_header(6, real_delta.len() as u64);
        real_entry.extend_from_slice(&encode_ofs_delta_varint(dist));
        real_entry.extend_from_slice(&zlib(&real_delta));
        let real_oid = Oid::hash_object(ObjectKind::Blob, &next_body);

        idx_entries.push((real_oid, crc32(&real_entry), cur_offset));
        body.extend_from_slice(&real_entry);
        prev_offset = cur_offset;
        prev_body = next_body;
        if depth == MAX_DELTA_DEPTH {
            oid_64 = real_oid;
        } else if depth == MAX_DELTA_DEPTH + 1 {
            oid_65 = real_oid;
        }
    }

    let (pack_bytes, pack_sha) = seal_pack((MAX_DELTA_DEPTH + 2) as u32, &body);
    let idx_bytes = seal_idx_v2(&idx_entries, pack_sha);
    let idx = PackIndex::parse(&idx_bytes).expect("idx");
    let pack =
        PackFile::from_parts("d.idx".into(), "d.pack".into(), idx, pack_bytes).expect("open pack");

    // Cache depth 64 first — succeeds!
    assert!(pack.read_object(oid_64).expect("d64 ok").is_some());
    // Depth 65 MUST still fail with DeltaDepthExceeded(64) even with d64 cached!
    assert!(matches!(
        pack.read_object(oid_65),
        Err(MiniGitError::DeltaDepthExceeded(MAX_DELTA_DEPTH))
    ));
    assert!(matches!(
        pack.verify(),
        Err(MiniGitError::DeltaDepthExceeded(MAX_DELTA_DEPTH))
    ));
}

#[test]
fn pack_cycles_gaps_crc_and_oid_mismatch_rejected() {
    // 1. 2-node REF_DELTA cycle: A -> B -> A
    let o_a = Oid::from_hex("1111111111111111111111111111111111111111").expect("oa");
    let o_b = Oid::from_hex("2222222222222222222222222222222222222222").expect("ob");
    let mut d_ab = Vec::new();
    le_varint(0, &mut d_ab);
    le_varint(0, &mut d_ab);
    let mut e_a = encode_entry_header(7, d_ab.len() as u64);
    e_a.extend_from_slice(o_b.as_bytes());
    e_a.extend_from_slice(&zlib(&d_ab));
    let mut e_b = encode_entry_header(7, d_ab.len() as u64);
    e_b.extend_from_slice(o_a.as_bytes());
    e_b.extend_from_slice(&zlib(&d_ab));
    let mut cyc_body = e_a.clone();
    let off_b = 12 + e_a.len() as u64;
    cyc_body.extend_from_slice(&e_b);
    let (cyc_pack, cyc_sha) = seal_pack(2, &cyc_body);
    let cyc_idx = PackIndex::parse(&seal_idx_v2(
        &[(o_a, crc32(&e_a), 12), (o_b, crc32(&e_b), off_b)],
        cyc_sha,
    ))
    .expect("cyc idx");
    let pack =
        PackFile::from_parts("c.idx".into(), "c.pack".into(), cyc_idx, cyc_pack).expect("open cyc");
    let err = pack.read_object(o_a).expect_err("must detect cycle");
    assert!(matches!(err, MiniGitError::CorruptPack(_)), "{err:?}");

    // 2. Self-referencing OFS_DELTA (distance = 0)
    let mut e_self = encode_entry_header(6, d_ab.len() as u64);
    e_self.extend_from_slice(&encode_ofs_delta_varint(0));
    e_self.extend_from_slice(&zlib(&d_ab));
    let (s_pack, s_sha) = seal_pack(1, &e_self);
    let s_idx = PackIndex::parse(&seal_idx_v2(&[(o_a, crc32(&e_self), 12)], s_sha)).expect("sidx");
    let sp = PackFile::from_parts("s.idx".into(), "s.pack".into(), s_idx, s_pack).expect("sp");
    assert!(sp.read_object(o_a).is_err());

    // 3. Unindexed trailing byte gap caught by verify()
    let raw = RawObject::new(ObjectKind::Blob, b"hi".to_vec());
    let mut e_hi = encode_entry_header(3, 2);
    e_hi.extend_from_slice(&zlib(b"hi"));
    let mut gap_body = e_hi.clone();
    gap_body.push(0xAA);
    let (g_pack, g_sha) = seal_pack(1, &gap_body);
    let g_idx =
        PackIndex::parse(&seal_idx_v2(&[(raw.oid(), crc32(&e_hi), 12)], g_sha)).expect("gidx");
    let gp = PackFile::from_parts("g.idx".into(), "g.pack".into(), g_idx, g_pack).expect("gp");
    assert!(gp.verify().is_err());

    // 4. Forged OID mismatch caught even by read_object()
    let (f_pack, f_sha) = seal_pack(1, &e_hi);
    let f_idx = PackIndex::parse(&seal_idx_v2(&[(o_a, crc32(&e_hi), 12)], f_sha)).expect("fidx");
    let fp = PackFile::from_parts("f.idx".into(), "f.pack".into(), f_idx, f_pack).expect("fp");
    assert!(fp.read_object(o_a).is_err());

    // 5. Corrupt CRC32 caught by verify()
    let (cr_pack, cr_sha) = seal_pack(1, &e_hi);
    let cr_idx = PackIndex::parse(&seal_idx_v2(
        &[(raw.oid(), crc32(&e_hi) ^ 0xDEAD_BEEF, 12)],
        cr_sha,
    ))
    .expect("cridx");
    let crp =
        PackFile::from_parts("cr.idx".into(), "cr.pack".into(), cr_idx, cr_pack).expect("crp");
    assert!(crp.verify().is_err());
}

#[test]
fn delta_copy_amplification_and_varint_overflow_rejected() {
    // Copy amplification: expected_target = 0, but delta tries to copy 64 KiB via 0x80.
    let source = vec![1u8; 0x10000];
    let mut delta = Vec::new();
    le_varint(source.len() as u64, &mut delta);
    le_varint(0, &mut delta);
    delta.extend(std::iter::repeat_n(0x80u8, 64));
    assert!(apply_delta(&source, &delta).is_err());

    // LE varint overflow at shift == 63 with low = 2 (represents 2^64).
    let mut ovf_delta = vec![0x80u8; 9];
    ovf_delta.push(0x02);
    assert!(apply_delta(b"", &ovf_delta).is_err());

    // OFS_DELTA 10-byte u64 overflow.
    let mut ofs_ovf = vec![0xFFu8; 10];
    ofs_ovf.push(0x00);
    assert!(decode_ofs_delta_varint(&ofs_ovf, 0).is_err());

    // Pack entry header overflow at shift == 60 with non-zero top bits.
    let mut hdr_ovf = vec![0xB0u8]; // type 3, MSB set
    hdr_ovf.extend(std::iter::repeat_n(0x80u8, 8));
    hdr_ovf.push(0x10u8); // shift == 60, bits 4..=6 overflow u64
    assert!(parse_entry_header(&hdr_ovf, 0).is_err());
}

#[test]
fn revparse_non_ascii_after_caret_no_panic() {
    let dir = TempDir::new().expect("tempdir");
    let repo = Repository::init(dir.path(), None).expect("init");
    let store = ObjectStore::new(repo.objects_dir());
    assert!(revparse(&repo, &store, "HEAD^é").is_err());
    assert!(revparse(&repo, &store, "HEAD~é").is_err());
}
