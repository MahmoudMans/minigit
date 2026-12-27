use crate::diff::is_binary;
use crate::diff::myers::{myers_ses, split_lines_keep_newline, IndexedEdit};
use crate::objects::{Oid, TreeMode};
use std::io::Write as _;

pub const DEFAULT_CONTEXT: usize = 3;

/// Input describing one side-by-side file comparison for unified diff rendering.
#[derive(Debug, Clone)]
pub struct FileDiffInput<'a> {
    pub path: &'a str,
    pub old: Option<(TreeMode, Oid, &'a [u8])>,
    pub new: Option<(TreeMode, Oid, &'a [u8])>,
}

/// Format a unified Git diff for a single file as raw bytes, preserving non-UTF-8 content verbatim.
pub fn format_file_diff_bytes(input: &FileDiffInput<'_>, context: usize) -> Vec<u8> {
    match (input.old, input.new) {
        (None, None) => Vec::new(),
        (Some((om, oo, ob)), Some((nm, no, nb))) if om == nm && oo == no && ob == nb => Vec::new(),
        (Some((om, oo, ob)), Some((nm, no, nb)))
            if (om == TreeMode::Symlink) != (nm == TreeMode::Symlink) =>
        {
            let mut out = render_diff(input.path, Some((om, oo, ob)), None, context);
            out.extend_from_slice(&render_diff(input.path, None, Some((nm, no, nb)), context));
            out
        }
        (old, new) => render_diff(input.path, old, new, context),
    }
}

/// Format a unified Git diff for a single file as a UTF-8 `String` (lossy for non-UTF-8 bytes).
pub fn format_file_diff(input: &FileDiffInput<'_>, context: usize) -> String {
    String::from_utf8_lossy(&format_file_diff_bytes(input, context)).into_owned()
}

fn render_diff(
    path: &str,
    old: Option<(TreeMode, Oid, &[u8])>,
    new: Option<(TreeMode, Oid, &[u8])>,
    context: usize,
) -> Vec<u8> {
    let mut out = Vec::new();
    let _ = writeln!(out, "diff --git a/{path} b/{path}");

    let (old_oid, old_bytes, old_label) = match old {
        Some((mode, oid, bytes)) => {
            if new.is_none() {
                let _ = writeln!(out, "deleted file mode {}", mode.as_padded_octal_str());
            } else if let Some((new_mode, _, _)) = new {
                if mode != new_mode {
                    let _ = writeln!(out, "old mode {}", mode.as_padded_octal_str());
                    let _ = writeln!(out, "new mode {}", new_mode.as_padded_octal_str());
                }
            }
            (oid, bytes, format!("a/{path}"))
        }
        None => (Oid::ZERO, &[][..], "/dev/null".to_string()),
    };

    let (new_oid, new_bytes, new_label) = match new {
        Some((mode, oid, bytes)) => {
            if old.is_none() {
                let _ = writeln!(out, "new file mode {}", mode.as_padded_octal_str());
            }
            (oid, bytes, format!("b/{path}"))
        }
        None => (Oid::ZERO, &[][..], "/dev/null".to_string()),
    };

    // Match real `git diff`: omit `index` header on mode-only changes where both sides exist and bytes match.
    if old.is_some() && new.is_some() && old_bytes == new_bytes {
        return out;
    }

    match (old, new) {
        (Some((om, _, _)), Some((nm, _, _))) if om == nm => {
            let _ = writeln!(
                out,
                "index {}..{} {}",
                old_oid.short(7),
                new_oid.short(7),
                om.as_padded_octal_str()
            );
        }
        _ => {
            let _ = writeln!(out, "index {}..{}", old_oid.short(7), new_oid.short(7));
        }
    }

    if old_bytes == new_bytes {
        return out;
    }

    if is_binary(old_bytes) || is_binary(new_bytes) {
        let _ = writeln!(out, "Binary files {old_label} and {new_label} differ");
        return out;
    }

    let _ = writeln!(out, "--- {old_label}");
    let _ = writeln!(out, "+++ {new_label}");

    let old_lines = split_lines_keep_newline(old_bytes);
    let new_lines = split_lines_keep_newline(new_bytes);
    let raw_edits = myers_ses(&old_lines, &new_lines);
    let edits = normalize_delete_before_insert(raw_edits);

    let hunks = group_hunks(&edits, context);
    for (start_idx, end_idx) in hunks {
        let Some(slice) = edits.get(start_idx..end_idx) else {
            continue;
        };
        let (old_start, old_count, new_start, new_count) =
            compute_hunk_range(&edits, start_idx, end_idx);
        let _ = writeln!(
            out,
            "@@ -{} +{} @@",
            format_range(old_start, old_count),
            format_range(new_start, new_count)
        );
        for edit in slice {
            match *edit {
                IndexedEdit::Equal(i, _) => {
                    if let Some(line) = old_lines.get(i).copied() {
                        push_diff_line(&mut out, b' ', line);
                    }
                }
                IndexedEdit::Delete(i) => {
                    if let Some(line) = old_lines.get(i).copied() {
                        push_diff_line(&mut out, b'-', line);
                    }
                }
                IndexedEdit::Insert(j) => {
                    if let Some(line) = new_lines.get(j).copied() {
                        push_diff_line(&mut out, b'+', line);
                    }
                }
            }
        }
    }
    out
}

/// Reorder each contiguous change block so deletions appear before insertions (Git convention).
fn normalize_delete_before_insert(edits: Vec<IndexedEdit>) -> Vec<IndexedEdit> {
    let mut out = Vec::with_capacity(edits.len());
    let mut deletes = Vec::new();
    let mut inserts = Vec::new();

    for e in edits {
        match e {
            IndexedEdit::Equal(_, _) => {
                out.append(&mut deletes);
                out.append(&mut inserts);
                out.push(e);
            }
            IndexedEdit::Delete(_) => deletes.push(e),
            IndexedEdit::Insert(_) => inserts.push(e),
        }
    }
    out.append(&mut deletes);
    out.append(&mut inserts);
    out
}

/// Group edit indices into hunks with `context` surrounding unchanged lines,
/// merging adjacent hunks separated by `<= 2 * context` equal lines.
fn group_hunks(edits: &[IndexedEdit], context: usize) -> Vec<(usize, usize)> {
    let mut change_blocks: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i < edits.len() {
        if !matches!(edits.get(i), Some(IndexedEdit::Equal(_, _))) {
            let start = i;
            while i < edits.len() && !matches!(edits.get(i), Some(IndexedEdit::Equal(_, _))) {
                i += 1;
            }
            change_blocks.push((start, i));
        } else {
            i += 1;
        }
    }

    if change_blocks.is_empty() {
        return Vec::new();
    }

    let mut hunks = Vec::new();
    let mut cur_start = change_blocks[0].0.saturating_sub(context);
    let mut cur_end = change_blocks[0].1.saturating_add(context).min(edits.len());

    for (b_start, b_end) in change_blocks.into_iter().skip(1) {
        let next_start = b_start.saturating_sub(context);
        let next_end = b_end.saturating_add(context).min(edits.len());
        if next_start <= cur_end {
            cur_end = next_end;
        } else {
            hunks.push((cur_start, cur_end));
            cur_start = next_start;
            cur_end = next_end;
        }
    }
    hunks.push((cur_start, cur_end));
    hunks
}

fn compute_hunk_range(
    all_edits: &[IndexedEdit],
    start_idx: usize,
    end_idx: usize,
) -> (usize, usize, usize, usize) {
    let mut old_pos = 0usize;
    let mut new_pos = 0usize;
    for e in all_edits.get(..start_idx).unwrap_or(&[]) {
        match e {
            IndexedEdit::Equal(_, _) => {
                old_pos += 1;
                new_pos += 1;
            }
            IndexedEdit::Delete(_) => old_pos += 1,
            IndexedEdit::Insert(_) => new_pos += 1,
        }
    }

    let mut old_count = 0usize;
    let mut new_count = 0usize;
    for e in all_edits.get(start_idx..end_idx).unwrap_or(&[]) {
        match e {
            IndexedEdit::Equal(_, _) => {
                old_count += 1;
                new_count += 1;
            }
            IndexedEdit::Delete(_) => old_count += 1,
            IndexedEdit::Insert(_) => new_count += 1,
        }
    }

    let old_start = if old_count == 0 { old_pos } else { old_pos + 1 };
    let new_start = if new_count == 0 { new_pos } else { new_pos + 1 };
    (old_start, old_count, new_start, new_count)
}

fn format_range(start: usize, count: usize) -> String {
    if count == 0 {
        format!("{start},0")
    } else if count == 1 {
        format!("{start}")
    } else {
        format!("{start},{count}")
    }
}

fn push_diff_line(out: &mut Vec<u8>, sigil: u8, line: &[u8]) {
    out.push(sigil);
    out.extend_from_slice(line);
    if !line.ends_with(b"\n") {
        out.push(b'\n');
        out.extend_from_slice(b"\\ No newline at end of file\n");
    }
}
