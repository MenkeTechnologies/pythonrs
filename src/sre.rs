//! A backtracking matcher with `_sre`'s semantics, run on the tree
//! [`crate::sre_parse`] builds.
//!
//! [`compile`] is `re/_compiler.py`: it resolves each item under the flags in
//! force where it stands and lays the pattern out as `Op`s. [`Program::find`]
//! is `sre_lib.h`'s `SRE(match)`/`SRE(search)`: the same operators, tried in the
//! same order, so which match is found, what every group holds afterwards and
//! which group closed last (`Match.lastindex`) are CPython's.
//!
//! `SRE(match)` keeps a stack of contexts and saves the marks around each
//! alternative. Here an alternative is a `Choice` on a stack, and every change
//! to the match state is logged on a trail; taking up a choice unwinds the
//! trail to where the choice was made. Nothing recurses per character matched.

use crate::sre_parse::{At, Member, Node, RepeatKind, FLAG_UNICODE, MAXREPEAT, TYPE_FLAGS};
use std::collections::HashMap;
use std::sync::OnceLock;

pub const FLAG_IGNORECASE: i64 = 2;
pub const FLAG_MULTILINE: i64 = 8;
pub const FLAG_DOTALL: i64 = 16;

/// `re/_casefix.py`'s `_EXTRA_CASES`: a lowercase character and the other
/// lowercase characters with the same uppercase.
const EXTRA_CASES: &[(u32, &[u32])] = &[
    (0x0069, &[0x0131]),
    (0x0073, &[0x017f]),
    (0x00b5, &[0x03bc]),
    (0x0131, &[0x0069]),
    (0x017f, &[0x0073]),
    (0x0345, &[0x03b9, 0x1fbe]),
    (0x0390, &[0x1fd3]),
    (0x03b0, &[0x1fe3]),
    (0x03b2, &[0x03d0]),
    (0x03b5, &[0x03f5]),
    (0x03b8, &[0x03d1]),
    (0x03b9, &[0x0345, 0x1fbe]),
    (0x03ba, &[0x03f0]),
    (0x03bc, &[0x00b5]),
    (0x03c0, &[0x03d6]),
    (0x03c1, &[0x03f1]),
    (0x03c2, &[0x03c3]),
    (0x03c3, &[0x03c2]),
    (0x03c6, &[0x03d5]),
    (0x03d0, &[0x03b2]),
    (0x03d1, &[0x03b8]),
    (0x03d5, &[0x03c6]),
    (0x03d6, &[0x03c0]),
    (0x03f0, &[0x03ba]),
    (0x03f1, &[0x03c1]),
    (0x03f5, &[0x03b5]),
    (0x0432, &[0x1c80]),
    (0x0434, &[0x1c81]),
    (0x043e, &[0x1c82]),
    (0x0441, &[0x1c83]),
    (0x0442, &[0x1c84, 0x1c85]),
    (0x044a, &[0x1c86]),
    (0x0463, &[0x1c87]),
    (0x1c80, &[0x0432]),
    (0x1c81, &[0x0434]),
    (0x1c82, &[0x043e]),
    (0x1c83, &[0x0441]),
    (0x1c84, &[0x0442, 0x1c85]),
    (0x1c85, &[0x0442, 0x1c84]),
    (0x1c86, &[0x044a]),
    (0x1c87, &[0x0463]),
    (0x1c88, &[0xa64b]),
    (0x1e61, &[0x1e9b]),
    (0x1e9b, &[0x1e61]),
    (0x1fbe, &[0x0345, 0x03b9]),
    (0x1fd3, &[0x0390]),
    (0x1fe3, &[0x03b0]),
    (0xa64b, &[0x1c88]),
    (0xfb05, &[0xfb06]),
    (0xfb06, &[0xfb05]),
];

fn extra_cases(c: u32) -> &'static [u32] {
    match EXTRA_CASES.binary_search_by_key(&c, |&(k, _)| k) {
        Ok(i) => EXTRA_CASES[i].1,
        Err(_) => &[],
    }
}

