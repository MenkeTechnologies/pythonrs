//! The source a traceback shows under a frame's `File` line: the lines the
//! failing expression spans, with carets under it — the source half of
//! `traceback.StackSummary.format_frame_summary`.

use crate::ast::Span;
use crate::suggest::dedent;
use crate::tbcolor;
use unicode_width::UnicodeWidthChar;

/// The indented source block for `lines`, the source lines from the frame's
/// first to its span's last. Without a span only the first line is shown.
pub fn frame_source(lines: &[String], span: Option<Span>) -> String {
    let originals: Vec<&str> = lines.iter().map(|l| l.trim_end()).collect();
    let text = dedent(&originals.join("\n"));
    if text.trim().is_empty() {
        return String::new();
    }
    let Some(span) = span else {
        return format!("    {}\n", originals[0].trim());
    };
    let shown: Vec<Vec<char>> = text.split('\n').map(|l| l.chars().collect()).collect();
    let removed = originals[0].chars().count() - shown[0].len();
    let mut rows = Vec::new();
    let carets = Carets::new(&shown, span, removed);
    let mut previous = None;
    for n in significant_lines(&shown, span) {
        match previous.map_or(0, |p| n - p) {
            2 => carets.draw(n - 1, &mut rows),
            gap @ 3.. => rows.push((format!("...<{} lines>...", gap - 1), None)),
            _ => {}
        }
        carets.draw(n, &mut rows);
        previous = Some(n);
    }
    // `textwrap.indent(textwrap.dedent(...), '    ')` over what is shown.
    let block: Vec<&str> = rows
        .iter()
        .flat_map(|(line, marks)| std::iter::once(line.as_str()).chain(marks.as_deref()))
        .collect();
    let block = dedent(&block.join("\n"));
    let mut block = block.split('\n').map(|l| format!("    {l}"));
    let mut out = String::new();
    for (_, marks) in &rows {
        let line = block.next().unwrap_or_default();
        if marks.is_none() {
            out.push_str(&format!("{line}\n"));
            continue;
        }
        let marks = block.next().unwrap_or_default();
        let (line, marks) = tbcolor::source_and_carets(&line, &marks);
        out.push_str(&format!("{line}\n{marks}\n"));
    }
    out
}

/// The first and last lines, and those around where the anchor starts and ends.
fn significant_lines(shown: &[Vec<char>], span: Span) -> std::collections::BTreeSet<usize> {
    let mut lines = std::collections::BTreeSet::from([0, shown.len() - 1]);
    if span.has_anchor() {
        for line in [span.anchor_line, span.anchor_end_line] {
            let n = (line - span.line) as usize;
            lines.extend(n.saturating_sub(1)..=(n + 1).min(shown.len() - 1));
        }
    }
    lines
}

/// The carets under a frame's lines, in display columns. A position is a (line,
/// column), the lines counted from the first shown.
struct Carets<'a> {
    shown: &'a [Vec<char>],
    visible: bool,
    start: usize,
    end: usize,
    anchor: Option<std::ops::Range<(usize, usize)>>,
}

impl<'a> Carets<'a> {
    /// `removed` is how many columns of indentation the dedent took off.
    fn new(shown: &'a [Vec<char>], span: Span, removed: usize) -> Self {
        let column = |col: u32| (col as usize).saturating_sub(removed);
        let at = |line: u32, col: u32| {
            let n = (line - span.line) as usize;
            (n, width(&shown[n], column(col)))
        };
        let (start, end) = (column(span.start), column(span.end));
        Carets {
            shown,
            visible: should_show(shown, span, start, end),
            start: width(&shown[0], start),
            end: width(&shown[shown.len() - 1], end),
            anchor: span.has_anchor().then(|| {
                at(span.anchor_line, span.anchor_start)..at(span.anchor_end_line, span.anchor_end)
            }),
        }
    }

    /// Push line `n` and the carets under it.
    fn draw(&self, n: usize, rows: &mut Vec<(String, Option<String>)>) {
        let line = &self.shown[n];
        let marks = self.visible.then(|| {
            let indent = line.iter().take_while(|c| c.is_whitespace()).count();
            let end = if n + 1 == self.shown.len() {
                self.end
            } else {
                width(line, line.len())
            };
            let mark = |col| match &self.anchor {
                _ if col < indent || (n == 0 && col < self.start) => ' ',
                Some(anchor) if !anchor.contains(&(n, col)) => '~',
                _ => '^',
            };
            (0..end).map(mark).collect()
        });
        rows.push((line.iter().collect(), marks));
    }
}

/// `_should_show_carets`: not under a call that is all an `x = f(...)` or
/// `return f(...)` statement does, and otherwise when there is an anchor or the
/// span leaves part of its lines out.
fn should_show(shown: &[Vec<char>], span: Span, start: usize, end: usize) -> bool {
    let (first, last) = (&shown[0], &shown[shown.len() - 1]);
    let (before, after) = (
        &first[..start.min(first.len())],
        &last[end.min(last.len())..],
    );
    // The statement is the one that starts the first line: `def g(): return f(x)`
    // starts with its `def`. Its call's AST offsets count UTF-8 bytes and the
    // span's characters, so non-ASCII text before either end keeps the carets.
    if span.suppress && is_ascii(before) && is_ascii(&last[..last.len() - after.len()]) {
        let before: String = before.iter().collect();
        let before = before.trim();
        let target = before.strip_suffix('=').map(str::trim_end);
        if before == "return" || target.is_some_and(crate::builtins::is_identifier) {
            return false;
        }
    }
    let blank = |part: &[char]| part.iter().all(|c| c.is_whitespace());
    span.has_anchor() || !blank(before) || !blank(after)
}

fn is_ascii(part: &[char]) -> bool {
    part.iter().all(char::is_ascii)
}

/// `_display_width`: the terminal columns the first `chars` characters take.
fn width(line: &[char], chars: usize) -> usize {
    line.iter()
        .take(chars)
        .map(|c| c.width().unwrap_or(1))
        .sum()
}
