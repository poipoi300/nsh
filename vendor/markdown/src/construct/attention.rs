//! Attention (emphasis, strong, optionally GFM strikethrough) occurs in the
//! [text][] content type.
//!
//! ## Grammar
//!
//! Attention sequences form with the following BNF
//! (<small>see [construct][crate::construct] for character groups</small>):
//!
//! ```bnf
//! attention_sequence ::= 1*'*' | 1*'_'
//! gfm_attention_sequence ::= 1*'~'
//! ```
//!
//! Sequences are matched together to form attention based on which character
//! they contain, how long they are, and what character occurs before and after
//! each sequence.
//! Otherwise they are turned into data.
//!
//! ## HTML
//!
//! When asterisk/underscore sequences match, and two markers can be “taken”
//! from them, they together relate to the `<strong>` element in HTML.
//! When one marker can be taken, they relate to the `<em>` element.
//! See [*§ 4.5.2 The `em` element*][html-em] and
//! [*§ 4.5.3 The `strong` element*][html-strong] in the HTML spec for more
//! info.
//!
//! When tilde sequences match, they together relate to the `<del>` element in
//! HTML.
//! See [*§ 4.7.2 The `del` element*][html-del] in the HTML spec for more info.
//!
//! ## Recommendation
//!
//! It is recommended to use asterisks for emphasis/strong attention when
//! writing markdown.
//!
//! There are some small differences in whether sequences can open and/or close
//! based on whether they are formed with asterisks or underscores.
//! Because underscores also frequently occur in natural language inside words,
//! while asterisks typically never do, `CommonMark` prohibits underscore
//! sequences from opening or closing when *inside* a word.
//!
//! Because asterisks can be used to form the most markdown constructs, using
//! them has the added benefit of making it easier to gloss over markdown: you
//! can look for asterisks to find syntax while not worrying about other
//! characters.
//!
//! For strikethrough attention, it is recommended to use two markers.
//! While `github.com` allows single tildes too, it technically prohibits it in
//! their spec.
//!
//! ## Tokens
//!
//! * [`Emphasis`][Name::Emphasis]
//! * [`EmphasisSequence`][Name::EmphasisSequence]
//! * [`EmphasisText`][Name::EmphasisText]
//! * [`GfmStrikethrough`][Name::GfmStrikethrough]
//! * [`GfmStrikethroughSequence`][Name::GfmStrikethroughSequence]
//! * [`GfmStrikethroughText`][Name::GfmStrikethroughText]
//! * [`Strong`][Name::Strong]
//! * [`StrongSequence`][Name::StrongSequence]
//! * [`StrongText`][Name::StrongText]
//!
//! > 👉 **Note**: while parsing, [`AttentionSequence`][Name::AttentionSequence]
//! > is used, which is later compiled away.
//!
//! ## References
//!
//! * [`attention.js` in `micromark`](https://github.com/micromark/micromark/blob/main/packages/micromark-core-commonmark/dev/lib/attention.js)
//! * [`micromark-extension-gfm-strikethrough`](https://github.com/micromark/micromark-extension-gfm-strikethrough)
//! * [*§ 6.2 Emphasis and strong emphasis* in `CommonMark`](https://spec.commonmark.org/0.31/#emphasis-and-strong-emphasis)
//! * [*§ 6.5 Strikethrough (extension)* in `GFM`](https://github.github.com/gfm/#strikethrough-extension-)
//!
//! [text]: crate::construct::text
//! [html-em]: https://html.spec.whatwg.org/multipage/text-level-semantics.html#the-em-element
//! [html-strong]: https://html.spec.whatwg.org/multipage/text-level-semantics.html#the-strong-element
//! [html-del]: https://html.spec.whatwg.org/multipage/edits.html#the-del-element

use crate::event::{Event, Kind, Name, Point};
use crate::resolve::Name as ResolveName;
use crate::state::{Name as StateName, State};
use crate::subtokenize::Subresult;
use crate::tokenizer::Tokenizer;
use crate::util::char::{
    after_index as char_after_index, before_index as char_before_index, classify_opt,
    Kind as CharacterKind,
};
use alloc::{
    collections::{BTreeMap, BTreeSet},
    vec,
    vec::Vec,
};

