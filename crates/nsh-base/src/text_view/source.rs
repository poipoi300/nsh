//! Plain-text coordinates attached by TextView to the text it mounts.

use std::{
    cell::{Cell, RefCell},
    ops::Range,
    sync::Arc,
};

use nsh_core::{
    prelude::*,
    selection::{TextSource, TextSourceFragment, TextSourceTag},
};

thread_local! {
    static NEXT_DOCUMENT: Cell<u64> = const { Cell::new(1) };
    static RENDERING: RefCell<Option<TextViewSource>> = const { RefCell::new(None) };
}

type Highlight = (Range<usize>, AdaptiveColor);

/// Opt-in source coordinates for a mounted [`super::TextView`].
///
/// Construct this from the document's plain text, once per document version,
/// and supply it to the view with [`super::TextViewElement::source`]. Offsets are UTF-8 bytes
/// in that text. TextView tags its own text and custom renderers may opt in
/// with [`Self::rendering`] and [`Self::tag`]. Other text has no projection.
#[derive(Clone, Debug, PartialEq)]
pub struct TextViewSource {
    document: u64,
    plain: Arc<str>,
    bounds: Range<usize>,
    highlight: Option<Memo<Option<Highlight>>>,
}

/// Exact source coordinates for a span in a selectable mounted text node.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TextViewSourceSpan {
    /// The mounted text node.
    pub node: nsh_core::NodeId,
    /// Its range in the node's text, in UTF-16 code units.
    pub mounted: Range<u32>,
    /// Its range in the document's plain text, in UTF-8 bytes.
    pub source: Range<usize>,
}

impl TextViewSource {
    /// Starts a new source scope for this exact plain text.
    pub fn new(plain: impl Into<Arc<str>>) -> Self {
        let plain = plain.into();
        let document = NEXT_DOCUMENT.with(|next| {
            let id = next.get();
            next.set(
                id.checked_add(1)
                    .expect("text source identifiers exhausted"),
            );
            id
        });
        Self {
            document,
            bounds: 0..plain.len(),
            plain,
            highlight: None,
        }
    }

    /// The plain text of this scope.
    pub fn plain_text(&self) -> &str {
        &self.plain[self.bounds.clone()]
    }

    /// Maps a selection event to a single contiguous range of this source.
    /// Decorations have no source characters. Only whitespace may lie
    /// between the selected source pieces.
    pub fn selection_range(
        &self,
        event: &nsh_core::element::TextSelectionEvent,
    ) -> Option<Range<usize>> {
        let mut ranges = Vec::new();
        for fragment in event.source_fragments.as_ref()? {
            if fragment.source.document != self.document {
                return None;
            }
            if fragment.source.offset.is_some() {
                ranges.push(self.fragment_range(fragment)?);
            }
        }
        ranges.sort_unstable_by_key(|r| r.start);
        let first = ranges.first()?.start;
        let last = ranges.last()?.end;
        let range = first..last;
        self.covers(&range, ranges.into_iter()).then_some(range)
    }

    /// A copy of this scope with a background for the given source range.
    /// The range must be covered by the current mount, as verified with
    /// [`Self::is_mounted`].
    pub fn with_highlight(
        mut self,
        highlight: Memo<Option<(Range<usize>, AdaptiveColor)>>,
    ) -> Self {
        self.highlight = Some(highlight);
        self
    }

    /// Whether this range of the document can be highlighted in the
    /// element's current mounted text. Await after placing the TextView.
    pub async fn is_mounted(&self, area: ElementRef, range: Range<usize>) -> bool {
        let mut ranges = self
            .mounted_spans(area)
            .await
            .into_iter()
            .map(|span| span.source)
            .filter(|piece| piece.start < range.end && range.start < piece.end)
            .map(|piece| piece.start.max(range.start)..piece.end.min(range.end))
            .collect::<Vec<_>>();
        ranges.sort_unstable_by_key(|r| r.start);
        self.covers(&range, ranges.into_iter())
    }

    /// Source ranges and corresponding mounted text positions under `area`.
    /// The two ranges spell the same text. Convert a point in `mounted`
    /// from UTF-16 to UTF-8 within the corresponding source substring.
    pub async fn mounted_spans(&self, area: ElementRef) -> Vec<TextViewSourceSpan> {
        area.text_sources()
            .await
            .into_iter()
            .filter_map(|span| {
                Some(TextViewSourceSpan {
                    node: span.node,
                    mounted: span.range,
                    source: self.fragment_range(&span.fragment)?,
                })
            })
            .collect()
    }

    fn fragment_range(&self, fragment: &TextSourceFragment) -> Option<Range<usize>> {
        if fragment.source.document != self.document {
            return None;
        }
        let from = fragment.source.offset?.checked_sub(self.bounds.start)?;
        let range = from..from.checked_add(fragment.text.len())?;
        (self.plain_text().get(range.clone())? == fragment.text).then_some(range)
    }

    fn covers(&self, range: &Range<usize>, ranges: impl Iterator<Item = Range<usize>>) -> bool {
        let Some(text) = self.plain_text().get(range.clone()) else {
            return false;
        };
        if text.trim().is_empty() {
            return false;
        }
        let plain = self.plain_text();
        let mut at = range.start;
        for piece in ranges {
            if !plain.get(at..piece.start).is_some_and(whitespace) {
                return false;
            }
            at = piece.end;
        }
        plain.get(at..range.end).is_some_and(whitespace)
    }

