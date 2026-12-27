use crate::error::{MiniGitError, Result};

/// Maximum copy size encoded by a decoded size field of `0`.
pub const DELTA_COPY_ZERO_SIZE: usize = 0x10000; // 64 KiB

/// Apply a Git binary delta stream onto `source`, returning the reconstructed target bytes.
/// Zero-panic: validates varints, source/target sizes, bounds, and rejects reserved opcode `0`.
pub fn apply_delta(source: &[u8], delta: &[u8]) -> Result<Vec<u8>> {
    let mut pos = 0usize;
    let source_size = decode_le_varint(delta, &mut pos)?;
    let target_size = decode_le_varint(delta, &mut pos)?;

    if source_size != source.len() as u64 {
        return Err(MiniGitError::CorruptDelta(format!(
            "source size mismatch: delta expects {source_size}, got {}",
            source.len()
        )));
    }
    let expected_target: usize = target_size
        .try_into()
        .map_err(|_| MiniGitError::CorruptDelta("target size exceeds addressable memory".into()))?;
    let mut target = Vec::with_capacity(expected_target.min(1 << 20));

    while pos < delta.len() {
        let cmd = read_u8(delta, &mut pos)?;
        if cmd == 0 {
            return Err(MiniGitError::CorruptDelta(
                "reserved delta opcode 0x00 is invalid".into(),
            ));
        }

        if cmd & 0x80 != 0 {
            let mut offset = 0usize;
            if cmd & 0x01 != 0 {
                offset |= usize::from(read_u8(delta, &mut pos)?);
            }
            if cmd & 0x02 != 0 {
                offset |= usize::from(read_u8(delta, &mut pos)?) << 8;
            }
            if cmd & 0x04 != 0 {
                offset |= usize::from(read_u8(delta, &mut pos)?) << 16;
            }
            if cmd & 0x08 != 0 {
                offset |= usize::from(read_u8(delta, &mut pos)?) << 24;
            }

            let mut size = 0usize;
            if cmd & 0x10 != 0 {
                size |= usize::from(read_u8(delta, &mut pos)?);
            }
            if cmd & 0x20 != 0 {
                size |= usize::from(read_u8(delta, &mut pos)?) << 8;
            }
            if cmd & 0x40 != 0 {
                size |= usize::from(read_u8(delta, &mut pos)?) << 16;
            }
            if size == 0 {
                size = DELTA_COPY_ZERO_SIZE;
            }

            let end = offset
                .checked_add(size)
                .ok_or_else(|| MiniGitError::CorruptDelta("copy range overflow".into()))?;
            let chunk = source.get(offset..end).ok_or_else(|| {
                MiniGitError::CorruptDelta(format!(
                    "copy range {offset}..{end} out of bounds for source length {}",
                    source.len()
                ))
            })?;
            if target
                .len()
                .checked_add(size)
                .is_none_or(|n| n > expected_target)
            {
                return Err(MiniGitError::CorruptDelta(
                    "delta copy exceeds declared target size".into(),
                ));
            }
            target.extend_from_slice(chunk);
        } else {
            let lit_len = usize::from(cmd);
            let end = pos
                .checked_add(lit_len)
                .ok_or_else(|| MiniGitError::CorruptDelta("insert range overflow".into()))?;
            let lit = delta
                .get(pos..end)
                .ok_or_else(|| MiniGitError::CorruptDelta("truncated insert literal".into()))?;
            if target
                .len()
                .checked_add(lit_len)
                .is_none_or(|n| n > expected_target)
            {
                return Err(MiniGitError::CorruptDelta(
                    "delta insert exceeds declared target size".into(),
                ));
            }
            target.extend_from_slice(lit);
            pos = end;
        }
    }

    if target.len() != expected_target {
        return Err(MiniGitError::CorruptDelta(format!(
            "target size mismatch: expected {expected_target}, produced {}",
            target.len()
        )));
    }
    Ok(target)
}

/// Decode Git's `OFS_DELTA` big-endian negative offset varint:
/// `val = ((val + 1) << 7) | (next & 0x7F)`.
/// Returns `(distance, bytes_consumed)`.
pub fn decode_ofs_delta_varint(data: &[u8], start: usize) -> Result<(u64, usize)> {
    let mut pos = start;
    let mut b = *data
        .get(pos)
        .ok_or_else(|| MiniGitError::CorruptPack("truncated OFS_DELTA varint".into()))?;
    pos = pos
        .checked_add(1)
        .ok_or_else(|| MiniGitError::CorruptPack("OFS_DELTA offset overflow".into()))?;
    let mut val = u64::from(b & 0x7F);

    while b & 0x80 != 0 {
        b = *data
            .get(pos)
            .ok_or_else(|| MiniGitError::CorruptPack("truncated OFS_DELTA continuation".into()))?;
        pos = pos
            .checked_add(1)
            .ok_or_else(|| MiniGitError::CorruptPack("OFS_DELTA offset overflow".into()))?;
        val = val
            .checked_add(1)
            .and_then(|v| v.checked_mul(1 << 7))
            .map(|v| v | u64::from(b & 0x7F))
            .ok_or_else(|| MiniGitError::CorruptPack("OFS_DELTA varint overflow".into()))?;
    }

    Ok((val, pos - start))
}

