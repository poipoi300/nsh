//! Tests of the Markdown parser.

use std::time::Instant;

use super::super::{
    Alert, Block, CodeBlock, ColumnAlign, CustomNode, Document, Footnote, Image, Inline, ListItem,
    MarkdownExtension, MarkdownOptions, MarkdownPlugin, ParseContext, Parser, Table, TableCell,
    mdast,
};

fn md(source: &str) -> Document {
    Parser::new().markdown(source)
}

fn blocks(source: &str) -> Vec<Block> {
    md(source).blocks
}

fn t(text: &str) -> Inline {
    Inline::text(text)
}

fn p(content: Vec<Inline>) -> Block {
    Block::paragraph(content)
}

fn strong(content: Vec<Inline>) -> Inline {
    Inline::Strong { content }
}

fn em(content: Vec<Inline>) -> Inline {
    Inline::Emphasis { content }
}

fn code(code: &str) -> Inline {
    Inline::Code { code: code.into() }
}

fn link(url: &str, content: Vec<Inline>) -> Inline {
    Inline::Link {
        url: url.into(),
        title: None,
        content,
    }
}

fn heading(level: u8, text: &str, anchor: &str) -> Block {
    Block::Heading {
        level,
        content: vec![t(text)],
        anchor: Some(anchor.into()),
    }
}

fn item(children: Vec<Block>) -> ListItem {
    ListItem::new(children)
}

fn options() -> MarkdownOptions {
    MarkdownOptions::default()
}

#[test]
fn paragraphs_and_emphasis() {
    assert_eq!(
        blocks("Hello **bold** and *it* and ~~gone~~ and `code`.\n\nSecond"),
        vec![
            p(vec![
                t("Hello "),
                strong(vec![t("bold")]),
                t(" and "),
                em(vec![t("it")]),
                t(" and "),
                Inline::Strikethrough {
                    content: vec![t("gone")]
                },
                t(" and "),
                code("code"),
                t("."),
            ]),
            p(vec![t("Second")]),
        ]
    );
}

#[test]
fn emphasis_beside_cjk_text() {
    // Closing after full-width punctuation, before a digit or a letter.
    assert_eq!(
        blocks("**涨幅：**5%"),
        vec![p(vec![strong(vec![t("涨幅：")]), t("5%")])]
    );
    // Opening after a CJK letter, before punctuation; no mispairing.
    assert_eq!(
        blocks("**涨幅：**5%，中**“引号”**中"),
        vec![p(vec![
            strong(vec![t("涨幅：")]),
            t("5%，中"),
            strong(vec![t("“引号”")]),
            t("中"),
        ])]
    );
    assert_eq!(
        blocks("这是**「重点」**吗，*注：*见下"),
        vec![p(vec![
            t("这是"),
            strong(vec![t("「重点」")]),
            t("吗，"),
            em(vec![t("注：")]),
            t("见下"),
        ])]
    );
    assert_eq!(
        blocks("~~旧价：~~新价"),
        vec![p(vec![
            Inline::Strikethrough {
                content: vec![t("旧价：")]
            },
            t("新价"),
        ])]
    );
    assert_eq!(
        blocks("**[文档](https://a.dev)**里有"),
        vec![p(vec![
            strong(vec![link("https://a.dev", vec![t("文档")])]),
            t("里有"),
        ])]
    );
    assert_eq!(
        blocks("- **注意：**这里\n\n| 项 |\n|---|\n| **说明：**内容 |"),
        vec![
            Block::List {
                ordered: false,
                start: 1,
                loose: false,
                items: vec![item(vec![p(vec![strong(vec![t("注意：")]), t("这里")])])],
            },
            Block::Table(Table {
                align: vec![ColumnAlign::None],
                head: vec![TableCell::new(vec![t("项")])],
                rows: vec![vec![TableCell::new(vec![
                    strong(vec![t("说明：")]),
                    t("内容")
                ])]],
            }),
        ]
    );
    // Full-width brackets inside, punctuation after; plain CJK letters.
    assert_eq!(
        blocks("说明**（可选）**为"),
        vec![p(vec![t("说明"), strong(vec![t("（可选）")]), t("为")])]
    );
    assert_eq!(
        blocks("**注意**：这里，中文**加粗**中文"),
        vec![p(vec![
            strong(vec![t("注意")]),
            t("：这里，中文"),
            strong(vec![t("加粗")]),
            t("中文"),
        ])]
    );
    // `_` reads as in CommonMark: not inside words.
    assert_eq!(blocks("中_“x”_中"), vec![p(vec![t("中_“x”_中")])]);
    // Code, HTML and links keep their text as written.
    let doc = md("`**涨幅：**5%` <span>中**“引号”**中</span>");
    let [Block::Paragraph { content }] = doc.blocks.as_slice() else {
        panic!("{doc:?}");
    };
    assert_eq!(content[0], code("**涨幅：**5%"));
    assert_eq!(doc.plain_text().trim(), "**涨幅：**5% 中**“引号”**中");
    let doc =
        md("[中**“x”**中](https://a.dev/中**“x”**中 \"中**：**x\")\n\n```\n**涨幅：**5%\n```");
    assert!(!format!("{doc:?}").contains('\u{FDD0}'), "{doc:?}");
}

/// Each node of `text`'s tree, in order, as its kind and the text its
/// position slices from `text`; every position's line and column checked
/// against its offset.
fn node_sources(text: &str) -> Vec<String> {
    let tree = super::tree(&Parser::new(), text, true);
    assert_eq!(tree.source, text);
    let mut out = Vec::new();
    let mut stack = vec![&tree.root];
    while let Some(node) = stack.pop() {
        let position = node.position().expect("a position");
        for point in [&position.start, &position.end] {
            let before = &text[..point.offset];
            let line_start = before.rfind('\n').map_or(0, |i| i + 1);
            assert_eq!(point.line, before.matches('\n').count() + 1, "{node:?}");
            assert_eq!(point.column, point.offset - line_start + 1, "{node:?}");
        }
        let debug = format!("{node:?}");
        let kind = debug.split([' ', '(']).next().unwrap_or_default();
        out.push(format!(
            "{kind}: {}",
            &text[position.start.offset..position.end.offset]
        ));
        if let Some(children) = node.children() {
            stack.extend(children.iter().rev());
        }
    }
    out
}

#[test]
fn positions_are_offsets_in_the_text_given() {
    // Marks beside the emphasis and the escapes of prose `$` are inserted
    // before parsing; the positions leave them out.
    let text = "**涨幅：**5%，中**“引号”**中\n\ncosts $5 and **$10：**涨";
    assert_eq!(
        node_sources(text),
        vec![
            format!("Root: {text}"),
            "Paragraph: **涨幅：**5%，中**“引号”**中".to_owned(),
            "Strong: **涨幅：**".to_owned(),
            "Text: 涨幅：".to_owned(),
            "Text: 5%，中".to_owned(),
            "Strong: **“引号”**".to_owned(),
            "Text: “引号”".to_owned(),
            "Text: 中".to_owned(),
            "Paragraph: costs $5 and **$10：**涨".to_owned(),
            "Text: costs $5 and ".to_owned(),
            "Strong: **$10：**".to_owned(),
            "Text: $10：".to_owned(),
            "Text: 涨".to_owned(),
        ]
    );
    // A plugin reads the text given.
    struct Sources(std::sync::Arc<std::sync::Mutex<Vec<String>>>);
    impl MarkdownPlugin for Sources {
        fn name(&self) -> &str {
            "sources"
        }
        fn inline(&self, node: &mdast::Node, cx: &mut ParseContext<'_>) -> Option<Inline> {
            assert!(!cx.source().contains('\u{FDD0}'));
            if let mdast::Node::Strong(_) = node {
                let source = cx.node_source(node).unwrap_or_default().to_owned();
                self.0.lock().unwrap().push(source);
            }
            None
        }
    }
    let sources = std::sync::Arc::default();
    Parser::new()
        .plugin(Sources(std::sync::Arc::clone(&sources)))
        .markdown("中**“引号”**中，**涨幅：**5%");
    assert_eq!(*sources.lock().unwrap(), vec!["**“引号”**", "**涨幅：**"]);
}

