# Upstream Provenance (`nsh-markdown`)

- **Upstream crate:** `markdown` `1.0.0` (MIT, `https://github.com/wooorm/markdown-rs`)
- **Crates.io checksum:** `a5cab8f2cadc416a82d2e783a1946388b31654d391d1c7d92cc1f03e295b1deb`
- **Upstream VCS commit:** `1506572f9b406431402928f3a8b3df0b4ae2d8f5`
- **Packaging note:** `publish = false` in `Cargo.toml` is intentional for the `poipoi300/nsh` fork (which is consumed via git revision pins rather than crates.io).

## Hardening Patches Against Upstream 1.0.0

1. **`src/construct/document.rs`**:
   - Clear `child.pierce = false` only in the `else` branch (after `Phase::Eof` flush) so EOF backtracking inside a list item cannot emit a `GfmTableRow` that merges into an outer `GfmTable` (`"a\n-|\n- <"`).
   - Bound block container nesting at `MAX_CONTAINER_DEPTH = 64` so deeply nested blockquotes/lists cannot overflow the stack before `to_mdast`.
2. **`src/construct/heading_setext.rs`**:
   - Rename the scheduled-for-deletion `Paragraph:Enter` (`events[exit + 3].name = Name::Data`) during setext underline merge so a subsequent setext underline cannot splice a heading inside a `Data` node (`"i\n-\n--\ne\n-"`).
3. **`src/construct/html_text.rs` + `src/tokenizer.rs`**:
   - Reset `tokenizer.tokenize_state.size = 0` on `State::Nok` in `cdata_open_inside`, matching `html_flow.rs` (`"<![C&#;"`, `"<![CDATA\u{5e3}aaa&;"`).
   - Memoize EOF-unclosed inline HTML constructs (`<!--`, `<?`, `<![CDATA[`, `<!A`) via `TokenizeState::html_text_eof_mask` and quoted attribute EOFs via minimum failed opening byte offset (`html_text_double_quote_eof_at` / `html_text_single_quote_eof_at`) so repeated unclosed delimiters stay linear without diverging from upstream on overlapping tags.
   - Clear `Tokenizer::column_start` when unclosed frontmatter fails at EOF (`frontmatter.rs` + `Tokenizer::clear_column_start`) so failed frontmatter backtracking (`"---\n\n- b"`, `"---\na\n- b"`) does not leave stale line-start entries that skip subsequent lines and corrupt `list_item::resolve`.
   - Known out-of-scope upstream issue: MDX-only `util/character_reference.rs:196` (`bytes[value_end]` out-of-bounds when an MDX JSX attribute value ends in an unterminated `&name` at EOF); MDX is never enabled by T3.
4. **`src/construct/partial_whitespace.rs`, `src/construct/gfm_autolink_literal.rs`, `src/construct/partial_data.rs`, `src/subtokenize.rs`**:
   - Do not rewrite linked `Name::Data` events (`link.is_some()`, which belong to `Content::String` subcontent such as link/image titles and destinations) during `Content::Text` whitespace/data/autolink-literal resolution (`"[x](u (- \n))"`, `"![](a (a@.a\n))"`, `"![](a (\na@.a))"`).
   - Fix `subtokenize::divide_events` to compute the shifted `next` link index from `child_index` rather than assuming `old_prev + 2`.
5. **`src/util/edit_map.rs`**:
   - Replace `EditMap`'s O(N) linear scan per insertion with `alloc::collections::BTreeMap` so large tables and many-edit paragraphs resolve in O(N log N) instead of O(N²).
   - Keep each index's additions in a `VecDeque`, so `add_before` at one index prepends without copying the additions already there: nested emphasis (`***…a***`) adds before the same index once per match, which took 2.4 s at 128 KB.
6. **`src/to_mdast.rs` + `src/mdast.rs`**:
   - Convert all `unreachable!()` / `panic!()` / `.unwrap()` / `.expect()` sites in `to_mdast.rs` to return `Result<..., message::Message>`, and bound AST depth at `MAX_TREE_DEPTH = 160`.
   - Implement iterative `Drop` and `ToString` for `mdast::Node`.
7. **`src/lib.rs`**:
   - Crate-level clippy lint allows for upstream code under Rust 1.100 pedantic lints, plus hardening unit tests (`harden_tests`).
8. **`src/construct/attention.rs`, `src/construct/list_item.rs`**:
   - Match attention closers through ordered sets of the openers that can match them (by marker, parent event, size class and whether the opener can close) instead of walking back over every earlier sequence, and keep removed sequences in place instead of shifting the rest of the vector. A run of closers that cannot match (`a_ a_ a_`, `~~a~~~~a~~`) and a run of matches (`*a*a*a*`) were quadratic: `~~a~~` repeated to 128 KB took 28 s. The parent event stands in for the cloned `stack`, because two sequences have the same stack exactly when they share the innermost open event.
   - Find the end of each list item run in one pass, and find the list a new item goes on with by balance, marker and the place the next item must start, instead of re-skipping the nested items after every candidate (`- ```` on every line: 2.6 s at 128 KB).
   - `to_html` still computes `list_loose` once per list over the span of the list, so a reply of 21,000 nested lists (`- ```` repeated) costs the square of its size there; `to_mdast` stops at `MAX_TREE_DEPTH` before that matters, and callers that want HTML for untrusted input must parse with `to_mdast` first.
9. **`src/construct/label_end.rs`, `src/parser.rs`**:
   - Normalize a label's identifier only when it has no more non-whitespace characters than the longest definition (`ParseState::longest_definition`, 0 when there are none). Nested labels (`[[[…]]]`) overlap, and normalizing each in full took 2.0 s at 128 KB. Normalizing collapses whitespace and folds case, which never removes a character, so a longer label cannot match.
