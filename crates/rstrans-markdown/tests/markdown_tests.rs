//! Integration tests for `rstrans-markdown`.

use std::collections::HashMap;
use std::fmt::Write as _;

use rstrans_markdown::{
    BlockKind, build_render_response, collect_translatable_items, diff_blocks, parse_markdown,
    render_block_html,
};
use rstrans_protocol::config::MarkdownViewMode;

#[test]
fn parses_headings_paragraphs_lists_quotes_tables_strikethrough() {
    let doc = "\
# Main Title

Hello **world** and ~~old~~ text.

- First bullet
- [x] Completed task
- [ ] Pending task

1. Ordered one
2. Ordered two

> A quoted thought

| Col A | Col B |
| :--- | ---: |
| Left | Right |

---
";
    let blocks = parse_markdown(doc);
    let kinds: Vec<&BlockKind> = blocks.iter().map(|b| &b.kind).collect();

    assert_eq!(
        kinds,
        vec![
            &BlockKind::Heading(1),
            &BlockKind::Paragraph,
            &BlockKind::ListItem,
            &BlockKind::ListItem,
            &BlockKind::ListItem,
            &BlockKind::ListItem,
            &BlockKind::ListItem,
            &BlockKind::BlockQuote,
            &BlockKind::Table,
            &BlockKind::ThematicBreak,
        ],
        "unexpected top-level block sequence: {kinds:?}"
    );

    let para_html = render_block_html(&blocks[1], &[], MarkdownViewMode::Replace);
    assert!(
        para_html.contains("<strong>world</strong>"),
        "expected strong element in {para_html}"
    );
    assert!(
        para_html.contains("<del>old</del>"),
        "expected strikethrough element in {para_html}"
    );

    let checked_html = render_block_html(&blocks[3], &[], MarkdownViewMode::Replace);
    assert!(
        checked_html.contains("checked disabled"),
        "expected checked task list checkbox in {checked_html}"
    );

    let unchecked_html = render_block_html(&blocks[4], &[], MarkdownViewMode::Replace);
    assert!(
        unchecked_html.contains("type=\"checkbox\" disabled")
            && !unchecked_html.contains("checked"),
        "expected unchecked task list checkbox in {unchecked_html}"
    );

    let ordered_second = render_block_html(&blocks[6], &[], MarkdownViewMode::Replace);
    assert!(
        ordered_second.contains("<ol start=\"2\">"),
        "expected ordered list start=2 in {ordered_second}"
    );

    let quote_html = render_block_html(&blocks[7], &[], MarkdownViewMode::Replace);
    assert!(
        quote_html.contains("<blockquote>"),
        "expected blockquote in {quote_html}"
    );

    let table_html = render_block_html(&blocks[8], &[], MarkdownViewMode::Replace);
    assert!(
        table_html.contains("<table><thead><tr><th class=\"rst-align-left\">Col A</th><th class=\"rst-align-right\">Col B</th></tr></thead><tbody><tr><td class=\"rst-align-left\">Left</td><td class=\"rst-align-right\">Right</td></tr></tbody></table>"),
        "unexpected table html: {table_html}"
    );

    let hr_html = render_block_html(&blocks[9], &[], MarkdownViewMode::Replace);
    assert!(hr_html.contains("<hr />"), "expected hr tag in {hr_html}");
}

#[test]
fn fenced_code_block_is_untranslated_and_html_escaped() {
    let doc = "```html\n<script>alert(\"xss\")</script>\n```\n";
    let blocks = parse_markdown(doc);
    assert_eq!(blocks.len(), 1, "expected single code block");
    assert_eq!(
        blocks[0].kind,
        BlockKind::CodeBlock {
            lang: Some("html".to_owned())
        },
        "expected html code block"
    );
    assert!(
        blocks[0].translatable_segments.is_empty(),
        "code block must have no translatable segments"
    );

    let html_bilingual = render_block_html(
        &blocks[0],
        &["SHOULD NOT APPEAR".to_owned()],
        MarkdownViewMode::Bilingual,
    );
    assert!(
        html_bilingual.contains("<pre><code class=\"language-html\">"),
        "expected language class in {html_bilingual}"
    );
    assert!(
        !html_bilingual.contains("<script>"),
        "raw script tag must be escaped in {html_bilingual}"
    );
    assert!(
        html_bilingual.contains("&lt;script&gt;alert(&quot;xss&quot;)&lt;/script&gt;")
            || html_bilingual.contains("&lt;script&gt;alert(\"xss\")&lt;/script&gt;"),
        "expected escaped script text in {html_bilingual}"
    );
    assert!(
        !html_bilingual.contains("rst-tr"),
        "protected code block must not emit translation div"
    );
    assert!(
        !html_bilingual.contains("SHOULD NOT APPEAR"),
        "code block must ignore translated segments"
    );
}