#[test]
fn bare_urls_end_at_cjk_text() {
    let url = |url: &str| link(url, vec![t(url)]);
    assert_eq!(
        blocks("https://example.com。下一句"),
        vec![p(vec![url("https://example.com"), t("。下一句")])]
    );
    assert_eq!(
        blocks("详见 https://a.dev/docs，然后看www.b.dev"),
        vec![p(vec![
            t("详见 "),
            url("https://a.dev/docs"),
            t("，然后看www.b.dev"),
        ])]
    );
    assert_eq!(
        blocks("www.a.dev很好"),
        vec![p(vec![
            link("http://www.a.dev", vec![t("www.a.dev")]),
            t("很好")
        ])]
    );
    // Curly quotes, trailing punctuation, a second URL after CJK text.
    assert_eq!(
        blocks("见“https://a.dev/x”。或 https://b.dev.。"),
        vec![p(vec![
            t("见“"),
            url("https://a.dev/x"),
            t("”。或 "),
            url("https://b.dev"),
            t(".。"),
        ])]
    );
    assert_eq!(
        blocks("https://a.dev中https://b.dev"),
        vec![p(vec![url("https://a.dev"), t("中"), url("https://b.dev")])]
    );
    // Emphasis closing after the URL.
    assert_eq!(
        blocks("**来源：https://x.dev**。后面"),
        vec![p(vec![
            strong(vec![t("来源："), url("https://x.dev")]),
            t("。后面"),
        ])]
    );
    // Emphasis after the CJK text that ends the URL.
    assert_eq!(
        blocks("访问https://a.dev获取**数据**"),
        vec![p(vec![
            t("访问"),
            url("https://a.dev"),
            t("获取"),
            strong(vec![t("数据")]),
        ])]
    );
    // A path keeps its CJK characters and ends at CJK punctuation; angle
    // brackets and links keep the whole URL.
    assert_eq!(
        blocks("https://zh.wikipedia.org/wiki/中文"),
        vec![p(vec![url("https://zh.wikipedia.org/wiki/中文")])]
    );
    assert_eq!(
        blocks("见https://zh.wikipedia.org/wiki/中文（维基）。"),
        vec![p(vec![
            t("见"),
            url("https://zh.wikipedia.org/wiki/中文"),
            t("（维基）。"),
        ])]
    );
    assert_eq!(
        blocks("<https://zh.wikipedia.org/wiki/中文> [维基](https://zh.wikipedia.org/wiki/中文)"),
        vec![p(vec![
            url("https://zh.wikipedia.org/wiki/中文"),
            t(" "),
            link("https://zh.wikipedia.org/wiki/中文", vec![t("维基")]),
        ])]
    );
    // Code keeps its text; positions are offsets in the text given.
    assert_eq!(
        blocks("`https://a.dev中`"),
        vec![p(vec![code("https://a.dev中")])]
    );
    assert_eq!(
        node_sources("https://example.com。下一句"),
        vec![
            "Root: https://example.com。下一句",
            "Paragraph: https://example.com。下一句",
            "Link: https://example.com",
            "Text: https://example.com",
            "Text: 。下一句",
        ]
    );
}

#[test]
fn bare_urls_beside_latin_text_are_githubs() {
    let url = |url: &str| link(url, vec![t(url)]);
    assert_eq!(
        blocks(
            "See https://example.com/a?b#c. Or www.example.com/path, (https://x.dev/a_(b)) café"
        ),
        vec![p(vec![
            t("See "),
            url("https://example.com/a?b#c"),
            t(". Or "),
            link(
                "http://www.example.com/path",
                vec![t("www.example.com/path")]
            ),
            t(", ("),
            url("https://x.dev/a_(b)"),
            t(") café"),
        ])]
    );
    assert_eq!(
        blocks("https://a.dev/é/ü"),
        vec![p(vec![url("https://a.dev/é/ü")])]
    );
}

#[test]
fn bare_urls_in_link_text_are_text() {
    // Links do not contain other links (GFM): a URL written as a link's
    // text is that text, at any depth, from a reference or `<a>` too.
    assert_eq!(
        blocks("[https://a.com](https://b.com)"),
        vec![p(vec![link("https://b.com", vec![t("https://a.com")])])]
    );
    assert_eq!(
        blocks("[see **www.a.com** 中文](https://b.com)"),
        vec![p(vec![link(
            "https://b.com",
            vec![t("see "), strong(vec![t("www.a.com")]), t(" 中文")]
        )])]
    );
    assert_eq!(
        blocks("[https://a.com][r]\n\n[r]: https://b.com"),
        vec![p(vec![link("https://b.com", vec![t("https://a.com")])])]
    );
    assert_eq!(
        blocks("<a href=\"https://b.com\">https://a.com</a>"),
        vec![p(vec![link("https://b.com", vec![t("https://a.com")])])]
    );
}

#[test]
fn emphasis_beside_latin_text_is_commonmarks() {
    // CommonMark's examples, unchanged.
    assert_eq!(blocks("a**\"foo\"**"), vec![p(vec![t("a**\"foo\"**")])]);
    assert_eq!(blocks("a*\"foo\"*"), vec![p(vec![t("a*\"foo\"*")])]);
    assert_eq!(blocks("__foo__bar"), vec![p(vec![t("__foo__bar")])]);
    assert_eq!(
        blocks("foo**bar**"),
        vec![p(vec![t("foo"), strong(vec![t("bar")])])]
    );
    assert_eq!(
        blocks("**foo \"*bar*\" foo**"),
        vec![p(vec![strong(vec![
            t("foo \""),
            em(vec![t("bar")]),
            t("\" foo"),
        ])])]
    );
    assert_eq!(blocks("naïve**“q”**x"), vec![p(vec![t("naïve**“q”**x")])]);
    assert_eq!(
        blocks("**bold**text a*b*c"),
        vec![p(vec![
            strong(vec![t("bold")]),
            t("text a"),
            em(vec![t("b")]),
            t("c"),
        ])]
    );
}

#[test]
fn soft_and_hard_breaks() {
    assert_eq!(
        blocks("one\ntwo  \nthree\\\nfour"),
        vec![p(vec![
            t("one two"),
            Inline::Break,
            t("three"),
            Inline::Break,
            t("four"),
        ])]
    );
    // CRLF reads as LF.
    assert_eq!(blocks("a\r\nb\r\n\r\nc"), blocks("a\nb\n\nc"));
}

#[test]
fn headings_and_anchors() {
    assert_eq!(
        blocks("# Intro\n\nIntro\n=====\n\n## Intro\n\nSub\n---\n\n###### Getting *started*!"),
        vec![
            heading(1, "Intro", "intro"),
            heading(1, "Intro", "intro-1"),
            heading(2, "Intro", "intro-2"),
            heading(2, "Sub", "sub"),
            Block::Heading {
                level: 6,
                content: vec![t("Getting "), em(vec![t("started")]), t("!")],
                anchor: Some("getting-started".into()),
            },
        ]
    );
}

#[test]
fn links_images_and_references() {
    let source = "[a](https://a.com \"T\") [b][ref] [ref] ![i](i.png) ![r][img] <https://auto.dev> www.x.com x@y.com [none]\n\n[ref]: https://ref.dev\n[img]: r.png \"R\"";
    assert_eq!(
        blocks(source),
        vec![p(vec![
            Inline::Link {
                url: "https://a.com".into(),
                title: Some("T".into()),
                content: vec![t("a")],
            },
            t(" "),
            link("https://ref.dev", vec![t("b")]),
            t(" "),
            link("https://ref.dev", vec![t("ref")]),
            t(" "),
            Inline::Image(Image {
                src: "i.png".into(),
                alt: "i".into(),
                title: None,
                ..Image::default()
            }),
            t(" "),
            Inline::Image(Image {
                src: "r.png".into(),
                alt: "r".into(),
                title: Some("R".into()),
                ..Image::default()
            }),
            t(" "),
            link("https://auto.dev", vec![t("https://auto.dev")]),
            t(" "),
            link("http://www.x.com", vec![t("www.x.com")]),
            t(" "),
            link("mailto:x@y.com", vec![t("x@y.com")]),
            t(" [none]"),
        ])]
    );
}

#[test]
fn entities_are_decoded() {
    assert_eq!(
        blocks("a &amp; b &copy; &#65;"),
        vec![p(vec![t("a & b © A")])]
    );
}

#[test]
fn quotes_and_alerts() {
    assert_eq!(
        blocks("> quoted\n> > nested"),
        vec![Block::Blockquote {
            children: vec![
                p(vec![t("quoted")]),
                Block::Blockquote {
                    children: vec![p(vec![t("nested")])],
                    alert: None,
                },
            ],
            alert: None,
        }]
    );
    assert_eq!(
        blocks("> [!NOTE]\n> Useful **info**.\n\n> [!warning]\n\n> [!TIP]\n> \n> Para"),
        vec![
            Block::Blockquote {
                children: vec![p(vec![t("Useful "), strong(vec![t("info")]), t(".")])],
                alert: Some(Alert::Note),
            },
            Block::Blockquote {
                children: vec![],
                alert: Some(Alert::Warning),
            },
            Block::Blockquote {
                children: vec![p(vec![t("Para")])],
                alert: Some(Alert::Tip),
            },
        ]
    );
    // Not alone on its line, unknown, or turned off: a quote.
    for (source, options) in [
        ("> [!NOTE] inline", options()),
        ("> [!OTHER]\n> x", options()),
        (
            "> [!NOTE]\n> x",
            MarkdownOptions {
                alerts: false,
                ..options()
            },
        ),
    ] {
        let doc = Parser::new().options(options).markdown(source);
        assert!(
            matches!(&doc.blocks[0], Block::Blockquote { alert: None, .. }),
            "{source}: {doc:?}"
        );
    }
}

#[test]
fn lists() {
    assert_eq!(
        blocks("- a\n- b\n  1. c\n\n3. x\n4. y\n\n   z\n\n- [ ] todo\n- [x] done"),
        vec![
            Block::List {
                ordered: false,
                start: 1,
                loose: false,
                items: vec![
                    item(vec![p(vec![t("a")])]),
                    item(vec![
                        p(vec![t("b")]),
                        Block::List {
                            ordered: true,
                            start: 1,
                            loose: false,
                            items: vec![item(vec![p(vec![t("c")])])],
                        },
                    ]),
                ],
            },
            Block::List {
                ordered: true,
                start: 3,
                loose: true,
                items: vec![
                    item(vec![p(vec![t("x")])]),
                    item(vec![p(vec![t("y")]), p(vec![t("z")])]),
                ],
            },
            Block::List {
                ordered: false,
                start: 1,
                loose: false,
                items: vec![
                    ListItem {
                        checked: Some(false),
                        children: vec![p(vec![t("todo")])],
                    },
                    ListItem {
                        checked: Some(true),
                        children: vec![p(vec![t("done")])],
                    },
                ],
            },
        ]
    );
}