/// Encode a positive distance into Git's `OFS_DELTA` big-endian varint representation.
pub fn encode_ofs_delta_varint(distance: u64) -> Vec<u8> {
    let mut buf = Vec::with_capacity(10);
    let mut n = distance;
    buf.push((n & 0x7F) as u8);
    while n >= 0x80 {
        n = (n >> 7) - 1;
        buf.push((0x80 | (n & 0x7F)) as u8);
    }
    buf.reverse();
    buf
}

fn decode_le_varint(data: &[u8], pos: &mut usize) -> Result<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    loop {
        let b = read_u8(data, pos)?;
        if shift >= 64 {
            return Err(MiniGitError::CorruptDelta("varint overflow".into()));
        }
        let low = u64::from(b & 0x7F);
        if low > (u64::MAX >> shift) {
            return Err(MiniGitError::CorruptDelta("varint overflow".into()));
        }
        val |= low << shift;
        if b & 0x80 == 0 {
            return Ok(val);
        }
        shift += 7;
    }
}

fn read_u8(data: &[u8], pos: &mut usize) -> Result<u8> {
    let b = *data
        .get(*pos)
        .ok_or_else(|| MiniGitError::CorruptDelta("unexpected end of delta stream".into()))?;
    *pos = pos
        .checked_add(1)
        .ok_or_else(|| MiniGitError::CorruptDelta("delta cursor overflow".into()))?;
    Ok(b)
}

const DELTA_BLOCK_LEN: usize = 16;

/// Produce a Git binary delta transforming `source` into `target` using a 16-byte block
/// hash index. Emits copy chunks `<= 0x10000` (encoding `0x10000` with size = 0) and insert
/// chunks `<= 127` bytes.
pub fn create_delta(source: &[u8], target: &[u8]) -> Vec<u8> {
    use std::collections::HashMap;

    let mut out = Vec::with_capacity(target.len().min(4096) + 16);
    encode_le_varint(source.len() as u64, &mut out);
    encode_le_varint(target.len() as u64, &mut out);

    if source.len() < DELTA_BLOCK_LEN || source.len() > u32::MAX as usize {
        emit_insert(&mut out, target);
        return out;
    }

    // Index 16-byte blocks across the full `source` using adaptive stride when > 1 MiB.
    let mut index: HashMap<u64, usize> = HashMap::new();
    let max_entries = 65_536usize;
    let max_span = max_entries * DELTA_BLOCK_LEN;
    let stride_blocks = source.len().div_ceil(max_span).max(1);
    let step = stride_blocks * DELTA_BLOCK_LEN;
    let mut s_pos = 0usize;
    while s_pos + DELTA_BLOCK_LEN <= source.len() && index.len() < max_entries {
        if let Some(block) = source.get(s_pos..s_pos + DELTA_BLOCK_LEN) {
            let h = fnv1a_64(block);
            index.entry(h).or_insert(s_pos);
        }
        s_pos = s_pos.saturating_add(step);
    }

    let mut pending_insert: Vec<u8> = Vec::new();
    let mut t_pos = 0usize;

    while t_pos < target.len() {
        let mut matched: Option<(usize, usize)> = None;
        if t_pos + DELTA_BLOCK_LEN <= target.len() {
            if let Some(block) = target.get(t_pos..t_pos + DELTA_BLOCK_LEN) {
                if let Some(&src_off) = index.get(&fnv1a_64(block)) {
                    if source.get(src_off..src_off + DELTA_BLOCK_LEN) == Some(block) {
                        let mut len = DELTA_BLOCK_LEN;
                        while src_off + len < source.len()
                            && t_pos + len < target.len()
                            && source.get(src_off + len) == target.get(t_pos + len)
                        {
                            len += 1;
                        }
                        matched = Some((src_off, len));
                    }
                }
            }
        }

        if let Some((src_off, len)) = matched {
            if !pending_insert.is_empty() {
                emit_insert(&mut out, &pending_insert);
                pending_insert.clear();
            }
            emit_copy(&mut out, src_off, len);
            t_pos += len;
        } else {
            if let Some(&b) = target.get(t_pos) {
                pending_insert.push(b);
                if pending_insert.len() == 127 {
                    emit_insert(&mut out, &pending_insert);
                    pending_insert.clear();
                }
            }
            t_pos += 1;
        }
    }

    if !pending_insert.is_empty() {
        emit_insert(&mut out, &pending_insert);
    }
    out
}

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

fn emit_insert(out: &mut Vec<u8>, bytes: &[u8]) {
    for chunk in bytes.chunks(127) {
        out.push(chunk.len() as u8);
        out.extend_from_slice(chunk);
    }
}

fn emit_copy(out: &mut Vec<u8>, mut offset: usize, mut remaining: usize) {
    while remaining > 0 {
        let chunk = remaining.min(DELTA_COPY_ZERO_SIZE);
        let enc_size = if chunk == DELTA_COPY_ZERO_SIZE {
            0usize
        } else {
            chunk
        };
        let mut cmd = 0x80u8;
        let mut operands = Vec::with_capacity(7);
        for (bit, shift) in [(0x01u8, 0), (0x02, 8), (0x04, 16), (0x08, 24)] {
            let b = ((offset >> shift) & 0xFF) as u8;
            if b != 0 {
                cmd |= bit;
                operands.push(b);
            }
        }
        for (bit, shift) in [(0x10u8, 0), (0x20, 8), (0x40, 16)] {
            let b = ((enc_size >> shift) & 0xFF) as u8;
            if b != 0 {
                cmd |= bit;
                operands.push(b);
            }
        }
        out.push(cmd);
        out.extend_from_slice(&operands);
        offset += chunk;
        remaining -= chunk;
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}
