//! Public API of `markdown-rs`.
//!
//! This module exposes primarily [`to_html()`][].
//! It also exposes [`to_html_with_options()`][] and [`to_mdast()`][].
//!
//! * [`to_html()`][]
//!   — safe way to transform (untrusted?) markdown into HTML
//! * [`to_html_with_options()`][]
//!   — like `to_html` but lets you configure how markdown is turned into
//!   HTML, such as allowing dangerous HTML or turning on/off different
//!   constructs (GFM, MDX, and the like)
//! * [`to_mdast()`][]
//!   — turn markdown into a syntax tree
//!
//! ## Features
//!
//! * **`default`**
//!   — nothing is enabled by default
//! * **`log`**
//!   — enable logging (includes `dep:log`);
//!   you can show logs with `RUST_LOG=debug`
//! * **`serde`**
//!   — enable serde to serialize ASTs and configuration (includes `dep:serde`)

#![no_std]
#![deny(clippy::pedantic)]
#![allow(clippy::doc_link_with_quotes)]
#![allow(clippy::missing_panics_doc)]
#![allow(clippy::must_use_candidate)]
#![allow(clippy::too_many_lines)]
#![allow(clippy::result_large_err)]
#![allow(
    clippy::byte_char_slices,
    clippy::implicit_saturating_sub,
    clippy::manual_assert_eq,
    clippy::manual_clear,
    clippy::useless_borrows_in_formatting
)]
#![doc(
    html_logo_url = "https://raw.githubusercontent.com/wooorm/markdown-rs/8924580/media/logo-monochromatic.svg?sanitize=true"
)]

extern crate alloc;
mod configuration;
mod construct;
mod event;
mod parser;
mod resolve;
mod state;
mod subtokenize;
mod to_html;
mod to_mdast;
mod tokenizer;
mod util;

pub mod mdast; // To do: externalize?
pub mod message; // To do: externalize.
pub mod unist; // To do: externalize.

#[doc(hidden)]
pub use util::character_reference::{decode_named, decode_numeric};

#[doc(hidden)]
pub use util::identifier::{id_cont, id_start};

#[doc(hidden)]
pub use util::sanitize_uri::sanitize;

#[doc(hidden)]
pub use util::location::Location;

pub use util::line_ending::LineEnding;

pub use util::mdx::{
    EsmParse as MdxEsmParse, ExpressionKind as MdxExpressionKind,
    ExpressionParse as MdxExpressionParse, Signal as MdxSignal,
};

pub use configuration::{CompileOptions, Constructs, Options, ParseOptions};

use alloc::string::String;

/// Turn markdown into HTML.
///
/// Compiles markdown to HTML according to `CommonMark`.
/// Use [`to_html_with_options()`][] to configure how markdown is turned into
/// HTML.
///
/// ## Examples
///
/// ```
/// use markdown::to_html;
///
/// assert_eq!(to_html("# Hi Mercury!"), "<h1>Hi Mercury!</h1>");
/// ```
pub fn to_html(value: &str) -> String {
    to_html_with_options(value, &Options::default()).unwrap()
}

/// Turn markdown into HTML, with configuration.
///
/// ## Errors
///
/// `to_html_with_options()` never errors with normal markdown because markdown
/// does not have syntax errors, so feel free to `unwrap()`.
/// However, MDX does have syntax errors.
/// When MDX is turned on, there are several errors that can occur with how
/// expressions, ESM, and JSX are written.
///
/// ## Examples
///
/// ```
/// use markdown::{to_html_with_options, CompileOptions, Options};
/// # fn main() -> Result<(), markdown::message::Message> {
///
/// // Use GFM:
/// let result = to_html_with_options("~Venus~Mars!", &Options::gfm())?;
///
/// assert_eq!(result, "<p><del>Venus</del>Mars!</p>");
///
/// // Live dangerously / trust the author:
/// let result = to_html_with_options("<div>\n\n# Hi Jupiter!\n\n</div>", &Options {
///     compile: CompileOptions {
///       allow_dangerous_html: true,
///       allow_dangerous_protocol: true,
///       ..CompileOptions::default()
///     },
///     ..Options::default()
/// })?;
///
/// assert_eq!(result, "<div>\n<h1>Hi Jupiter!</h1>\n</div>");
/// # Ok(())
/// # }
/// ```
pub fn to_html_with_options(value: &str, options: &Options) -> Result<String, message::Message> {
    let (events, parse_state) = parser::parse(value, &options.parse)?;
    Ok(to_html::compile(
        &events,
        parse_state.bytes,
        &options.compile,
    ))
}

