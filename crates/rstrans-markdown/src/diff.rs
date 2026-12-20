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
    let mut known: HashSet<&str> = HashSet::with_capacity(known_hashes.len());
    known.extend(known_hashes.iter().map(String::as_str));
    let mut unchanged = Vec::with_capacity(blocks.len().min(known.len()));
    let mut changed = Vec::with_capacity(blocks.len());

    for block in blocks {
        if known.contains(block.hash.as_str()) {
            unchanged.push(block);
        } else {
            changed.push(block);
        }
    }

    BlockDiff { unchanged, changed }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_markdown;

    #[test]
    fn diff_blocks_partitions_known_and_changed_and_handles_reordering() {
        let blocks = parse_markdown("# Title\n\nParagraph one.\n\nParagraph two.\n");
        assert_eq!(blocks.len(), 3, "expected heading + 2 paragraphs");

        // Mark blocks 0 and 2 as known (in reverse order).
        let known = vec![blocks[2].hash.clone(), blocks[0].hash.clone()];
        let diff = diff_blocks(&blocks, &known);

        assert_eq!(
            diff.unchanged.len(),
            2,
            "two blocks with known hashes should be unchanged"
        );
        assert_eq!(
            diff.changed.len(),
            1,
            "one block with unknown hash should be marked changed"
        );
        assert_eq!(
            diff.changed[0].hash, blocks[1].hash,
            "middle paragraph should be the only changed block"
        );
    }

    #[test]
    fn diff_blocks_empty_known_marks_all_changed() {
        let blocks = parse_markdown("Hello world.\n");
        let diff = diff_blocks(&blocks, &[]);

        assert_eq!(diff.unchanged.len(), 0, "no blocks should be unchanged");
        assert_eq!(
            diff.changed.len(),
            blocks.len(),
            "all blocks should be marked changed when known_hashes is empty"
        );
    }
}
