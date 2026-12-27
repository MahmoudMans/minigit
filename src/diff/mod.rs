pub mod myers;
pub mod unified;

pub use myers::{diff_lines, myers_ses, split_lines_keep_newline, Edit, IndexedEdit};
pub use unified::{format_file_diff, format_file_diff_bytes, FileDiffInput, DEFAULT_CONTEXT};

/// Git binary detection heuristic: NUL (`0x00`) within the first 8,000 bytes.
pub const BINARY_CHECK_LEN: usize = 8_000;

pub fn is_binary(data: &[u8]) -> bool {
    let limit = data.len().min(BINARY_CHECK_LEN);
    data.get(..limit).is_some_and(|head| head.contains(&0))
}