/// Turn markdown into a syntax tree.
///
/// ## Errors
///
/// `to_mdast()` never errors with normal markdown because markdown does not
/// have syntax errors, so feel free to `unwrap()`.
/// However, MDX does have syntax errors.
/// When MDX is turned on, there are several errors that can occur with how
/// JSX, expressions, or ESM are written.
///
/// ## Examples
///
/// ```
/// use markdown::{to_mdast, ParseOptions};
/// # fn main() -> Result<(), markdown::message::Message> {
///
/// let tree = to_mdast("# Hi *Earth*!", &ParseOptions::default())?;
///
/// println!("{:?}", tree);
/// // => Root { children: [Heading { children: [Text { value: "Hi ", position: Some(1:3-1:6 (2-5)) }, Emphasis { children: [Text { value: "Earth", position: Some(1:7-1:12 (6-11)) }], position: Some(1:6-1:13 (5-12)) }, Text { value: "!", position: Some(1:13-1:14 (12-13)) }], position: Some(1:1-1:14 (0-13)), depth: 1 }], position: Some(1:1-1:14 (0-13)) }
/// # Ok(())
/// # }
/// ```
pub fn to_mdast(value: &str, options: &ParseOptions) -> Result<mdast::Node, message::Message> {
    let (events, parse_state) = parser::parse(value, options)?;
    let node = to_mdast::compile(&events, parse_state.bytes)?;
    Ok(node)
}