#[test]
fn code_blocks_and_rules() {
    assert_eq!(
        blocks(
            "```rust title=\"main.rs\"\nfn main() {}\n```\n\n    indented\n\n***\n\n~~~\nplain\n~~~"
        ),
        vec![
            Block::CodeBlock(CodeBlock {
                language: Some("rust".into()),
                meta: Some("title=\"main.rs\"".into()),
                code: "fn main() {}".into(),
                ..Default::default()
            }),
            Block::CodeBlock(CodeBlock::new(None, "indented")),
            Block::Rule,
            Block::CodeBlock(CodeBlock::new(None, "plain")),
        ]
    );
    // An unclosed fence runs to the end.
    assert_eq!(
        blocks("```js\nlet a"),
        vec![Block::CodeBlock(CodeBlock::new(Some("js".into()), "let a"))]
    );
}

#[test]
fn tables() {
    assert_eq!(
        blocks("| a | b | c |\n|:--|:-:|--:|\n| 1 | **2** |\n| x | y | z | extra |"),
        vec![Block::Table(Table {
            align: vec![ColumnAlign::Left, ColumnAlign::Center, ColumnAlign::Right],
            head: vec![
                TableCell::new(vec![t("a")]),
                TableCell::new(vec![t("b")]),
                TableCell::new(vec![t("c")]),
            ],
            rows: vec![
                vec![
                    TableCell::new(vec![t("1")]),
                    TableCell::new(vec![strong(vec![t("2")])]),
                    TableCell::default(),
                ],
                vec![
                    TableCell::new(vec![t("x")]),
                    TableCell::new(vec![t("y")]),
                    TableCell::new(vec![t("z")]),
                ],
            ],
        })]
    );
}

#[test]
fn footnotes_numbered_by_first_reference() {
    let doc = md(
        "B[^b] A[^a] B again[^b]\n\n[^a]: Note A[^c]\n[^b]: Note B\n[^c]: Note C\n[^unused]: Never",
    );
    assert_eq!(
        doc.blocks,
        vec![p(vec![
            t("B"),
            Inline::FootnoteReference {
                label: "b".into(),
                index: 1
            },
            t(" A"),
            Inline::FootnoteReference {
                label: "a".into(),
                index: 2
            },
            t(" B again"),
            Inline::FootnoteReference {
                label: "b".into(),
                index: 1
            },
        ])]
    );
    assert_eq!(
        doc.footnotes,
        vec![
            Footnote {
                label: "b".into(),
                index: 1,
                children: vec![p(vec![t("Note B")])],
            },
            Footnote {
                label: "a".into(),
                index: 2,
                children: vec![p(vec![
                    t("Note A"),
                    Inline::FootnoteReference {
                        label: "c".into(),
                        index: 3
                    }
                ])],
            },
            Footnote {
                label: "c".into(),
                index: 3,
                children: vec![p(vec![t("Note C")])],
            },
        ]
    );
}

#[test]
fn math() {
    assert_eq!(
        blocks(
            "Euler: $e^{i\\pi}+1=0$ and $$x$$.\n\n$$\n\\int_0^1 x\\,dx\n$$\n\n```math\na^2\n```"
        ),
        vec![
            p(vec![
                t("Euler: "),
                Inline::Math {
                    tex: "e^{i\\pi}+1=0".into()
                },
                t(" and "),
                Inline::Math { tex: "x".into() },
                t("."),
            ]),
            Block::Math {
                tex: "\\int_0^1 x\\,dx".into()
            },
            Block::Math { tex: "a^2".into() },
        ]
    );
    // Prices are prose.
    assert_eq!(
        blocks("It costs $5 and $10, or $x$."),
        vec![p(vec![
            t("It costs $5 and $10, or "),
            Inline::Math { tex: "x".into() },
            t("."),
        ])]
    );
    assert_eq!(
        blocks("Between $1 and *$2*"),
        vec![p(vec![t("Between $1 and "), em(vec![t("$2")])])]
    );
    // Turned off: text.
    let doc = Parser::new()
        .options(MarkdownOptions {
            math: false,
            ..options()
        })
        .markdown("$x$\n\n```math\na\n```");
    assert_eq!(
        doc.blocks,
        vec![
            p(vec![t("$x$")]),
            Block::CodeBlock(CodeBlock::new(Some("math".into()), "a"))
        ]
    );
}

#[test]
fn tex_delimiters() {
    assert_eq!(
        blocks(
            "Euler \\(e^{i\\pi} + 1 = 0\\), inline \\[x\\].\n\n\\[\n\\int_0^1 x\\,dx\n\\]\n\nAfter `\\(code\\)`"
        ),
        vec![
            p(vec![
                t("Euler "),
                Inline::Math {
                    tex: "e^{i\\pi} + 1 = 0".into()
                },
                t(", inline "),
                Inline::Math { tex: "x".into() },
                t("."),
            ]),
            Block::Math {
                tex: "\\int_0^1 x\\,dx".into()
            },
            p(vec![t("After "), code("\\(code\\)")]),
        ]
    );
    // In a list item and a quote.
    assert_eq!(
        blocks("> \\[ a^2 \\]"),
        vec![Block::Blockquote {
            children: vec![Block::Math { tex: "a^2".into() }],
            alert: None,
        }]
    );
    // In a fence: code.
    assert_eq!(
        blocks("```\n\\(x\\)\n```"),
        vec![Block::CodeBlock(CodeBlock::new(None, "\\(x\\)"))]
    );
    // Math off: escaped parentheses, as Markdown reads them.
    let doc = Parser::new()
        .options(MarkdownOptions {
            math: false,
            ..options()
        })
        .markdown("\\(x\\)");
    assert_eq!(doc.blocks, vec![p(vec![t("(x)")])]);
    // Streamed: closed while open.
    let doc = Parser::new()
        .options(MarkdownOptions {
            streaming: true,
            ..options()
        })
        .markdown("So \\(x^2 + y");
    assert_eq!(
        doc.blocks,
        vec![p(vec![
            t("So "),
            Inline::Math {
                tex: "x^2 + y".into()
            }
        ])]
    );
}

#[test]
fn escaped_brackets_are_text() {
    // Reference numbers written with escaped brackets: text, not display
    // formulas.
    assert_eq!(blocks("\\[1\\]\\[3\\]"), vec![p(vec![t("[1][3]")])]);
    assert_eq!(
        blocks("增长较快\\[1\\]\\[3\\]，见\\[注\\]。"),
        vec![p(vec![t("增长较快[1][3]，见[注]。")])]
    );
    // A formula in the same brackets.
    assert_eq!(blocks("\\[x^2\\]"), vec![Block::Math { tex: "x^2".into() }]);
}

#[test]
fn frontmatter() {
    let source = "---\ntitle: Hi\n---\n# Body";
    let doc = Parser::new()
        .options(MarkdownOptions {
            frontmatter: true,
            ..options()
        })
        .markdown(source);
    assert_eq!(
        doc.blocks,
        vec![
            Block::Custom(CustomNode::new("frontmatter").with_text("title: Hi")),
            heading(1, "Body", "body"),
        ]
    );
    // Off: a rule and a heading.
    assert_eq!(blocks(source)[0], Block::Rule);
}

#[test]
fn html_in_markdown() {
    let doc = md("Press <kbd>Ctrl</kbd> + <b>x</b>, E=mc<sup>2</sup><br>next");
    let [Block::Paragraph { content }] = doc.blocks.as_slice() else {
        panic!("{doc:?}");
    };
    assert_eq!(content[0], t("Press "));
    assert!(
        content.contains(&Inline::Keyboard {
            text: "Ctrl".into()
        }),
        "{content:?}"
    );
    assert!(content.contains(&strong(vec![t("x")])), "{content:?}");
    assert!(
        content.contains(&Inline::Superscript {
            content: vec![t("2")]
        }),
        "{content:?}"
    );
    assert!(content.contains(&Inline::Break), "{content:?}");

    // Flow HTML with Markdown between its tags.
    let doc = md("<details>\n<summary>More</summary>\n\nHidden **text**\n\n</details>\n\nAfter");
    assert_eq!(
        doc.blocks,
        vec![
            Block::Details {
                open: false,
                summary: vec![t("More")],
                children: vec![p(vec![t("Hidden "), strong(vec![t("text")])])],
            },
            p(vec![t("After")]),
        ]
    );

    // Turned off: text.
    let doc = Parser::new()
        .options(MarkdownOptions {
            html: false,
            ..options()
        })
        .markdown("a <b>x</b>\n\n<div>\nblock\n</div>");
    assert_eq!(
        doc.blocks,
        vec![
            p(vec![t("a <b>x</b>")]),
            p(vec![
                t("<div>"),
                Inline::Break,
                t("block"),
                Inline::Break,
                t("</div>")
            ]),
        ]
    );
}

