//! Incremental Markdown AST segmentation and bilingual HTML rendering.

pub mod diff;
pub mod parser;
pub mod render;

pub use diff::{BlockDiff, diff_blocks};
pub use parser::{BlockKind, ParsedBlock, parse_markdown};
pub use render::{
    TranslationItem, build_render_response, collect_translatable_items, render_block_html,
};

const _: () = {
    fn assert_send_sync<T: Send + Sync>() {}

    let _ = assert_send_sync::<BlockKind>;
    let _ = assert_send_sync::<ParsedBlock>;
    let _ = assert_send_sync::<BlockDiff<'_>>;
    let _ = assert_send_sync::<TranslationItem>;
};
