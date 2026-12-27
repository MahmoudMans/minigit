use minigit::pack::{apply_delta, decode_ofs_delta_varint, encode_ofs_delta_varint};

fn encode_le_varint(mut n: u64, out: &mut Vec<u8>) {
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

#[test]
fn copy_size_zero_means_64kib() {
    let mut source = vec![0u8; 0x10000 + 16];
    for (i, byte) in source.iter_mut().enumerate() {
        *byte = (i % 251) as u8;
    }
    let mut delta = Vec::new();
    encode_le_varint(source.len() as u64, &mut delta);
    encode_le_varint(0x10000, &mut delta);
    // Copy opcode 0x80: offset=0, size=0 => copy 0x10000 bytes from offset 0.
    delta.push(0x80);

    let result = apply_delta(&source, &delta).expect("apply 64KiB copy");
    assert_eq!(result.len(), 0x10000);
    assert_eq!(result, source[..0x10000]);
}

#[test]
fn mixed_copy_and_insert_instructions() {
    let source = b"The quick brown fox jumps over the lazy dog.";
    let mut delta = Vec::new();
    encode_le_varint(source.len() as u64, &mut delta);
    let expected = b"The slow brown fox leaps over the lazy dog!";
    encode_le_varint(expected.len() as u64, &mut delta);

    // Copy "The " (offset=0, size=4)
    delta.extend_from_slice(&[0x80 | 0x10, 4]);
    // Insert "slow"
    delta.push(4);
    delta.extend_from_slice(b"slow");
    // Copy " brown fox " (offset=9, size=11)
    delta.extend_from_slice(&[0x80 | 0x01 | 0x10, 9, 11]);
    // Insert "leaps"
    delta.push(5);
    delta.extend_from_slice(b"leaps");
    // Copy " over the lazy dog" (offset=25, size=18)
    delta.extend_from_slice(&[0x80 | 0x01 | 0x10, 25, 18]);
    // Insert "!"
    delta.push(1);
    delta.push(b'!');

    assert_eq!(apply_delta(source, &delta).expect("apply"), expected);
}

#[test]
fn rejects_cmd_zero_and_malformed_inputs() {
    let source = b"hello";

    // Reserved opcode 0x00
    let mut d_zero = Vec::new();
    encode_le_varint(5, &mut d_zero);
    encode_le_varint(5, &mut d_zero);
    d_zero.push(0x00);
    assert!(apply_delta(source, &d_zero).is_err());

    // Source size mismatch
    let mut d_src = Vec::new();
    encode_le_varint(99, &mut d_src);
    encode_le_varint(0, &mut d_src);
    assert!(apply_delta(source, &d_src).is_err());

    // Out-of-bounds copy
    let mut d_oob = Vec::new();
    encode_le_varint(5, &mut d_oob);
    encode_le_varint(10, &mut d_oob);
    d_oob.extend_from_slice(&[0x80 | 0x10, 10]);
    assert!(apply_delta(source, &d_oob).is_err());

    // Truncated insert
    let mut d_ins = Vec::new();
    encode_le_varint(5, &mut d_ins);
    encode_le_varint(5, &mut d_ins);
    d_ins.extend_from_slice(&[5, b'a', b'b']);
    assert!(apply_delta(source, &d_ins).is_err());

    // Target size mismatch
    let mut d_tgt = Vec::new();
    encode_le_varint(5, &mut d_tgt);
    encode_le_varint(3, &mut d_tgt);
    d_tgt.extend_from_slice(&[1, b'x']);
    assert!(apply_delta(source, &d_tgt).is_err());
}

#[test]
fn ofs_delta_varint_round_trips() {
    for &dist in &[
        0u64,
        1,
        127,
        128,
        129,
        16_511,
        16_512,
        16_513,
        1_000_000,
        u32::MAX as u64,
    ] {
        let enc = encode_ofs_delta_varint(dist);
        let (dec, consumed) = decode_ofs_delta_varint(&enc, 0).expect("decode");
        assert_eq!(dec, dist, "mismatch for {dist}");
        assert_eq!(consumed, enc.len());
    }
    // Truncated continuation must error cleanly.
    assert!(decode_ofs_delta_varint(&[0x80], 0).is_err());
}