/// Attentention sequence that we can take markers from.
#[derive(Debug)]
struct Sequence {
    /// Marker as a byte (`u8`) used in this sequence.
    marker: u8,
    /// We track whether sequences are in balanced events, and where those
    /// events start, so that one attention doesn’t start in say, one link, and
    /// end in another.
    /// Two sequences share their whole stack exactly when they share the
    /// innermost event that is open at them (an event is open for one span),
    /// so that event identifies the stack in O(1) instead of cloning it.
    parent: Option<usize>,
    /// Whether the sequence is still there: a sequence that has no markers
    /// left is dropped, but ids stay stable, so the order of sequences can be
    /// searched without shifting everything after one.
    alive: bool,
    /// The index into events where this sequence’s `Enter` currently resides.
    index: usize,
    /// The (shifted) point where this sequence starts.
    start_point: Point,
    /// The (shifted) point where this sequence end.
    end_point: Point,
    /// The number of markers we can still use.
    size: usize,
    /// Whether this sequence can open attention.
    open: bool,
    /// Whether this sequence can close attention.
    close: bool,
}

/// At start of attention.
///
/// ```markdown
/// > | **
///     ^
/// ```
pub fn start(tokenizer: &mut Tokenizer) -> State {
    // Emphasis/strong:
    if (tokenizer.parse_state.options.constructs.attention
        && matches!(tokenizer.current, Some(b'*' | b'_')))
        // GFM strikethrough:
        || (tokenizer.parse_state.options.constructs.gfm_strikethrough && tokenizer.current == Some(b'~'))
    {
        tokenizer.tokenize_state.marker = tokenizer.current.unwrap();
        tokenizer.enter(Name::AttentionSequence);
        State::Retry(StateName::AttentionInside)
    } else {
        State::Nok
    }
}

/// In sequence.
///
/// ```markdown
/// > | **
///     ^^
/// ```
pub fn inside(tokenizer: &mut Tokenizer) -> State {
    if tokenizer.current == Some(tokenizer.tokenize_state.marker) {
        tokenizer.consume();
        State::Next(StateName::AttentionInside)
    } else {
        tokenizer.exit(Name::AttentionSequence);
        tokenizer.register_resolver(ResolveName::Attention);
        tokenizer.tokenize_state.marker = 0;
        State::Ok
    }
}

/// The openers a closer can match are found in `Openers`, not by walking
/// back over every sequence before it, which made a long run of sequences
/// that can’t match (`a_ a_ a_`, `*a_ *a_`, `~~a~~~~a~~`) cost the square of
/// their number.
///
/// A closer matches the *nearest* earlier sequence that can open, has the
/// same marker and stack, and is not ruled out by the “multiple of three” rule
/// or by strikethrough’s size rules.
/// All of those depend on the opener only through its marker, its stack, the
/// kind of its size (strikethrough: the size, which matches or does not;
/// emphasis: the size modulo 3) and whether it can close, so sequences are
/// kept in one ordered set for each such combination, and the nearest of every
/// set that is allowed for the closer is the answer.
#[derive(Default)]
struct Openers {
    /// Every sequence that is alive and can open, in order.
    all: BTreeSet<usize>,
    /// The same sequences by what a closer asks of them.
    by_kind: BTreeMap<OpenerKind, BTreeSet<usize>>,
}

/// What a closer asks of an opener: marker, stack, the size class, and
/// whether the opener can close.
type OpenerKind = (u8, Option<usize>, u8, bool);

impl Openers {
    /// The kind an opener is looked up by, if it could ever be matched.
    fn kind(sequence: &Sequence) -> Option<OpenerKind> {
        if !sequence.alive || !sequence.open {
            return None;
        }
        // Strikethrough matches only a sequence of the same size, one or two
        // markers; emphasis only depends on the size modulo three.
        let class = if sequence.marker == b'~' {
            if sequence.size == 0 || sequence.size > 2 {
                return None;
            }
            sequence.size
        } else {
            sequence.size % 3
        };
        Some((
            sequence.marker,
            sequence.parent,
            // A class is below three.
            #[allow(clippy::cast_possible_truncation)]
            {
                class as u8
            },
            sequence.close,
        ))
    }

    fn insert(&mut self, id: usize, sequence: &Sequence) {
        if let Some(kind) = Self::kind(sequence) {
            self.all.insert(id);
            self.by_kind.entry(kind).or_default().insert(id);
        }
    }

    /// Call before a sequence’s size, `open` or `alive` changes.
    fn remove(&mut self, id: usize, sequence: &Sequence) {
        if let Some(kind) = Self::kind(sequence) {
            self.all.remove(&id);
            if let Some(set) = self.by_kind.get_mut(&kind) {
                set.remove(&id);
                if set.is_empty() {
                    self.by_kind.remove(&kind);
                }
            }
        }
    }