#[test]
fn nested_code_block_in_blockquote_is_protected() {
    let doc = "> Intro text\n>\n> ```rust\n> let secret_fn = 42;\n> ```\n";
    let blocks = parse_markdown(doc);
    assert_eq!(blocks.len(), 1, "expected single blockquote block");
    assert_eq!(
        blocks[0].translatable_segments,
        vec!["Intro text".to_owned()],
        "nested code block must not leak into translatable segments"
    );

    let html = render_block_html(
        &blocks[0],
        &["介绍文本".to_owned()],
        MarkdownViewMode::Replace,
    );
    assert!(html.contains("介绍文本"), "expected translated intro text");
    assert!(
        html.contains("<pre><code class=\"language-rust\">let secret_fn = 42;\n</code></pre>"),
        "expected verbatim nested code block in {html}"
    );
}

#[test]
fn inline_code_and_latex_math_are_preserved_verbatim() {
    let doc = "Call `foo_bar()` with $E=mc^2$ and $a * b * c$ today.\n\n$$\n\\int_0^1 x\\,dx\n$$\n";
    let blocks = parse_markdown(doc);
    assert_eq!(blocks.len(), 2, "expected paragraph and math block");

    let para = &blocks[0];
    assert_eq!(
        para.kind,
        BlockKind::Paragraph,
        "first block must be paragraph"
    );
    assert_eq!(
        para.translatable_segments,
        vec![
            "Call".to_owned(),
            "with".to_owned(),
            "and".to_owned(),
            "today.".to_owned()
        ],
        "inline code and math must be excluded from translatable segments"
    );

    let html = render_block_html(
        para,
        &[
            "调用".to_owned(),
            "使用".to_owned(),
            "以及".to_owned(),
            "今天".to_owned(),
        ],
        MarkdownViewMode::Replace,
    );
    assert!(
        html.contains("<code>foo_bar()</code>"),
        "inline code missing in {html}"
    );
    assert!(
        html.contains("<span class=\"math-inline\">$E=mc^2$</span>"),
        "inline math E=mc^2 missing in {html}"
    );
    assert!(
        html.contains("<span class=\"math-inline\">$a * b * c$</span>"),
        "inline math with asterisks corrupted in {html}"
    );
    assert!(
        !html.contains("<em>"),
        "asterisks inside inline math must not become emphasis: {html}"
    );

    let math_block = &blocks[1];
    assert_eq!(
        math_block.kind,
        BlockKind::MathBlock,
        "second block must be math block"
    );
    assert!(
        math_block.translatable_segments.is_empty(),
        "math block must not be translatable"
    );
    let math_html = render_block_html(math_block, &[], MarkdownViewMode::Bilingual);
    assert!(
        math_html.contains("<div class=\"math-block\">$$\n\\int_0^1 x\\,dx\n$$</div>"),
        "unexpected display math html: {math_html}"
    );
    assert!(
        !math_html.contains("rst-tr"),
        "math block must not emit translation wrapper"
    );
}

