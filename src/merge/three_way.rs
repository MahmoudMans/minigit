use crate::diff::{is_binary, myers_ses, split_lines_keep_newline, IndexedEdit};

/// Result of a line-level 3-way merge on a single file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeOutcome {
    pub content: Vec<u8>,
    pub has_conflicts: bool,
}

#[derive(Debug, Clone, Copy)]
struct BaseChange {
    b_start: usize,
    b_end: usize,
    s_start: usize,
    s_end: usize,
}

/// Perform a line-level 3-way merge using Myers diff between `base -> ours` and `base -> theirs`.
/// Conflict regions use standard Git markers (`<<<<<<< HEAD`, `=======`, `>>>>>>> <their_label>`).
pub fn merge_bytes(base: &[u8], ours: &[u8], theirs: &[u8], their_label: &str) -> MergeOutcome {
    if ours == theirs || theirs == base {
        return MergeOutcome {
            content: ours.to_vec(),
            has_conflicts: false,
        };
    }
    if ours == base {
        return MergeOutcome {
            content: theirs.to_vec(),
            has_conflicts: false,
        };
    }
    if is_binary(base) || is_binary(ours) || is_binary(theirs) {
        return MergeOutcome {
            content: ours.to_vec(),
            has_conflicts: true,
        };
    }

    let base_lines = split_lines_keep_newline(base);
    let ours_lines = split_lines_keep_newline(ours);
    let theirs_lines = split_lines_keep_newline(theirs);

    let o_changes = collect_changes(&myers_ses(&base_lines, &ours_lines));
    let t_changes = collect_changes(&myers_ses(&base_lines, &theirs_lines));

    let mut out = Vec::with_capacity(ours.len().max(theirs.len()) + 64);
    let mut has_conflicts = false;

    let mut b_pos = 0usize;
    let mut oi = 0usize;
    let mut ti = 0usize;

    while oi < o_changes.len() || ti < t_changes.len() {
        let next_o = o_changes.get(oi).map(|c| c.b_start);
        let next_t = t_changes.get(ti).map(|c| c.b_start);
        let cluster_start = match (next_o, next_t) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => break,
        };

        // Emit unchanged base lines before this cluster.
        append_lines(&mut out, &base_lines, b_pos, cluster_start);

        let mut cluster_end = cluster_start;
        let o_from = oi;
        let t_from = ti;
        loop {
            let mut extended = false;
            if let Some(c) = o_changes.get(oi) {
                if c.b_start <= cluster_end {
                    cluster_end = cluster_end.max(c.b_end);
                    oi += 1;
                    extended = true;
                }
            }
            if let Some(c) = t_changes.get(ti) {
                if c.b_start <= cluster_end {
                    cluster_end = cluster_end.max(c.b_end);
                    ti += 1;
                    extended = true;
                }
            }
            if !extended {
                break;
            }
        }

        let base_chunk = slice_lines(&base_lines, cluster_start, cluster_end);
        let ours_chunk = apply_changes(
            &base_lines,
            &ours_lines,
            cluster_start,
            cluster_end,
            o_changes.get(o_from..oi).unwrap_or(&[]),
        );
        let theirs_chunk = apply_changes(
            &base_lines,
            &theirs_lines,
            cluster_start,
            cluster_end,
            t_changes.get(t_from..ti).unwrap_or(&[]),
        );

        if ours_chunk == theirs_chunk || theirs_chunk == base_chunk {
            append_chunks(&mut out, &ours_chunk);
        } else if ours_chunk == base_chunk {
            append_chunks(&mut out, &theirs_chunk);
        } else {
            has_conflicts = true;
            out.extend_from_slice(b"<<<<<<< HEAD\n");
            append_chunks_ensure_nl(&mut out, &ours_chunk);
            out.extend_from_slice(b"=======\n");
            append_chunks_ensure_nl(&mut out, &theirs_chunk);
            out.extend_from_slice(b">>>>>>> ");
            out.extend_from_slice(their_label.as_bytes());
            out.push(b'\n');
        }

        b_pos = cluster_end;
    }

    append_lines(&mut out, &base_lines, b_pos, base_lines.len());

    MergeOutcome {
        content: out,
        has_conflicts,
    }
}