/// `sre_lower_unicode`: the simple lowercase mapping.
fn lower_unicode(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Every character whose lowercase is another one, by that lowercase.
fn uppers() -> &'static HashMap<u32, Vec<u32>> {
    /// Past the last cased script (Adlam, U+1E900).
    const CASED_END: u32 = 0x1F000;
    static MAP: OnceLock<HashMap<u32, Vec<u32>>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut map: HashMap<u32, Vec<u32>> = HashMap::new();
        for c in (0..CASED_END).filter_map(char::from_u32) {
            let lower = lower_unicode(c);
            if lower != c {
                map.entry(lower as u32).or_default().push(c as u32);
            }
        }
        map
    })
}

/// How a pattern part compares characters.
#[derive(Clone, Copy, PartialEq)]
pub enum Fold {
    Exact,
    Ascii,
    Unicode,
}

impl Fold {
    fn of(flags: i64, ascii: bool) -> Fold {
        match (flags & FLAG_IGNORECASE != 0, ascii) {
            (false, _) => Fold::Exact,
            (true, true) => Fold::Ascii,
            (true, false) => Fold::Unicode,
        }
    }

    fn lower(self, c: char) -> char {
        match self {
            Fold::Exact => c,
            Fold::Ascii => c.to_ascii_lowercase(),
            Fold::Unicode => lower_unicode(c),
        }
    }

    /// Push the characters that match `c` under this folding, `c` included.
    fn variants(self, c: u32, out: &mut Vec<(u32, u32)>) {
        out.push((c, c));
        let Some(ch) = char::from_u32(c) else { return };
        match self {
            Fold::Exact => {}
            Fold::Ascii if ch.is_ascii_alphabetic() => out.push((c ^ 0x20, c ^ 0x20)),
            Fold::Ascii => {}
            Fold::Unicode => {
                let lower = lower_unicode(ch) as u32;
                for &l in std::iter::once(&lower).chain(extra_cases(lower)) {
                    out.push((l, l));
                    for &u in uppers().get(&l).into_iter().flatten() {
                        out.push((u, u));
                    }
                }
            }
        }
    }
}

/// A category escape and whether it is restricted to ASCII.
#[derive(Clone, Copy)]
pub struct Category {
    /// `d`, `s` or `w`.
    pub kind: char,
    pub negate: bool,
    pub ascii: bool,
}

impl Category {
    fn has(self, c: char) -> bool {
        let inside = match (self.kind, self.ascii) {
            ('d', true) => c.is_ascii_digit(),
            ('d', false) => crate::builtins::is_decimal_char(c),
            ('s', true) => matches!(c, '\t'..='\r' | ' '),
            ('s', false) => crate::builtins::is_py_space(c),
            (_, true) => c.is_ascii_alphanumeric() || c == '_',
            (_, false) => is_word(c),
        };
        inside != self.negate
    }

    fn spelling(self) -> &'static str {
        match (self.kind, self.negate, self.ascii) {
            ('d', false, true) => "0-9",
            ('d', true, true) => "[^0-9]",
            ('d', false, false) => r"\p{Nd}",
            ('d', true, false) => r"\P{Nd}",
            ('s', false, true) => r"\x09-\x0D\x20",
            ('s', true, true) => r"[^\x09-\x0D\x20]",
            ('s', false, false) => r"\s\x1C-\x1F",
            ('s', true, false) => r"[^\s\x1C-\x1F]",
            (_, false, true) => "0-9A-Za-z_",
            (_, true, true) => "[^0-9A-Za-z_]",
            (_, false, false) => r"\p{L}\p{N}_",
            (_, true, false) => r"[^\p{L}\p{N}_]",
        }
    }
}

fn is_word(c: char) -> bool {
    crate::builtins::is_alnum_char(c) || c == '_'
}

/// A one-character test with case folding already worked into its members.
pub struct CharSet {
    pub negate: bool,
    /// Sorted and disjoint.
    pub ranges: Vec<(u32, u32)>,
    pub categories: Vec<Category>,
    /// The answer for each ASCII character.
    ascii: u128,
}

