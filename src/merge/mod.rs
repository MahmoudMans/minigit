pub mod lca;
pub mod three_way;

pub use lca::{find_merge_base, find_merge_bases, is_ancestor};
pub use three_way::{merge_bytes, MergeOutcome};
