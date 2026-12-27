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
            target.extend_from_slice(chunk);
        } else {
            let lit_len = usize::from(cmd);
            let end = pos
                .checked_add(lit_len)
                .ok_or_else(|| MiniGitError::CorruptDelta("insert range overflow".into()))?;
            let lit = delta
                .get(pos..end)
                .ok_or_else(|| MiniGitError::CorruptDelta("truncated insert literal".into()))?;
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
            .and_then(|v| v.checked_shl(7))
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
        let shifted = low
            .checked_shl(shift)
            .ok_or_else(|| MiniGitError::CorruptDelta("varint shift overflow".into()))?;
        val |= shifted;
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