impl CharSet {
    fn new(negate: bool, mut ranges: Vec<(u32, u32)>, categories: Vec<Category>) -> CharSet {
        ranges.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
        for (lo, hi) in ranges {
            match merged.last_mut() {
                Some(last) if lo <= last.1.saturating_add(1) => last.1 = last.1.max(hi),
                _ => merged.push((lo, hi)),
            }
        }
        let mut set = CharSet {
            negate,
            ranges: merged,
            categories,
            ascii: 0,
        };
        for c in 0..128u8 {
            set.ascii |= u128::from(set.test(c as char)) << c;
        }
        set
    }

    fn of_members(negate: bool, members: &[Member], flags: i64) -> CharSet {
        let ascii = flags & FLAG_UNICODE == 0;
        let fold = Fold::of(flags, ascii);
        let mut ranges = Vec::new();
        let mut categories = Vec::new();
        for member in members {
            match *member {
                Member::Literal(c) => fold.variants(c, &mut ranges),
                Member::Range(lo, hi) => {
                    ranges.push((lo, hi));
                    fold_range(fold, lo, hi, &mut ranges);
                }
                Member::Category(c) => categories.push(Category {
                    kind: c.to_ascii_lowercase(),
                    negate: c.is_ascii_uppercase(),
                    ascii,
                }),
            }
        }
        CharSet::new(negate, ranges, categories)
    }

    fn test(&self, c: char) -> bool {
        let code = c as u32;
        let after = self.ranges.partition_point(|&(lo, _)| lo <= code);
        let listed = after > 0 && code <= self.ranges[after - 1].1;
        (listed || self.categories.iter().any(|k| k.has(c))) != self.negate
    }

    fn has(&self, c: char) -> bool {
        if c.is_ascii() {
            self.ascii >> (c as u8) & 1 != 0
        } else {
            self.test(c)
        }
    }

    /// Write the set as a class in the `regex` crates' syntax.
    pub fn spell(&self, out: &mut String) {
        out.push_str(if self.negate { "[^" } else { "[" });
        // `[]` is not empty there; no character is both of these.
        if self.ranges.is_empty() && self.categories.is_empty() {
            out.push_str(r"\x00&&[^\x00]");
        }
        for (lo, hi) in &self.ranges {
            out.push_str(&format!(r"\x{{{lo:x}}}-\x{{{hi:x}}}"));
        }
        for category in &self.categories {
            out.push_str(category.spelling());
        }
        out.push(']');
    }

    /// The single character this set holds, if it is one.
    fn single(&self) -> Option<char> {
        match self.ranges[..] {
            [(lo, hi)] if lo == hi && !self.negate && self.categories.is_empty() => {
                char::from_u32(lo)
            }
            _ => None,
        }
    }
}

/// Push the characters outside `lo..=hi` that match one inside it.
fn fold_range(fold: Fold, lo: u32, hi: u32, out: &mut Vec<(u32, u32)>) {
    match fold {
        Fold::Exact => {}
        Fold::Ascii => {
            for (first, last) in [(b'a', b'z'), (b'A', b'Z')] {
                let (from, to) = (lo.max(first.into()), hi.min(last.into()));
                if from <= to {
                    out.push((from ^ 0x20, to ^ 0x20));
                }
            }
        }
        Fold::Unicode => {
            let inside = |c: u32| (lo..=hi).contains(&c);
            for (&lower, ups) in uppers() {
                if inside(lower) || ups.iter().any(|&u| inside(u)) {
                    fold.variants(lower, out);
                }
            }
            for &(c, _) in EXTRA_CASES {
                if inside(c) {
                    fold.variants(c, out);
                }
            }
        }
    }
}

/// The character test a one-character node makes under `flags`; `None` for any
/// other node.
pub fn char_set(node: &Node, flags: i64) -> Option<CharSet> {
    Some(match node {
        Node::Any if flags & FLAG_DOTALL != 0 => CharSet::new(true, vec![], vec![]),
        Node::Any => CharSet::new(true, vec![(10, 10)], vec![]),
        Node::Literal(c) => CharSet::of_members(false, &[Member::Literal(*c)], flags),
        Node::In { negate, members } => CharSet::of_members(*negate, members, flags),
        _ => return None,
    })
}

