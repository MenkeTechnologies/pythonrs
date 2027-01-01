//! The regex engine behind `re`.
//!
//! [`crate::sre_parse`] parses a pattern as CPython does, and two matchers run
//! the tree it gives:
//!
//! * [`crate::sre`], a backtracking matcher that is `_sre` operator for
//!   operator. It takes every pattern.
//! * the `regex-automata` crate's finite automata, which never backtrack. A
//!   pattern goes there only when `automaton_spelling` can write it in the
//!   crate's syntax with the same meaning, so which one ran cannot be seen.

use crate::sre::{self, Found, Mode, Program};
use crate::sre_parse::{At, Node, Parsed, RepeatKind, FLAG_UNICODE, MAXREPEAT};
use regex_automata::{meta, Anchored, Input};
use std::cell::OnceCell;
use std::fmt::Write;

/// A compiled pattern.
pub struct PyRegex {
    parsed: Parsed,
    automaton: Option<Automaton>,
    /// Compiled the first time a match needs it: always, when there is no
    /// automaton.
    program: OnceCell<Program>,
}

struct Automaton {
    re: meta::Regex,
    /// The capture groups in the order their `)` come in the pattern.
    closes: Vec<usize>,
}

/// The capture spans of one match: byte `(start, end)` per group, `None` for a
/// group that did not participate. Index 0 is the whole match.
pub type Spans = Vec<Option<(usize, usize)>>;

// ── the byte/codepoint boundary ─────────────────────────────────────────────
//
// Both matchers index a `&str` by BYTE, and every span, slice and `pos` inside
// this crate's `re` implementation is a byte offset — which is what the slicing
// needs. CPython's `re` indexes a `str` by CODEPOINT: `re.search('b', 'éb')`
// reports `span() == (1, 2)`, not `(2, 3)`.
//
// The two agree on ASCII and only on ASCII, so the difference is invisible to
// an ASCII-only test and silently wrong on every other subject. The conversion
// therefore happens exactly at the boundary where a position becomes visible to
// Python (`start`/`end`/`span`/`pos`/`endpos`/the `repr`) or arrives from it
// (the `pos`/`endpos` arguments), and NOWHERE else: the stored spans stay byte
// offsets so the slicing that reads them stays correct.

/// The codepoint index of byte offset `byte` in `text` — the number CPython
/// reports for that position. `byte` is a char boundary for anything the engines
/// produce; a stray interior offset counts the characters before it.
pub fn char_index_of(text: &str, byte: usize) -> usize {
    match text.get(..byte) {
        Some(prefix) => prefix.chars().count(),
        // Not on a boundary (or past the end): count what is reachable.
        None => text
            .char_indices()
            .take_while(|(i, _)| *i < byte)
            .count()
            .min(text.chars().count()),
    }
}

/// The byte offset of codepoint index `ch` in `text` — the inverse of
/// [`char_index_of`], clamped to the end so an out-of-range `pos` argument
/// behaves like CPython's (which clamps to `len(string)`).
pub fn byte_index_of(text: &str, ch: usize) -> usize {
    text.char_indices()
        .nth(ch)
        .map(|(i, _)| i)
        .unwrap_or(text.len())
}

impl PyRegex {
    pub fn new(parsed: Parsed) -> Self {
        PyRegex {
            automaton: Automaton::new(&parsed),
            program: OnceCell::new(),
            parsed,
        }
    }

    /// `Pattern.groups`: the number of capture groups, not counting group 0.
    pub fn groups(&self) -> usize {
        self.parsed.groups
    }

    /// `(name, index)` for each named group, in pattern order.
    pub fn named_groups(&self) -> &[(String, usize)] {
        &self.parsed.names
    }

    /// The first match at or after byte `start` that satisfies `mode`, searched
    /// with ALL of `text` in view. That is what CPython's `pos` argument means:
    /// `^`, `\b` and look-behind still see the characters before `start`, so
    /// `re.compile('^a').search('ba', 1)` is `None` where searching the slice
    /// `'a'` would have matched.
    pub fn find(&self, text: &str, start: usize, mode: Mode) -> Option<Found> {
        match &self.automaton {
            // An automaton's match is the one preferred match; asking for another
            // takes backtracking.
            Some(automaton) if !mode.full && !mode.must_advance => {
                automaton.find(text, start, mode.anchored)
            }
            _ => self
                .program
                .get_or_init(|| {
                    sre::compile(&self.parsed.tree, self.parsed.groups, self.parsed.flags)
                })
                .find(text, start, mode),
        }
    }