#[test]
fn links_preserve_safe_urls_and_block_dangerous_schemes() {
    let doc = "Visit [Read docs](https://example.com) and [Click](javascript:alert(1)) or [VB](vbscript:msgbox(1)) or [Obf](  JaVa\tScRiPt:alert(2)).";
    let blocks = parse_markdown(doc);
    assert_eq!(blocks.len(), 1, "expected single paragraph");

    let segments = &blocks[0].translatable_segments;
    assert!(
        segments
            .iter()
            .all(|s| !s.contains("https://") && !s.contains("javascript:")),
        "URLs must never be sent for translation: {segments:?}"
    );
    assert!(
        segments.contains(&"Read docs".to_owned()),
        "anchor text should be translatable: {segments:?}"
    );

    let translations = vec![
        "访问".to_owned(),
        "阅读文档".to_owned(),
        "和".to_owned(),
        "点击".to_owned(),
        "或".to_owned(),
        "脚本".to_owned(),
        "或".to_owned(),
        "混淆".to_owned(),
    ];
    let html = render_block_html(&blocks[0], &translations, MarkdownViewMode::Replace);
    assert!(
        html.contains("<a href=\"https://example.com\" rel=\"noopener noreferrer\">阅读文档</a>"),
        "safe href must be preserved with translated anchor in {html}"
    );
    assert!(
        !html.to_ascii_lowercase().contains("javascript:"),
        "javascript URL must be stripped in {html}"
    );
    assert!(
        !html.to_ascii_lowercase().contains("vbscript:"),
        "vbscript URL must be stripped in {html}"
    );
    assert!(
        html.contains("<span class=\"rst-blocked-link\">点击</span>"),
        "blocked link should render safely in {html}"
    );
}

#[test]
fn images_preserve_src_and_escape_alt_and_block_unsafe_src() {
    let doc = "![Diagram](https://example.com/a.png) ![Bad](javascript:alert(1))";
    let blocks = parse_markdown(doc);
    let html = render_block_html(
        &blocks[0],
        &["架构\"图\"".to_owned(), "危险".to_owned()],
        MarkdownViewMode::Replace,
    );
    assert!(
        html.contains("<img src=\"https://example.com/a.png\" alt=\"架构&quot;图&quot;\" />"),
        "image src should be preserved and alt escaped: {html}"
    );
    assert!(
        !html.contains("javascript:"),
        "unsafe image src must be blocked: {html}"
    );
    assert!(
        html.contains("<span class=\"rst-blocked-image\">危险</span>"),
        "blocked image should render safe fallback span: {html}"
    );
}

#[test]
fn currency_amounts_are_not_treated_as_math() {
    let doc = "Price is $5 and $10 today.";
    let blocks = parse_markdown(doc);
    let html = render_block_html(&blocks[0], &[], MarkdownViewMode::Replace);
    assert!(
        !html.contains("math-inline"),
        "currency must not be parsed as math: {html}"
    );
}

#[test]
fn raw_html_block_is_escaped_and_protected() {
    let doc = "<div><script>alert(1)</script></div>\n";
    let blocks = parse_markdown(doc);
    assert_eq!(blocks.len(), 1, "expected raw html block");
    assert_eq!(blocks[0].kind, BlockKind::RawHtml, "expected RawHtml kind");
    assert!(
        blocks[0].translatable_segments.is_empty(),
        "raw html must have no translatable segments"
    );
    let html = render_block_html(&blocks[0], &[], MarkdownViewMode::Replace);
    assert!(
        !html.contains("<script>"),
        "raw html must be escaped: {html}"
    );
    assert!(
        html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
        "expected escaped html text in {html}"
    );
}

#[test]
fn incremental_diff_and_render_response_only_translate_changed_blocks() {
    let doc_v1 = "# Title\n\nFirst paragraph.\n\nSecond paragraph.\n";
    let blocks_v1 = parse_markdown(doc_v1);
    let known_hashes: Vec<String> = blocks_v1.iter().map(|b| b.hash.clone()).collect();

    let doc_v2 = "# Title\n\nFirst paragraph updated.\n\nSecond paragraph.\n";
    let blocks_v2 = parse_markdown(doc_v2);

    let diff = diff_blocks(&blocks_v2, &known_hashes);
    assert_eq!(
        diff.unchanged.len(),
        2,
        "heading and second para should be unchanged"
    );
    assert_eq!(
        diff.changed.len(),
        1,
        "only modified paragraph should be changed"
    );
    assert_eq!(
        diff.changed[0].raw_markdown.trim(),
        "First paragraph updated.",
        "wrong changed block identified"
    );

    let items = collect_translatable_items(&blocks_v2, &known_hashes);
    assert_eq!(
        items.len(),
        1,
        "only changed block segments should be collected"
    );
    assert_eq!(items[0].block_hash, blocks_v2[1].hash, "item hash mismatch");
    assert_eq!(items[0].segment_index, 0, "item segment index mismatch");
    assert_eq!(
        items[0].text, "First paragraph updated.",
        "item text mismatch"
    );

    let mut translated_map = HashMap::new();
    translated_map.insert(blocks_v2[1].hash.clone(), vec!["第一段已更新。".to_owned()]);

    let response = build_render_response(
        &blocks_v2,
        &known_hashes,
        &translated_map,
        MarkdownViewMode::Bilingual,
    );
    assert_eq!(response.block_order.len(), 3, "block_order length mismatch");
    assert_eq!(response.patches.len(), 3, "patches length mismatch");
    assert!(
        response.patches[0].unchanged,
        "heading patch should be unchanged"
    );
    assert!(
        response.patches[0].html.is_empty(),
        "unchanged patch html should be empty"
    );
    assert!(
        !response.patches[1].unchanged,
        "edited paragraph should be changed"
    );
    assert!(
        response.patches[1].html.contains("第一段已更新。"),
        "changed patch missing translation"
    );
    assert!(
        response.patches[2].unchanged,
        "second paragraph should be unchanged"
    );
}