/// `_combine_flags`.
pub fn combine_flags(mut flags: i64, add: i64, del: i64) -> i64 {
    if add & TYPE_FLAGS != 0 {
        flags &= !TYPE_FLAGS;
    }
    (flags | add) & !del
}

enum Op {
    Char(CharSet),
    At {
        at: At,
        ascii: bool,
        multiline: bool,
    },
    /// Set a mark: `2 * group` where it opens, `2 * group + 1` where it closes.
    Mark(usize),
    /// Try the op after this one, then the one at `.0`.
    Split(usize),
    Jump(usize),
    /// A repeat of one character test (`REPEAT_ONE` and its kin).
    One {
        set: CharSet,
        min: u32,
        max: u32,
        kind: RepeatKind,
    },
    /// `REPEAT`: enter a loop whose body follows and whose [`Op::Until`] is at
    /// `.until`.
    Repeat {
        until: usize,
    },
    /// `MAX_UNTIL`/`MIN_UNTIL` of the loop whose body starts at `body`.
    Until {
        min: u32,
        max: u32,
        lazy: bool,
        body: usize,
    },
    /// The body follows, ended by [`Op::Success`]; the tail is at `.tail`.
    Possessive {
        min: u32,
        max: u32,
        tail: usize,
    },
    Atomic {
        tail: usize,
    },
    /// A look-around of the body that follows, `back` characters back.
    Assert {
        back: usize,
        negate: bool,
        tail: usize,
    },
    GroupRef {
        group: usize,
        fold: Fold,
    },
    /// `GROUPREF_EXISTS`: go on if the group matched, else jump.
    Conditional {
        group: usize,
        no: usize,
    },
    Fail,
    Success,
}

/// A compiled pattern.
pub struct Program {
    ops: Vec<Op>,
    /// Capture groups, not counting group 0.
    groups: usize,
}

/// How a match is to be found.
#[derive(Clone, Copy, Default)]
pub struct Mode {
    /// It starts exactly at the given position (`match`, `fullmatch`).
    pub anchored: bool,
    /// It ends at the end of the text (`fullmatch`).
    pub full: bool,
    /// It is not empty at the given position (`must_advance`).
    pub must_advance: bool,
}

/// A successful match: byte spans by group (group 0 the whole match) and the
/// group that closed last.
#[derive(Debug, Clone)]
pub struct Found {
    pub spans: Vec<Option<(usize, usize)>>,
    pub lastindex: Option<usize>,
}

/// Compile a parsed pattern with `groups` capture groups under `flags`.
pub fn compile(tree: &[Node], groups: usize, flags: i64) -> Program {
    let mut ops = Vec::new();
    emit(&mut ops, tree, flags);
    ops.push(Op::Success);
    Program { ops, groups }
}

fn bound(n: u128) -> u32 {
    n.min(MAXREPEAT) as u32
}

/// `_simple`: the one-character test `item` amounts to, if it does.
fn simple(item: &[Node], flags: i64) -> Option<CharSet> {
    match item {
        [Node::Group {
            group: None,
            add_flags,
            del_flags,
            p,
        }] => simple(p, combine_flags(flags, *add_flags, *del_flags)),
        [node] => char_set(node, flags),
        _ => None,
    }
}