    /// The source slice of a custom node currently being rendered by
    /// TextView. Clone it into deferred custom content before returning.
    pub fn rendering() -> Option<Self> {
        RENDERING.with(|source| source.borrow().clone())
    }

    pub(super) fn during<R>(source: Option<Self>, render: impl FnOnce() -> R) -> R {
        struct Restore(Option<TextViewSource>);
        impl Drop for Restore {
            fn drop(&mut self) {
                RENDERING.with(|slot| slot.replace(self.0.take()));
            }
        }
        let _restore = Restore(RENDERING.with(|slot| slot.replace(source)));
        render()
    }

    /// A subrange of this scope, for a custom renderer that places pieces
    /// of the source in different text views.
    pub fn slice(&self, range: Range<usize>) -> Option<Self> {
        self.plain_text().get(range.clone())?;
        Some(Self {
            bounds: self.bounds.start + range.start..self.bounds.start + range.end,
            ..self.clone()
        })
    }

    /// Tags a text or span from this slice. The mounted string must match
    /// `mounted` exactly, and `mapped` selects the substring corresponding
    /// to this source slice. Prefixes and suffixes are decoration (for
    /// example the delimiters around a TeX fallback).
    pub fn tag(&self, text: Text, mounted: &str, mapped: Range<usize>) -> Text {
        let Some(tag) = self.checked_tag(mounted, mapped) else {
            return text;
        };
        let Some(highlight) = self.highlight else {
            return text.text_source(tag);
        };
        let bounds = self.bounds.clone();
        text.text_source(move || {
            let highlight = highlight.get().and_then(|(range, color)| {
                let start = range.start.max(bounds.start);
                let end = range.end.min(bounds.end);
                (start < end).then(|| {
                    (
                        start - bounds.start..end - bounds.start,
                        nsh_core::element::color(color).into(),
                    )
                })
            });
            TextSourceTag {
                highlight,
                ..tag.clone()
            }
        })
    }

    fn checked_tag(&self, mounted: &str, mapped: Range<usize>) -> Option<TextSourceTag> {
        if mounted.get(mapped.clone()) != Some(self.plain_text()) {
            return None;
        }
        Some(TextSourceTag {
            source: TextSource {
                document: self.document,
                offset: Some(self.bounds.start),
            },
            mounted: Some(mounted.into()),
            mapped,
            highlight: None,
        })
    }

    /// Marks a text as decorative for source selection, such as a list
    /// bullet. A selection of only decorative text has no source range.
    pub fn decoration(&self, text: Text) -> Text {
        text.text_source(TextSourceTag {
            source: TextSource {
                document: self.document,
                offset: None,
            },
            mounted: None,
            mapped: 0..0,
            highlight: None,
        })
    }
}

fn whitespace(text: &str) -> bool {
    text.bytes()
        .all(|byte| matches!(byte, b' ' | b'\n' | b'\t'))
}

#[cfg(test)]
mod tests {
    use nsh_core::element::TextSelectionEvent;

    use super::*;

    fn fragment(source: &TextViewSource, offset: Option<usize>, text: &str) -> TextSourceFragment {
        TextSourceFragment {
            source: TextSource {
                document: source.document,
                offset,
            },
            text: text.into(),
        }
    }

    fn select(source: &TextViewSource, fragments: Vec<TextSourceFragment>) -> Option<Range<usize>> {
        let mut event = TextSelectionEvent::default();
        event.source_fragments = Some(fragments);
        source.selection_range(&event)
    }

    #[test]
    fn tag_requires_exact_authored_text() {
        let source = TextViewSource::new("authored");
        assert!(source.checked_tag("(authored)", 1..9).is_some());
        assert!(source.checked_tag("(different)", 1..10).is_none());
        assert!(source.checked_tag("(authored)", 2..9).is_none());
    }

    #[test]
    fn projection_declines_whitespace_only_even_when_exactly_tagged() {
        let source = TextViewSource::new("letters   follow");
        assert_eq!(
            select(&source, vec![fragment(&source, Some(7), "   ")]),
            None
        );
    }

    #[test]
    fn projection_requires_exact_nonoverlapping_fragments_from_one_document() {
        let source = TextViewSource::new("left right gap end");
        assert_eq!(
            select(
                &source,
                vec![
                    fragment(&source, Some(5), "right"),
                    fragment(&source, None, "•"),
                    fragment(&source, Some(0), "left"),
                ]
            ),
            Some(0..10)
        );

        let foreign = TextViewSource::new(source.plain_text());
        for fragments in [
            vec![fragment(&source, Some(0), "wrong")],
            vec![
                fragment(&source, Some(0), "left"),
                fragment(&source, Some(15), "end"),
            ],
            vec![
                fragment(&source, Some(0), "left"),
                fragment(&source, Some(2), "ft"),
            ],
            vec![
                fragment(&source, Some(0), "left"),
                fragment(&foreign, None, "•"),
            ],
            vec![fragment(&foreign, Some(0), "left")],
            vec![fragment(&source, None, "•")],
        ] {
            assert_eq!(select(&source, fragments), None);
        }
    }
}