#[test]
fn tags_of_no_element_are_text() {
    // Not HTML's elements: the tags show as written.
    assert_eq!(
        blocks("美股 <US tech> 板块与 <公司名> 都涨了"),
        vec![p(vec![t("美股 <US tech> 板块与 <公司名> 都涨了")])]
    );
    assert_eq!(
        blocks("a <Foo bar>b</Foo> c"),
        vec![p(vec![t("a <Foo bar>b</Foo> c")])]
    );
    // Alone on its line: the tag is text, the lines after it Markdown.
    assert_eq!(
        blocks("<US tech>\n**涨了** 2%\n\nNext"),
        vec![
            p(vec![t("<US tech> "), strong(vec![t("涨了")]), t(" 2%")]),
            p(vec![t("Next")]),
        ]
    );
    // HTML's elements, any case, and comments read as before.
    assert_eq!(
        blocks("x <B>y</B> <!-- hidden --> z"),
        blocks("x <b>y</b> <!-- hidden --> z")
    );
    assert_eq!(
        blocks("x <b>y</b>"),
        vec![p(vec![t("x "), strong(vec![t("y")])])]
    );
    // A `tag` extension's element is read as the extension.
    let doc = Parser::new()
        .extension(MarkdownExtension::tag("ticker", "Ticker"))
        .markdown("Buy <Ticker sym=\"AAPL\">Apple</Ticker> now");
    let [Block::Paragraph { content }] = doc.blocks.as_slice() else {
        panic!("{doc:?}");
    };
    assert!(
        content
            .iter()
            .any(|i| matches!(i, Inline::Custom(node) if node.name == "ticker")),
        "{content:?}"
    );
}

#[test]
fn mdx() {
    let parser = Parser::new()
        .options(MarkdownOptions {
            mdx: true,
            ..options()
        })
        .extension(MarkdownExtension::tag("callout", "Callout"));
    let doc = parser.markdown(
        "<Callout kind=\"tip\" open n={1 + 1}>\n  Some *text*\n</Callout>\n\nHi <Badge tone='x'>New</Badge> {name}\n\n{flow}\n\n<>\nfrag\n</>",
    );
    assert_eq!(
        doc.blocks,
        vec![
            Block::Custom(CustomNode {
                name: "callout".into(),
                attributes: [("kind", "tip"), ("open", "true"), ("n", "1 + 1")]
                    .into_iter()
                    .map(|(k, v)| (k.into(), v.into()))
                    .collect(),
                text: "Some text".into(),
                children: vec![p(vec![t("Some "), em(vec![t("text")])])],
                ..CustomNode::default()
            }),
            p(vec![
                t("Hi "),
                Inline::Custom(CustomNode {
                    name: "Badge".into(),
                    attributes: [("tone".into(), "x".into())].into_iter().collect(),
                    text: "New".into(),
                    content: vec![t("New")],
                    ..CustomNode::default()
                }),
                t(" "),
                Inline::Custom(CustomNode::new("expression").with_text("name")),
            ]),
            Block::Custom(CustomNode::new("expression").with_text("flow")),
            p(vec![t("frag")]),
        ]
    );
    // JSX not closed yet: read as Markdown.
    let doc = parser.markdown("Text <Callout");
    assert_eq!(doc.blocks.len(), 1);
}

#[test]
fn language_extension() {
    let doc = Parser::new()
        .extension(MarkdownExtension::language("chart", "Chart"))
        .markdown("```chart {\"w\":1}\nbar 1 2\n```\n\n```rust\nx\n```");
    assert_eq!(
        doc.blocks,
        vec![
            Block::Custom(
                CustomNode::new("chart")
                    .with_text("bar 1 2")
                    .with_attribute("meta", "{\"w\":1}")
            ),
            Block::CodeBlock(CodeBlock::new(Some("rust".into()), "x")),
        ]
    );
}

#[test]
fn pattern_extension() {
    let doc = Parser::new()
        .extension(MarkdownExtension::pattern("mention", r"@(\w+)"))
        .markdown("# Hi @ann\n\n**@bo** `@code` [@link](u) | x |\n\n| @c |\n|--|\n| @d |");
    let mention = |name: &str| {
        Inline::Custom(
            CustomNode::new("mention")
                .with_text(format!("@{name}"))
                .with_attribute("1", name),
        )
    };
    assert_eq!(
        doc.blocks,
        vec![
            Block::Heading {
                level: 1,
                content: vec![t("Hi "), mention("ann")],
                anchor: Some("hi-ann".into()),
            },
            p(vec![
                strong(vec![mention("bo")]),
                t(" "),
                code("@code"),
                t(" "),
                link("u", vec![t("@link")]),
                t(" | x |"),
            ]),
            Block::Table(Table {
                align: vec![ColumnAlign::None],
                head: vec![TableCell::new(vec![mention("c")])],
                rows: vec![vec![TableCell::new(vec![mention("d")])]],
            }),
        ]
    );
}

#[test]
fn container_extension() {
    let parser = Parser::new()
        .extension(MarkdownExtension::container("note", "note"))
        .extension(MarkdownExtension::pattern("mention", r"@\w+"));
    let doc = parser.markdown(
        "Intro[^1]\n\n:::note[Heads up]{kind=tip .wide}\nInside **bold** @x\n\n```\n:::\n```\n:::\n\n:::other\nstays\n:::\n\n[^1]: Foot",
    );
    assert_eq!(
        doc.blocks,
        vec![
            p(vec![
                t("Intro"),
                Inline::FootnoteReference {
                    label: "1".into(),
                    index: 1
                }
            ]),
            Block::Custom(CustomNode {
                name: "note".into(),
                attributes: [("label", "Heads up"), ("kind", "tip"), ("class", "wide")]
                    .into_iter()
                    .map(|(k, v)| (k.into(), v.into()))
                    .collect(),
                children: vec![
                    p(vec![
                        t("Inside "),
                        strong(vec![t("bold")]),
                        t(" "),
                        Inline::Custom(CustomNode::new("mention").with_text("@x")),
                    ]),
                    Block::CodeBlock(CodeBlock::new(None, ":::")),
                ],
                ..CustomNode::default()
            }),
            p(vec![t(":::other stays :::")]),
        ]
    );
    assert_eq!(doc.footnotes.len(), 1);
}

/// Inline code starting with `=` is a formula of the plugin's.
struct Formulas;

impl MarkdownPlugin for Formulas {
    fn name(&self) -> &str {
        "formulas"
    }

    fn inline(&self, node: &mdast::Node, cx: &mut ParseContext<'_>) -> Option<Inline> {
        let mdast::Node::InlineCode(code) = node else {
            return None;
        };
        let formula = code.value.strip_prefix('=')?;
        assert!(cx.node_source(node).is_some_and(|s| s.starts_with('`')));
        Some(Inline::Custom(
            CustomNode::new("formula").with_text(formula),
        ))
    }

    fn block(&self, node: &mdast::Node, cx: &mut ParseContext<'_>) -> Option<Block> {
        let mdast::Node::Blockquote(quote) = node else {
            return None;
        };
        // Read the children as the parser would, inside a node of its own.
        let children = cx.blocks(&quote.children);
        Some(Block::Custom(
            CustomNode::new("aside").with_children(children),
        ))
    }
}

#[test]
fn plugins() {
    let doc = Parser::new()
        .plugin(Formulas)
        .markdown("Sum `=A1+B1` and `code`\n\n> quoted `=x`");
    assert_eq!(
        doc.blocks,
        vec![
            p(vec![
                t("Sum "),
                Inline::Custom(CustomNode::new("formula").with_text("A1+B1")),
                t(" and "),
                code("code"),
            ]),
            Block::Custom(CustomNode::new("aside").with_children(vec![p(vec![
                t("quoted "),
                Inline::Custom(CustomNode::new("formula").with_text("x")),
            ])])),
        ]
    );
}

#[test]
fn streaming() {
    let parser = Parser::new().options(MarkdownOptions {
        streaming: true,
        ..options()
    });
    assert_eq!(
        parser.markdown("Some **bold").blocks,
        vec![p(vec![t("Some "), strong(vec![t("bold")])])]
    );
    assert_eq!(
        parser.markdown("See [docs](https://exa").blocks,
        vec![p(vec![t("See docs")])]
    );
    assert_eq!(
        parser.markdown("Run `cargo").blocks,
        vec![p(vec![t("Run "), code("cargo")])]
    );
    assert_eq!(
        parser.markdown("| a | b |\n| -").blocks,
        vec![Block::Table(Table {
            align: vec![ColumnAlign::None, ColumnAlign::None],
            head: vec![TableCell::new(vec![t("a")]), TableCell::new(vec![t("b")])],
            rows: vec![],
        })]
    );
    // Without the option, as written.
    assert_eq!(md("Some **bold").blocks, vec![p(vec![t("Some **bold")])]);
}