/// `_compile`.
fn emit(ops: &mut Vec<Op>, p: &[Node], flags: i64) {
    let ascii = flags & FLAG_UNICODE == 0;
    for node in p {
        if let Some(set) = char_set(node, flags) {
            ops.push(Op::Char(set));
            continue;
        }
        match node {
            Node::Any | Node::Literal(_) | Node::In { .. } => {}
            Node::At(at) => ops.push(Op::At {
                at: *at,
                ascii,
                multiline: flags & FLAG_MULTILINE != 0,
            }),
            Node::Repeat {
                min,
                max,
                kind,
                item,
            } => {
                let (min, max) = (bound(*min), bound(*max));
                if let Some(set) = simple(item, flags) {
                    ops.push(Op::One {
                        set,
                        min,
                        max,
                        kind: *kind,
                    });
                    continue;
                }
                let at = ops.len();
                ops.push(Op::Fail);
                emit(ops, item, flags);
                let end = ops.len();
                if *kind == RepeatKind::Possessive {
                    ops.push(Op::Success);
                    ops[at] = Op::Possessive {
                        min,
                        max,
                        tail: end + 1,
                    };
                } else {
                    ops.push(Op::Until {
                        min,
                        max,
                        lazy: *kind == RepeatKind::Lazy,
                        body: at + 1,
                    });
                    ops[at] = Op::Repeat { until: end };
                }
            }
            Node::Group {
                group,
                add_flags,
                del_flags,
                p,
            } => {
                if let Some(g) = group {
                    ops.push(Op::Mark(2 * g));
                }
                emit(ops, p, combine_flags(flags, *add_flags, *del_flags));
                if let Some(g) = group {
                    ops.push(Op::Mark(2 * g + 1));
                }
            }
            Node::Branch(items) => {
                let mut jumps = Vec::new();
                for (i, item) in items.iter().enumerate() {
                    if i + 1 == items.len() {
                        emit(ops, item, flags);
                        break;
                    }
                    let split = ops.len();
                    ops.push(Op::Fail);
                    emit(ops, item, flags);
                    jumps.push(ops.len());
                    ops.push(Op::Fail);
                    ops[split] = Op::Split(ops.len());
                }
                let end = ops.len();
                for at in jumps {
                    ops[at] = Op::Jump(end);
                }
            }
            Node::AtomicGroup(p) => {
                let at = ops.len();
                ops.push(Op::Fail);
                emit(ops, p, flags);
                ops.push(Op::Success);
                ops[at] = Op::Atomic { tail: ops.len() };
            }
            Node::Assert { behind, negate, p } => {
                let at = ops.len();
                ops.push(Op::Fail);
                emit(ops, p, flags);
                ops.push(Op::Success);
                ops[at] = Op::Assert {
                    back: behind.map_or(0, |(width, _)| width as usize),
                    negate: *negate,
                    tail: ops.len(),
                };
            }
            Node::GroupRef(group) => ops.push(Op::GroupRef {
                group: *group,
                fold: Fold::of(flags, ascii),
            }),
            Node::GroupRefExists { group, yes, no } => {
                let at = ops.len();
                ops.push(Op::Fail);
                emit(ops, yes, flags);
                let skip = ops.len();
                if let Some(no) = no {
                    ops.push(Op::Fail);
                    emit(ops, no, flags);
                    ops[skip] = Op::Jump(ops.len());
                }
                ops[at] = Op::Conditional {
                    group: *group,
                    no: skip + usize::from(no.is_some()),
                };
            }
            Node::Failure => ops.push(Op::Fail),
        }
    }
}

/// `SRE_REPEAT`: one entry into a loop.
#[derive(Clone, Copy)]
struct Loop {
    prev: Option<usize>,
    /// Iterations begun, less one.
    count: i64,
    last_ptr: Option<usize>,
}

/// A change to the match state, as what it replaced.
enum Undo {
    Mark(usize, Option<usize>),
    LastIndex(Option<usize>),
    /// The current loop.
    Current(Option<usize>),
    Loop(usize, Loop),
    /// A loop was entered.
    Entered,
}

/// What is left to try from an earlier position.
enum Alternative {
    /// Go on at an op.
    Resume(usize),
    /// Give back a character of a greedy [`Op::One`], down to `floor`.
    Fewer { op: usize, floor: usize },
    /// Take one more character of a lazy [`Op::One`], at most `left`.
    More { op: usize, left: u32 },
    /// Leave the loop at a greedy [`Op::Until`].
    Leave(usize),
    /// Run a lazy [`Op::Until`]'s body again.
    Again(usize),
}

struct Choice {
    alternative: Alternative,
    at: usize,
    trail: usize,
}

struct Matcher<'a> {
    ops: &'a [Op],
    text: &'a str,
    marks: Vec<Option<usize>>,
    lastindex: Option<usize>,
    loops: Vec<Loop>,
    current: Option<usize>,
    trail: Vec<Undo>,
    choices: Vec<Choice>,
    full: bool,
    /// Where the match may not be empty.
    must_advance: Option<usize>,
}

