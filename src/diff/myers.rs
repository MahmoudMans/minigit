/// A single line-level edit referencing input byte slices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit<'a> {
    Equal(&'a [u8]),
    Delete(&'a [u8]),
    Insert(&'a [u8]),
}

/// A single line-level edit referencing original line indices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexedEdit {
    Equal(usize, usize),
    Delete(usize),
    Insert(usize),
}

/// Split raw bytes into line slices preserving each line's trailing `\n` (if present).
/// Empty input returns an empty slice vector.
pub fn split_lines_keep_newline(data: &[u8]) -> Vec<&[u8]> {
    if data.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut start = 0usize;
    for (idx, &b) in data.iter().enumerate() {
        if b == b'\n' {
            if let Some(slice) = data.get(start..=idx) {
                lines.push(slice);
            }
            start = idx.saturating_add(1);
        }
    }
    if start < data.len() {
        if let Some(tail) = data.get(start..) {
            lines.push(tail);
        }
    }
    lines
}

/// Compute a shortest edit script (SES) over `&[&[u8]]` using Myers `O(ND)`
/// with common prefix/suffix fast paths and compact `O(D^2)` `V`-array snapshots.
pub fn diff_lines<'a>(old: &[&'a [u8]], new: &[&'a [u8]]) -> Vec<Edit<'a>> {
    myers_ses(old, new)
        .into_iter()
        .filter_map(|e| match e {
            IndexedEdit::Equal(i, _) => old.get(i).copied().map(Edit::Equal),
            IndexedEdit::Delete(i) => old.get(i).copied().map(Edit::Delete),
            IndexedEdit::Insert(j) => new.get(j).copied().map(Edit::Insert),
        })
        .collect()
}

/// Compute an index-based shortest edit script over `&[&[u8]]` using Myers `O(ND)`.
pub fn myers_ses(old: &[&[u8]], new: &[&[u8]]) -> Vec<IndexedEdit> {
    let mut prefix = 0usize;
    while prefix < old.len() && prefix < new.len() && old.get(prefix) == new.get(prefix) {
        prefix += 1;
    }

    let mut old_end = old.len();
    let mut new_end = new.len();
    while old_end > prefix && new_end > prefix && old.get(old_end - 1) == new.get(new_end - 1) {
        old_end -= 1;
        new_end -= 1;
    }

    let a = old.get(prefix..old_end).unwrap_or(&[]);
    let b = new.get(prefix..new_end).unwrap_or(&[]);

    let mut out = Vec::with_capacity(old.len() + new.len());
    for i in 0..prefix {
        out.push(IndexedEdit::Equal(i, i));
    }

    if a.is_empty() {
        for j in prefix..new_end {
            out.push(IndexedEdit::Insert(j));
        }
    } else if b.is_empty() {
        for i in prefix..old_end {
            out.push(IndexedEdit::Delete(i));
        }
    } else {
        for edit in myers_core(a, b) {
            out.push(match edit {
                IndexedEdit::Equal(i, j) => IndexedEdit::Equal(i + prefix, j + prefix),
                IndexedEdit::Delete(i) => IndexedEdit::Delete(i + prefix),
                IndexedEdit::Insert(j) => IndexedEdit::Insert(j + prefix),
            });
        }
    }

    let suffix_len = old.len().saturating_sub(old_end);
    for s in 0..suffix_len {
        out.push(IndexedEdit::Equal(old_end + s, new_end + s));
    }
    out
}

fn myers_core(a: &[&[u8]], b: &[&[u8]]) -> Vec<IndexedEdit> {
    let n = a.len();
    let m = b.len();
    let max = n.saturating_add(m);
    let offset = max as isize;
    let mut v = vec![0isize; max.saturating_mul(2).saturating_add(1)];
    let mut trace: Vec<Vec<isize>> = Vec::new();

    'outer: for d in 0..=max {
        let di = d as isize;
        let mut k = -di;
        while k <= di {
            let x_start = if k == -di {
                let idx = (k + 1 + offset) as usize;
                v.get(idx).copied().unwrap_or(0)
            } else if k == di {
                let idx = (k - 1 + offset) as usize;
                v.get(idx).copied().unwrap_or(0) + 1
            } else {
                let left = v.get((k - 1 + offset) as usize).copied().unwrap_or(0);
                let up = v.get((k + 1 + offset) as usize).copied().unwrap_or(0);
                if left < up {
                    up
                } else {
                    left + 1
                }
            };

            let mut x = x_start;
            let mut y = x - k;
            while x >= 0
                && y >= 0
                && (x as usize) < n
                && (y as usize) < m
                && a.get(x as usize) == b.get(y as usize)
            {
                x += 1;
                y += 1;
            }

            if let Some(slot) = v.get_mut((k + offset) as usize) {
                *slot = x;
            }

            if x >= n as isize && y >= m as isize {
                let start = (offset - di) as usize;
                let end = (offset + di) as usize;
                if let Some(snap) = v.get(start..=end) {
                    trace.push(snap.to_vec());
                }
                break 'outer;
            }
            k += 2;
        }

        let start = (offset - di) as usize;
        let end = (offset + di) as usize;
        if let Some(snap) = v.get(start..=end) {
            trace.push(snap.to_vec());
        }
    }

    // Backtrack from (n, m) down to (0, 0).
    let mut rev_edits = Vec::new();
    let mut x = n as isize;
    let mut y = m as isize;

    for d in (0..trace.len()).rev() {
        if d == 0 {
            while x > 0 && y > 0 {
                x -= 1;
                y -= 1;
                rev_edits.push(IndexedEdit::Equal(x as usize, y as usize));
            }
            break;
        }
        let di = d as isize;
        let prev_d = di - 1;
        let Some(prev) = trace.get(d - 1) else {
            break;
        };
        let get_prev = |diag: isize| -> isize {
            let idx = diag + prev_d;
            if idx < 0 {
                0
            } else {
                prev.get(idx as usize).copied().unwrap_or(0)
            }
        };

        let k = x - y;
        let prev_k = if k == -di || (k != di && get_prev(k - 1) < get_prev(k + 1)) {
            k + 1
        } else {
            k - 1
        };
        let prev_x = get_prev(prev_k);
        let prev_y = prev_x - prev_k;

        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            rev_edits.push(IndexedEdit::Equal(x as usize, y as usize));
        }

        if x == prev_x && y > prev_y {
            y -= 1;
            rev_edits.push(IndexedEdit::Insert(y as usize));
        } else if x > prev_x {
            x -= 1;
            rev_edits.push(IndexedEdit::Delete(x as usize));
        }
        x = prev_x;
        y = prev_y;
    }

    rev_edits.reverse();
    rev_edits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dp_edit_distance(a: &[&[u8]], b: &[&[u8]]) -> usize {
        let n = a.len();
        let m = b.len();
        let mut dp = vec![vec![0usize; m + 1]; n + 1];
        for (i, row) in dp.iter_mut().enumerate() {
            row[0] = i;
        }
        for (j, cell) in dp[0].iter_mut().enumerate() {
            *cell = j;
        }
        for i in 1..=n {
            for j in 1..=m {
                dp[i][j] = if a[i - 1] == b[j - 1] {
                    dp[i - 1][j - 1]
                } else {
                    1 + dp[i - 1][j].min(dp[i][j - 1])
                };
            }
        }
        dp[n][m]
    }

    fn verify_ses(a: &[&[u8]], b: &[&[u8]]) {
        let edits = diff_lines(a, b);
        let reconstructed_old: Vec<&[u8]> = edits
            .iter()
            .filter_map(|e| match e {
                Edit::Equal(s) | Edit::Delete(s) => Some(*s),
                Edit::Insert(_) => None,
            })
            .collect();
        let reconstructed_new: Vec<&[u8]> = edits
            .iter()
            .filter_map(|e| match e {
                Edit::Equal(s) | Edit::Insert(s) => Some(*s),
                Edit::Delete(_) => None,
            })
            .collect();
        assert_eq!(reconstructed_old, a);
        assert_eq!(reconstructed_new, b);

        let dist = edits
            .iter()
            .filter(|e| matches!(e, Edit::Delete(_) | Edit::Insert(_)))
            .count();
        assert_eq!(dist, dp_edit_distance(a, b));
    }

    #[test]
    fn edge_cases_and_minimal_distance() {
        let empty: &[&[u8]] = &[];
        let a: &[&[u8]] = &[b"a", b"b", b"c", b"a", b"b", b"b", b"a"];
        let b: &[&[u8]] = &[b"c", b"b", b"a", b"b", b"a", b"c"];
        verify_ses(empty, empty);
        verify_ses(empty, a);
        verify_ses(a, empty);
        verify_ses(a, a);
        verify_ses(a, b);
        verify_ses(&[b"x", b"y"], &[b"z", b"w"]);
        verify_ses(&[b"p", b"a", b"s"], &[b"p", b"b", b"c", b"s"]);
    }

    #[test]
    fn deterministic_fuzz_against_dp() {
        let alphabet: &[&[u8]] = &[b"0", b"1", b"2", b"3", b"4"];
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            seed
        };
        for _ in 0..80 {
            let n = (next() % 18) as usize;
            let m = (next() % 18) as usize;
            let a: Vec<&[u8]> = (0..n)
                .map(|_| alphabet[(next() as usize) % alphabet.len()])
                .collect();
            let b: Vec<&[u8]> = (0..m)
                .map(|_| alphabet[(next() as usize) % alphabet.len()])
                .collect();
            verify_ses(&a, &b);
        }
    }

    #[test]
    fn split_lines_preserves_missing_final_newline() {
        assert_eq!(split_lines_keep_newline(b""), Vec::<&[u8]>::new());
        assert_eq!(
            split_lines_keep_newline(b"a\nb\n"),
            vec![b"a\n".as_slice(), b"b\n".as_slice()]
        );
        assert_eq!(
            split_lines_keep_newline(b"a\nb"),
            vec![b"a\n".as_slice(), b"b".as_slice()]
        );
    }
}