    /// Every non-overlapping match, left to right, as `findall`, `finditer`,
    /// `sub`, `split` and the `scanner` object all step through them: an empty
    /// match may follow a non-empty one where it ended, and after an empty match
    /// the next may not be empty at the same place.
    pub fn all_matches(&self, text: &str) -> Vec<Found> {
        let mut out = Vec::new();
        let mut pos = 0;
        let mut mode = Mode::default();
        while let Some(found) = self.find(text, pos, mode) {
            let Some((s, e)) = found.spans[0] else { break };
            mode.must_advance = s == e;
            pos = e;
            out.push(found);
        }
        out
    }
}

impl Automaton {
    fn new(parsed: &Parsed) -> Option<Self> {
        let mut spelling = String::new();
        let mut closes = Vec::new();
        automaton_spelling(&parsed.tree, parsed.flags, &mut spelling, &mut closes)?;
        // Too large for the crate's size limit is the one error left.
        let re = meta::Regex::new(&spelling).ok()?;
        Some(Automaton { re, closes })
    }

    fn find(&self, text: &str, start: usize, anchored: bool) -> Option<Found> {
        let mut caps = self.re.create_captures();
        let anchored = if anchored {
            Anchored::Yes
        } else {
            Anchored::No
        };
        let input = Input::new(text).range(start..).anchored(anchored);
        self.re.search_captures(&input, &mut caps);
        caps.is_match().then(|| {
            let spans: Spans = (0..caps.group_len())
                .map(|g| caps.get_group(g).map(|m| (m.start, m.end)))
                .collect();
            let lastindex = self.last_closed(&spans);
            Found { spans, lastindex }
        })
    }

    /// `Match.lastindex`: the group that closed last. The automaton does not
    /// report the order, but it follows from the spans: a match only moves
    /// forward, so a group that ends later closed later, and of two that end at
    /// one place the one whose `)` comes later in the pattern did.
    fn last_closed(&self, spans: &Spans) -> Option<usize> {
        let ends = self.closes.iter().filter_map(|&g| Some((spans[g]?.1, g)));
        ends.max_by_key(|&(end, _)| end).map(|(_, g)| g)
    }
}

/// Write `p` under `flags` in the crate's syntax, listing its groups in the
/// order they close. `None` if the crate cannot express it, or gives it another
/// meaning:
///
/// * look-around, back-references, conditionals, atomic groups and possessive
///   repeats, and `$` before a final newline, which is a look-ahead;
/// * a repeat of something that can match nothing, where `_sre` and an automaton
///   stop after a different empty iteration;
/// * `\b` in a Unicode pattern: the crate's word characters include combining
///   marks, CPython's do not.
fn automaton_spelling(
    p: &[Node],
    flags: i64,
    out: &mut String,
    closes: &mut Vec<usize>,
) -> Option<()> {
    for node in p {
        if let Some(set) = sre::char_set(node, flags) {
            set.spell(out);
            continue;
        }
        match node {
            Node::At(at) => out.push_str(match at {
                At::Beginning if flags & sre::FLAG_MULTILINE != 0 => r"(?m:^)",
                At::Beginning | At::BeginningString => r"\A",
                At::End if flags & sre::FLAG_MULTILINE != 0 => r"(?m:$)",
                At::EndString => r"\z",
                At::Boundary if flags & FLAG_UNICODE == 0 => r"(?-u:\b)",
                At::NonBoundary if flags & FLAG_UNICODE == 0 => r"(?-u:\B)",
                _ => return None,
            }),
            Node::Repeat {
                min,
                max,
                kind,
                item,
            } => {
                if *kind == RepeatKind::Possessive || can_be_empty(item) {
                    return None;
                }
                out.push_str("(?:");
                automaton_spelling(item, flags, out, closes)?;
                write!(out, "){{{min},").ok()?;
                if *max != MAXREPEAT {
                    write!(out, "{max}").ok()?;
                }
                out.push('}');
                if *kind == RepeatKind::Lazy {
                    out.push('?');
                }
            }
            Node::Group {
                group,
                add_flags,
                del_flags,
                p,
            } => {
                out.push_str(if group.is_some() { "(" } else { "(?:" });
                let flags = sre::combine_flags(flags, *add_flags, *del_flags);
                automaton_spelling(p, flags, out, closes)?;
                out.push(')');
                closes.extend(group);
            }
            Node::Branch(items) => {
                out.push_str("(?:");
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push('|');
                    }
                    automaton_spelling(item, flags, out, closes)?;
                }
                out.push(')');
            }
            _ => return None,
        }
    }
    Some(())
}

/// Whether `p` can match the empty string, for the nodes an automaton takes.
fn can_be_empty(p: &[Node]) -> bool {
    p.iter().all(|node| match node {
        Node::Any | Node::Literal(_) | Node::In { .. } => false,
        Node::Repeat { min, item, .. } => *min == 0 || can_be_empty(item),
        Node::Group { p, .. } => can_be_empty(p),
        Node::Branch(items) => items.iter().any(|item| can_be_empty(item)),
        _ => true,
    })
}