#[test]
fn streamed_reference_brackets_and_unknown_tags_stay_text() {
    // Every prefix of a streamed reply: reference numbers in escaped
    // brackets never flash as a formula, and words in an unknown tag never
    // vanish once their `>` has arrived.
    let parser = Parser::new().options(MarkdownOptions {
        streaming: true,
        ..options()
    });
    for source in [
        "增长较快\\[1\\]\\[3\\]，见 <US tech> 板块",
        "\\[1\\] \\[3\\]",
        "<foo> and <US tech>\nnext",
    ] {
        for (end, _) in source.char_indices().skip(1).chain([(source.len(), ' ')]) {
            let prefix = &source[..end];
            let doc = parser.markdown(prefix);
            let debug = format!("{:?}", doc.blocks);
            assert!(!debug.contains("Math"), "{prefix:?}: {debug}");
            let text = doc.plain_text();
            for tag in ["<US tech>", "<foo>"] {
                if prefix.contains(tag) {
                    assert!(text.contains(tag), "{prefix:?}: {text:?}");
                }
            }
        }
    }
    // Finished, the same text.
    assert_eq!(
        blocks("增长较快\\[1\\]\\[3\\]，见 <US tech> 板块"),
        vec![p(vec![t("增长较快[1][3]，见 <US tech> 板块")])]
    );
    assert_eq!(blocks("\\[1\\] \\[3\\]"), vec![p(vec![t("[1] [3]")])]);
    assert_eq!(blocks("<foo> x"), vec![p(vec![t("<foo> x")])]);
}

/// Every prefix of `source` (at each character), as a streamed reply
/// shows it.
fn streamed_prefixes(source: &str) -> impl Iterator<Item = (&str, Document)> {
    let parser = Parser::new().options(MarkdownOptions {
        streaming: true,
        ..options()
    });
    source
        .char_indices()
        .skip(1)
        .map(|(end, _)| end)
        .chain([source.len()])
        .map(move |end| (&source[..end], parser.markdown(&source[..end])))
}

/// The list items and blocks of code in `blocks`, at any depth.
fn walk<'b>(blocks: &'b [Block], items: &mut Vec<&'b ListItem>, code: &mut Vec<&'b CodeBlock>) {
    for block in blocks {
        match block {
            Block::List { items: list, .. } => {
                for item in list {
                    items.push(item);
                    walk(&item.children, items, code);
                }
            }
            Block::Blockquote { children, .. } | Block::Details { children, .. } => {
                walk(children, items, code);
            }
            Block::CodeBlock(block) => code.push(block),
            _ => {}
        }
    }
}

#[test]
fn streamed_markers_never_flash_empty_items_or_headings() {
    // A list marker alone, digits that become one and a `-` line being
    // typed: no empty item and no heading of the line above in any
    // prefix, and the finished reply as it parses without streaming.
    for source in [
        "para\n\n- one\n- two\n\n1. first\n2. second\n10. tenth",
        "Intro\n- **bold** item\n  - nested\n> - quoted\n> - again",
        "Title\n-- not a heading, a dash\n\nText\n== and equals",
        "Done: 1 + 1\n= 2, and -1\n-2 stays text",
    ] {
        for (prefix, doc) in streamed_prefixes(source) {
            let debug = format!("{:?}", doc.blocks);
            assert!(!debug.contains("Heading"), "{prefix:?}: {debug}");
            let (mut items, mut code) = (Vec::new(), Vec::new());
            walk(&doc.blocks, &mut items, &mut code);
            assert!(
                items.iter().all(|item| !item.children.is_empty()),
                "{prefix:?}: {debug}"
            );
        }
        let (_, streamed) = streamed_prefixes(source).last().expect("a prefix");
        assert_eq!(streamed.blocks, blocks(source), "{source:?}");
    }
    // A heading's underline is one once its line ends.
    let source = "Title\n---\nBody";
    for (prefix, doc) in streamed_prefixes(source) {
        let heading = doc
            .blocks
            .iter()
            .any(|b| matches!(b, Block::Heading { .. }));
        assert_eq!(heading, prefix.contains("---\n"), "{prefix:?}: {doc:?}");
    }
    assert_eq!(
        blocks(source),
        vec![heading(2, "Title", "title"), p(vec![t("Body")])]
    );
    // Finished, CommonMark as written.
    assert_eq!(
        blocks("para\n\n-"),
        vec![
            p(vec![t("para")]),
            Block::List {
                ordered: false,
                start: 1,
                loose: false,
                items: vec![item(vec![])],
            }
        ]
    );
    assert_eq!(blocks("Title\n--")[0], heading(2, "Title", "title"));
}

#[test]
fn streamed_fences_never_flash_empty_code_or_their_closer() {
    // A fence's info string and its closer being typed: no block of code
    // before its opening line ends, and no backtick of the closer in the
    // code.
    for source in [
        "Intro\n\n```python\nprint(1)\n```\n\nAfter",
        "- step\n\n  ```sh\n  ls\n  ```",
        "````md\n```\nnested\n```\n````",
        "~~~\nplain\n~~~",
    ] {
        let finished = blocks(source);
        let mut finished_code = Vec::new();
        walk(&finished, &mut Vec::new(), &mut finished_code);
        for (prefix, doc) in streamed_prefixes(source) {
            let (mut items, mut code) = (Vec::new(), Vec::new());
            walk(&doc.blocks, &mut items, &mut code);
            for block in code {
                // What a block holds is the start of what it holds
                // finished, never more (a closer's backtick).
                assert!(
                    finished_code
                        .iter()
                        .any(|f| f.code.starts_with(&block.code) && f.language == block.language),
                    "{prefix:?}: {block:?}"
                );
                // A language's name never shows half typed.
                let opener = format!("{}\n", block.language.as_deref().unwrap_or(""));
                assert!(prefix.contains(&opener), "{prefix:?}: {block:?}");
            }
        }
        let (_, streamed) = streamed_prefixes(source).last().expect("a prefix");
        assert_eq!(streamed.blocks, finished, "{source:?}");
    }
    // Finished, CommonMark as written: an open fence runs to the end.
    assert_eq!(
        blocks("```py\nx\n``"),
        vec![Block::CodeBlock(CodeBlock {
            language: Some("py".into()),
            meta: None,
            code: "x\n``".into(),
            ..Default::default()
        })]
    );
}

#[test]
fn streamed_stars_inside_words_stay_text() {
    // A `*` inside a word is closed by nothing the stream adds: no prefix
    // shows emphasis the finished reply does not have.
    for source in ["a*b", "f(x) = a*x + b\n\nso 2*3 is 6", "- x*y\n- a*b"] {
        for (prefix, doc) in streamed_prefixes(source) {
            let debug = format!("{:?}", doc.blocks);
            assert!(!debug.contains("Emphasis"), "{prefix:?}: {debug}");
        }
        let (_, streamed) = streamed_prefixes(source).last().expect("a prefix");
        assert_eq!(streamed.blocks, blocks(source), "{source:?}");
    }
    assert_eq!(blocks("a*b"), vec![p(vec![t("a*b")])]);
    // Emphasis written inside a word is still emphasis once closed.
    assert_eq!(
        blocks("a*b*c"),
        vec![p(vec![t("a"), em(vec![t("b")]), t("c")])]
    );
}

#[test]
fn empty_paragraphs_are_dropped() {
    assert_eq!(
        blocks("<!-- comment -->\n\na <!-- c --> b"),
        vec![p(vec![t("a  b")])]
    );
    assert_eq!(blocks(""), vec![]);
    assert_eq!(blocks("   \n\n  "), vec![]);
}

#[test]
fn never_panics() {
    let deep_list: String = (0..200)
        .map(|i| format!("{}- x\n", "  ".repeat(i)))
        .collect();
    let deep_quote = format!("{} x", ">".repeat(500));
    let parser = Parser::new()
        .options(MarkdownOptions {
            frontmatter: true,
            streaming: true,
            ..options()
        })
        .extension(MarkdownExtension::container("box", "box"))
        .extension(MarkdownExtension::pattern("any", r"\b"))
        .extension(MarkdownExtension::pattern("bad", r"("));
    let mdx = Parser::new().options(MarkdownOptions {
        mdx: true,
        streaming: true,
        ..options()
    });
    for source in [
        "",
        "***",
        "---",
        "\n",
        "\r\n\r\n",
        "[",
        "![",
        "<",
        "$",
        "$$",
        "`",
        "|",
        "| a |\n|",
        "> [!NOTE]",
        ":::box",
        ":::box\n:::",
        "::::::",
        "[^1]",
        "[^1]:",
        "<details>",
        "</details>",
        "{",
        "<A",
        "中文 **粗体** 😀 *é*",
        "a\u{0}b",
        &deep_list,
        &deep_quote,
    ] {
        let _ = parser.markdown(source);
        let _ = mdx.markdown(source);
        let _ = md(source);
    }
}

#[test]
fn a_long_reply_parses_quickly() {
    let chunk = "## Section\n\nSome **bold** text with `code`, a [link](https://example.com) and $x^2$.\n\n- item one\n- item two with *emphasis*\n\n```rust\nfn main() { println!(\"hi\"); }\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n> [!NOTE]\n> A note.\n\n";
    let source = chunk.repeat(20_000 / chunk.len() + 1);
    let parser = Parser::new()
        .options(MarkdownOptions {
            streaming: true,
            ..options()
        })
        .extension(MarkdownExtension::pattern("mention", r"@\w+"));
    let start = Instant::now();
    let doc = parser.markdown(&source);
    let elapsed = start.elapsed();
    assert!(doc.blocks.len() > 100);
    // Generous for debug builds; a release build takes a few milliseconds.
    assert!(elapsed.as_secs_f64() < 2.0, "{elapsed:?}");
}