    /// The nearest opener before `close` that matches it, as the backwards
    /// walk over all sequences found.
    fn find(&self, sequences: &[Sequence], close: usize, single_tilde: bool) -> Option<usize> {
        let closer = &sequences[close];
        if closer.marker == b'~' && (closer.size > 2 || closer.size == 1 && !single_tilde) {
            return None;
        }
        let mut found: Option<usize> = None;
        for class in 0..3_u8 {
            if closer.marker == b'~' && usize::from(class) != closer.size {
                continue;
            }
            for opener_closes in [false, true] {
                // If the opening can close or the closing can open, and the
                // close size *is not* a multiple of three, but the sum of the
                // opening and closing size *is* multiple of three, then
                // **don’t** match.
                if (opener_closes || closer.open)
                    && closer.size % 3 != 0
                    && (usize::from(class) + closer.size) % 3 == 0
                {
                    continue;
                }
                let Some(set) =
                    self.by_kind
                        .get(&(closer.marker, closer.parent, class, opener_closes))
                else {
                    continue;
                };
                if let Some(&nearest) = set.range(..close).next_back() {
                    found = found.max(Some(nearest));
                }
            }
        }
        found
    }
}

/// Resolve sequences.
pub fn resolve(tokenizer: &mut Tokenizer) -> Option<Subresult> {
    // Find all sequences, gather info about them.
    let mut sequences = get_sequences(tokenizer);
    let mut openers = Openers::default();
    for (id, sequence) in sequences.iter().enumerate() {
        openers.insert(id, sequence);
    }

    // Now walk through them and match them.
    let mut close = 0;

    while close < sequences.len() {
        if !sequences[close].alive {
            close += 1;
            continue;
        }

        let mut next_index = close + 1;

        // Find a sequence that can close, and the opener to walk back to.
        if sequences[close].close {
            if let Some(open) = openers.find(
                &sequences,
                close,
                tokenizer.parse_state.options.gfm_strikethrough_single_tilde,
            ) {
                // We found a match!
                next_index = match_sequences(tokenizer, &mut sequences, &mut openers, open, close);
            }
        }

        close = next_index;
    }

    // Mark remaining sequences as data.
    for sequence in sequences.iter().filter(|sequence| sequence.alive) {
        tokenizer.events[sequence.index].name = Name::Data;
        tokenizer.events[sequence.index + 1].name = Name::Data;
    }

    tokenizer.map.consume(&mut tokenizer.events);
    None
}

/// Get sequences.
fn get_sequences(tokenizer: &mut Tokenizer) -> Vec<Sequence> {
    let mut index = 0;
    let mut stack: Vec<usize> = vec![];
    let mut sequences = vec![];

    while index < tokenizer.events.len() {
        let enter = &tokenizer.events[index];

        if enter.name == Name::AttentionSequence {
            if enter.kind == Kind::Enter {
                let end = index + 1;
                let exit = &tokenizer.events[end];

                let marker = tokenizer.parse_state.bytes[enter.point.index];
                let before_char = char_before_index(tokenizer.parse_state.bytes, enter.point.index);
                let before = classify_opt(before_char);
                let after_char = char_after_index(tokenizer.parse_state.bytes, exit.point.index);
                let after = classify_opt(after_char);
                let open = after == CharacterKind::Other
                    || (after == CharacterKind::Punctuation && before != CharacterKind::Other)
                    // For regular attention markers (not strikethrough), the
                    // other attention markers can be used around them
                    || (marker != b'~' && matches!(after_char, Some('*' | '_')))
                    || (marker != b'~' && tokenizer.parse_state.options.constructs.gfm_strikethrough && matches!(after_char, Some('~')));
                let close = before == CharacterKind::Other
                    || (before == CharacterKind::Punctuation && after != CharacterKind::Other)
                    || (marker != b'~' && matches!(before_char, Some('*' | '_')))
                    || (marker != b'~'
                        && tokenizer.parse_state.options.constructs.gfm_strikethrough
                        && matches!(before_char, Some('~')));

                sequences.push(Sequence {
                    index,
                    parent: stack.last().copied(),
                    alive: true,
                    start_point: enter.point.clone(),
                    end_point: exit.point.clone(),
                    size: exit.point.index - enter.point.index,
                    open: if marker == b'_' {
                        open && (before != CharacterKind::Other || !close)
                    } else {
                        open
                    },
                    close: if marker == b'_' {
                        close && (after != CharacterKind::Other || !open)
                    } else {
                        close
                    },
                    marker,
                });
            }
        } else if enter.kind == Kind::Enter {
            stack.push(index);
        } else {
            stack.pop();
        }

        index += 1;
    }

    sequences
}