#[test]
fn bilingual_and_replace_modes_emit_hash_wrapper_without_stale_line_attrs() {
    let doc = "Hello world\n";
    let blocks = parse_markdown(doc);
    let block = &blocks[0];
    let tr = vec!["你好世界".to_owned()];

    let bilingual = render_block_html(block, &tr, MarkdownViewMode::Bilingual);
    let expected_attrs = format!(
        "class=\"rst-block-paragraph\" data-block-hash=\"{}\"",
        block.hash
    );
    assert!(
        bilingual.contains(&expected_attrs),
        "missing hash wrapper attrs in bilingual html: {bilingual}"
    );
    assert!(
        !bilingual.contains("data-source-line=") && !bilingual.contains("class=\"rst-block "),
        "inner html must not duplicate .rst-block or bake stale line attrs: {bilingual}"
    );
    assert!(
        bilingual.contains("<div class=\"rst-orig\"><p>Hello world</p></div>"),
        "missing original div in bilingual html: {bilingual}"
    );
    assert!(
        bilingual.contains("<div class=\"rst-tr\"><p>你好世界</p></div>"),
        "missing translation div in bilingual html: {bilingual}"
    );

    let replace = render_block_html(block, &tr, MarkdownViewMode::Replace);
    assert!(
        replace.contains(&expected_attrs),
        "missing data attributes in replace html: {replace}"
    );
    assert!(
        !replace.contains("Hello world"),
        "replace mode must not include original prose: {replace}"
    );
    assert!(
        !replace.contains("rst-orig") && !replace.contains("rst-tr"),
        "replace mode must not wrap bilingual divs: {replace}"
    );
    assert!(
        replace.contains("<p>你好世界</p>"),
        "replace mode missing translated prose: {replace}"
    );
}

#[test]
fn exact_zero_based_line_mapping_with_trailing_newline_and_crlf() {
    let lf_doc = "# Title\n\nLine 1\nLine 2\n\n```rust\nfn main() {}\n```\n";
    let lf_blocks = parse_markdown(lf_doc);
    assert_eq!(lf_blocks.len(), 3, "expected 3 blocks in LF doc");
    assert_eq!(
        (lf_blocks[0].start_line, lf_blocks[0].end_line),
        (0, 0),
        "heading lines"
    );
    assert_eq!(
        (lf_blocks[1].start_line, lf_blocks[1].end_line),
        (2, 3),
        "paragraph lines"
    );
    assert_eq!(
        (lf_blocks[2].start_line, lf_blocks[2].end_line),
        (5, 7),
        "code block lines"
    );

    let crlf_doc = "# Title\r\n\r\nLine 1\r\nLine 2\r\n\r\n---\r\n";
    let crlf_blocks = parse_markdown(crlf_doc);
    assert_eq!(crlf_blocks.len(), 3, "expected 3 blocks in CRLF doc");
    assert_eq!(
        (crlf_blocks[0].start_line, crlf_blocks[0].end_line),
        (0, 0),
        "CRLF heading lines"
    );
    assert_eq!(
        (crlf_blocks[1].start_line, crlf_blocks[1].end_line),
        (2, 3),
        "CRLF paragraph lines"
    );
    assert_eq!(
        (crlf_blocks[2].start_line, crlf_blocks[2].end_line),
        (5, 5),
        "CRLF thematic break lines"
    );

    let no_trailing = "# Single";
    let single_blocks = parse_markdown(no_trailing);
    assert_eq!(single_blocks.len(), 1, "expected 1 block");
    assert_eq!(
        (single_blocks[0].start_line, single_blocks[0].end_line),
        (0, 0),
        "single-line no-trailing-newline mapping"
    );
}