#[test]
fn inline_html_images_keep_their_size_in_the_paragraph() {
    use nsh_core::geometry::Points;

    use super::super::ImageLength;
    // gpui-kit's `test_inline_html_image_stays_in_markdown_paragraph`.
    assert_eq!(
        blocks(
            r#"Before <img src="https://example.com/avatar.png" alt="Avatar" width="32" height="32" /> after."#
        ),
        vec![p(vec![
            t("Before "),
            Inline::Image(Image {
                alt: "Avatar".into(),
                width: Some(ImageLength::Points(Points(32.0))),
                height: Some(ImageLength::Points(Points(32.0))),
                ..Image::new("https://example.com/avatar.png")
            }),
            t(" after."),
        ])]
    );
    // `..._without_size_...`: no size is none.
    assert_eq!(
        blocks(r#"Before <img src="https://example.com/avatar.png" alt="Avatar"> after."#),
        vec![p(vec![
            t("Before "),
            Inline::Image(Image {
                alt: "Avatar".into(),
                ..Image::new("https://example.com/avatar.png")
            }),
            t(" after."),
        ])]
    );
    // A percentage, in an HTML block of its own.
    assert_eq!(
        blocks(r#"<img src="a.png" alt="A" width="100%" />"#),
        vec![p(vec![Inline::Image(Image {
            alt: "A".into(),
            width: Some(ImageLength::Fraction(nsh_core::geometry::Percentage(1.0))),
            ..Image::new("a.png")
        })])]
    );
}

#[test]
fn linked_images_are_in_their_link() {
    let image = Inline::Image(Image {
        alt: "alt".into(),
        ..Image::new("i.png")
    });
    assert_eq!(
        blocks("[![alt](i.png)](https://x.y)"),
        vec![p(vec![link("https://x.y", vec![image.clone()])])]
    );
    assert_eq!(
        blocks(r#"<a href="https://x.y"><img src="i.png" alt="alt"></a>"#),
        vec![p(vec![link("https://x.y", vec![image])])]
    );
}

#[test]
fn inline_html_marks_keep_their_color() {
    // gpui-kit's `inline_html_mark_applies_highlight_colors`.
    assert_eq!(
        blocks(
            r#"a <mark color="yellow">b</mark> <mark style="background-color: #336699">c</mark>"#
        ),
        vec![p(vec![
            t("a "),
            Inline::Highlight {
                content: vec![t("b")],
                color: Some("#facc15".into()),
            },
            t(" "),
            Inline::Highlight {
                content: vec![t("c")],
                color: Some("#336699".into()),
            },
        ])]
    );
}

#[test]
fn inline_html_marks_follow_gpui_kits_colors() {
    // gpui-kit's `inline_html_mark_applies_highlight_colors`.
    let source = concat!(
        r#"Plain <mark>highlighted</mark> text and "#,
        r##"<mark data_id="1" color="#ff000059">red</mark> and "##,
        r#"<mark style="background-color: #336699">hex</mark>."#
    );
    let mark = |text: &str, color: Option<&str>| Inline::Highlight {
        content: vec![t(text)],
        color: color.map(str::to_owned),
    };
    assert_eq!(
        blocks(source),
        vec![p(vec![
            t("Plain "),
            mark("highlighted", None),
            t(" text and "),
            mark("red", Some("#ff000059")),
            t(" and "),
            mark("hex", Some("#336699")),
            t("."),
        ])]
    );
}

#[test]
fn inline_html_formatting_holds_markdown() {
    // gpui-kit's `inline_html_formatting_tags_pair_across_siblings`: the
    // Markdown between paired tags is read as Markdown.
    let doc = blocks(
        "a <strong>b *c* <em>d</em></strong> e <b>f</b> <i>g</i> <del>h</del> <br> <strong>unclosed",
    );
    assert_eq!(
        doc,
        vec![p(vec![
            t("a "),
            strong(vec![
                t("b "),
                Inline::Emphasis {
                    content: vec![t("c")]
                },
                t(" "),
                Inline::Emphasis {
                    content: vec![t("d")]
                },
            ]),
            t(" e "),
            strong(vec![t("f")]),
            t(" "),
            Inline::Emphasis {
                content: vec![t("g")]
            },
            t(" "),
            Inline::Strikethrough {
                content: vec![t("h")]
            },
            t(" "),
            Inline::Break,
            t(" unclosed"),
        ])]
    );
    // A link's content as well; a `<mark>` keeps its color around it.
    assert_eq!(
        blocks(r#"<a href="https://x.y" title="T">**go**</a> <mark color="blue">`x`</mark>"#),
        vec![p(vec![
            Inline::Link {
                url: "https://x.y".into(),
                title: Some("T".into()),
                content: vec![strong(vec![t("go")])],
            },
            t(" "),
            Inline::Highlight {
                content: vec![Inline::Code { code: "x".into() }],
                color: Some("#3b82f6".into()),
            },
        ])]
    );
    // Elements with literal content stay HTML.
    assert_eq!(
        blocks("<code>*x*</code>"),
        vec![p(vec![Inline::Code { code: "*x*".into() }])]
    );
}

#[test]
fn hostile_markdown_shapes_do_not_panic_and_render_readable_text() {
    let inputs = [
        ("a\n-|\n- <", "a"),
        ("a\n-|\n- <a\nb", "a"),
        ("a\n-:\n- <", "a"),
        ("> a\n> -|\n> - <", "a"),
        ("i\n-\n--\ne\n-", "i"),
        ("i\n=\n==\ne\n=", "i"),
        ("i\n-\n--\n---\ne\n-", "i"),
        ("> i\n> -\n> --\n> e\n> -", "i"),
    ];
    for (source, expected) in inputs {
        for (streaming, math, mdx) in [
            (false, true, false),
            (true, true, false),
            (false, false, false),
            (false, true, true),
        ] {
            let doc = Parser::new()
                .options(MarkdownOptions {
                    streaming,
                    math,
                    mdx,
                    ..options()
                })
                .markdown(source);
            let plain = doc.plain_text();
            assert!(
                plain.contains(expected),
                "missing {expected:?} in {plain:?} for {source:?} (streaming={streaming} math={math} mdx={mdx})"
            );
        }
    }
}

#[test]
fn deep_nesting_near_and_past_bound_survives_small_stack() {
    let handle = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            for n in [1, 31, 32, 33, 63, 64, 65, 128, 1_000, 20_000, 130_000] {
                let quotes = format!("{}<b>x</b>", ">".repeat(n));
                let doc = Parser::new().markdown(&quotes);
                assert!(
                    doc.plain_text().contains('x'),
                    "deep quotes ({n}) lost content"
                );
            }
            for n in [31, 32, 33, 63, 64, 65, 2_000] {
                let lists = format!("{}item", "- ".repeat(n));
                let doc = Parser::new().markdown(&lists);
                assert!(
                    doc.plain_text().contains("item"),
                    "deep lists ({n}) lost content"
                );
            }
            // Past `to_mdast`'s tree depth limit: degrades to readable plain text.
            let deep_em = format!("{}hello{}", "*".repeat(400), "*".repeat(400));
            assert!(Parser::new().markdown(&deep_em).plain_text().contains("hello"));

            let deep_links = format!("{}hello{}", "[".repeat(400), "](https://example.com)".repeat(400));
            assert!(
                Parser::new()
                    .markdown(&deep_links)
                    .plain_text()
                    .contains("hello")
            );

            // Deep HTML, custom containers, and streaming held lines.
            let deep_html = format!("{}ok{}", "<div>".repeat(2_000), "</div>".repeat(2_000));
            assert!(
                Parser::new().markdown(&deep_html).plain_text().contains("ok"),
                "deep HTML must flatten to readable text instead of dropping content"
            );

            let deep_containers = format!("{}inside", ":::note\n".repeat(1_000));
            let doc = Parser::new()
                .extension(MarkdownExtension::container("note", "note"))
                .markdown(&deep_containers);
            assert!(doc.plain_text().contains("inside"));

            let deep_hold = format!("{}``", "```a\n".repeat(2_000));
            let _ = Parser::new()
                .options(MarkdownOptions {
                    streaming: true,
                    ..options()
                })
                .markdown(&deep_hold);

            // An image before a deeply nested quote stays intact, while an image inside it
            // past MAX_DEPTH flattens to text (never mounted as an image).
            let with_image = format!("![a](/work/a.png)\n\n{}<b>x</b>", ">".repeat(20_000));
            let doc = Parser::new()
                .options(MarkdownOptions {
                    math: false,
                    ..options()
                })
                .markdown(&with_image);
            assert!(matches!(
                doc.blocks.first(),
                Some(Block::Paragraph { content })
                    if matches!(content.as_slice(), [Inline::Image(img)] if img.src == "/work/a.png")
            ));

            let hidden_image = format!("{}![secret](/work/secret.png)", ">".repeat(20_000));
            let doc = Parser::new()
                .options(MarkdownOptions {
                    math: false,
                    ..options()
                })
                .markdown(&hidden_image);
            fn has_image(blocks: &[Block]) -> bool {
                blocks.iter().any(|b| match b {
                    Block::Paragraph { content } | Block::Heading { content, .. } => {
                        content.iter().any(|i| matches!(i, Inline::Image(_)))
                    }
                    Block::Blockquote { children, .. } | Block::Details { children, .. } => {
                        has_image(children)
                    }
                    Block::List { items, .. } => items.iter().any(|i| has_image(&i.children)),
                    _ => false,
                })
            }
            assert!(!has_image(&doc.blocks));
        })
        .expect("spawn small-stack thread");
    handle.join().expect("small-stack thread did not panic");
}

/// Emphasis, strikethrough and list items are matched through indexes instead of by looking at
/// everything before them; the trees must stay those of upstream markdown 1.0.0.
#[test]
fn emphasis_and_list_matching_differential_matches_upstream() {
    const EMPHASIS: &[&str] = &[
        "*", "**", "***", "****", "_", "__", "___", "~", "~~", "~~~", "a", "a", "b", " ", " ", ".",
        "!", "[", "]", "(u)", "![", "\n", "<b>", "</b>", "`", "\\", "中", "-", "|", "(", ")",
        "\u{a0}", "*****", "_____", "~~~~~", "[a](b)", "[a][b]", "![a](b)", "\n\n",
    ];
    const LISTS: &[&str] = &[
        "- ", "* ", "+ ", "1. ", "2) ", "\n", "\n", "  ", "   ", "    ", "> ", "```\n", "```", "a",
        "b", "\n\n", "[ ] ", "[x] ", "|", "---", "\t", "# ", "<b>", "-",
    ];
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = |bound: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % bound as u64) as usize
    };
    let mut checked = 0usize;
    for tokens in [EMPHASIS, LISTS] {
        for _ in 0..6_000 {
            let cap = if next(4) == 0 { 60 } else { 16 };
            let text: String = (0..=next(cap))
                .map(|_| tokens[next(tokens.len())])
                .collect();
            for single_tilde in [true, false] {
                let mut ours_options = markdown::ParseOptions::gfm();
                ours_options.gfm_strikethrough_single_tilde = single_tilde;
                let mut upstream_options = upstream_markdown::ParseOptions::gfm();
                upstream_options.gfm_strikethrough_single_tilde = single_tilde;
                // Upstream panics on a few list shapes, which the vendored copy fixes.
                let upstream = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    upstream_markdown::to_mdast(&text, &upstream_options)
                }));
                let (Ok(Ok(upstream)), Ok(ours)) =
                    (upstream, markdown::to_mdast(&text, &ours_options))
                else {
                    continue;
                };
                assert_eq!(
                    format!("{ours:?}"),
                    format!("{upstream:?}"),
                    "AST mismatch for {text:?} with single_tilde={single_tilde}"
                );
                checked += 1;
            }
        }
    }
    assert!(checked > 20_000, "only {checked} documents were comparable");
}