fn char_at(text: &str, at: usize) -> Option<char> {
    let b = *text.as_bytes().get(at)?;
    if b.is_ascii() {
        return Some(b as char);
    }
    text[at..].chars().next()
}

fn char_before(text: &str, at: usize) -> Option<char> {
    text[..at].chars().next_back()
}

impl Program {
    /// The first match in `text` from byte `start` on that satisfies `mode`.
    pub fn find(&self, text: &str, start: usize, mode: Mode) -> Option<Found> {
        let mut m = Matcher {
            ops: &self.ops,
            text,
            marks: vec![None; 2 * (self.groups + 1)],
            lastindex: None,
            loops: Vec::new(),
            current: None,
            trail: Vec::new(),
            choices: Vec::new(),
            full: mode.full,
            must_advance: mode.must_advance.then_some(start),
        };
        let first = self.first();
        let mut at = start;
        loop {
            let hopeless = first.is_some_and(|set| !char_at(text, at).is_some_and(|c| set.has(c)));
            if !hopeless {
                if let Some(end) = m.run(0, at, true) {
                    let group = |g: usize| Some((m.marks[2 * g]?, m.marks[2 * g + 1]?));
                    let spans = std::iter::once(Some((at, end)))
                        .chain((1..=self.groups).map(group))
                        .collect();
                    return Some(Found {
                        spans,
                        lastindex: m.lastindex,
                    });
                }
            }
            if mode.anchored {
                return None;
            }
            at += char_at(text, at)?.len_utf8();
        }
    }

    /// The test every match's first character passes, if it has to have one.
    fn first(&self) -> Option<&CharSet> {
        match self.ops.iter().find(|op| !matches!(op, Op::Mark(_)))? {
            Op::Char(set) => Some(set),
            Op::One { set, min, .. } if *min > 0 => Some(set),
            _ => None,
        }
    }
}