/// Match two sequences.
#[allow(clippy::too_many_lines)]
fn match_sequences(
    tokenizer: &mut Tokenizer,
    sequences: &mut [Sequence],
    openers: &mut Openers,
    open: usize,
    close: usize,
) -> usize {
    // Number of markers to use from the sequence.
    let take = if sequences[open].size > 1 && sequences[close].size > 1 {
        2
    } else {
        1
    };

    // We’re *on* a closing sequence, with a matching opening
    // sequence.
    // Now we make sure that we can’t have misnested attention:
    //
    // ```html
    // <em>a <strong>b</em> c</strong>
    // ```
    //
    // Do that by marking everything between it as no longer
    // possible to open anything.
    // Theoretically we should mark as `close: false` too, but
    // we don’t look for closers backwards, so it’s not needed.
    // Only sequences that can open have anything to lose.
    while let Some(&between) = openers.all.range(open + 1..close).next() {
        openers.remove(between, &sequences[between]);
        sequences[between].open = false;
    }
    openers.remove(open, &sequences[open]);
    openers.remove(close, &sequences[close]);

    let (group_name, seq_name, text_name) = if sequences[open].marker == b'~' {
        (
            Name::GfmStrikethrough,
            Name::GfmStrikethroughSequence,
            Name::GfmStrikethroughText,
        )
    } else if take == 1 {
        (Name::Emphasis, Name::EmphasisSequence, Name::EmphasisText)
    } else {
        (Name::Strong, Name::StrongSequence, Name::StrongText)
    };
    let open_index = sequences[open].index;
    let close_index = sequences[close].index;
    let open_exit = sequences[open].end_point.clone();
    let close_enter = sequences[close].start_point.clone();

    // No need to worry about `VS`, because sequences are only actual characters.
    sequences[open].size -= take;
    sequences[close].size -= take;
    sequences[open].end_point.column -= take;
    sequences[open].end_point.index -= take;
    sequences[close].start_point.column += take;
    sequences[close].start_point.index += take;

    // Opening.
    tokenizer.map.add_before(
        // Add after the current sequence (it might remain).
        open_index + 2,
        0,
        vec![
            Event {
                kind: Kind::Enter,
                name: group_name.clone(),
                point: sequences[open].end_point.clone(),
                link: None,
            },
            Event {
                kind: Kind::Enter,
                name: seq_name.clone(),
                point: sequences[open].end_point.clone(),
                link: None,
            },
            Event {
                kind: Kind::Exit,
                name: seq_name.clone(),
                point: open_exit.clone(),
                link: None,
            },
            Event {
                kind: Kind::Enter,
                name: text_name.clone(),
                point: open_exit,
                link: None,
            },
        ],
    );
    // Closing.
    tokenizer.map.add(
        close_index,
        0,
        vec![
            Event {
                kind: Kind::Exit,
                name: text_name,
                point: close_enter.clone(),
                link: None,
            },
            Event {
                kind: Kind::Enter,
                name: seq_name.clone(),
                point: close_enter,
                link: None,
            },
            Event {
                kind: Kind::Exit,
                name: seq_name,
                point: sequences[close].start_point.clone(),
                link: None,
            },
            Event {
                kind: Kind::Exit,
                name: group_name,
                point: sequences[close].start_point.clone(),
                link: None,
            },
        ],
    );

    // Remove closing sequence if fully used.
    if sequences[close].size == 0 {
        sequences[close].alive = false;
        tokenizer.map.add(close_index, 2, vec![]);
    } else {
        // Shift remaining closing sequence forward.
        // Do it here because a sequence can open and close different
        // other sequences, and the remainder can be on any side or
        // somewhere in the middle.
        tokenizer.events[close_index].point = sequences[close].start_point.clone();
    }

    if sequences[open].size == 0 {
        sequences[open].alive = false;
        tokenizer.map.add(open_index, 2, vec![]);
    } else {
        tokenizer.events[open_index + 1].point = sequences[open].end_point.clone();
    }

    // Their sizes changed, which can change what a closer asks of them.
    openers.insert(open, &sequences[open]);
    openers.insert(close, &sequences[close]);

    // Stay on this closing sequence for the next iteration: it might close
    // more things, unless it was used up.
    if sequences[close].alive {
        close
    } else {
        close + 1
    }
}