#[test]
fn currency_and_tilde_code_fences_are_not_masked_as_math() {
    let doc = "Price is $5-$10 today.\n\n~~~bash\necho $HOME and $USER\n~~~\n";
    let blocks = parse_markdown(doc);
    assert_eq!(blocks.len(), 2, "expected paragraph + tilde code block");
    let para_html = render_block_html(&blocks[0], &[], MarkdownViewMode::Replace);
    assert!(
        !para_html.contains("math-inline"),
        "currency $5-$10 must not be parsed as inline math: {para_html}"
    );
    assert!(
        para_html.contains("$5-$10"),
        "currency text preserved verbatim: {para_html}"
    );
    let code_html = render_block_html(&blocks[1], &[], MarkdownViewMode::Replace);
    assert!(
        !code_html.contains("math-inline"),
        "tilde code fence must not mask $VARS as math: {code_html}"
    );
    assert!(
        code_html.contains("$HOME") && code_html.contains("$USER"),
        "shell variables preserved in tilde fence: {code_html}"
    );
}

#[test]
fn fences_indented_code_and_blockquote_tildes_never_leak_math_sentinels() {
    let doc = "\
```bash
echo \"```\"
echo $a$ and $b$
````

> ~~~bash
> echo $x$ and $y$
> ~~~

- Item

      echo $z$
";
    let blocks = parse_markdown(doc);
    for block in &blocks {
        let html = render_block_html(block, &[], MarkdownViewMode::Replace);
        assert!(
            !html.contains('\u{E000}') && !html.contains("RSTMATH"),
            "math sentinel leaked into html: {html}"
        );
    }
    let fence_html = render_block_html(&blocks[0], &[], MarkdownViewMode::Replace);
    assert!(
        fence_html.contains("$a$") && fence_html.contains("$b$"),
        "3-open/4-close fence with embedded backticks must preserve $vars verbatim: {fence_html}"
    );
    let bq_html = render_block_html(&blocks[1], &[], MarkdownViewMode::Replace);
    assert!(
        bq_html.contains("$x$") && bq_html.contains("$y$"),
        "tilde fence inside blockquote must preserve $vars verbatim: {bq_html}"
    );
    let list_html = render_block_html(&blocks[2], &[], MarkdownViewMode::Replace);
    assert!(
        list_html.contains("$z$"),
        "indented code block inside list must preserve $z$ verbatim: {list_html}"
    );
}

#[test]
fn dollar_signs_in_link_urls_do_not_corrupt_links_or_leak_sentinels() {
    let doc = "See [first](https://x.com?q=$foo) and [second](https://y.com?q=$bar) plus [pair](https://z.com/$a$b).";
    let blocks = parse_markdown(doc);
    assert_eq!(blocks.len(), 1, "expected single paragraph");
    let html = render_block_html(&blocks[0], &[], MarkdownViewMode::Replace);
    assert!(
        !html.contains('\u{E000}') && !html.contains("RSTMATH"),
        "sentinel leaked into link html: {html}"
    );
    assert!(
        html.contains("href=\"https://x.com?q=$foo\"")
            && html.contains("href=\"https://y.com?q=$bar\"")
            && html.contains("href=\"https://z.com/$a$b\""),
        "all three links with $ in URL must stay intact: {html}"
    );
}