impl Matcher<'_> {
    fn set_mark(&mut self, mark: usize, at: usize) {
        self.trail.push(Undo::Mark(mark, self.marks[mark]));
        self.marks[mark] = Some(at);
        if mark & 1 == 1 {
            self.trail.push(Undo::LastIndex(self.lastindex));
            self.lastindex = Some(mark / 2);
        }
    }

    fn set_current(&mut self, current: Option<usize>) {
        self.trail.push(Undo::Current(self.current));
        self.current = current;
    }

    fn update_loop(&mut self, id: usize, f: impl FnOnce(&mut Loop)) {
        self.trail.push(Undo::Loop(id, self.loops[id]));
        f(&mut self.loops[id]);
    }

    fn unwind(&mut self, to: usize) {
        while self.trail.len() > to {
            match self.trail.pop() {
                Some(Undo::Mark(mark, at)) => self.marks[mark] = at,
                Some(Undo::LastIndex(last)) => self.lastindex = last,
                Some(Undo::Current(current)) => self.current = current,
                Some(Undo::Loop(id, was)) => self.loops[id] = was,
                Some(Undo::Entered) => {
                    self.loops.pop();
                }
                None => {}
            }
        }
    }

    fn choose(&mut self, alternative: Alternative, at: usize) {
        self.choices.push(Choice {
            alternative,
            at,
            trail: self.trail.len(),
        });
    }

    /// Run from `op` at `at` to a `Success`, giving where the match ends. The
    /// choices made on the way are dropped, the changes of a failed run undone.
    fn run(&mut self, op: usize, at: usize, toplevel: bool) -> Option<usize> {
        let (floor, trail) = (self.choices.len(), self.trail.len());
        let mut state = Some((op, at));
        loop {
            state = match state {
                Some((op, at)) if matches!(self.ops[op], Op::Success) => {
                    let refused = toplevel
                        && (self.full && at != self.text.len() || self.must_advance == Some(at));
                    if !refused {
                        self.choices.truncate(floor);
                        return Some(at);
                    }
                    None
                }
                Some((op, at)) => self.step(op, at),
                None if self.choices.len() > floor => {
                    let choice = self.choices.pop()?;
                    self.unwind(choice.trail);
                    self.take(choice)
                }
                None => {
                    self.unwind(trail);
                    return None;
                }
            };
        }
    }

    /// Execute one op: the next op and position, or `None` for a failure.
    fn step(&mut self, op: usize, at: usize) -> Option<(usize, usize)> {
        let next = op + 1;
        let ops = self.ops;
        Some(match &ops[op] {
            Op::Char(set) => {
                let c = char_at(self.text, at).filter(|&c| set.has(c))?;
                (next, at + c.len_utf8())
            }
            Op::At {
                at: kind,
                ascii,
                multiline,
            } => {
                self.is_at(*kind, *ascii, *multiline, at).then_some(())?;
                (next, at)
            }
            Op::Mark(mark) => {
                self.set_mark(*mark, at);
                (next, at)
            }
            Op::Split(other) => {
                self.choose(Alternative::Resume(*other), at);
                (next, at)
            }
            Op::Jump(to) => (*to, at),
            Op::One {
                set,
                min,
                max,
                kind,
            } => {
                let least = self.skip(set, at, *min)?;
                match kind {
                    RepeatKind::Lazy => {
                        let left = if *max == u32::MAX { *max } else { max - min };
                        self.choose(Alternative::More { op, left }, least);
                        (next, least)
                    }
                    _ => {
                        let mut end = least;
                        let mut left = if *max == u32::MAX { *max } else { max - min };
                        while left > 0 {
                            let Some(c) = char_at(self.text, end).filter(|&c| set.has(c)) else {
                                break;
                            };
                            end += c.len_utf8();
                            left -= u32::from(*max != u32::MAX);
                        }
                        if *kind == RepeatKind::Greedy {
                            return self.greedy_tail(op, least, end);
                        }
                        (next, end)
                    }
                }
            }
            Op::Repeat { until } => {
                self.trail.push(Undo::Entered);
                self.loops.push(Loop {
                    prev: self.current,
                    count: -1,
                    last_ptr: None,
                });
                self.set_current(Some(self.loops.len() - 1));
                (*until, at)
            }
            Op::Until {
                min,
                max,
                lazy,
                body,
            } => {
                let id = self.current?;
                let entry = self.loops[id];
                let count = entry.count + 1;
                if count < i64::from(*min) {
                    self.update_loop(id, |l| l.count = count);
                    (*body, at)
                } else if *lazy {
                    self.choose(Alternative::Again(op), at);
                    self.set_current(entry.prev);
                    (next, at)
                } else if self.may_repeat(entry, *max, at) {
                    self.choose(Alternative::Leave(op), at);
                    self.update_loop(id, |l| {
                        l.count = count;
                        l.last_ptr = Some(at);
                    });
                    (*body, at)
                } else {
                    self.set_current(entry.prev);
                    (next, at)
                }
            }
            Op::Possessive { min, max, tail } => {
                let mut end = at;
                for _ in 0..*min {
                    end = self.run(next, end, false)?;
                }
                let mut left = if *max == u32::MAX { *max } else { max - min };
                while left > 0 {
                    let Some(to) = self.run(next, end, false) else {
                        break;
                    };
                    left -= u32::from(*max != u32::MAX);
                    if std::mem::replace(&mut end, to) == to {
                        break;
                    }
                }
                (*tail, end)
            }
            Op::Atomic { tail } => (*tail, self.run(next, at, false)?),
            Op::Assert { back, negate, tail } => {
                let mut from = Some(at);
                for _ in 0..*back {
                    from = from.and_then(|p| Some(p - char_before(self.text, p)?.len_utf8()));
                }
                let found = from.and_then(|p| self.run(next, p, false)).is_some();
                (found != *negate).then_some(())?;
                (*tail, at)
            }
            Op::GroupRef { group, fold } => {
                let (from, to) = self.group(*group)?;
                let mut end = at;
                for c in self.text[from..to].chars() {
                    let d = char_at(self.text, end)?;
                    (fold.lower(c) == fold.lower(d)).then_some(())?;
                    end += d.len_utf8();
                }
                (next, end)
            }
            Op::Conditional { group, no } => match self.group(*group) {
                Some(_) => (next, at),
                None => (*no, at),
            },
            Op::Fail | Op::Success => return None,
        })
    }

    /// Take up an alternative.
    fn take(&mut self, choice: Choice) -> Option<(usize, usize)> {
        let at = choice.at;
        let ops = self.ops;
        match choice.alternative {
            Alternative::Resume(op) => Some((op, at)),
            Alternative::Fewer { op, floor } => {
                self.greedy_tail(op, floor, at - char_before(self.text, at)?.len_utf8())
            }
            Alternative::More { op, left } => {
                let Op::One { set, max, .. } = &ops[op] else {
                    return None;
                };
                let c = char_at(self.text, at).filter(|&c| left > 0 && set.has(c))?;
                let at = at + c.len_utf8();
                let left = left - u32::from(*max != u32::MAX);
                self.choose(Alternative::More { op, left }, at);
                Some((op + 1, at))
            }
            Alternative::Leave(op) => {
                let prev = self.loops[self.current?].prev;
                self.set_current(prev);
                Some((op + 1, at))
            }
            Alternative::Again(op) => {
                let Op::Until { max, body, .. } = ops[op] else {
                    return None;
                };
                let id = self.current?;
                let entry = self.loops[id];
                if !self.may_repeat(entry, max, at) {
                    return None;
                }
                self.update_loop(id, |l| {
                    l.count += 1;
                    l.last_ptr = Some(at);
                });
                Some((body, at))
            }
        }
    }

    /// Run the tail of a greedy [`Op::One`] that reaches `end`, leaving the
    /// shorter repeats down to `floor` to try. When the tail starts with a known
    /// character, repeats it does not follow are passed over, as `REPEAT_ONE`
    /// does.
    fn greedy_tail(&mut self, op: usize, floor: usize, mut end: usize) -> Option<(usize, usize)> {
        if let Some(Op::Char(set)) = self.ops.get(op + 1) {
            if set.single().is_some() {
                while !char_at(self.text, end).is_some_and(|c| set.has(c)) {
                    if end <= floor {
                        return None;
                    }
                    end -= char_before(self.text, end)?.len_utf8();
                }
            }
        }
        if end > floor {
            self.choose(Alternative::Fewer { op, floor }, end);
        }
        Some((op + 1, end))
    }

    /// Whether a loop that has its minimum may run again: below its maximum, and
    /// not where its last optional iteration started (an empty match would
    /// repeat for ever).
    fn may_repeat(&self, entry: Loop, max: u32, at: usize) -> bool {
        (max == u32::MAX || entry.count + 1 < i64::from(max)) && entry.last_ptr != Some(at)
    }

    /// The position after `n` characters of `set` from `at`.
    fn skip(&self, set: &CharSet, mut at: usize, n: u32) -> Option<usize> {
        for _ in 0..n {
            at += char_at(self.text, at).filter(|&c| set.has(c))?.len_utf8();
        }
        Some(at)
    }

    fn group(&self, group: usize) -> Option<(usize, usize)> {
        let (from, to) = (self.marks[2 * group]?, self.marks[2 * group + 1]?);
        (from <= to).then_some((from, to))
    }

    /// `SRE(at)`.
    fn is_at(&self, kind: At, ascii: bool, multiline: bool, at: usize) -> bool {
        let rest = &self.text[at..];
        let word = |c: Option<char>| {
            c.is_some_and(|c| {
                if ascii {
                    c.is_ascii_alphanumeric() || c == '_'
                } else {
                    is_word(c)
                }
            })
        };
        let boundary = || word(char_before(self.text, at)) != word(char_at(self.text, at));
        match kind {
            At::Beginning if multiline => at == 0 || self.text.as_bytes()[at - 1] == b'\n',
            At::Beginning | At::BeginningString => at == 0,
            At::End if multiline => rest.is_empty() || rest.starts_with('\n'),
            At::End => rest.is_empty() || rest == "\n",
            At::EndString => rest.is_empty(),
            At::Boundary => boundary(),
            At::NonBoundary => !boundary(),
        }
    }
}