fn collect_changes(edits: &[IndexedEdit]) -> Vec<BaseChange> {
    let mut changes = Vec::new();
    let mut b_pos = 0usize;
    let mut s_pos = 0usize;
    let mut i = 0usize;

    while i < edits.len() {
        if matches!(edits.get(i), Some(IndexedEdit::Equal(_, _))) {
            b_pos += 1;
            s_pos += 1;
            i += 1;
            continue;
        }
        let b_start = b_pos;
        let s_start = s_pos;
        while let Some(e) = edits.get(i) {
            match e {
                IndexedEdit::Equal(_, _) => break,
                IndexedEdit::Delete(_) => b_pos += 1,
                IndexedEdit::Insert(_) => s_pos += 1,
            }
            i += 1;
        }
        changes.push(BaseChange {
            b_start,
            b_end: b_pos,
            s_start,
            s_end: s_pos,
        });
    }
    changes
}

fn slice_lines<'a>(lines: &[&'a [u8]], start: usize, end: usize) -> Vec<&'a [u8]> {
    lines.get(start..end).unwrap_or(&[]).to_vec()
}

fn apply_changes<'a>(
    base_lines: &[&'a [u8]],
    side_lines: &[&'a [u8]],
    cluster_start: usize,
    cluster_end: usize,
    changes: &[BaseChange],
) -> Vec<&'a [u8]> {
    let mut out = Vec::new();
    let mut b_pos = cluster_start;
    for c in changes {
        if c.b_start > b_pos {
            out.extend_from_slice(base_lines.get(b_pos..c.b_start).unwrap_or(&[]));
        }
        out.extend_from_slice(side_lines.get(c.s_start..c.s_end).unwrap_or(&[]));
        b_pos = c.b_end;
    }
    if cluster_end > b_pos {
        out.extend_from_slice(base_lines.get(b_pos..cluster_end).unwrap_or(&[]));
    }
    out
}

fn append_lines(out: &mut Vec<u8>, lines: &[&[u8]], start: usize, end: usize) {
    for line in lines.get(start..end).unwrap_or(&[]) {
        out.extend_from_slice(line);
    }
}

fn append_chunks(out: &mut Vec<u8>, chunks: &[&[u8]]) {
    for chunk in chunks {
        out.extend_from_slice(chunk);
    }
}

fn append_chunks_ensure_nl(out: &mut Vec<u8>, chunks: &[&[u8]]) {
    for chunk in chunks {
        out.extend_from_slice(chunk);
    }
    if let Some(last) = chunks.last() {
        if !last.ends_with(b"\n") {
            out.push(b'\n');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_overlapping_changes_merge_cleanly() {
        let base = b"1\n2\n3\n4\n5\n";
        let ours = b"ONE\n2\n3\n4\n5\n";
        let theirs = b"1\n2\n3\n4\nFIVE\n";
        let res = merge_bytes(base, ours, theirs, "feature");
        assert!(!res.has_conflicts);
        assert_eq!(res.content, b"ONE\n2\n3\n4\nFIVE\n");
    }

    #[test]
    fn convergent_identical_edits_auto_resolve() {
        let base = b"a\nb\nc\n";
        let both = b"a\nB\nc\n";
        let res = merge_bytes(base, both, both, "topic");
        assert!(!res.has_conflicts);
        assert_eq!(res.content, both);
    }

    #[test]
    fn overlapping_edit_produces_standard_markers() {
        let base = b"head\nmid\ntail\n";
        let ours = b"head\nours\ntail\n";
        let theirs = b"head\ntheirs\ntail\n";
        let res = merge_bytes(base, ours, theirs, "feature");
        assert!(res.has_conflicts);
        assert_eq!(
            String::from_utf8_lossy(&res.content),
            "head\n<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> feature\ntail\n"
        );
    }

    #[test]
    fn missing_trailing_newline_in_conflict() {
        let base = b"alpha";
        let ours = b"ours";
        let theirs = b"theirs";
        let res = merge_bytes(base, ours, theirs, "side");
        assert!(res.has_conflicts);
        assert_eq!(
            String::from_utf8_lossy(&res.content),
            "<<<<<<< HEAD\nours\n=======\ntheirs\n>>>>>>> side\n"
        );
    }

    #[test]
    fn binary_conflict_returns_ours_flagged() {
        let res = merge_bytes(b"\x00a", b"\x00b", b"\x00c", "bin");
        assert!(res.has_conflicts);
        assert_eq!(res.content, b"\x00b");
    }
}