#[test]
fn allowlist_blocks_dangerous_and_custom_schemes() {
    let doc = "\
[cmd](command:workbench.action.terminal.new) \
[file](file:///etc/passwd) \
[vsc](vscode://ms-vscode.foo) \
[proto](//evil.example/x) \
[pslash](/\\evil.example/x) \
[bslash](\\/evil.example/x) \
[dblbs](\\\\evil.example/x) \
![protoimg](/\\evil.example/i.png) \
[nb](ja\u{00A0}vascript:alert(1)) \
[mail](mailto:hi@example.com) \
![mailimg](mailto:hi@example.com) \
[rel](./guide.md?a=1) \
[frag](#section-1) \
[ok](https://example.com/ok)";
    let blocks = parse_markdown(doc);
    let html = render_block_html(&blocks[0], &[], MarkdownViewMode::Replace);
    for forbidden in [
        "href=\"command:",
        "href=\"file:",
        "href=\"vscode:",
        "href=\"//evil.example",
        "href=\"/\\evil.example",
        "href=\"\\/evil.example",
        "href=\"\\\\",
        "src=\"/\\evil.example",
        "href=\"javascript:",
        "src=\"mailto:",
    ] {
        assert!(
            !html.to_ascii_lowercase().contains(forbidden),
            "forbidden scheme `{forbidden}` slipped into html: {html}"
        );
    }
    for allowed in [
        "href=\"mailto:hi@example.com\"",
        "href=\"./guide.md?a=1\"",
        "href=\"#section-1\"",
        "href=\"https://example.com/ok\"",
    ] {
        assert!(
            html.contains(allowed),
            "allowed URL `{allowed}` missing from html: {html}"
        );
    }
}

#[test]
fn escaped_closing_double_dollar_is_not_math_block() {
    let doc = "$$a\\$$\n\n$$a\\\\$$\n";
    let blocks = parse_markdown(doc);
    assert_eq!(blocks.len(), 2, "expected two blocks");
    assert_eq!(
        blocks[0].kind,
        BlockKind::Paragraph,
        "escaped closing \\$$ must remain a paragraph"
    );
    assert_eq!(
        blocks[1].kind,
        BlockKind::MathBlock,
        "even preceding backslashes before $$ must be a MathBlock"
    );
}

#[test]
fn nested_image_inside_alt_text_closes_outer_image_at_depth_zero() {
    let doc = "![outer ![inner](https://example.com/b.png) tail](https://example.com/a.png)\n";
    let blocks = parse_markdown(doc);
    let html = render_block_html(&blocks[0], &[], MarkdownViewMode::Replace);
    assert!(
        html.contains("<img src=\"https://example.com/a.png\" alt=\"outer inner tail\" />"),
        "nested image must not close outer image early: {html}"
    );
    assert_eq!(
        html.matches("<img ").count(),
        1,
        "expected exactly one outer img tag: {html}"
    );
}

#[test]
fn reference_style_links_resolve_and_invalidate_hash_on_def_change() {
    let doc_v1 = "Read [the docs][docs] now.\n\n[docs]: https://example.com/v1 \"Docs\"\n";
    let doc_v2 = "Read [the docs][docs] now.\n\n[docs]: https://example.com/v2 \"Docs\"\n";
    let blocks_v1 = parse_markdown(doc_v1);
    let blocks_v2 = parse_markdown(doc_v2);
    assert_eq!(blocks_v1.len(), 1, "ref def itself emits no block");
    assert_ne!(
        blocks_v1[0].hash, blocks_v2[0].hash,
        "updating a referenced link definition must invalidate block hash"
    );
    assert!(
        blocks_v1[0]
            .translatable_segments
            .iter()
            .all(|s| !s.contains("[docs]")),
        "reference label must not leak into translatable segments: {:?}",
        blocks_v1[0].translatable_segments
    );
    let html = render_block_html(
        &blocks_v1[0],
        &["阅读".to_owned(), "文档".to_owned(), "现在。".to_owned()],
        MarkdownViewMode::Replace,
    );
    assert!(
        html.contains(
            "<a href=\"https://example.com/v1\" rel=\"noopener noreferrer\" title=\"Docs\">文档</a>"
        ),
        "reference link must resolve with title and translated text: {html}"
    );
}

#[test]
fn duplicate_and_reordered_blocks_and_footnote_kind() {
    let doc = "Alpha\n\n---\n\nAlpha\n\n[^1]: Footnote body.\n";
    let blocks = parse_markdown(doc);
    assert_eq!(blocks.len(), 4, "expected 4 top-level blocks");
    assert_eq!(
        blocks[0].hash, blocks[2].hash,
        "duplicate blocks share content hash"
    );
    assert_eq!(
        blocks[3].kind,
        BlockKind::Footnote,
        "footnote definition should use BlockKind::Footnote"
    );

    let items = collect_translatable_items(&blocks, &[]);
    assert_eq!(
        items
            .iter()
            .filter(|item| item.block_hash == blocks[0].hash)
            .count(),
        1,
        "duplicate changed blocks must be deduplicated for translation"
    );

    let known = vec![blocks[2].hash.clone(), blocks[1].hash.clone()];
    let diff = diff_blocks(&blocks, &known);
    assert_eq!(diff.unchanged.len(), 3, "both Alpha and --- match set");
    assert_eq!(diff.changed.len(), 1, "only footnote is new");
    assert_eq!(
        diff.changed[0].kind,
        BlockKind::Footnote,
        "footnote changed"
    );
}