#[cfg(test)]
mod harden_tests {
    extern crate std;
    use super::*;
    use alloc::{
        format,
        string::{String, ToString},
    };

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn range(&mut self, upper: usize) -> usize {
            #[allow(clippy::cast_possible_truncation)]
            ((self.next() as usize) % upper)
        }
    }

    #[test]
    fn known_panics_and_variants_do_not_panic() {
        let cases = [
            "a\n-|\n- <",
            "a\n-|\n- <a\nb",
            "a\n-:\n- <",
            "a\n-|\n> <",
            "a\n-|\n1. <",
            "a\n-|\n[^1]: <",
            "> a\n> -|\n> - <",
            "i\n-\n--\ne\n-",
            "i\n=\n==\ne\n=",
            "i\n-\n--\n---\ne\n-",
            "> i\n> -\n> --\n> e\n> -",
            "- i\n  -\n  --\n  e\n  -",
            // Round 2 security review reproducers:
            "[x](u (- \n))",
            "![](a (a@.a\n))",
            "![](a (\na@.a))",
            "<![C&#;",
            "<![CDATA\u{5e3}aaa&;",
            // Related multi-line title and CDATA/character-reference variants:
            "[x](u (a  \nb))",
            "[x](u (a\n b))",
            "![x](u (me@x.io\n))",
            "<![CD&#x;",
            // Regression inputs for container continuation:
            "a\n> ---",
            "Summary\n> ---\nquoted",
            "a\n> -\n> b",
            "\ta\n-\t\ta\n\t\ta",
            // EOF-memoized HTML text edge cases that still close validly:
            "<!-- a <!-->",
            "<!-- a <!--->",
            "<? a ??>",
            "<![CDATA[ a ]]>",
            // Unclosed frontmatter backtracking before a list item:
            "---\n\n- b",
            "---\na\n- b",
            "+++\na\n- b",
        ];
        let mut gfm_math = ParseOptions::gfm();
        gfm_math.constructs.math_text = true;
        gfm_math.constructs.math_flow = true;
        let mut gfm_frontmatter = ParseOptions::gfm();
        gfm_frontmatter.constructs.math_text = true;
        gfm_frontmatter.constructs.math_flow = true;
        gfm_frontmatter.constructs.frontmatter = true;
        for case in cases {
            let gfm = to_mdast(case, &ParseOptions::gfm());
            assert!(gfm.is_ok(), "expected GFM parse ok for {:?}: {:?}", case, gfm);
            let math = to_mdast(case, &gfm_math);
            assert!(
                math.is_ok(),
                "expected GFM+math parse ok for {:?}: {:?}",
                case,
                math
            );
            let fm = to_mdast(case, &gfm_frontmatter);
            assert!(
                fm.is_ok(),
                "expected GFM+math+frontmatter parse ok for {:?}: {:?}",
                case,
                fm
            );
            let _ = to_mdast(case, &ParseOptions::mdx());
        }
    }

    #[test]
    fn deep_nesting_survives_small_stack() {
        let handle = std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(|| {
                for n in [1, 31, 32, 33, 63, 64, 65, 128, 1_000, 20_000, 130_000] {
                    let quotes = format!("{}<b>x</b>", ">".repeat(n));
                    let node = to_mdast(&quotes, &ParseOptions::gfm()).expect("deep quotes");
                    let _ = node.to_string();
                }
                for n in [32, 64, 65, 2_000] {
                    let lists = format!("{}x", "- ".repeat(n));
                    let node = to_mdast(&lists, &ParseOptions::gfm()).expect("deep lists");
                    let _ = node.to_string();

                    let mixed = format!("{}x", "> - ".repeat(n));
                    let node = to_mdast(&mixed, &ParseOptions::gfm()).expect("deep mixed");
                    let _ = node.to_string();
                }
                // Deep inline nesting past MAX_TREE_DEPTH degrades cleanly to Err (no panic/overflow).
                let em = format!("{}x{}", "*".repeat(500), "*".repeat(500));
                let _ = to_mdast(&em, &ParseOptions::gfm());
                let links = format!("{}x{}", "[".repeat(500), "](u)".repeat(500));
                let _ = to_mdast(&links, &ParseOptions::gfm());
            })
            .expect("spawn small-stack thread");
        handle.join().expect("small-stack thread did not panic");
    }

    #[test]
    fn fuzz_generated_markdown_no_panic_or_overflow() {
        const TOKENS: &[&str] = &[
            "\n", "\r\n", "-", "--", "---", "=", "==", "|", ":", ">", "> ", "- ", "* ", "1. ",
            "[^a]:", "[^a]", "<", "</", ">", "<b>", "</b>", "<a ", "<!--", "-->", "`", "```", "~",
            "~~", "*", "**", "_", "[", "]", "(", ")", "{", "}", "$", "$$", "#", "\\", " ", "\t",
            "a", "i", "e", "x", "0", "&amp;", "&#12;", "中文",
        ];
        let handle = std::thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(|| {
                let mut rng = Rng(0x5eed_cafe_1234_5678);
                let mut gfm_math = ParseOptions::gfm();
                gfm_math.constructs.math_text = true;
                gfm_math.constructs.math_flow = true;
                gfm_math.constructs.frontmatter = true;
                let mut mdx = ParseOptions::gfm();
                mdx.constructs.autolink = false;
                mdx.constructs.code_indented = false;
                mdx.constructs.html_flow = false;
                mdx.constructs.html_text = false;
                mdx.constructs.mdx_expression_flow = true;
                mdx.constructs.mdx_expression_text = true;
                mdx.constructs.mdx_jsx_flow = true;
                mdx.constructs.mdx_jsx_text = true;

                let mut buf = String::new();
                for case_idx in 0..20_000 {
                    buf.clear();
                    let len = if case_idx < 15_000 {
                        1 + rng.range(18)
                    } else {
                        10 + rng.range(80)
                    };
                    for _ in 0..len {
                        buf.push_str(TOKENS[rng.range(TOKENS.len())]);
                    }
                    let _ = to_mdast(&buf, &gfm_math);
                    if case_idx % 4 == 0 {
                        let _ = to_mdast(&buf, &mdx);
                    }
                }
            })
            .expect("spawn fuzz thread");
        handle.join().expect("fuzz thread panicked");
    }

    /// The CPU time the calling thread has used. Wall-clock bounds fail under load; this only
    /// grows while the thread runs.
    fn thread_cpu_time() -> std::time::Duration {
        #[cfg(target_os = "linux")]
        {
            use std::convert::TryFrom;
            let now = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
            std::time::Duration::new(
                u64::try_from(now.tv_sec).unwrap_or(0),
                u32::try_from(now.tv_nsec).unwrap_or(0),
            )
        }
        #[cfg(not(target_os = "linux"))]
        {
            static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
            START.get_or_init(std::time::Instant::now).elapsed()
        }
    }

    /// The least CPU time of three parses: other work on the machine only adds to a run.
    fn parse_cost(text: &str, options: &ParseOptions) -> f64 {
        (0..3)
            .map(|_| {
                let before = thread_cpu_time();
                let _ = to_mdast(text, options);
                thread_cpu_time()
                    .checked_sub(before)
                    .unwrap_or_default()
                    .as_secs_f64()
            })
            .fold(f64::INFINITY, f64::min)
    }

    /// Quadrupling the input must not much more than quadruple the cost; a quadratic parse
    /// multiplies it by sixteen. The shapes repeat `unit` to about `bytes`.
    fn assert_linear(unit: &str, bytes: usize, options: &ParseOptions) {
        let small = unit.repeat(bytes / unit.len());
        let large = unit.repeat(4 * bytes / unit.len());
        assert_linear_ratio(unit, &small, &large, options);
    }

    fn assert_linear_ratio(name: &str, small: &str, large: &str, options: &ParseOptions) {
        let ratio = parse_cost(large, options) / parse_cost(small, options).max(1e-4);
        assert!(
            ratio < 9.0,
            "4x {name} ({} bytes) cost {ratio:.1}x the CPU time",
            small.len()
        );
    }

    /// A label is normalized only when it has no more non-whitespace characters than the
    /// longest definition. These sit on that bound, where whitespace collapses and case folding
    /// grows a character (`ﬃ` folds to `FFI`).
    #[test]
    fn labels_on_the_length_of_the_longest_definition_still_match() {
        let options = Options::gfm();
        for (doc, links) in [
            ("[ab]\n\n[ab]: /x", 1),
            ("[abc]\n\n[ab]: /x", 0),
            // Upstream's normalizing drops the first space of a label that starts with a word.
            ("[a b]\n\n[ab]: /x", 1),
            ("[ab]\n\n[a b]: /x", 1),
            ("[a \n  b]\n\n[a b]: /x", 1),
            ("[ﬃ]\n\n[ffi]: /x", 1),
            ("[ffi]\n\n[ﬃ]: /x", 1),
            ("[[[ab]]]\n\n[ab]: /x", 1),
            ("[x][ab] [ab][] [abc][ab]\n\n[ab]: /x", 3),
        ] {
            let html = to_html_with_options(doc, &options).unwrap();
            assert_eq!(
                html.matches("href=\"/x\"").count(),
                links,
                "{:?}: {}",
                doc,
                html
            );
        }
        // The longest definition is a footnote's.
        let html = to_html_with_options("[^abc]\n\n[^abc]: note\n\n[a]: /x", &options).unwrap();
        assert!(html.contains("data-footnote-ref"), "{}", html);
    }

    #[test]
    fn nested_brackets_cost_grows_linearly() {
        let options = ParseOptions::gfm();
        for definitions in ["", "[ref]: /url\n\n"] {
            let brackets =
                |depth| format!("{definitions}{}{}", "[".repeat(depth), "]".repeat(depth));
            assert_linear_ratio(
                "nested brackets",
                &brackets(8_192),
                &brackets(32_768),
                &options,
            );
        }
    }

    #[test]
    fn nested_emphasis_cost_grows_linearly() {
        let options = ParseOptions::gfm();
        let emphasis = |depth| format!("{}a{}", "*".repeat(depth), "*".repeat(depth));
        assert_linear_ratio(
            "nested emphasis",
            &emphasis(8_192),
            &emphasis(32_768),
            &options,
        );
    }

    #[test]
    fn emphasis_matching_cost_grows_linearly() {
        // Each of these made every closing sequence look back over every sequence before it,
        // and every match shift all the sequences after it.
        let options = ParseOptions::gfm();
        for unit in [
            "~~a~~", "~a~", "*a*", "_a_ ", "a_ ", "a~ ", "a* ", "*a_ ", "**a*b*", "~~a~ ",
        ] {
            assert_linear(unit, 8 * 1024, &options);
        }
        // Inside links the sequences have different parents, and the ones between a match are
        // closed to later openers.
        assert_linear("[*a*](u) ~b~ ", 8 * 1024, &options);
        assert_linear("*a ", 8 * 1024, &options);
    }

    #[test]
    fn list_item_merging_cost_grows_linearly() {
        // An item that never ends before the next begins (a fenced code block holds the
        // line) nests each list in the previous one: every item looked at every list that
        // was still open, and skipped over every item after the one it looked at.
        let options = ParseOptions::gfm();
        for unit in ["- ```\n", "- ```\n+ ```\n", "1. ```\n", "- a\n- ```\n"] {
            assert_linear(unit, 8 * 1024, &options);
        }
    }
}
