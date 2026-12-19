//! Incremental block diffing against client-cached content hashes.

use std::collections::HashSet;

use crate::parser::ParsedBlock;

/// Result of comparing parsed blocks against previously known block hashes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockDiff<'a> {
    /// Blocks whose hash is already known to the client.
    pub unchanged: Vec<&'a ParsedBlock>,
    /// Blocks whose hash is new or modified and must be rendered (and translated if applicable).
    pub changed: Vec<&'a ParsedBlock>,
}

/// Partition `blocks` into unchanged and changed slices relative to `known_hashes`.
///
/// Uses content-addressed set membership (`HashSet`): any block whose hash appears
/// in `known_hashes` is classified as `unchanged` regardless of position or duplicate
/// count. Callers should cache rendered HTML by block hash so reordered or duplicated
/// unchanged blocks can be reused without re-translation.
pub fn diff_blocks<'a>(blocks: &'a [ParsedBlock], known_hashes: &[String]) -> BlockDiff<'a> {
    let known: HashSet<&str> = known_hashes.iter().map(String::as_str).collect();
    let mut unchanged = Vec::new();
    let mut changed = Vec::new();

    for block in blocks {
        if known.contains(block.hash.as_str()) {
            unchanged.push(block);
        } else {
            changed.push(block);
        }
    }

    BlockDiff { unchanged, changed }
}