#[test]
fn inline_code_stops_at_blank_line_and_midline_resume_skips_sol_checks() {
    let bq = "> unclosed ` tick\n>\n> Math $a * b * c$ here\n>\n> closing ` tick\n";
    let blocks = parse_markdown(bq);
    let html = render_block_html(&blocks[0], &[], MarkdownViewMode::Replace);
    assert!(
        html.contains("math-inline") && html.contains("$a * b * c$"),
        "unclosed backtick in para 1 must not swallow math in para 2: {html}"
    );

    let fence_after = "`line1\nline2` ~~~\n$x + y$\n";
    let blocks2 = parse_markdown(fence_after);
    let html2 = render_block_html(&blocks2[0], &[], MarkdownViewMode::Replace);
    assert!(
        !html2.contains("<pre><code") && html2.contains("$x + y$"),
        "mid-line ~~~ after multi-line backtick span must not open a fence: {html2}"
    );

    let indent_after = "`line1\nline2`\n    $x + y$\n";
    let blocks3 = parse_markdown(indent_after);
    let html3 = render_block_html(&blocks3[0], &[], MarkdownViewMode::Replace);
    assert!(
        html3.contains("math-inline") && html3.contains("$x + y$"),
        "trailing newline after multi-line backtick span must not trigger indented code: {html3}"
    );
}

#[test]
fn link_def_scan_ignores_inline_and_fenced_code_blocks() {
    let doc1 = "> Inline `arr[ref]` and code:\n>\n> ```rust\n> let x = [ref];\n> ```\n\n[ref]: https://one.example\n";
    let doc2 = "> Inline `arr[ref]` and code:\n>\n> ```rust\n> let x = [ref];\n> ```\n\n[ref]: https://two.example\n";
    let b1 = parse_markdown(doc1);
    let b2 = parse_markdown(doc2);
    assert!(
        b1[0].link_defs.is_empty(),
        "code references must not pull in link defs: {:?}",
        b1[0].link_defs
    );
    assert_eq!(
        b1[0].hash, b2[0].hash,
        "changing unused [ref] definition must not invalidate block hash"
    );
}

#[test]
fn auto_numbered_ordered_list_preserves_sequential_start_numbers() {
    let doc = "1. First\n1. Second\n1. Third\n";
    let blocks = parse_markdown(doc);
    assert_eq!(blocks.len(), 3, "expected 3 list items");
    let h1 = render_block_html(&blocks[0], &[], MarkdownViewMode::Replace);
    let h2 = render_block_html(&blocks[1], &[], MarkdownViewMode::Replace);
    let h3 = render_block_html(&blocks[2], &[], MarkdownViewMode::Replace);
    assert!(h1.contains("<ol><li>"), "item 1 starts at 1: {h1}");
    assert!(
        h2.contains("<ol start=\"2\"><li>"),
        "item 2 preserves start=2: {h2}"
    );
    assert!(
        h3.contains("<ol start=\"3\"><li>"),
        "item 3 preserves start=3: {h3}"
    );
}

#[test]
fn unclosed_brackets_across_paragraphs_stop_at_blank_lines() {
    let mut doc = String::new();
    for i in 0..400 {
        let _ = write!(doc, "[unclosed paragraph {i} with \\ escaped text\n\n");
    }
    doc.push_str("Valid [link][ref].\n\n[ref]: https://example.com\n");

    let blocks = parse_markdown(&doc);
    assert_eq!(
        blocks.len(),
        401,
        "400 unclosed-bracket paragraphs plus 1 valid link paragraph"
    );
    let last = blocks.last().expect("last block");
    assert!(
        last.link_defs.contains("https://example.com"),
        "valid reference link definition must still resolve after many unclosed brackets"
    );
}