#[test]
fn normal_markdown_differential_matches_upstream() {
    let corpus = [
        "# Heading 1\n\n## Heading 2\n\nParagraph with **bold**, *italic*, ~~strike~~, `code`.",
        "- one\n- two\n  - nested\n    1. ordered\n    2. second\n- [x] done\n- [ ] todo",
        "| Col A | Col B |\n| :--- | ---: |\n| 1 | `a\\|b` |\n| 2 | **bold** |",
        "> Quote line 1\n> > Nested quote\n>\n> - list in quote\n> - second",
        "> [!NOTE]\n> Alert content with [link](https://example.com) and ![img](https://example.com/a.png).",
        "```rust title=main.rs\nfn main() {\n    println!(\"hi\");\n}\n```",
        "Reference [example][ref] and footnote[^1].\n\n[ref]: https://example.com \"Title\"\n[^1]: Footnote body.",
        "Math $a + b = c$ and display:\n\n$$\nx^2 + y^2 = z^2\n$$",
        "---\ntitle: Hello\n---\n\nBody after frontmatter.",
        "HTML <details><summary>More</summary>\n\nInner **markdown**.\n\n</details>",
        "Setext H1\n=========\n\nSetext H2\n---------\n\n---\n\nAfter rule.",
        "Autolink https://example.com/path and user@example.com.",
        "Escapes \\*not italic\\* and entities &amp; &#123; &#x7D;.",
        "Hard break  \nnext line\\\nthird line.",
        "<b>bold html</b> and <a href=\"https://example.com\">link</a>.",
        // Multi-line container/continuation regression inputs (Round 2 Finding 2):
        "a\n> ---",
        "Summary\n> ---\nquoted",
        "a\n> -\n> b",
        "\ta\n-\t\ta\n\t\ta",
        // Valid EOF-memoized inline HTML edge cases:
        "<!-- a <!-->",
        "<!-- a <!--->",
        "<? a ??>",
        "<![CDATA[ a ]]>",
        // Unclosed-quote / overlapping-tag inline HTML cases (Round 3 Finding 4):
        "\n<g Src=' S\n<g Src=' Srcg Src=' S-->rcdib9",
        "\n<g Src=\" S\n<g Src=\" Srcg Src=\" S-->rcdib9",
        "<a b='c <d e='f' g='h'>",
        "<a b=\"c <d e=\"f\" g=\"h\">",
        "<a b='unclosed <c d='also",
    ];

    let mut opts = markdown::ParseOptions::gfm();
    opts.constructs.math_text = true;
    opts.constructs.math_flow = true;
    opts.constructs.frontmatter = true;
    let mut up_opts = upstream_markdown::ParseOptions::gfm();
    up_opts.constructs.math_text = true;
    up_opts.constructs.math_flow = true;
    up_opts.constructs.frontmatter = true;

    for sample in corpus {
        let ours = markdown::to_mdast(sample, &opts).expect("vendored parse");
        let upstream = upstream_markdown::to_mdast(sample, &up_opts).expect("upstream parse");
        assert_eq!(
            format!("{ours:?}"),
            format!("{upstream:?}"),
            "AST mismatch on corpus sample: {sample:?}"
        );
    }

    // Verify rendered structure for the container-continuation regressions explicitly.
    let quote_rule = Parser::new().markdown("a\n> ---");
    assert!(
        matches!(
            quote_rule.blocks.as_slice(),
            [Block::Paragraph { .. }, Block::Blockquote { children, .. }]
                if matches!(children.as_slice(), [Block::Rule])
        ),
        "a\\n> --- must produce a quote holding a horizontal rule, got: {quote_rule:?}"
    );
    let quote_para = Parser::new().markdown("a\n> -\n> b");
    assert!(
        matches!(
            quote_para.blocks.as_slice(),
            [Block::Paragraph { .. }, Block::Blockquote { children, .. }]
                if matches!(children.as_slice(), [Block::Paragraph { .. }])
        ),
        "a\\n> -\\n> b must produce a quote holding one paragraph, got: {quote_para:?}"
    );

    // Also test exact parity for blockquotes and lists up to MAX_DEPTH (32).
    for depth in [1, 8, 16, 32] {
        let quotes = format!("{}hello **world**", "> ".repeat(depth));
        let ours = markdown::to_mdast(&quotes, &opts).unwrap();
        let upstream = upstream_markdown::to_mdast(&quotes, &up_opts).unwrap();
        assert_eq!(format!("{ours:?}"), format!("{upstream:?}"));

        let lists = format!("{}item", "- ".repeat(depth));
        let ours = markdown::to_mdast(&lists, &opts).unwrap();
        let upstream = upstream_markdown::to_mdast(&lists, &up_opts).unwrap();
        assert_eq!(format!("{ours:?}"), format!("{upstream:?}"));
    }

    // Differential check over 2,000 generated multi-line documents where adjacent lines
    // directly interact (containers, lazy continuation, setext underlines, thematic breaks,
    // tables, indented code) without blank lines separating every fragment.
    // Uses `frontmatter: false` (T3's options) because upstream 1.0.0 has a `column_start`
    // bug on unclosed `---` frontmatter (fixed here, covered by `harden_tests`).
    let mut multi_opts = markdown::ParseOptions::gfm();
    multi_opts.constructs.math_text = true;
    multi_opts.constructs.math_flow = true;
    let mut multi_up_opts = upstream_markdown::ParseOptions::gfm();
    multi_up_opts.constructs.math_text = true;
    multi_up_opts.constructs.math_flow = true;
    let mut state: u64 = 0x1234_5678_9abc_def0;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let lines = [
        "a",
        "Summary",
        "> ---",
        "> -",
        "> b",
        "> quoted **text**",
        "- item a",
        "- item b",
        "  continued",
        "1. first",
        "2. second",
        "---",
        "===",
        "|",
        "| h1 | h2 |",
        "| - | - |",
        "| c1 | c2 |",
        "\ta",
        "-\t\ta",
        "\t\ta",
        "# Title",
        "```js",
        "const x = 1;",
        "```",
        "Inline $x+1$ formula.",
        "[link](https://example.com)",
        "<b>bold</b>",
        "<g a=' S",
        "<g a=' x' b=' y>",
        "<g a=\" S",
        "<g a=\" x\" b=\" y>",
        "<!-- open",
        "<? open",
        "",
    ];
    let mut doc = String::new();
    for _ in 0..2_000 {
        doc.clear();
        let count = 2 + (next() as usize % 8);
        for i in 0..count {
            if i > 0 {
                doc.push('\n');
            }
            doc.push_str(lines[next() as usize % lines.len()]);
        }
        let upstream = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            upstream_markdown::to_mdast(&doc, &multi_up_opts)
        }));
        let Ok(Ok(upstream)) = upstream else {
            // Upstream panicked on a hostile combination; vendored must still succeed.
            let _ = markdown::to_mdast(&doc, &multi_opts);
            continue;
        };
        let ours = markdown::to_mdast(&doc, &multi_opts).expect("vendored generated");
        assert_eq!(
            format!("{ours:?}"),
            format!("{upstream:?}"),
            "AST mismatch on multi-line generated doc: {doc:?}"
        );
    }
}

#[test]
fn round2_parser_panics_do_not_panic_under_any_t3_options() {
    let inputs = [
        "[x](u (- \n))",
        "![](a (a@.a\n))",
        "![](a (\na@.a))",
        "<![C&#;",
        "<![CDATA\u{5e3}aaa&;",
    ];
    for input in inputs {
        for streaming in [false, true] {
            for math in [false, true] {
                for html in [false, true] {
                    let opts = MarkdownOptions {
                        streaming,
                        math,
                        html,
                        frontmatter: false,
                        mdx: false,
                        ..options()
                    };
                    let doc = Parser::new().options(opts).markdown(input);
                    let _ = doc.plain_text();
                }
            }
        }
    }
}

#[test]
fn table_padding_bounds_prevent_memory_blowup_and_preserve_text() {
    // 1. 96 KB GFM table with ~16,000 header columns and 16,000 short body rows.
    let n = 16_000usize;
    let gfm_wide = format!(
        "{}\n{}\n{}",
        "|a".repeat(n),
        "|-".repeat(n),
        "b\n".repeat(n)
    );
    let doc = Parser::new().markdown(&gfm_wide);
    let total_table_cells: usize = doc
        .blocks
        .iter()
        .map(|b| match b {
            Block::Table(t) => t.head.len() + t.rows.iter().map(Vec::len).sum::<usize>(),
            _ => 0,
        })
        .sum();
    assert!(
        total_table_cells <= crate::text_view::common::MAX_DOCUMENT_TABLE_CELLS,
        "table cells exceeded budget: {total_table_cells}"
    );
    let plain = doc.plain_text();
    assert!(plain.contains('a') && plain.contains('b'));

    // 2. 48 KB HTML table with colspan=64 and empty rows alongside a valid image.
    let m = 1_300usize;
    let html_wide = format!(
        "![ok](/work/ok.png)\n\n<table>\n<tr>{}</tr>\n{}</table>",
        "<td colspan=64>cell</td>".repeat(m),
        "<tr></tr>\n".repeat(3 * m)
    );
    let doc = Parser::new()
        .options(MarkdownOptions {
            math: false,
            ..options()
        })
        .markdown(&html_wide);
    assert!(
        matches!(
            doc.blocks.first(),
            Some(Block::Paragraph { content })
                if matches!(content.as_slice(), [Inline::Image(img)] if img.src == "/work/ok.png")
        ),
        "image outside oversized HTML table must remain intact"
    );
    assert!(doc.plain_text().contains("cell"));

    // 3. Multiple moderately wide tables stay under the per-document table cell budget.
    let mut many = String::new();
    let cols = 100usize;
    let body_rows = 200usize;
    let one_table = format!(
        "{}\n{}\n{}\n",
        "|h".repeat(cols),
        "|-".repeat(cols),
        "x\n".repeat(body_rows)
    );
    for _ in 0..4 {
        many.push_str(&one_table);
    }
    let doc = Parser::new().markdown(&many);
    let total_cells: usize = doc
        .blocks
        .iter()
        .map(|b| match b {
            Block::Table(t) => t.head.len() + t.rows.iter().map(Vec::len).sum::<usize>(),
            _ => 0,
        })
        .sum();
    assert!(
        total_cells <= crate::text_view::common::MAX_DOCUMENT_TABLE_CELLS,
        "document table cell budget exceeded: {total_cells}"
    );
}

#[test]
fn previously_quadratic_html_and_unclosed_shapes_stay_fast() {
    let repeat_to = |pat: &str, bytes: usize| pat.repeat((bytes / pat.len()).max(1));
    let parser = Parser::new();
    for (name, pat) in [
        ("<b><p>", "<b><p>"),
        ("<b>", "<b>"),
        ("<a><b><div>", "<a><b><div>"),
        ("a <?", "a <?"),
        ("a <!-- ", "a <!-- "),
    ] {
        let input = repeat_to(pat, 32 * 1024);
        let t0 = std::time::Instant::now();
        let _ = parser.markdown(&input);
        let elapsed = t0.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "{name} at 32 KiB took too long: {elapsed:?}"
        );
    }
}

#[test]
fn nested_non_tag_html_shares_document_table_cell_budget() {
    let cols = 256usize;
    let body_rows = 63usize;
    let chunk = format!(
        "<US tech>\n{}\n{}\n{}\n",
        "|a".repeat(cols),
        "|-".repeat(cols),
        "b\n".repeat(body_rows),
    );
    let mut input = String::new();
    while input.len() + chunk.len() <= 131_000 {
        input.push_str(&chunk);
    }
    let doc = Parser::new().markdown(&input);
    fn count_table_cells(blocks: &[Block]) -> usize {
        blocks
            .iter()
            .map(|b| match b {
                Block::Table(t) => t.head.len() + t.rows.iter().map(Vec::len).sum::<usize>(),
                Block::Blockquote { children, .. } | Block::Details { children, .. } => {
                    count_table_cells(children)
                }
                Block::List { items, .. } => {
                    items.iter().map(|i| count_table_cells(&i.children)).sum()
                }
                Block::Custom(node) => count_table_cells(&node.children),
                _ => 0,
            })
            .sum()
    }
    let total_cells = count_table_cells(&doc.blocks);
    assert!(
        total_cells <= crate::text_view::common::MAX_DOCUMENT_TABLE_CELLS,
        "nested non-tag HTML parses bypassed document table cell budget: {total_cells}"
    );
    assert!(doc.plain_text().contains("US tech"));
}

#[test]
#[should_panic]
fn parser_panic_is_not_swallowed_in_tests() {
    // Known upstream MDX-only panic at `character_reference.rs:196` (MDX is never enabled
    // by T3). In `cfg(test)`, `call_to_mdast` must re-raise instead of silently swallowing
    // a parser panic that would abort wasm32.
    let mdx_panic = "![C\0[x]  <img src=\"a.[\0&aolmg\">\n]";
    let _ = Parser::new()
        .options(MarkdownOptions {
            mdx: true,
            ..options()
        })
        .markdown(mdx_panic);
}

#[test]
fn plain_text_fallback_preserves_paragraphs_and_line_breaks() {
    let deep_em = format!(
        "# Title\n\nline one\nline two\n\n{}deep{}",
        "*".repeat(400),
        "*".repeat(400)
    );
    let doc = Parser::new().markdown(&deep_em);
    assert!(
        doc.blocks.len() >= 3,
        "fallback should keep paragraphs separate instead of collapsing into one: {doc:?}"
    );
    let plain = doc.plain_text();
    assert!(plain.contains("Title"));
    assert!(plain.contains("line one\nline two"));
    assert!(plain.contains("deep"));
}

#[test]
fn fuzz_parser_markdown_thousands_of_cases_no_panic() {
    const TOKENS: &[&str] = &[
        "\n",
        "\r\n",
        "-",
        "--",
        "---",
        "=",
        "==",
        "|",
        ":",
        ">",
        "> ",
        "- ",
        "* ",
        "1. ",
        "[^a]:",
        "[^a]",
        "<",
        "</",
        "<b>",
        "</b>",
        "<a ",
        "<US tech>",
        "<!--",
        "-->",
        "`",
        "```",
        "~",
        "~~",
        "*",
        "**",
        "_",
        "[",
        "]",
        "(",
        ")",
        "{",
        "}",
        "$",
        "$$",
        "\\(",
        "\\)",
        "\\[",
        "\\]",
        "#",
        "\\",
        " ",
        "\t",
        "a",
        "i",
        "e",
        "x",
        "https://example.com",
        "中文",
        "。",
        ":::note\n",
        ":::\n",
    ];
    let handle = std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| {
            let mut state: u64 = 0xfeed_face_cafe_beef;
            let mut next = || {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state
            };
            let parser_default =
                Parser::new().extension(MarkdownExtension::container("note", "note"));
            let parser_streaming = Parser::new().options(MarkdownOptions {
                streaming: true,
                ..options()
            });
            let parser_mdx = Parser::new().options(MarkdownOptions {
                mdx: true,
                frontmatter: true,
                ..options()
            });

            let mut buf = String::new();
            for i in 0..5_000 {
                buf.clear();
                let len = if i < 4_000 {
                    1 + (next() as usize % 20)
                } else {
                    15 + (next() as usize % 60)
                };
                for _ in 0..len {
                    buf.push_str(TOKENS[next() as usize % TOKENS.len()]);
                }
                let _ = parser_default.markdown(&buf);
                let _ = parser_streaming.markdown(&buf);
                if i % 5 == 0 {
                    let _ = parser_mdx.markdown(&buf);
                }
            }
        })
        .expect("spawn fuzz thread");
    handle.join().expect("parser fuzz thread panicked");
}
