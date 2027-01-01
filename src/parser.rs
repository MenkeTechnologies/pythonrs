//! Recursive-descent Python parser: token stream -> AST.
//!
//! Precedence climbs from the ternary `a if b else c` down through boolean,
//! comparison (chained), bitwise, shift, arithmetic, unary, power (right-assoc),
//! and postfix (call/subscript/attribute) to atoms. Suites are the
//! `NEWLINE INDENT ... DEDENT` blocks the lexer delimits, or a one-line simple
//! statement after `:`.

use crate::ast::*;
use crate::lexer::{lex, Tok, Token};

/// `keyword.kwlist`: the hard keywords, in its (sorted) order.
pub(crate) const KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

pub(crate) fn is_keyword(s: &str) -> bool {
    KEYWORDS.contains(&s)
}

/// The soft keywords: names everywhere except where the grammar asks for the
/// literal spelling (`match` / `case` statements, the `type` alias statement,
/// the `_` wildcard pattern).
pub(crate) fn is_soft_keyword(s: &str) -> bool {
    matches!(s, "match" | "case" | "type" | "_")
}

/// Parse a full module into a list of statements. Inline `rust { ... }` FFI
/// blocks are desugared to `__rust_compile(...)` calls before lexing. A
/// tokenizer or parser error carries the source as its `_metadata` (see
/// [`with_metadata`]).
pub fn parse(src: &str) -> Result<Vec<Stmt>, String> {
    crate::stack::with_frontend_stack(|| parse_source(src, 0))
        .map_err(|e| with_metadata(e, &exec_input_source(src)))
}

/// Parse `src` with `level` rules already open around it — `0` for a module,
/// more for an f-string's replacement field, read as a module of its own (see
/// [`Parser::build_fstring_field`]).
fn parse_source(src: &str, level: u32) -> Result<Vec<Stmt>, String> {
    let src = crate::rust_ffi::desugar(src);
    let lexed = lex(&src)?;
    let unclosed = lexed.unclosed;
    let mut p = Parser::new(lexed.toks, lexed.deferred, &src);
    p.level = level;
    let err = match p.parse_module() {
        Ok(stmts) => match unclosed {
            Some(e) => e,
            None => return Ok(stmts),
        },
        // CPython's tokenizer reports a bracket still open at end of input
        // only when the parser gets that far: an error earlier in the file
        // wins, one at the end of the input is this one.
        Err(e) => match unclosed {
            Some(u) if p.at_end_of_input(true) => u,
            // The parser failed while asking for the token after the bad
            // dedent that cut the stream short (`try:` whose body ends there
            // wants an `except`): in CPython that request is what raises the
            // tokenizer's `IndentationError`.
            _ => match p.deferred.take() {
                Some(d) if matches!(p.cur(), Tok::Eof) => d,
                _ => e,
            },
        },
    };
    // The offending line, as CPython's parser sees it: newline-terminated,
    // unless the error spans further lines — pegen then reads the line back
    // from the tokenizer's buffers, which drop the newline (measured:
    // `f(**x,\n  *y)`, `(1 +\n 2) = 3`).
    let pos = split_syntax_error(&err).1;
    let lineno = pos.as_ref().and_then(|p| p.lineno);
    let multiline = pos.is_some_and(|p| p.end_lineno.zip(p.lineno).is_some_and(|(e, l)| e > l));
    Err(match lineno.and_then(|l| source_line(&src, l, true)) {
        Some(text) if multiline => with_text(err, text.trim_end_matches('\n')),
        Some(text) => with_text(err, &text),
        None => err,
    })
}

// ── SyntaxError positions ────────────────────────────────────────────────────
//
// A syntax error travels as an error STRING (`"SyntaxError: msg"`), like every
// other error in the crate. What CPython attaches to one — `lineno`, `offset`,
// `end_lineno`, `end_offset`, `text`, `filename` — rides behind the message as
// a trailer of `\u{1}key=value` fields, which no source text can contain. The
// exception builder (`builtins::synth_exc`) turns them into attributes, the
// traceback renderer draws the `File`/source/caret block from them, and every
// place that shows the raw string strips them with [`split_syntax_error`].

/// Starts each field of a syntax error's position trailer.
pub const SYNTAX_FIELD: char = '\u{1}';

/// Where a syntax error is, in CPython's terms: 1-based line and column of
/// the start and end (`end_offset` exclusive, and 0 or -1 where CPython puts
/// those), the source line, and the file name.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SyntaxPos {
    pub lineno: Option<i64>,
    pub offset: Option<i64>,
    pub end_lineno: Option<i64>,
    pub end_offset: Option<i64>,
    pub text: Option<String>,
    pub filename: Option<String>,
    /// Raised by the compiler rather than the parser, which gives no source
    /// line: a traceback shows one only when it can read the file.
    pub no_source: bool,
    /// Raised by the symbol table, which builds the exception from its message
    /// alone (`args == (msg,)`) and sets the position only as attributes.
    pub bare_args: bool,
    /// `_metadata`, for an error the tokenizer or the parser raised.
    pub metadata: Option<SyntaxMetadata>,
}

/// `SyntaxError._metadata` as the parser sets it: `(lineno, offset, source)`.
/// pegen (`_PyPegen_raise_error_known_location`) records the whole source it
/// was reading, with line and offset 0; `traceback`'s keyword-typo search
/// (`TracebackException._find_keyword_typos`) reads the lines before the error
/// from it. A compiler or symbol-table error has none.
#[derive(Debug, Clone, PartialEq)]
pub struct SyntaxMetadata {
    pub lineno: i64,
    pub offset: i64,
    /// `None` when user code built the tuple with no source; `traceback` then
    /// reads the file, or falls back to the error's `text`.
    pub source: Option<String>,
}

/// Attach the source a tokenizer or parser error was raised over as its
/// [`SyntaxMetadata`], unless the error is positionless, raised by the
/// compiler or the symbol table (`nosrc`), or already carries one.
pub fn with_metadata(err: String, source: &str) -> String {
    let fields = err.find(SYNTAX_FIELD).map_or("", |i| &err[i..]);
    if !fields.contains("\u{1}pos=")
        || fields.contains("\u{1}nosrc=")
        || fields.contains("\u{1}meta=")
    {
        return err;
    }
    // The source is the one field whose value can hold anything, so the
    // field separator (and the escape character itself) is escaped in it.
    let escaped = source
        .replace('\u{2}', "\u{2}2")
        .replace(SYNTAX_FIELD, "\u{2}1");
    format!("{err}{SYNTAX_FIELD}meta={escaped}")
}

fn unescape_metadata(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\u{2}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('1') => out.push(SYNTAX_FIELD),
            _ => out.push('\u{2}'),
        }
    }
    out
}

/// The source as CPython's tokenizer holds it for `exec`/file input, which is
/// what pegen records in `_metadata`: newlines translated to `\n` and one
/// appended when the source does not end with one.
pub fn exec_input_source(src: &str) -> String {
    let mut s = translate_newlines(src);
    if !s.ends_with('\n') {
        s.push('\n');
    }
    s
}

/// `\r\n` and a lone `\r` become `\n`, as the tokenizer's
/// `translate_newlines` makes them.
pub fn translate_newlines(src: &str) -> String {
    src.replace("\r\n", "\n").replace('\r', "\n")
}

/// Attach a position to a syntax error message.
pub fn at_pos(msg: &str, lineno: u32, offset: i64, end_lineno: u32, end_offset: i64) -> String {
    format!("{msg}{SYNTAX_FIELD}pos={lineno}:{offset}:{end_lineno}:{end_offset}")
}

/// The trailer field marking a compiler or symbol-table error whose position
/// was measured in characters (a [`crate::ast::Span`]) and still has to be
/// turned into the UTF-8 byte columns CPython reports. See
/// [`with_byte_columns`].
pub const CHAR_COLUMNS: &str = "\u{1}charcols=1";

/// Character column `col` (0-based) of `text` as a UTF-8 byte column. A
/// column past the end of the line (an error positioned after its last
/// character) moves one byte per column there.
pub fn byte_column(text: &str, col: u32) -> u32 {
    let mut chars = 0;
    let mut bytes = 0;
    for c in text.chars().take(col as usize) {
        chars += 1;
        bytes += c.len_utf8() as u32;
    }
    bytes + (col - chars)
}

/// Turn the character position of a compiler or symbol-table error marked
/// [`CHAR_COLUMNS`] into byte columns, reading its lines from `src`, the
/// source it was compiled from. `_PyCompile_Error` and the symbol table's
/// `PyErr_RangedSyntaxLocationObject` report a node's `col_offset + 1`, and
/// `col_offset` is a UTF-8 byte column — unlike a parser error, which pegen
/// converts to characters — so `'yield' outside function` after `"éé"` is two
/// columns further right per accented letter. An error with no mark is
/// returned as is.
pub fn with_byte_columns(err: String, src: &str) -> String {
    let Some(at) = err.find(CHAR_COLUMNS) else {
        return err;
    };
    let mut err = err;
    err.replace_range(at..at + CHAR_COLUMNS.len(), "");
    let Some(field) = err.find("\u{1}pos=") else {
        return err;
    };
    let value_start = field + "\u{1}pos=".len();
    let value_end = err[value_start..]
        .find(SYNTAX_FIELD)
        .map_or(err.len(), |i| value_start + i);
    let n: Vec<Option<i64>> = err[value_start..value_end]
        .split(':')
        .map(|s| s.parse().ok())
        .collect();
    let [Some(l), Some(o), Some(el), Some(eo)] = n[..] else {
        return err;
    };
    let lines: Vec<&str> = src.split('\n').collect();
    let to_bytes = |line: i64, offset: i64| -> i64 {
        let text = usize::try_from(line - 1).ok().and_then(|i| lines.get(i));
        match text {
            Some(text) if offset > 0 => {
                byte_column(text.trim_end_matches('\r'), offset as u32 - 1) as i64 + 1
            }
            _ => offset,
        }
    };
    let value = format!("{l}:{}:{el}:{}", to_bytes(l, o), to_bytes(el, eo));
    err.replace_range(value_start..value_end, &value);
    err
}

/// Attach the offending source line, unless the error already carries one or
/// carries no position to show it against.
pub fn with_text(err: String, text: &str) -> String {
    let fields = err.find(SYNTAX_FIELD).map_or("", |i| &err[i..]);
    if !fields.contains("\u{1}pos=")
        || fields.contains("\u{1}text=")
        || fields.contains("\u{1}nosrc=")
    {
        return err;
    }
    format!("{err}{SYNTAX_FIELD}text={text}")
}

/// Name the file a positioned syntax error came from (`<string>` for `exec`),
/// unless it already names one.
pub fn with_filename(err: String, filename: &str) -> String {
    let fields = err.find(SYNTAX_FIELD).map_or("", |i| &err[i..]);
    if !fields.contains("\u{1}pos=") || fields.contains("\u{1}file=") {
        return err;
    }
    format!("{err}{SYNTAX_FIELD}file={filename}")
}

/// The message part of an error string, and its position if it has one.
pub fn split_syntax_error(err: &str) -> (&str, Option<SyntaxPos>) {
    let Some(i) = err.find(SYNTAX_FIELD) else {
        return (err, None);
    };
    let mut pos = SyntaxPos::default();
    for field in err[i + 1..].split(SYNTAX_FIELD) {
        let Some((key, value)) = field.split_once('=') else {
            continue;
        };
        match key {
            "pos" => {
                let n: Vec<Option<i64>> = value.split(':').map(|s| s.parse().ok()).collect();
                if let [l, o, el, eo] = n[..] {
                    pos.lineno = l;
                    pos.offset = o;
                    pos.end_lineno = el;
                    pos.end_offset = eo;
                }
            }
            "text" => pos.text = Some(value.to_string()),
            "nosrc" => pos.no_source = true,
            "bare" => pos.bare_args = true,
            "file" => pos.filename = Some(value.to_string()),
            "meta" => {
                pos.metadata = Some(SyntaxMetadata {
                    lineno: 0,
                    offset: 0,
                    source: Some(unescape_metadata(value)),
                })
            }
            _ => {}
        }
    }
    (&err[..i], Some(pos))
}

/// Check the source given to `eval` (or `compile(..., 'eval')`): it parses,
/// and it is one expression list. A syntax error in it is positioned as eval
/// input positions it ([`for_eval_input`]), and its `_metadata` is the source
/// as the eval tokenizer holds it — leading spaces and tabs stripped (as
/// `builtin_eval` strips them), newlines translated, none appended.
pub fn check_eval_source(given: &str) -> Result<(), String> {
    let src = given.trim();
    parse(src)
        .map_err(|e| for_eval_input(e, src))
        .and_then(|_| check_eval_input(src))
        .map_err(|e| {
            with_metadata(
                e,
                &translate_newlines(given.trim_start_matches([' ', '\t'])),
            )
        })
}

/// Re-read a syntax error in `eval()` input, which CPython tokenizes WITHOUT
/// the newline it adds to a file or to `exec` input: the offending line has no
/// newline unless the source gave it one, and an error at the end of the input
/// — where that newline would have been — is at offset 0.
pub fn for_eval_input(err: String, src: &str) -> String {
    let (head, Some(mut pos)) = split_syntax_error(&err) else {
        return err;
    };
    let last_line = src.split_inclusive('\n').count() as i64;
    let ends_without_newline = !src.ends_with('\n');
    if let (Some(text), Some(l)) = (&pos.text, pos.lineno) {
        if l == last_line && ends_without_newline {
            let bare = text.trim_end_matches('\n').to_string();
            let at_end = pos.offset == Some(bare.chars().count() as i64 + 1);
            if at_end {
                pos.offset = Some(0);
                pos.end_offset = Some(0);
            }
            pos.text = Some(bare);
        }
    }
    let mut out = head.to_string();
    if let (Some(l), Some(o), Some(el), Some(eo)) =
        (pos.lineno, pos.offset, pos.end_lineno, pos.end_offset)
    {
        out.push_str(&format!("{SYNTAX_FIELD}pos={l}:{o}:{el}:{eo}"));
    }
    if let Some(t) = &pos.text {
        out.push_str(&format!("{SYNTAX_FIELD}text={t}"));
    }
    if let Some(f) = &pos.filename {
        out.push_str(&format!("{SYNTAX_FIELD}file={f}"));
    }
    out
}

/// Re-read a syntax error in a script or standard input, which CPython
/// tokenizes from the file, line by line: an error positioned past the end of
/// the last line for want of a token there (end offset -1) is at offset 0.
pub fn for_file_input(pos: &mut SyntaxPos) {
    let past_end = pos
        .text
        .as_ref()
        .map(|t| t.trim_end_matches('\n').chars().count() as i64 + 1);
    if pos.end_offset == Some(-1) && pos.offset == past_end {
        pos.offset = Some(0);
    }
}

/// The line `lineno` of `src` as a syntax error's `text`: with its newline for
/// an error the PARSER raised (CPython's parser sees every line newline-
/// terminated), without it for one the tokenizer raised past the last newline.
pub fn source_line(src: &str, lineno: i64, keep_newline: bool) -> Option<String> {
    let idx = usize::try_from(lineno).ok()?.checked_sub(1)?;
    let line = src.split_inclusive('\n').nth(idx)?;
    Some(if keep_newline && !line.ends_with('\n') {
        format!("{line}\n")
    } else {
        line.to_string()
    })
}

/// CPython's rendering of a positioned syntax error below a traceback
/// (`traceback.TracebackException._format_syntax_error`): the `File` line, the
/// source line stripped of its indentation, and a caret run under
/// `[offset, end_offset)`; plus `msg` as the final line shows it. Once the
/// `File` line is out, `_find_keyword_typos` may move the source line and the
/// carets to a misspelled keyword and reword the message
/// ([`crate::suggest::keyword_typo`]).
pub fn render_syntax_error(pos: &SyntaxPos, msg: &str, default_file: &str) -> (String, String) {
    let file = pos.filename.as_deref().unwrap_or(default_file);
    let mut out = match pos.lineno {
        Some(l) => crate::tbcolor::file_line(file, l, None),
        None => format!("  File \"{file}\"\n"),
    };
    if pos.text.is_none() {
        return (out, msg.to_string());
    }
    let (pos, msg) = match crate::suggest::keyword_typo(msg, pos) {
        Some((typo_pos, typo_msg)) => (typo_pos, typo_msg),
        None => (pos.clone(), msg.to_string()),
    };
    out.push_str(&render_source_and_carets(&pos));
    (out, msg)
}

/// [`render_syntax_error`] for an error string's `Class: msg` head: the block
/// followed by the head as it is to be shown.
pub fn render_syntax_head(pos: &SyntaxPos, head: &str, default_file: &str) -> String {
    match head.split_once(": ") {
        Some((class, msg)) => {
            let (block, msg) = render_syntax_error(pos, msg, default_file);
            format!(
                "{block}{}",
                crate::tbcolor::final_line(&format!("{class}: {msg}"))
            )
        }
        None => format!(
            "{}{}",
            render_syntax_error(pos, "", default_file).0,
            crate::tbcolor::final_line(head)
        ),
    }
}

/// The offending line and its carets, below the `File` line.
fn render_source_and_carets(pos: &SyntaxPos) -> String {
    let mut out = String::new();
    let Some(text) = &pos.text else {
        return out;
    };
    let rtext = text.trim_end_matches('\n');
    let ltext = rtext.trim_start_matches([' ', '\n', '\x0c']);
    let spaces = (rtext.chars().count() - ltext.chars().count()) as i64;
    let Some(mut offset) = pos.offset else {
        out.push_str(&format!("    {ltext}\n"));
        return out;
    };
    let len = rtext.chars().count() as i64;
    let mut end = if pos.lineno == pos.end_lineno {
        match pos.end_offset {
            Some(e) if e != 0 => e,
            _ => offset,
        }
    } else {
        len + 1
    };
    let text_len = text.chars().count() as i64;
    if offset > text_len {
        offset = len + 1;
    }
    if end > text_len {
        end = len + 1;
    }
    if offset >= end || end < 0 {
        end = offset + 1;
    }
    let col = offset - 1 - spaces;
    let end_col = end - 1 - spaces;
    if col >= 0 {
        let lead: String = ltext
            .chars()
            .take(col as usize)
            .map(|c| if c.is_whitespace() { c } else { ' ' })
            .collect();
        let carets = "^".repeat((end_col - col).max(0) as usize);
        out.push_str(&crate::tbcolor::syntax_source(
            ltext,
            col as usize,
            end_col.max(0) as usize,
            &lead,
            &carets,
        ));
    } else {
        out.push_str(&format!("    {ltext}\n"));
    }
    out
}

/// Check `src` is what `eval` accepts — CPython's `eval_input`: one expression
/// list, then nothing but line breaks. Anything after the expression is the
/// error, at that token; empty input is an error at line 0.
pub fn check_eval_input(src: &str) -> Result<(), String> {
    crate::stack::with_frontend_stack(|| check_eval_input_here(src))
}

fn check_eval_input_here(src: &str) -> Result<(), String> {
    let lexed = lex(src)?;
    let mut p = Parser::new(lexed.toks, None, src);
    p.skip_newlines();
    if matches!(p.cur(), Tok::Eof) {
        return Err(with_text(
            at_pos("SyntaxError: invalid syntax", 0, 0, 0, 0),
            "",
        ));
    }
    let checked = p.parse_exprlist().and_then(|_| {
        p.skip_newlines();
        if matches!(p.cur(), Tok::Eof) {
            Ok(())
        } else {
            Err(p.err_here("invalid syntax"))
        }
    });
    let lineno = checked
        .as_ref()
        .err()
        .and_then(|e| split_syntax_error(e).1?.lineno);
    checked.map_err(|e| match lineno.and_then(|l| source_line(src, l, false)) {
        Some(text) => with_text(e, &text),
        None => e,
    })
}

/// Whether `src` fails to parse only because it stops early — what CPython
/// raises as `_IncompleteInputError` under `PyCF_ALLOW_INCOMPLETE_INPUT`
/// (`codeop` sets it to tell "more lines needed" from "invalid"). pegen raises
/// it when the parse fails with the tokenizer at the end of the source
/// (`_is_end_of_source`): out of tokens with a bracket still open, inside a
/// triple-quoted string, after a line continuation, or at the ENDMARKER. With
/// `PyCF_DONT_IMPLY_DEDENT` CPython's tokenizer adds no closing DEDENTs, so a
/// parse that fails on one of the DEDENTs pythonrs's lexer closes the input
/// with has failed where CPython's would meet the ENDMARKER (`try:\n  pass`,
/// `class A:\n  def f(self):`). A failure on the final NEWLINE is not one:
/// `x = 1 +` and `for x in y` are errors, not incomplete.
pub fn is_incomplete_input(src: &str) -> bool {
    let src = crate::rust_ffi::desugar(src);
    let lexed = match lex(&src) {
        Ok(lexed) => lexed,
        Err(e) => {
            let (head, _) = split_syntax_error(&e);
            return head.starts_with("SyntaxError: unterminated triple-quoted string literal")
                || head == "SyntaxError: unexpected EOF while parsing";
        }
    };
    // Inside an open bracket CPython's tokenizer reads no NEWLINE at all, so
    // the lexer's closing one is part of the end of the input there.
    let in_bracket = lexed.unclosed.is_some();
    let mut p = Parser::new(lexed.toks, lexed.deferred, &src);
    if p.parse_module().is_ok() {
        return in_bracket;
    }
    p.at_end_of_input(in_bracket)
}

/// How deep pegen's rules may nest: `MAXSTACK` in `Parser/parser.c` (6000 on
/// every 64-bit build that is neither a debug nor a sanitizer build).
///
/// pegen counts one level per rule function on the C stack (`p->level`), and a
/// rule entered with the count already at `MAXSTACK` raises `MemoryError:
/// Parser stack overflowed`. The parser here is not pegen, so it reproduces the
/// count rather than inheriting it: each parse function charges the levels its
/// counterpart rules occupy — `expression` 1, a left-recursive rule such as
/// `sum` 2 (the rule and its `_raw` body), `atom` 1 and the `_tmp` rule of the
/// `&(STRING|FSTRING_START|TSTRING_START)` lookahead another — and the
/// thresholds come out where pegen's do: `'-'*5968+'1'` parses and
/// `'-'*5969+'1'` does not, two levels per `lambda` and per `**` but one per
/// `not`, `-` and `else`.
///
/// What the count does not cover is a left-recursive CHAIN. pegen grows `a.b.c`,
/// `1+1+1` or `f()()` in a loop, so the parse is shallow however long the chain
/// is, and the tree it builds is as deep as the chain. Such a tree is the
/// compiler's problem: its walks check the native stack (see [`crate::stack`])
/// and raise `RecursionError: Stack overflow (used N kB) during compilation`,
/// the class CPython raises for `'a'+'.b'*100000`.
///
/// The count is exact where the deepest descent pegen makes is the parse that
/// succeeds. Where pegen first descends into a construct while trying an
/// alternative that later fails — the leading primary of a statement, tried as
/// an assignment target (`print(...)`, `[...]` at the start of a line), is the
/// common case and is modelled — the levels it reached in that attempt are
/// reproduced only as far as the attempt is modelled here.
const MAXSTACK: u32 = 6000;

/// The levels from an `expression` rule down to the `_tmp` rule of `atom`'s
/// `&(STRING|FSTRING_START|TSTRING_START)` lookahead, both counted:
/// `expression`, `disjunction`, `conjunction`, `inversion`, `comparison`, the
/// six two-level left-recursive rules `bitwise_or` … `term`, `factor`, `power`,
/// `await_primary`, `primary` and its `_raw`, `atom`, the lookahead.
const EXPRESSION_TO_LOOKAHEAD: u32 = 23;

/// The compiler's refusal of a jump out of an `except*` block.
const EXCEPT_STAR_JUMP: &str = "'break', 'continue' and 'return' cannot appear in an except* block";

/// What pegen raises when its rules nest past [`MAXSTACK`] or the native stack
/// runs low — `_Pypegen_stack_overflow`'s `MemoryError`, verified against
/// `python3 -c "exec('-'*100000+'1')"`.
const TOO_COMPLEX: &str =
    "MemoryError: Parser stack overflowed - Python source too complex to parse";

/// What an argument list has already seen, so a later argument CPython cannot
/// lower is refused while parsing instead of being silently reordered.
///
/// The AST keeps positionals and keywords in two separate lists, so the source
/// order is gone by the time anything else could check it: `f(a=1, 2)` simply
/// became `args=[2], keywords=[a=1]` and called `f` with `(2,) {'a': 1}` where
/// CPython refuses the program outright. All three messages and the precedence
/// between them were measured against CPython 3.14.7.
#[derive(Default)]
struct ArgOrder {
    /// A `name=value` argument has been seen.
    keyword: bool,
    /// A `**mapping` unpacking has been seen.
    kw_unpack: bool,
}

impl ArgOrder {
    /// A plain positional argument. Illegal once any keyword has appeared;
    /// `**` unpacking takes precedence in the wording when both apply.
    fn positional(&self) -> Result<(), String> {
        if self.kw_unpack {
            Err("SyntaxError: positional argument follows keyword argument unpacking".into())
        } else if self.keyword {
            Err("SyntaxError: positional argument follows keyword argument".into())
        } else {
            Ok(())
        }
    }

    /// `*iterable`. Legal after a plain keyword — `f(a=1, *b)` is valid Python —
    /// but never after `**`.
    fn star(&self) -> Result<(), String> {
        if self.kw_unpack {
            Err(
                "SyntaxError: iterable argument unpacking follows keyword argument unpacking"
                    .into(),
            )
        } else {
            Ok(())
        }
    }
}

struct Parser {
    toks: Vec<Token>,
    pos: usize,
    /// A tokenizer error held back so an earlier parse error wins. See
    /// [`crate::lexer::Lexed::deferred`].
    deferred: Option<String>,
    /// pegen's `p->level`: how many grammar rules enclose the one being read.
    /// See [`MAXSTACK`].
    level: u32,
    /// Tokens at which a statement's leading primary starts, each with the
    /// level of the `t_primary_raw` rule pegen reads it under. pegen tries a
    /// statement's start as an assignment target before it tries it as an
    /// expression, and the target rules descend into the primary's atom and
    /// trailers (`print(...)`, `[...]`, `a[...]`) — so that, shallower, descent
    /// is the one its level count records. A statement opening with `(` has
    /// two: its `'(' single_target ')'` alternative reaches the primary inside
    /// the parenthesis one level below where the parenthesis itself is read.
    /// See [`Parser::parse_primary`].
    lead: Vec<(usize, u32)>,
    /// The token of a `yield` whose `yield_expr` rule sits at the given level:
    /// a `yield` statement, or one on the right of `=`, an augmented `=` or an
    /// annotated assignment's `=`. Read as an atom here, it is a rule of its
    /// own there, close to the statement. Any other `yield` is in parentheses.
    yield_at: Option<(usize, u32)>,
    /// Whether the statements being read are in a function body, and how many
    /// loop bodies deep they are within it — what `return`, `break` and
    /// `continue` need. A `class` body starts both afresh.
    in_function: bool,
    loop_depth: u32,
    /// Inside an `except*` block: the loop depth it was entered at, so a `break` or
    /// `continue` is refused unless a loop opened since. `None` outside one, and
    /// in a `def` or `class` nested in one.
    except_star: Option<u32>,
    /// How many `def`/`class` bodies enclose the statements being read.
    nesting: u32,
    /// The first `'return' outside function` / `'break' outside loop` /
    /// `'continue' not properly in loop` met. CPython's compiler raises these
    /// only once the whole file has PARSED, so a syntax error anywhere in the
    /// file wins over them; it is reported when the parse succeeds.
    misplaced: Option<String>,
    /// Every parenthesized group read so far, keyed by the token index of its
    /// `(`: the index of its `)` and the (line, column) of the expression
    /// inside. CPython's AST has no node for a group, so the position it gives
    /// `(x)` is `x`'s — see [`Parser::node_start`].
    groups: std::collections::HashMap<usize, (usize, u32, u32)>,
    /// The source lines, for converting a token's character column to the
    /// UTF-8 byte column CPython's AST positions are in (see [`Loc`]).
    lines: Vec<String>,
    /// Inside `expression_without_invalid`: the expressions read are the
    /// items of an `invalid_expression` match being tried, under which pegen
    /// runs no `invalid_*` rule. See [`Parser::string_interrupted`].
    without_invalid: bool,
}

/// A (line, column) in the source.
type Pos = (u32, u32);

/// PEP 646: the annotation `*inner` — the one value the star unpacks to,
/// `(*inner,)[0]`.
fn sole_unpacked(inner: Expr) -> Expr {
    Expr::Subscript(
        Box::new(Expr::Tuple(vec![Expr::Starred(Box::new(inner))])),
        Box::new(Expr::Int(0)),
    )
}

impl Parser {
    fn new(toks: Vec<Token>, deferred: Option<String>, src: &str) -> Parser {
        Parser {
            toks,
            pos: 0,
            deferred,
            level: 0,
            lead: Vec::new(),
            yield_at: None,
            in_function: false,
            loop_depth: 0,
            except_star: None,
            nesting: 0,
            misplaced: None,
            groups: std::collections::HashMap::new(),
            lines: src.lines().map(str::to_string).collect(),
            without_invalid: false,
        }
    }

    /// Whether the parser stands on the run of tokens the lexer closes the
    /// input with — the DEDENTs and the EOF, and, inside a bracket left open
    /// (where CPython's tokenizer reads no NEWLINE), the NEWLINE before them.
    /// A parse that fails there failed where CPython's tokenizer reports the
    /// end of the source.
    fn at_end_of_input(&self, in_bracket: bool) -> bool {
        let mut end = self.toks.len();
        while end > 0
            && (matches!(self.toks[end - 1].tok, Tok::Dedent | Tok::Eof)
                || in_bracket && matches!(self.toks[end - 1].tok, Tok::Newline))
        {
            end -= 1;
        }
        self.pos >= end
    }

    // ── stack guard ───────────────────────────────────────────────────────
    /// Enter `n` nested rules, pegen's `p->level++` on entry to each, and
    /// answer the level to restore on the way out. Every caller pairs this
    /// with `self.level = saved` on the success path; the error path never
    /// restores because it unwinds the whole parse.
    fn rule(&mut self, n: u32) -> Result<u32, String> {
        let saved = self.level;
        self.level += n;
        self.reach(self.level)?;
        Ok(saved)
    }

    /// A rule entered at `level` and left again — a lookahead's `_tmp` rule, or
    /// an alternative pegen tries before the one that succeeds. pegen checks
    /// on every entry, so a level reached only in passing still counts; and
    /// beside the count it asks whether the native stack is running low
    /// (`_Py_ReachedRecursionLimitWithMargin(tstate, 1)`).
    fn reach(&self, level: u32) -> Result<(), String> {
        if level > MAXSTACK || crate::stack::parser_exhausted() {
            return Err(TOO_COMPLEX.to_string());
        }
        Ok(())
    }

    /// pegen tried an `expression` at `level` where none starts — in empty
    /// brackets, after a trailing comma, for a missing slice bound — and went
    /// down every rule of the precedence chain before failing at `atom`'s
    /// string lookahead: [`EXPRESSION_TO_LOOKAHEAD`] levels further.
    fn reach_absent_expression(&self, level: u32) -> Result<(), String> {
        self.reach(level + EXPRESSION_TO_LOOKAHEAD)
    }

    /// Run `f` as the child of a rule at `level`: what `f` charges, it charges
    /// from there. Restores the level `f` was entered with.
    fn under<T>(
        &mut self,
        level: u32,
        f: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<T, String> {
        let saved = self.level;
        self.level = level;
        let r = f(self)?;
        self.level = saved;
        Ok(r)
    }

    // ── cursor ────────────────────────────────────────────────────────────
    fn cur(&self) -> &Tok {
        &self.toks[self.pos].tok
    }
    fn line(&self) -> u32 {
        self.toks[self.pos].line
    }
    /// 0-based character column where the current token starts (for carets).
    fn col(&self) -> u32 {
        self.toks[self.pos].col
    }
    /// Where the just-consumed token ends — the end of the expression whose last
    /// token it is.
    fn prev_end(&self) -> Pos {
        let prev = &self.toks[self.pos.saturating_sub(1)];
        (prev.end_line, prev.end_col)
    }
    /// Wrap a caret-bearing expression that starts at `start` and ends with the
    /// last token read in its source span. `anchor` is the operator or bracket
    /// region: it renders `^` and the rest of the span `~` — CPython's `~^~` /
    /// `~~~^^^` traceback carets; without one the whole span renders `^`.
    fn spanned(&self, e: Expr, start: Pos, anchor: Option<(Pos, Pos)>) -> Expr {
        let (end_line, end) = self.prev_end();
        let ((anchor_line, anchor_start), (anchor_end_line, anchor_end)) =
            anchor.unwrap_or_default();
        Expr::Spanned(
            Box::new(e),
            Span {
                line: start.0,
                end_line,
                start: start.1,
                end,
                anchor_line,
                anchor_start,
                anchor_end_line,
                anchor_end,
                suppress: false,
            },
        )
    }
    /// The (line, column) CPython's AST gives the expression spanning tokens
    /// `[first, end)`: its first token's, unless the expression is one
    /// parenthesized group, whose position is the inner expression's.
    fn node_start(&self, first: usize, end: usize) -> (u32, u32) {
        match self.groups.get(&first) {
            Some(&(close, line, col)) if close + 1 == end => (line, col),
            _ => (self.toks[first].line, self.toks[first].col),
        }
    }

    /// The rest of a binary operation whose left operand `left` started at
    /// (`sl`, `sc`) and whose operator `op` is the current token: the operator,
    /// the right operand `parse_right` reads, and the caret span over both.
    ///
    /// The `^` anchor is CPython's `traceback._extract_caret_anchors_from_line_segment`
    /// for `ast.BinOp`: it starts at the operator and is one character wider than
    /// a one-character operator when the next character is not blank, `\` or
    /// `#` and lies before the right operand's AST position. That holds only
    /// when the right operand is a parenthesized group, whose position is inside
    /// the parentheses, so `1+("a")` anchors `+(`.
    fn binop_tail(
        &mut self,
        left: Expr,
        op: BinOp,
        (sl, sc): (u32, u32),
        parse_right: fn(&mut Self) -> Result<Expr, String>,
    ) -> Result<Expr, String> {
        let op_tok = self.toks[self.pos].clone();
        self.advance();
        let right_first = self.pos;
        let right = parse_right(self)?;
        let mut anchor_end = op_tok.end_col;
        let next = &self.toks[right_first];
        if op_tok.end_col - op_tok.col == 1
            && next.line == op_tok.line
            && next.col == op_tok.end_col
            && self.node_start(right_first, self.pos) > (op_tok.line, op_tok.end_col)
        {
            anchor_end += 1;
        }
        let e = Expr::BinOp(op, Box::new(left), Box::new(right));
        let anchor = ((op_tok.line, op_tok.col), (op_tok.line, anchor_end));
        Ok(self.spanned(e, (sl, sc), Some(anchor)))
    }

    fn advance(&mut self) -> Tok {
        let t = self.toks[self.pos].tok.clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }
    fn at_op(&self, s: &str) -> bool {
        matches!(self.cur(), Tok::Op(o) if o == s)
    }
    fn eat_op(&mut self, s: &str) -> bool {
        if self.at_op(s) {
            self.advance();
            true
        } else {
            false
        }
    }
    fn expect_op(&mut self, s: &str) -> Result<(), String> {
        if self.eat_op(s) {
            Ok(())
        } else {
            // A block header that runs into the end of its line lacks its `:`,
            // which CPython names; anything else found where punctuation was
            // due is its generic message. Either way the position is the token
            // found instead.
            Err(self.err_here(if s == ":" && self.at_newline() {
                "expected ':'"
            } else {
                "invalid syntax"
            }))
        }
    }
    fn at_kw(&self, kw: &str) -> bool {
        matches!(self.cur(), Tok::Name(n) if n == kw)
    }
    fn eat_kw(&mut self, kw: &str) -> bool {
        if self.at_kw(kw) {
            self.advance();
            true
        } else {
            false
        }
    }
    fn at_newline(&self) -> bool {
        matches!(self.cur(), Tok::Newline)
    }
    fn skip_newlines(&mut self) {
        while matches!(self.cur(), Tok::Newline) {
            self.advance();
        }
    }
    /// The current token is an identifier (not a reserved word): what
    /// [`Self::expect_name`] would accept.
    fn at_identifier(&self) -> bool {
        match self.cur() {
            Tok::Name(n) => !is_keyword(n),
            Tok::Ident(_) => true,
            _ => false,
        }
    }
    fn expect_name(&mut self) -> Result<String, String> {
        match self.cur().clone() {
            Tok::Name(n) if !is_keyword(&n) => {
                self.advance();
                Ok(n)
            }
            Tok::Ident(n) => {
                self.advance();
                Ok(n)
            }
            _ => Err(self.err_here("invalid syntax")),
        }
    }

    /// A syntax error spanning the current token.
    fn err_here(&self, msg: &str) -> String {
        if msg == "invalid syntax" {
            match self.cur() {
                Tok::Dedent => return self.unexpected_unindent(),
                Tok::Indent => return self.unexpected_indent(),
                _ => {}
            }
        }
        self.err_span(msg, self.pos, self.pos)
    }

    /// `IndentationError: unexpected indent` for the INDENT token at `pos`: a
    /// stray indent at a statement boundary, and pegen's generic failure on an
    /// INDENT (`@dec` followed by an indented line). CPython's position is the
    /// indentation's WIDTH (so one short of the first character's 1-based
    /// column) and an end of -1.
    fn unexpected_indent(&self) -> String {
        let first = &self.toks[(self.pos + 1).min(self.toks.len() - 1)];
        at_pos(
            "IndentationError: unexpected indent",
            first.line,
            first.col as i64,
            first.line,
            -1,
        )
    }

    /// pegen's generic failure on a DEDENT token is `IndentationError:
    /// unexpected unindent` rather than `invalid syntax` (`try:` whose body is
    /// only a decorator). A dedent before a statement is positioned at that
    /// statement's indentation width; one at the end of the input just past
    /// the end of the last line. The end offset is -1.
    fn unexpected_unindent(&self) -> String {
        let next = self.toks[self.pos..]
            .iter()
            .find(|t| !matches!(t.tok, Tok::Dedent));
        // A stream the tokenizer cut short at a bad dedent ends here: its
        // deferred error is what CPython raises.
        if let (Some(d), true) = (
            &self.deferred,
            next.map_or(true, |t| matches!(t.tok, Tok::Eof)),
        ) {
            return d.clone();
        }
        self.err_at_layout("IndentationError", "unexpected unindent")
    }

    /// An error at the current token, which may be one that has no text. A
    /// dedent before a statement is positioned at that statement's indentation
    /// width, and the end of the input just past the end of the last line; the
    /// end offset is then -1.
    fn err_at_layout(&self, class: &str, msg: &str) -> String {
        let next = self.toks[self.pos..]
            .iter()
            .find(|t| !matches!(t.tok, Tok::Dedent));
        let (line, offset) = match next {
            Some(t) if matches!(t.tok, Tok::Eof) => {
                let last = self.lines.last().map_or(0, |l| l.chars().count());
                (self.lines.len() as u32, last as i64 + 1)
            }
            Some(t) if matches!(self.cur(), Tok::Dedent) => (t.line, t.col as i64),
            _ => return self.err_span_as(class, msg, self.pos, self.pos),
        };
        at_pos(&format!("{class}: {msg}"), line, offset, line, -1)
    }

    /// A syntax error spanning tokens `from..=to`, in CPython's terms: the
    /// 1-based column of the first token's start and of the last one's end. A
    /// line break has no width in the source, so CPython underlines one column
    /// there.
    fn err_span(&self, msg: &str, from: usize, to: usize) -> String {
        self.err_span_as("SyntaxError", msg, from, to)
    }

    /// A statement read from token `start` to the last one consumed, carrying
    /// that extent for the compiler's errors about it.
    fn spanned_stmt(&self, kind: StmtKind, line: u32, start: usize) -> Stmt {
        let mut stmt = Stmt::new(kind, line);
        stmt.span = Some(self.token_span(start, self.last_real_token()));
        stmt
    }

    /// [`Parser::err_span`] for an error CPython's compiler or symbol table
    /// raises, which it positions in UTF-8 byte columns (see
    /// [`with_byte_columns`]).
    fn compiler_err_span(&self, msg: &str, from: usize, to: usize) -> String {
        let (line, offset, end_line, end_offset) = self.token_span(from, to);
        at_pos(
            &format!("SyntaxError: {msg}"),
            line,
            self.byte_col(line, offset - 1) as i64 + 1,
            end_line,
            self.byte_col(end_line, end_offset - 1) as i64 + 1,
        )
    }

    /// [`Parser::err_span`] for a subclass: `IndentationError`.
    fn err_span_as(&self, class: &str, msg: &str, from: usize, to: usize) -> String {
        let (line, offset, end_line, end_offset) = self.token_span(from, to);
        at_pos(
            &format!("{class}: {msg}"),
            line,
            offset as i64,
            end_line,
            end_offset as i64,
        )
    }

    /// The extent of tokens `from..=to` in `SyntaxError` terms: `(lineno,
    /// offset, end_lineno, end_offset)`, 1-based, end exclusive.
    fn token_span(&self, from: usize, to: usize) -> (u32, u32, u32, u32) {
        let a = &self.toks[from.min(self.toks.len() - 1)];
        let b = &self.toks[to.min(self.toks.len() - 1)];
        let end = match b.tok {
            Tok::Newline | Tok::Eof | Tok::Indent | Tok::Dedent => b.col + 1,
            _ => b.end_col,
        };
        (a.line, a.col + 1, b.end_line, end + 1)
    }

    /// Wrap `e`, read from token `start` up to the last token consumed, with that
    /// extent as its span.
    fn span_from(&self, e: Expr, start: usize) -> Expr {
        let first = &self.toks[start];
        self.spanned(e, (first.line, first.col), None)
    }

    /// A simple statement must end the logical line or be followed by `;`.
    /// Anything else after it — `a b`, `x = 1 2` — is where CPython's parser
    /// gives up, except that a bare `print` followed by an expression is the
    /// Python 2 statement it names.
    fn check_stmt_end(&self, stmt_start: usize) -> Result<(), String> {
        if matches!(self.cur(), Tok::Newline | Tok::Eof | Tok::Dedent) || self.at_op(";") {
            return Ok(());
        }
        let legacy = match &self.toks[stmt_start].tok {
            Tok::Name(n) if self.pos == stmt_start + 1 && (n == "print" || n == "exec") => {
                Some(n.clone())
            }
            _ => None,
        };
        if let (Some(n), true) = (legacy, self.starts_expression()) {
            let mut last = self.pos;
            while last + 1 < self.toks.len()
                && !matches!(self.toks[last + 1].tok, Tok::Newline | Tok::Eof)
            {
                last += 1;
            }
            return Err(self.err_span(
                &format!("Missing parentheses in call to '{n}'. Did you mean {n}(...)?"),
                stmt_start,
                last,
            ));
        }
        Err(self.err_here("invalid syntax"))
    }

    /// Two expressions side by side inside brackets — `f(a b)`, `[1 2]` — are
    /// CPython's `invalid_expression`: `invalid syntax. Perhaps you forgot a
    /// comma?` underlining both. Not when the first is a name directly before
    /// a string (a mistyped prefix) or the legacy `print`/`exec` statement.
    fn comma_hint(&mut self, a_start: usize) -> Result<(), String> {
        if !self.starts_expression() {
            return Ok(());
        }
        let a = self.toks[a_start].tok.clone();
        let single_name = self.pos == a_start + 1 && matches!(a, Tok::Name(_));
        if single_name && matches!(self.cur(), Tok::Str(..)) {
            return Ok(());
        }
        let legacy = match &a {
            Tok::Name(n) if single_name && (n == "print" || n == "exec") => Some(n.clone()),
            _ => None,
        };
        let b_start = self.pos;
        let b_end = match self.parse_expr() {
            Ok(_) => self.pos - 1,
            Err(_) => b_start,
        };
        let msg = match legacy {
            // `invalid_legacy_expression`: the Python 2 statement, named.
            Some(n) => format!("Missing parentheses in call to '{n}'. Did you mean {n}(...)?"),
            None => "invalid syntax. Perhaps you forgot a comma?".to_string(),
        };
        Err(self.err_span(&msg, a_start, b_end))
    }

    /// `[*a for a in b]`: a starred item cannot be a comprehension's element.
    fn starred_comprehension_item(
        &self,
        item: &Expr,
        from: usize,
        to: usize,
    ) -> Result<(), String> {
        match unspan(item) {
            Expr::Starred(_) => Err(self.err_span(
                "iterable unpacking cannot be used in comprehension",
                from,
                to,
            )),
            _ => Ok(()),
        }
    }

    /// Record a compile-time error over tokens `from..=to` (the first one wins),
    /// reported once the whole file has parsed, as CPython's compiler does.
    fn note_compile_error(&mut self, msg: &str, from: usize, to: usize) {
        if self.misplaced.is_none() {
            let e = self.compiler_err_span(msg, from, to);
            self.misplaced = Some(format!("{e}{SYNTAX_FIELD}nosrc=1"));
        }
    }

    /// The symbol table's `check_name` for a name bound by tokens `from..=to`.
    fn note_bound_name(&mut self, name: &str, from: usize, to: usize) {
        if name == "__debug__" {
            self.note_symtable_error("cannot assign to __debug__", from, to);
        }
    }

    /// Record an error CPython's symbol table raises over tokens `from..=to`
    /// (`args == (msg,)`), the first one winning.
    fn note_symtable_error(&mut self, msg: &str, from: usize, to: usize) {
        if self.misplaced.is_none() {
            let span = self.token_span(from, to);
            self.misplaced = Some(crate::symtable::symtable_error(
                &format!("SyntaxError: {msg}"),
                span,
            ));
        }
    }

    /// The last token of the statement just read that is not layout.
    fn last_real_token(&self) -> usize {
        (0..self.pos)
            .rev()
            .find(|&i| !matches!(self.toks[i].tok, Tok::Newline | Tok::Indent | Tok::Dedent))
            .unwrap_or(0)
    }

    /// The starred-target rules CPython's compiler enforces on an assignment
    /// target spanning tokens `a..=b`: at most one `*` per tuple or list, and a
    /// `*` only inside one. `top` is whether `e` is the whole target.
    fn note_star_targets(&mut self, e: &Expr, a: usize, b: usize, top: bool) {
        if matches!(self.groups.get(&a), Some(&(close, _, _)) if close == b) {
            return self.note_star_targets(e, a + 1, b - 1, top);
        }
        match unspan(e) {
            Expr::Starred(inner) => {
                if top {
                    self.note_compile_error(
                        "starred assignment target must be in a list or tuple",
                        a,
                        b,
                    );
                } else {
                    self.note_star_targets(inner, a + 1, b, true);
                }
            }
            Expr::Tuple(items) | Expr::List(items) => {
                let (ia, ib) = self.strip_brackets(a, b);
                let parts = self.split_commas(ia, ib);
                let stars = items
                    .iter()
                    .filter(|i| matches!(unspan(i), Expr::Starred(_)))
                    .count();
                if stars > 1 {
                    self.note_compile_error("multiple starred expressions in assignment", a, b);
                }
                for (item, (x, y)) in items.iter().zip(parts) {
                    self.note_star_targets(item, x, y, false);
                }
            }
            _ => {}
        }
    }

    /// CPython's `invalid_assignment` / `invalid_named_expression`: the first
    /// target, left to right, that is not a name, attribute, subscript or a
    /// list/tuple/star of those. A lone `target = value` whose target is an
    /// ordinary expression is the likely typo for `==`, and says so.
    fn check_assign_targets(
        &self,
        targets: &[Expr],
        spans: &[(usize, usize)],
    ) -> Result<(), String> {
        let single = targets.len() == 1;
        // `*a, 1 = x`: the LAST item of a bare tuple target is itself read as
        // `1 = x`, which is the `==` typo CPython's parser meets first.
        if let (true, Some(Expr::Tuple(items))) = (single, targets.first().map(unspan)) {
            let (a, b) = spans[0];
            let bare = !matches!(&self.toks[a].tok, Tok::Op(o) if o == "(");
            if let (true, Some(last), Some(&(la, lb))) =
                (bare, items.last(), self.split_commas(a, b).last())
            {
                let last = unspan(last);
                let plain = !matches!(
                    last,
                    Expr::Name(_)
                        | Expr::Attribute(..)
                        | Expr::Subscript(..)
                        | Expr::Starred(_)
                        | Expr::Tuple(_)
                        | Expr::List(_)
                        | Expr::GenExp(..)
                        | Expr::True
                        | Expr::False
                        | Expr::None
                        | Expr::BoolOp(..)
                        | Expr::UnaryOp(UnOp::Not, _)
                        | Expr::Compare(..)
                        | Expr::IfExp { .. }
                        | Expr::Lambda { .. }
                        | Expr::NamedExpr(..)
                );
                if plain {
                    return Err(self.err_span(
                        &format!(
                            "cannot assign to {} here. Maybe you meant '==' instead of '='?",
                            expr_name(last)
                        ),
                        la,
                        lb,
                    ));
                }
            }
        }
        for (t, &(a, b)) in targets.iter().zip(spans) {
            let Some((what, (ia, ib))) = self.invalid_target(t, a, b) else {
                continue;
            };
            let e = unspan(t);
            let comparable = !matches!(
                e,
                Expr::Tuple(_)
                    | Expr::List(_)
                    | Expr::GenExp(..)
                    | Expr::True
                    | Expr::False
                    | Expr::None
                    | Expr::BoolOp(..)
                    | Expr::UnaryOp(UnOp::Not, _)
                    | Expr::Compare(..)
                    | Expr::IfExp { .. }
                    | Expr::Lambda { .. }
                    | Expr::NamedExpr(..)
            );
            // `a = yield_expr '='`; a parenthesized one is a `genexp | group`.
            if matches!(e, Expr::Yield(_) | Expr::YieldFrom(_)) && !self.groups.contains_key(&a) {
                return Err(self.err_span("assignment to yield expression not possible", a, b));
            }
            let msg = if single && comparable {
                format!("cannot assign to {what} here. Maybe you meant '==' instead of '='?")
            } else {
                format!("cannot assign to {what}")
            };
            return Err(self.err_span(&msg, ia, ib));
        }
        Ok(())
    }

    /// The part of `e` — spanning tokens `a..=b` — that cannot be assigned to
    /// or deleted, with CPython's name for it (`_PyPegen_get_invalid_target`).
    fn invalid_target(
        &self,
        e: &Expr,
        a: usize,
        b: usize,
    ) -> Option<(&'static str, (usize, usize))> {
        self.invalid_target_of(e, a, b, false)
    }

    /// [`Parser::invalid_target`], or with `for_targets` its `FOR_TARGETS`
    /// case: a `for` clause read as expressions turns `a in b` into a
    /// comparison, so an `in` comparison stands for its left side and any other
    /// comparison is not reported.
    fn invalid_target_of(
        &self,
        e: &Expr,
        a: usize,
        b: usize,
        for_targets: bool,
    ) -> Option<(&'static str, (usize, usize))> {
        // A parenthesized group has no node, so the part named is inside it:
        // `for (1) in x` points at the `1`.
        if matches!(self.groups.get(&a), Some(&(close, _, _)) if close == b) {
            return self.invalid_target_of(e, a + 1, b - 1, for_targets);
        }
        match unspan(e) {
            Expr::Name(_) | Expr::Attribute(..) | Expr::Subscript(..) => None,
            Expr::Starred(inner) => self.invalid_target_of(inner, a + 1, b, for_targets),
            Expr::Tuple(items) | Expr::List(items) => {
                let (ia, ib) = self.strip_brackets(a, b);
                let parts = self.split_commas(ia, ib);
                items
                    .iter()
                    .zip(parts)
                    .find_map(|(item, (x, y))| self.invalid_target_of(item, x, y, for_targets))
            }
            Expr::Compare(left, ops) if for_targets => match ops.first() {
                Some((CmpOp::In, _)) => {
                    let in_tok = self.top_level_in(a, b)?;
                    self.invalid_target_of(left, a, in_tok - 1, for_targets)
                }
                _ => None,
            },
            other => Some((expr_name(other), (a, b))),
        }
    }

    /// Position `err`, an argument-order error raised at a `*iterable` whose
    /// `*` was just consumed, as CPython's `invalid_arguments` does: from the
    /// `,` before it (`RAISE_SYNTAX_ERROR_STARTING_FROM`) to the end of the
    /// furthest token the tokenizer read, which is the one after the run of
    /// `*` arguments that follows — past one more `,` when there is one. That
    /// end is the tokenizer's cursor (`CURRENT_POS`), which pegen reports
    /// without the 1-based adjustment it gives a column, so it is one short of
    /// the token's own end offset.
    fn star_error_span(&mut self, err: String) -> String {
        let star = self.pos - 1;
        let msg = err
            .strip_prefix("SyntaxError: ")
            .unwrap_or(&err)
            .to_string();
        let run_end = self.reparse(star, |p| loop {
            p.expect_op("*")?;
            p.parse_expr()?;
            if !(p.at_op(",") && matches!(&p.toks[p.pos + 1].tok, Tok::Op(o) if o == "*")) {
                return Ok(Expr::None);
            }
            p.advance();
        });
        let Some((_, last)) = run_end else {
            return err;
        };
        let mut furthest = last + 1;
        if matches!(&self.toks[furthest].tok, Tok::Op(o) if o == ",") {
            furthest += 1;
        }
        let (line, offset, end_line, end_offset) = self.token_span(star - 1, furthest);
        at_pos(
            &format!("SyntaxError: {msg}"),
            line,
            offset as i64,
            end_line,
            end_offset as i64 - 1,
        )
    }

    /// What stands between a `for` clause's targets, read from token `start`,
    /// and its `in`, checked the way CPython's grammar falls back when the
    /// clause does not parse: in a comprehension first `invalid_for_if_clause`
    /// (`bitwise_or` items not followed by `in`), then `invalid_for_target`,
    /// then the generic error at the current token. Leaves the cursor on `in`.
    fn check_for_target(
        &mut self,
        target: &Expr,
        start: usize,
        comprehension: bool,
    ) -> Result<(), String> {
        let invalid = self.invalid_target(target, start, self.pos - 1);
        if self.at_kw("in") && invalid.is_none() {
            self.note_star_targets(target, start, self.pos - 1, true);
            return Ok(());
        }
        if comprehension {
            let items = self.reparse(start, |p| {
                p.parse_bitor()?;
                while p.eat_op(",") && p.starts_expression() {
                    p.parse_bitor()?;
                }
                Ok(Expr::None)
            });
            if let Some((_, end)) = items {
                if !matches!(&self.toks[end + 1].tok, Tok::Name(n) if n == "in") {
                    let msg = "'in' expected after for-loop variables";
                    return Err(self.err_span(msg, end + 1, end + 1));
                }
            }
        }
        if let Some(e) = self.invalid_for_target(start) {
            return Err(e);
        }
        Err(match invalid {
            Some((what, (a, b))) => self.err_span(&format!("cannot assign to {what}"), a, b),
            None => self.err_here("invalid syntax"),
        })
    }

    /// CPython's `invalid_for_target`, for a `for` statement or a comprehension's
    /// `for` clause whose targets start at token `start` and did not parse as
    /// targets followed by `in`. The clause is re-read as `star_expressions`;
    /// a trailing `in` makes that a comparison whose left side is the target
    /// (`_PyPegen_get_invalid_target`'s `FOR_TARGETS` case). The error names the
    /// first part that cannot be assigned to, or is `None` when every part can.
    fn invalid_for_target(&mut self, start: usize) -> Option<String> {
        let (target, end) = self.reparse(start, |p| p.parse_exprlist())?;
        let (what, (a, b)) = self.invalid_target_of(&target, start, end, true)?;
        Some(self.err_span(&format!("cannot assign to {what}"), a, b))
    }

    /// Parse with `parse` from token `start` without moving the cursor or
    /// keeping any state the attempt changed: the expression and the index of
    /// its last token, or `None` when it does not parse.
    fn reparse(
        &mut self,
        start: usize,
        parse: impl FnOnce(&mut Self) -> Result<Expr, String>,
    ) -> Option<(Expr, usize)> {
        let saved = (self.pos, self.level, self.misplaced.clone());
        self.pos = start;
        let parsed = parse(self).ok().map(|e| (e, self.pos - 1));
        (self.pos, self.level, self.misplaced) = saved;
        parsed
    }

    /// The first `in` keyword in tokens `a..=b` outside brackets.
    fn top_level_in(&self, a: usize, b: usize) -> Option<usize> {
        let mut depth = 0i32;
        (a..=b).find(|&i| {
            match &self.toks[i].tok {
                Tok::Op(o) if matches!(o.as_str(), "(" | "[" | "{") => depth += 1,
                Tok::Op(o) if matches!(o.as_str(), ")" | "]" | "}") => depth -= 1,
                Tok::Name(n) => return depth == 0 && n == "in",
                _ => {}
            }
            false
        })
    }

    /// A `with` item's `as` target that cannot be assigned to — CPython's
    /// `invalid_with_item`, which applies when the target is followed by `,`,
    /// `)` or `:` — positioned on the part that cannot be.
    fn check_with_target(&mut self, target: &Expr, start: usize) -> Result<(), String> {
        if !(self.at_op(",") || self.at_op(")") || self.at_op(":")) {
            return Ok(());
        }
        match self.invalid_target(target, start, self.pos - 1) {
            Some((what, (a, b))) => Err(self.err_span(&format!("cannot assign to {what}"), a, b)),
            None => {
                self.note_star_targets(target, start, self.pos - 1, true);
                Ok(())
            }
        }
    }

    /// Tokens `a..=b` without one enclosing pair of brackets, if they have one.
    fn strip_brackets(&self, a: usize, b: usize) -> (usize, usize) {
        let open = matches!(&self.toks[a].tok, Tok::Op(o) if o == "(" || o == "[");
        let close = matches!(&self.toks[b].tok, Tok::Op(o) if o == ")" || o == "]");
        if open && close && b > a + 1 && self.split_commas(a, b).len() == 1 {
            (a + 1, b - 1)
        } else {
            (a, b)
        }
    }

    /// The comma-separated items of tokens `a..=b`, at bracket depth 0, as
    /// token ranges. A trailing comma adds no item.
    fn split_commas(&self, a: usize, b: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut depth = 0i32;
        let mut start = a;
        for (i, token) in self.toks.iter().enumerate().take(b + 1).skip(a) {
            match &token.tok {
                Tok::Op(o) if matches!(o.as_str(), "(" | "[" | "{") => depth += 1,
                Tok::Op(o) if matches!(o.as_str(), ")" | "]" | "}") => depth -= 1,
                Tok::Op(o) if o == "," && depth == 0 => {
                    if i > start {
                        out.push((start, i - 1));
                    }
                    start = i + 1;
                }
                _ => {}
            }
        }
        if start <= b {
            out.push((start, b));
        }
        out
    }

    /// Whether the current token can begin an expression.
    fn starts_expression(&self) -> bool {
        match self.cur() {
            Tok::Name(n) => {
                !is_keyword(n)
                    || matches!(
                        n.as_str(),
                        "None" | "True" | "False" | "not" | "lambda" | "await"
                    )
            }
            Tok::Op(o) => matches!(o.as_str(), "(" | "[" | "{" | "-" | "+" | "~" | "..."),
            Tok::Newline | Tok::Indent | Tok::Dedent | Tok::Eof => false,
            _ => true,
        }
    }

    // ── module / suites ───────────────────────────────────────────────────
    /// `file`: `file` → `statements` → `statement+`'s `_loop1`, three levels,
    /// under which each `statement` is read.
    fn parse_module(&mut self) -> Result<Vec<Stmt>, String> {
        self.rule(3)?;
        let mut stmts = Vec::new();
        self.skip_newlines();
        while !matches!(self.cur(), Tok::Eof) {
            self.parse_statement(&mut stmts)?;
            self.skip_newlines();
        }
        // Everything the tokenizer did produce parsed: the bad dedent that cut
        // it short IS the error, so report it now.
        match self.deferred.take().or_else(|| self.misplaced.take()) {
            Some(e) => Err(e),
            None => Ok(stmts),
        }
    }

    /// Record a control statement outside what it controls, spanning the
    /// statement from `start` to the last token read. See
    /// [`Parser::misplaced`]. Its text is left for the traceback to read from
    /// the file, as CPython's compiler leaves it.
    fn note_misplaced(&mut self, msg: &str, start: usize) {
        if self.misplaced.is_none() {
            let e = self.compiler_err_span(msg, start, self.pos.saturating_sub(1));
            self.misplaced = Some(format!("{e}{SYNTAX_FIELD}nosrc=1"));
        }
    }

    /// Read a loop body: `break` and `continue` are legal in it.
    fn parse_loop_body(&mut self, desc: &str, line: u32) -> Result<Vec<Stmt>, String> {
        self.loop_depth += 1;
        let body = self.parse_suite(desc, line);
        self.loop_depth -= 1;
        body
    }

    /// Read a `def` or `class` body, which starts a new function context (or,
    /// for a class, none) with no enclosing loop.
    fn parse_scope_body(
        &mut self,
        desc: &str,
        line: u32,
        function: bool,
    ) -> Result<Vec<Stmt>, String> {
        let saved = (self.in_function, self.loop_depth, self.except_star.take());
        self.in_function = function;
        self.loop_depth = 0;
        self.nesting += 1;
        let body = self.parse_suite(desc, line);
        self.nesting -= 1;
        (self.in_function, self.loop_depth, self.except_star) = saved;
        body
    }

    /// A suite after a `:` — either a one-line simple statement or an indented
    /// block — read under the compound statement's rule (the current level),
    /// whose `block` is one level further.
    /// `desc` names the construct for the missing-block error (CPython's
    /// `expected an indented block after <desc> on line <kw_line>`), e.g. `'if'
    /// statement`, `function definition`, `class definition`. `kw_line` is the
    /// line of the compound-statement keyword, not the (later) blank/dedent line.
    fn parse_suite(&mut self, desc: &str, kw_line: u32) -> Result<Vec<Stmt>, String> {
        // `def`, `try`, `else` and `finally` take their `:` as a FORCED token
        // (`&&':'` in CPython's grammar): whatever stands in its place is
        // reported as the missing colon.
        let forced = matches!(
            desc,
            "function definition" | "'try' statement" | "'else' statement" | "'finally' statement"
        );
        if forced && !self.at_op(":") {
            return Err(self.err_here("expected ':'"));
        }
        self.expect_op(":")?;
        if self.at_newline() {
            self.skip_newlines();
            if !matches!(self.cur(), Tok::Indent) {
                return Err(self.missing_block(desc, kw_line));
            }
            self.advance(); // Indent
                            // `block` → `statements` → `_loop1`, each statement under them.
            let statements = self.level + 3;
            let mut body = Vec::new();
            while !matches!(self.cur(), Tok::Dedent | Tok::Eof) {
                self.under(statements, |p| p.parse_statement(&mut body))?;
                self.skip_newlines();
            }
            if matches!(self.cur(), Tok::Dedent) {
                self.advance();
            }
            Ok(body)
        } else {
            // Simple statement(s) on the same line: `block`'s `simple_stmts`
            // alternative.
            let mut body = Vec::new();
            let block = self.level + 1;
            self.under(block, |p| p.parse_simple_line(&mut body))?;
            Ok(body)
        }
    }

    /// The block a `:` at the end of a line calls for is not there.
    fn missing_block(&self, desc: &str, kw_line: u32) -> String {
        self.err_at_layout(
            "IndentationError",
            &format!("expected an indented block after {desc} on line {kw_line}"),
        )
    }

    /// `statement`: one level, over a compound statement or a line of simple
    /// ones.
    fn parse_statement(&mut self, out: &mut Vec<Stmt>) -> Result<(), String> {
        let saved = self.rule(1)?;
        self.parse_statement_kind(out)?;
        self.level = saved;
        Ok(())
    }

    /// Dispatch one statement (simple or compound) into `out`.
    fn parse_statement_kind(&mut self, out: &mut Vec<Stmt>) -> Result<(), String> {
        let line = self.line();
        // A block consumes its own `Indent` in `parse_suite`, so an `Indent` at a
        // statement boundary is always stray — CPython's `IndentationError:
        // unexpected indent` (the line lives in the traceback's `File` header).
        if matches!(self.cur(), Tok::Indent) {
            return Err(self.unexpected_indent());
        }
        if let Tok::Name(n) = self.cur().clone() {
            match n.as_str() {
                "if" => return self.parse_if(out, line),
                "while" => return self.parse_while(out, line),
                "for" => return self.parse_for(out, line, false),
                "def" => return self.parse_funcdef(out, line, Vec::new(), false),
                "class" => return self.parse_classdef(out, line, Vec::new()),
                "try" => return self.parse_try(out, line),
                "with" => return self.parse_with(out, line, false),
                "async" => return self.parse_async(out, line),
                // `match` is a soft keyword: only a match statement when the
                // logical line ends in a `:` NEWLINE INDENT `case` shape.
                "match" if self.looks_like_match() => return self.parse_match(out, line),
                _ => {}
            }
        }
        if self.at_op("@") {
            return self.parse_decorated(out, line);
        }
        // `case NAME … :` at statement start (outside a `match`) is the classic
        // Python 3.10+ mistake; CPython reports `invalid syntax. Did you mean
        // 'class'?`. `case` immediately followed by a bare name is never a valid
        // expression (two adjacent names), and the trailing `:` is the block-header
        // shape CPython keys the `class` suggestion on — so this is unambiguous. A
        // real `case = …` / `case.attr` / `case(…)` (non-name next) is untouched.
        if self.looks_like_stray_case() {
            return Err("SyntaxError: invalid syntax. Did you mean 'class'?".to_string());
        }
        self.parse_simple_line(out)
    }

    /// `case NAME:` at statement start — the misused `case` soft keyword (a bare
    /// capture pattern with the block-header `:`). Kept narrow (a single name then
    /// `:`) so only the unambiguous misuse trips it, matching CPython's `class`
    /// suggestion for `case _:` / `case x:`.
    fn looks_like_stray_case(&self) -> bool {
        matches!(self.cur(), Tok::Name(n) if n == "case")
            && matches!(
                self.toks.get(self.pos + 1).map(|t| &t.tok),
                Some(Tok::Name(_))
            )
            && matches!(
                self.toks.get(self.pos + 2).map(|t| &t.tok),
                Some(Tok::Op(o)) if o == ":"
            )
    }

    /// `simple_stmts`: a logical line of one or more `;`-separated simple
    /// statements. The first `simple_stmt` is one level under it; a statement
    /// after a `;` is read by the `';'.simple_stmt+` alternative, under its
    /// gather and loop, two further.
    fn parse_simple_line(&mut self, out: &mut Vec<Stmt>) -> Result<(), String> {
        let saved = self.rule(1)?;
        let simple_stmts = self.level;
        let mut first = true;
        loop {
            let stmt_start = self.pos;
            let level = if first {
                simple_stmts
            } else {
                simple_stmts + 2
            };
            first = false;
            self.under(level, |p| p.parse_simple_stmt(out))?;
            self.check_stmt_end(stmt_start)?;
            if self.eat_op(";") {
                if self.at_newline() || matches!(self.cur(), Tok::Eof) {
                    break;
                }
                continue;
            }
            break;
        }
        if self.at_newline() {
            self.advance();
        }
        self.level = saved;
        Ok(())
    }

    /// `simple_stmt`: one level. Each statement's own rule (`return_stmt`,
    /// `assert_stmt`, `assignment`, …) is one further, and reads its
    /// expressions under it.
    fn parse_simple_stmt(&mut self, out: &mut Vec<Stmt>) -> Result<(), String> {
        let saved = self.rule(1)?;
        self.parse_simple_stmt_kind(out)?;
        self.level = saved;
        Ok(())
    }

    fn parse_simple_stmt_kind(&mut self, out: &mut Vec<Stmt>) -> Result<(), String> {
        let line = self.line();
        let stmt = self.level + 1;
        if let Tok::Name(n) = self.cur().clone() {
            match n.as_str() {
                "pass" => {
                    self.advance();
                    out.push(Stmt::new(StmtKind::Pass, line));
                    return Ok(());
                }
                "break" => {
                    let start = self.pos;
                    self.advance();
                    if self.except_star == Some(self.loop_depth) {
                        self.note_compile_error(EXCEPT_STAR_JUMP, start, start);
                    } else if self.loop_depth == 0 {
                        self.note_misplaced("'break' outside loop", start);
                    }
                    out.push(self.spanned_stmt(StmtKind::Break, line, start));
                    return Ok(());
                }
                "continue" => {
                    let start = self.pos;
                    self.advance();
                    if self.except_star == Some(self.loop_depth) {
                        self.note_compile_error(EXCEPT_STAR_JUMP, start, start);
                    } else if self.loop_depth == 0 {
                        self.note_misplaced("'continue' not properly in loop", start);
                    }
                    out.push(self.spanned_stmt(StmtKind::Continue, line, start));
                    return Ok(());
                }
                "return" => {
                    let start = self.pos;
                    self.advance();
                    let v =
                        if self.at_newline() || self.at_op(";") || matches!(self.cur(), Tok::Eof) {
                            // `[star_expressions]` tried one anyway.
                            self.reach_absent_expression(stmt + 3)?;
                            None
                        } else {
                            Some(self.under(stmt, Self::parse_exprlist)?)
                        };
                    if self.except_star.is_some() {
                        self.note_compile_error(EXCEPT_STAR_JUMP, start, self.pos - 1);
                    } else if !self.in_function {
                        self.note_misplaced("'return' outside function", start);
                    }
                    out.push(self.spanned_stmt(StmtKind::Return(v), line, start));
                    return Ok(());
                }
                "raise" => return self.parse_raise(out, line),
                "del" => {
                    self.advance();
                    let start = self.pos;
                    // `del_targets` → its gather → `del_target` → `t_primary`
                    // and its `_raw`: each target is a primary read as a
                    // target, the first at `del_stmt` + 5 and the rest under
                    // the gather's loop.
                    let targets = match self.parse_target_list(stmt + 5) {
                        Ok(t) => t,
                        // `invalid_del_stmt`: read as expressions, a `*` item is
                        // what cannot be deleted.
                        Err(e) => {
                            let items = self.reparse(start, |p| p.parse_exprlist());
                            if let Some((Expr::Tuple(es), end)) = &items {
                                let parts = self.split_commas(start, *end);
                                if let Some((_, (a, b))) = es
                                    .iter()
                                    .zip(parts)
                                    .find(|(x, _)| matches!(unspan(x), Expr::Starred(_)))
                                {
                                    return Err(self.err_span("cannot delete starred", a, b));
                                }
                            }
                            if let Some((Expr::Starred(_), end)) = items {
                                return Err(self.err_span("cannot delete starred", start, end));
                            }
                            return Err(e);
                        }
                    };
                    let items = self.split_commas(start, self.pos - 1);
                    for (t, (a, b)) in targets.iter().zip(items) {
                        if let Some((what, (a, b))) = self.invalid_target(t, a, b) {
                            return Err(self.err_span(&format!("cannot delete {what}"), a, b));
                        }
                    }
                    out.push(Stmt::new(StmtKind::Delete(targets), line));
                    return Ok(());
                }
                "assert" => {
                    self.advance();
                    let start = self.pos;
                    let test = self.under(stmt, Self::parse_assert_operand)?;
                    let test = if test.span().is_some() {
                        test
                    } else {
                        self.span_from(test, start)
                    };
                    let msg = if self.eat_op(",") {
                        Some(self.under(stmt, Self::parse_assert_operand)?)
                    } else {
                        None
                    };
                    out.push(Stmt::new(StmtKind::Assert { test, msg }, line));
                    return Ok(());
                }
                "global" => {
                    let start = self.pos;
                    self.advance();
                    let names = self.parse_name_list()?;
                    let mut stmt = Stmt::new(StmtKind::Global(names), line);
                    stmt.span = Some(self.token_span(start, self.pos - 1));
                    out.push(stmt);
                    return Ok(());
                }
                "nonlocal" => {
                    let start = self.pos;
                    self.advance();
                    let names = self.parse_name_list()?;
                    if self.nesting == 0 && self.misplaced.is_none() {
                        self.note_misplaced(
                            "nonlocal declaration not allowed at module level",
                            start,
                        );
                        // A symbol-table error: see `SyntaxPos::bare_args`.
                        if let Some(e) = &mut self.misplaced {
                            e.push_str(&format!("{SYNTAX_FIELD}bare=1"));
                        }
                    }
                    let mut stmt = Stmt::new(StmtKind::Nonlocal(names), line);
                    stmt.span = Some(self.token_span(start, self.pos - 1));
                    out.push(stmt);
                    return Ok(());
                }
                "import" => return self.parse_import(out, line),
                "from" => return self.parse_from_import(out, line),
                // `type` is a soft keyword: a type alias statement only when a
                // name and then `=` or a `[` type-parameter list follow it.
                "type" if self.looks_like_type_alias() => return self.parse_type_alias(out, line),
                // `type NAME` and then neither: no other rule reads two names.
                "type" if self.name_follows() => {
                    return Err(self.err_span("invalid syntax", self.pos + 2, self.pos + 2))
                }
                _ => {}
            }
        }
        self.parse_expr_stmt(out, line)
    }

    /// `type NAME =` / `type NAME[`: the PEP 695 `type_alias` rule's start.
    fn looks_like_type_alias(&self) -> bool {
        let after = self.toks.get(self.pos + 2).map(|t| &t.tok);
        self.name_follows() && matches!(after, Some(Tok::Op(o)) if o == "=" || o == "[")
    }

    /// Whether the token after the current one is a name.
    fn name_follows(&self) -> bool {
        match self.toks.get(self.pos + 1).map(|t| &t.tok) {
            Some(Tok::Name(n)) => !is_keyword(n),
            Some(Tok::Ident(_)) => true,
            _ => false,
        }
    }

    /// `type NAME [type_params] = expression` (PEP 695).
    fn parse_type_alias(&mut self, out: &mut Vec<Stmt>, line: u32) -> Result<(), String> {
        self.advance(); // type
        let name = self.expect_name()?;
        self.note_bound_name(&name, self.pos - 1, self.pos - 1);
        let params = self.parse_type_params()?;
        self.expect_op("=")?;
        // `simple_stmt` → `type_alias` → `expression`.
        let value = self.under(self.level + 1, Self::parse_expr)?;
        out.push(Stmt::new(
            StmtKind::TypeAlias {
                name,
                params,
                value,
            },
            line,
        ));
        Ok(())
    }

    fn parse_name_list(&mut self) -> Result<Vec<String>, String> {
        let mut names = vec![self.expect_name()?];
        while self.eat_op(",") {
            names.push(self.expect_name()?);
        }
        Ok(names)
    }

    /// A `del` statement's targets, each a primary whose `t_primary_raw` is at
    /// `raw` for the first and one level further for the rest.
    fn parse_target_list(&mut self, raw: u32) -> Result<Vec<Expr>, String> {
        self.lead = vec![(self.pos, raw)];
        let mut ts = vec![self.parse_expr()?];
        while self.eat_op(",") {
            if self.at_newline() || matches!(self.cur(), Tok::Eof) {
                break;
            }
            self.lead = vec![(self.pos, raw + 1)];
            ts.push(self.parse_expr()?);
        }
        Ok(ts)
    }

    /// An expression statement or an assignment, read under `simple_stmt`
    /// (`SS`, the current level).
    ///
    /// pegen tries `assignment` first, and its `single_subscript_attribute_target`
    /// alternative reads the statement's leading primary as a `t_primary`,
    /// whose `_raw` is at SS+5, before `star_expressions` (SS+1) reads the
    /// statement as an expression. The right-hand sides of `=` are read under
    /// the `(yield_expr | star_expressions)` group (`star_expressions` at
    /// SS+3), each first tried as a further `star_targets` whose `t_primary_raw`
    /// is at SS+8; an augmented assignment's right-hand side under the same
    /// group, with no target attempt; an annotation as an `expression` under
    /// `assignment` and its value under `annotated_rhs` (`star_expressions` at
    /// SS+4).
    fn parse_expr_stmt(&mut self, out: &mut Vec<Stmt>, line: u32) -> Result<(), String> {
        let simple_stmt = self.level;
        let first_start = self.pos;
        if self.at_kw("yield") {
            // `yield_stmt` → `yield_expr`.
            self.yield_at = Some((self.pos, simple_stmt + 2));
        }
        self.lead = vec![(self.pos, simple_stmt + 5)];
        if self.at_op("(") {
            self.lead.push((self.pos + 1, simple_stmt + 6));
        }
        let first = self.parse_exprlist()?;
        // An assignment expression is not a statement unless parenthesized:
        // `a := 1` stops at the `:=`.
        if matches!(first.unspanned(), Expr::NamedExpr(..))
            && matches!(self.toks[first_start].tok, Tok::Name(_))
        {
            return Err(self.err_span("invalid syntax", first_start + 1, first_start + 1));
        }
        if self.at_op(":=") && !matches!(first, Expr::Tuple(_)) {
            return Err(if self.is_bare_name(&first, first_start) {
                self.err_here("invalid syntax")
            } else {
                self.invalid_named_expression(&first, first_start)
            });
        }
        // Annotated assignment: target: ann [= value]
        if self.at_op(":") {
            self.advance();
            let annotation = self.under(simple_stmt + 1, Self::parse_expr)?;
            let value = if self.eat_op("=") {
                if self.at_kw("yield") {
                    self.yield_at = Some((self.pos, simple_stmt + 4));
                }
                Some(self.under(simple_stmt + 3, Self::parse_exprlist)?)
            } else {
                None
            };
            out.push(Stmt::new(
                StmtKind::AnnAssign {
                    target: first,
                    annotation,
                    value,
                },
                line,
            ));
            return Ok(());
        }
        let first_end = self.pos.saturating_sub(1);
        // Augmented assignment.
        if let Tok::Op(o) = self.cur().clone() {
            if let Some(op) = augassign_op(&o) {
                // Only a name, an attribute or a subscript can be augmented.
                let target = unspan(&first);
                if !matches!(
                    target,
                    Expr::Name(_) | Expr::Attribute(..) | Expr::Subscript(..)
                ) {
                    return Err(self.err_span(
                        &format!(
                            "'{}' is an illegal expression for augmented assignment",
                            expr_name(target)
                        ),
                        first_start,
                        first_end,
                    ));
                }
                self.advance();
                if self.at_kw("yield") {
                    self.yield_at = Some((self.pos, simple_stmt + 3));
                }
                let value = self.under(simple_stmt + 2, Self::parse_exprlist)?;
                out.push(self.spanned_stmt(
                    StmtKind::AugAssign {
                        target: first,
                        op,
                        value,
                    },
                    line,
                    first_start,
                ));
                return Ok(());
            }
        }
        // Plain / chained assignment.
        if self.at_op("=") {
            let mut targets = vec![first];
            let mut spans = vec![(first_start, first_end)];
            let mut value = None;
            while self.eat_op("=") {
                let start = self.pos;
                if self.at_kw("yield") {
                    self.yield_at = Some((self.pos, simple_stmt + 3));
                }
                self.lead = vec![(self.pos, simple_stmt + 8)];
                let e = self.under(simple_stmt + 2, Self::parse_exprlist)?;
                if let Some(prev) = value.take() {
                    targets.push(prev);
                }
                spans.push((start, self.pos - 1));
                value = Some(e);
            }
            self.check_assign_targets(&targets, &spans)?;
            for (t, &(a, b)) in targets.iter().zip(&spans) {
                self.note_star_targets(t, a, b, true);
            }
            // A bare `*x` on the right is not a tuple: nothing collects it.
            if let (Some(v), Some(&(a, b))) = (value.as_ref(), spans.last()) {
                if matches!(unspan(v), Expr::Starred(_)) {
                    self.note_compile_error("can't use starred expression here", a, b);
                }
            }
            // A tuple/list target raises on a wrong item count, and CPython
            // carets the whole target (`a, b = [1]` → `^^^^`). Parenthesized
            // ones already carry a span; a bare `a, b` gets its token extent.
            for (t, &(from, to)) in targets.iter_mut().zip(&spans) {
                if matches!(t, Expr::Tuple(_) | Expr::List(_)) {
                    let (a, b) = (&self.toks[from], &self.toks[to]);
                    let span = Span {
                        line: a.line,
                        start: a.col,
                        end_line: b.end_line,
                        end: b.end_col,
                        ..Span::NONE
                    };
                    let bare = std::mem::replace(t, Expr::Tuple(Vec::new()));
                    *t = Expr::Spanned(Box::new(bare), span);
                }
            }
            out.push(Stmt::new(
                StmtKind::Assign {
                    targets,
                    value: value.unwrap(),
                },
                line,
            ));
            return Ok(());
        }
        if matches!(unspan(&first), Expr::Starred(_)) {
            self.note_compile_error("can't use starred expression here", first_start, first_end);
        }
        out.push(Stmt::new(StmtKind::Expr(first), line));
        Ok(())
    }

    // ── compound statements ───────────────────────────────────────────────
    /// `if_stmt`, under `compound_stmt`: two levels, with the condition's
    /// `named_expression` and the `block` one further. Each `elif` is an
    /// `elif_stmt` one level under the clause before it, so a chain of them
    /// nests; an `else` is an `else_block` one under its clause.
    fn parse_if(&mut self, out: &mut Vec<Stmt>, line: u32) -> Result<(), String> {
        let saved = self.rule(2)?;
        self.parse_if_clause(out, line)?;
        self.level = saved;
        Ok(())
    }

    /// An `if` or `elif` clause and what follows it, at the clause's rule.
    fn parse_if_clause(&mut self, out: &mut Vec<Stmt>, line: u32) -> Result<(), String> {
        let clause = self.level;
        let kw = if matches!(self.cur(), Tok::Name(n) if n == "elif") {
            "'elif' statement"
        } else {
            "'if' statement"
        };
        self.advance(); // if / elif
        let test = self.under(clause + 1, Self::parse_namedexpr)?;
        let body = self.parse_suite(kw, line)?;
        let mut orelse = Vec::new();
        self.skip_newlines_shallow();
        if self.at_kw("elif") {
            let elif_line = self.line();
            self.under(clause + 1, |p| p.parse_if_clause(&mut orelse, elif_line))?;
        } else if self.at_kw("else") {
            let else_line = self.line();
            self.advance();
            orelse = self.under(clause + 1, |p| p.parse_suite("'else' statement", else_line))?;
        }
        out.push(Stmt::new(StmtKind::If { test, body, orelse }, line));
        Ok(())
    }

    /// Peek past newlines to see if an `elif`/`else`/`except`/`finally` clause
    /// continues the current compound statement; only consume if so.
    fn skip_newlines_shallow(&mut self) {
        // The lexer already closes suites with Dedent, so a continuation clause
        // sits at the same indent with no leading Newline to skip. Nothing to do.
    }

    /// `while_stmt`, laid out as `if_stmt` is.
    fn parse_while(&mut self, out: &mut Vec<Stmt>, line: u32) -> Result<(), String> {
        let saved = self.rule(2)?;
        let rule = self.level;
        self.advance();
        let test = self.under(rule + 1, Self::parse_namedexpr)?;
        let body = self.parse_loop_body("'while' statement", line)?;
        let orelse = if self.at_kw("else") {
            let el = self.line();
            self.advance();
            self.under(rule + 1, |p| p.parse_suite("'else' statement", el))?
        } else {
            Vec::new()
        };
        self.level = saved;
        out.push(Stmt::new(StmtKind::While { test, body, orelse }, line));
        Ok(())
    }

    /// `for_stmt`, under `compound_stmt`: its iterable is `star_expressions`
    /// one level under it.
    fn parse_for(&mut self, out: &mut Vec<Stmt>, line: u32, is_async: bool) -> Result<(), String> {
        let saved = self.rule(2)?;
        let rule = self.level;
        self.advance();
        let start = self.pos;
        let target = self.parse_target_tuple()?;
        self.check_for_target(&target, start, false)?;
        self.advance(); // in
        let iter = self.parse_exprlist()?;
        let body = self.parse_loop_body("'for' statement", line)?;
        let orelse = if self.at_kw("else") {
            let el = self.line();
            self.advance();
            self.under(rule + 1, |p| p.parse_suite("'else' statement", el))?
        } else {
            Vec::new()
        };
        self.level = saved;
        out.push(Stmt::new(
            StmtKind::For {
                target,
                iter,
                body,
                orelse,
                is_async,
            },
            line,
        ));
        Ok(())
    }

    /// A for/with/comprehension target: possibly a tuple of names without parens.
    /// Targets parse at postfix level so a trailing `in` is left for the `for`
    /// clause rather than being consumed as an `in` comparison.
    fn parse_target_tuple(&mut self) -> Result<Expr, String> {
        let start = self.pos;
        let first = self.parse_target_atom()?;
        let target = if self.at_op(",") {
            let mut items = vec![first];
            while self.eat_op(",") {
                if self.at_kw("in") || self.at_op("=") || self.at_op(":") {
                    break;
                }
                items.push(self.parse_target_atom()?);
            }
            Expr::Tuple(items)
        } else {
            first
        };
        Ok(self.span_unpack_target(target, start))
    }

    /// An unpacking target (`a, b` / `(a, b)` / `[a, b]`) raises on a wrong
    /// item count, and CPython carets the whole target, parentheses included
    /// (`for a, b in …` → `^^^^`). Any other target is returned as it is.
    fn span_unpack_target(&self, target: Expr, start: usize) -> Expr {
        match target {
            Expr::Tuple(_) | Expr::List(_) => self.span_from(target, start),
            other => other,
        }
    }

    /// A single assignment/for target: an optionally-starred postfix expression
    /// (name, attribute, subscript, or a parenthesized/bracketed target list).
    fn parse_target_atom(&mut self) -> Result<Expr, String> {
        if self.eat_op("*") {
            return Ok(Expr::Starred(Box::new(self.parse_await_postfix()?)));
        }
        self.parse_await_postfix()
    }

    /// A parenthesized with-item list — `with (a as x, b as y):`, CPython 3.10+
    /// (PEP 617 rewrote the grammar in PEG, which can backtrack over the
    /// `(`-tuple ambiguity). The alternative is tried FIRST and wins whenever
    /// the group closes immediately before the `:`, so `with (a, b):` is TWO
    /// context managers, not one tuple. Anything else — `with (a, b)[0]:`,
    /// `with (x for x in y):`, `with (a) as x:`, `with ():` — fails the shape
    /// test, the cursor is restored, and the plain expression path parses it.
    ///
    /// Returns `Ok(None)` with the cursor exactly where it started when the
    /// group is not an item list; a parse error inside the group is not an
    /// error here, it is a non-match (the fallback path reports the real one).
    /// The one error it does report is CPython's `invalid_with_item`: an `as`
    /// target that cannot be assigned to.
    fn parenthesized_with_items(&mut self) -> Result<Option<Vec<WithItem>>, String> {
        if !self.at_op("(") {
            return Ok(None);
        }
        let save = (self.pos, self.level);
        let with_stmt = self.level;
        self.advance();
        let mut items = Vec::new();
        let shaped = loop {
            if self.at_op(")") {
                // Closing paren: end of a `a, b,` trailing-comma list. An empty
                // group is the `()` tuple literal, not an item list.
                break !items.is_empty();
            }
            let item = with_stmt + if items.is_empty() { 2 } else { 3 };
            let Ok(context) = self.under(item, Self::parse_expr) else {
                break false;
            };
            let vars = if self.eat_kw("as") {
                let start = self.pos;
                let Ok(v) = self.parse_ternary() else {
                    break false;
                };
                self.check_with_target(&v, start)?;
                Some(self.span_unpack_target(v, start))
            } else {
                None
            };
            items.push(WithItem { context, vars });
            if !self.eat_op(",") {
                break true;
            }
        };
        if shaped && self.eat_op(")") && self.at_op(":") {
            return Ok(Some(items));
        }
        (self.pos, self.level) = save;
        Ok(None)
    }

    /// `with_stmt`, under `compound_stmt`: each item's `expression` is under
    /// the items' gather and `with_item`, the first at `with_stmt` + 3 and the
    /// rest under the gather's loop.
    fn parse_with(&mut self, out: &mut Vec<Stmt>, line: u32, is_async: bool) -> Result<(), String> {
        let saved = self.rule(2)?;
        let with_stmt = self.level;
        self.advance();
        let items = match self.parenthesized_with_items()? {
            Some(items) => items,
            None => {
                let mut items = Vec::new();
                loop {
                    let item = with_stmt + if items.is_empty() { 2 } else { 3 };
                    let context = self.under(item, Self::parse_expr)?;
                    let vars = if self.eat_kw("as") {
                        let start = self.pos;
                        let v = self.parse_ternary()?;
                        self.check_with_target(&v, start)?;
                        Some(self.span_unpack_target(v, start))
                    } else {
                        None
                    };
                    items.push(WithItem { context, vars });
                    if !self.eat_op(",") {
                        break;
                    }
                }
                items
            }
        };
        let body = self.parse_suite("'with' statement", line)?;
        self.level = saved;
        out.push(Stmt::new(
            StmtKind::With {
                items,
                body,
                is_async,
            },
            line,
        ));
        Ok(())
    }

    fn parse_async(&mut self, out: &mut Vec<Stmt>, line: u32) -> Result<(), String> {
        self.advance(); // async
        if self.at_kw("def") {
            return self.parse_funcdef(out, line, Vec::new(), true);
        }
        if self.at_kw("for") {
            return self.parse_for(out, line, true);
        }
        if self.at_kw("with") {
            return self.parse_with(out, line, true);
        }
        let _ = line;
        Err(self.err_here("invalid syntax"))
    }

    /// Decorators, read under `function_def`/`class_def` (two levels under the
    /// statement) → `decorators` → its `_loop1` → the `('@' named_expression
    /// NEWLINE)` group: each `named_expression` six levels under the statement.
    fn parse_decorated(&mut self, out: &mut Vec<Stmt>, line: u32) -> Result<(), String> {
        let decorator = self.level + 6;
        let mut decorators = Vec::new();
        while self.eat_op("@") {
            decorators.push(self.under(decorator, Self::parse_namedexpr)?);
            if !matches!(self.cur(), Tok::Newline | Tok::Eof) {
                return Err(self.err_here("invalid syntax"));
            }
            self.skip_newlines();
        }
        if self.eat_kw("async") {
            return self.parse_funcdef(out, line, decorators, true);
        }
        if self.at_kw("def") {
            self.parse_funcdef(out, line, decorators, false)
        } else if self.at_kw("class") {
            self.parse_classdef(out, line, decorators)
        } else {
            // CPython names nothing here — its grammar has no rule left to
            // try after a decorator that no `def`/`class` follows, so it
            // reports the generic message. Checked against 3.14.6 for `@dec`
            // alone, `@dec` + a statement, and `@dec` + a blank line.
            // When a dedent is what follows, pegen's generic failure is
            // `unexpected unindent` (`try:` whose body is only `@dec`).
            match self.cur() {
                Tok::Dedent => return Err(self.unexpected_unindent()),
                Tok::Indent => return Err(self.unexpected_indent()),
                Tok::Eof => {
                    let last = self.lines.len() as u32;
                    return Err(at_pos("SyntaxError: invalid syntax", last, 0, last, 0));
                }
                _ => {}
            }
            Err(self.err_here("invalid syntax"))
        }
    }

    /// PEP 695: an optional type-parameter list after a class, function or
    /// `type` alias name (`class C[T: int]`, `def f[T, *Ts, **P]`).
    fn parse_type_params(&mut self) -> Result<Vec<TypeParam>, String> {
        let mut params: Vec<TypeParam> = Vec::new();
        if !self.at_op("[") {
            return Ok(params);
        }
        self.advance(); // [
        if self.at_op("]") {
            let (line, offset, ..) = self.token_span(self.pos, self.pos);
            let at = i64::from(offset);
            return Err(at_pos(
                "SyntaxError: Type parameter list cannot be empty",
                line,
                at,
                line,
                at,
            ));
        }
        let level = self.level + 1;
        loop {
            let start = self.pos;
            let kind = if self.eat_op("*") {
                TypeParamKind::TypeVarTuple
            } else if self.eat_op("**") {
                TypeParamKind::ParamSpec
            } else {
                TypeParamKind::TypeVar
            };
            let name = self.expect_name()?;
            self.note_bound_name(&name, self.pos - 1, self.pos - 1);
            let mut bound = None;
            if self.at_op(":") {
                let colon = self.pos;
                self.advance();
                let e = self.under(level, Self::parse_expr)?;
                let what = match kind {
                    TypeParamKind::TypeVar => None,
                    TypeParamKind::TypeVarTuple => Some("TypeVarTuple"),
                    TypeParamKind::ParamSpec => Some("ParamSpec"),
                };
                if let Some(what) = what {
                    let which = match e.unspanned() {
                        Expr::Tuple(_) => "constraints",
                        _ => "bound",
                    };
                    let msg = format!("cannot use {which} with {what}");
                    return Err(self.err_span(&msg, colon, self.pos - 1));
                }
                bound = Some(e);
            }
            let default = if !self.eat_op("=") {
                None
            } else if kind == TypeParamKind::TypeVarTuple && self.eat_op("*") {
                // `*Ts = *tuple[int]`: the one value the star unpacks to.
                let inner = self.under(level, Self::parse_expr)?;
                Some(sole_unpacked(inner))
            } else {
                Some(self.under(level, Self::parse_expr)?)
            };
            if params.iter().any(|p| p.name == name) {
                self.note_symtable_error(
                    &format!("duplicate type parameter '{name}'"),
                    start,
                    self.pos - 1,
                );
            }
            if default.is_none() && params.iter().any(|p| p.default.is_some()) {
                self.note_compile_error(
                    &format!("non-default type parameter '{name}' follows default type parameter"),
                    start,
                    self.pos - 1,
                );
            }
            params.push(TypeParam {
                name,
                kind,
                bound,
                default,
            });
            if !self.eat_op(",") || self.at_op("]") {
                break;
            }
        }
        self.expect_op("]")?;
        Ok(params)
    }

    /// What a failed optional part starting at token `at` is reported as when a
    /// forced token follows it: pegen has gone back to `at` and demands `msg`
    /// there. An error one of its `invalid_*` rules named stands.
    fn forced_at(&self, err: String, msg: &str, at: usize) -> String {
        match err.split(SYNTAX_FIELD).next() {
            Some("SyntaxError: invalid syntax") => self.err_span(msg, at, at),
            _ => err,
        }
    }

    fn parse_funcdef(
        &mut self,
        out: &mut Vec<Stmt>,
        line: u32,
        decorators: Vec<Expr>,
        is_async: bool,
    ) -> Result<(), String> {
        // `compound_stmt` → `function_def` → `function_def_raw`, whose `block`
        // and parameter list are under it.
        let saved = self.rule(3)?;
        let rule = self.level;
        let def = self.pos;
        self.advance(); // def
        let name = self.expect_name()?;
        // The `(` is a forced token (`&&'('`): an optional type-parameter list
        // (PEP 695 `def f[T](...)`) that does not parse leaves the `[` in its place.
        let brackets = self.pos;
        let type_params = self
            .parse_type_params()
            .map_err(|e| self.forced_at(e, "expected '('", brackets))?;
        if !self.eat_op("(") {
            return Err(self.err_here("expected '('"));
        }
        let mut params = self.parse_params(")")?;
        self.expect_op(")")?;
        let arrow = self.pos;
        if self.eat_op("->") {
            // Return annotation, recorded as `"return"`: an `expression` under
            // the `['->' expression]` group. The `:` is forced likewise.
            let ret = self
                .under(rule + 1, Self::parse_expr)
                .map_err(|e| self.forced_at(e, "expected ':'", arrow))?;
            params.annotations.push(("return".to_string(), ret));
        }
        let body = self.parse_scope_body("function definition", line, true)?;
        self.note_bound_name(&name, def, self.last_real_token());
        self.level = saved;
        out.push(Stmt::new(
            StmtKind::FuncDef {
                name,
                type_params,
                params,
                body,
                decorators,
                is_async,
            },
            line,
        ));
        Ok(())
    }

    /// Parse a formal-parameter list, stopping at `close` (`)` for def, `:` for
    /// lambda).
    /// A parameter list — `def`'s up to `)`, a lambda's up to `:` — with the
    /// ordering rules CPython's `invalid_parameters` family reports, each at
    /// the parameter that breaks it. A repeated name is the compiler's
    /// `duplicate argument`, raised once the whole file has parsed.
    ///
    /// Read under the `def` or `lambda` rule (the current level). pegen first
    /// reads parameters with `slash_with_default`/`slash_no_default`, the
    /// earliest alternatives of `parameters`, so a default is an `expression`
    /// under `params`, `parameters`, `slash_with_default`, its loop,
    /// `param_with_default` and `default` — seven levels further — and an
    /// annotation one deeper, under `param_no_default`, `param` and
    /// `annotation`.
    fn parse_params(&mut self, close: &str) -> Result<Params, String> {
        let default_level = self.level + 6;
        let annotation_level = self.level + 7;
        let mut p = Params::default();
        let mut seen_star = false;
        let mut seen_default = false;
        let mut seen_kwargs = false;
        let mut names_seen: Vec<String> = Vec::new();
        let mut check_dup = |parser: &mut Self, name: &str, at: usize| {
            if names_seen.iter().any(|n| n == name) {
                if parser.misplaced.is_none() {
                    let e = parser.compiler_err_span(
                        &format!("duplicate argument '{name}' in function definition"),
                        at,
                        at,
                    );
                    parser.misplaced =
                        Some(format!("{e}{SYNTAX_FIELD}nosrc=1{SYNTAX_FIELD}bare=1"));
                }
            } else {
                names_seen.push(name.to_string());
            }
        };
        loop {
            if self.at_op(close) {
                break;
            }
            if seen_kwargs {
                return Err(self.err_here("arguments cannot follow var-keyword argument"));
            }
            if self.eat_op("/") {
                p.posonly = p.names.len();
                let _ = self.eat_op(",");
                continue;
            }
            if self.at_op("*") {
                if seen_star {
                    return Err(self.err_here("* argument may appear only once"));
                }
                let star_at = self.pos;
                self.advance();
                if self.at_op(close)
                    || self.at_op(",")
                        && matches!(&self.toks[self.pos + 1].tok, Tok::Op(o) if o == close || o == "**")
                {
                    // A `def` names the `*`; a lambda's rule raises at the
                    // token it had read past it.
                    let at = if close == ")" { star_at } else { self.pos };
                    return Err(self.err_span("named arguments must follow bare *", at, at));
                }
                if self.at_op(",") {
                    p.star = Some(String::new()); // bare `*`
                } else {
                    let name_at = self.pos;
                    let star_name = self.expect_name()?;
                    check_dup(self, &star_name, name_at);
                    self.note_bound_name(&star_name, name_at, name_at);
                    if close == ")" && self.at_op(":") {
                        self.advance();
                        // PEP 646: `*args: *Ts` annotates with `(*Ts,)[0]`.
                        let ann = if self.eat_op("*") {
                            sole_unpacked(self.under(annotation_level, Self::parse_expr)?)
                        } else {
                            self.under(annotation_level, Self::parse_expr)?
                        };
                        p.annotations.push((star_name.clone(), ann));
                    }
                    p.star = Some(star_name);
                }
                seen_star = true;
                let _ = self.eat_op(",");
                continue;
            }
            if self.eat_op("**") {
                let name_at = self.pos;
                let kw_name = self.expect_name()?;
                check_dup(self, &kw_name, name_at);
                self.note_bound_name(&kw_name, name_at, name_at);
                seen_kwargs = true;
                if close == ")" && self.at_op(":") {
                    self.advance();
                    let ann = self.under(annotation_level, Self::parse_expr)?;
                    p.annotations.push((kw_name.clone(), ann));
                }
                p.kwargs = Some(kw_name);
                let _ = self.eat_op(",");
                continue;
            }
            let name_at = self.pos;
            let name = self.expect_name()?;
            check_dup(self, &name, name_at);
            self.note_bound_name(&name, name_at, name_at);
            // `name: annotation` — recorded for `__annotations__` (only in a
            // `def`, `close == ")"`; a `lambda` has no annotations).
            if close == ")" && self.eat_op(":") {
                let ann = self.under(annotation_level, Self::parse_expr)?;
                p.annotations.push((name.clone(), ann));
            }
            let equals = self.pos;
            let default = if self.eat_op("=") {
                if close == ")" && (self.at_op(")") || self.at_op(",")) {
                    return Err(self.err_span("expected default value expression", equals, equals));
                }
                Some(self.under(default_level, Self::parse_expr)?)
            } else {
                None
            };
            if default.is_some() {
                seen_default = !seen_star;
            } else if seen_default && !seen_star {
                return Err(self.err_span(
                    "parameter without a default follows parameter with a default",
                    name_at,
                    name_at,
                ));
            }
            if seen_star {
                p.kwonly.push(name);
                p.kwonly_defaults.push(default);
            } else {
                p.names.push(name);
                if let Some(d) = default {
                    p.defaults.push(d);
                }
            }
            if !self.eat_op(",") {
                break;
            }
        }
        Ok(p)
    }

    fn parse_classdef(
        &mut self,
        out: &mut Vec<Stmt>,
        line: u32,
        decorators: Vec<Expr>,
    ) -> Result<(), String> {
        // `compound_stmt` → `class_def` → `class_def_raw`. Its bases are a
        // call's `arguments` under the `['(' [arguments] ')']` group, with no
        // `genexp` tried first: `expression` at `_raw` + 6 for the first and
        // + 7 under the gather's loop for the rest.
        let saved = self.rule(3)?;
        let rule = self.level;
        let first_base = rule + 6;
        let class = self.pos;
        self.advance(); // class
        let name = self.expect_name()?;
        let type_params = self.parse_type_params()?; // PEP 695 `class C[T](...)`
        let mut bases = Vec::new();
        let mut keywords = Vec::new();
        if self.eat_op("(") {
            let mut order = ArgOrder::default();
            let mut late_order: Option<String> = None;
            while !self.at_op(")") {
                // `class C(*bases)`: the base list is built at run time, as
                // a call's `*iterable` argument is.
                let level = if bases.is_empty() && keywords.is_empty() {
                    first_base
                } else {
                    first_base + 1
                };
                if self.eat_op("*") {
                    order.star().map_err(|e| self.star_error_span(e))?;
                    bases.push(Expr::Starred(Box::new(
                        self.under(level, Self::parse_expr)?,
                    )));
                } else if self.eat_op("**") {
                    order.kw_unpack = true;
                    let start = self.pos - 1;
                    let value = self.under(level, Self::parse_expr)?;
                    keywords.push(Keyword {
                        name: None,
                        value,
                        span: Some(self.token_span(start, self.pos - 1)),
                    });
                } else if self.at_identifier()
                    && matches!(&self.toks[self.pos + 1].tok, Tok::Op(o) if o == "=")
                {
                    order.keyword = true;
                    let start = self.pos;
                    let kn = self.keyword_name()?;
                    let value_start = self.pos;
                    let value = self.under(level, Self::parse_expr)?;
                    self.comma_hint(value_start)?;
                    keywords.push(Keyword {
                        name: Some(kn),
                        value,
                        span: Some(self.token_span(start, self.pos - 1)),
                    });
                } else {
                    late_order = late_order.or(order.positional().err());
                    // An argument is an `assignment_expression` or an `expression`.
                    let start = self.pos;
                    bases.push(self.under(level, Self::parse_named_argument)?);
                    self.comma_hint(start)?;
                }
                if !self.eat_op(",") {
                    break;
                }
            }
            self.check_late_order(late_order)?;
            self.expect_op(")")?;
        }
        let body = self.parse_scope_body("class definition", line, false)?;
        self.note_bound_name(&name, class, self.last_real_token());
        self.level = saved;
        out.push(self.spanned_stmt(
            StmtKind::ClassDef {
                name,
                type_params,
                bases,
                keywords,
                body,
                decorators,
            },
            line,
            class,
        ));
        Ok(())
    }

    /// `try_stmt`, under `compound_stmt`. Its `block` is one level under it,
    /// and so are an `else_block` and a `finally_block`; an `except_block` is
    /// two, under the `except_block+` loop. A handler's type is an
    /// `expression` under its block's rule and each block one further.
    fn parse_try(&mut self, out: &mut Vec<Stmt>, line: u32) -> Result<(), String> {
        let saved = self.rule(2)?;
        // `else_block` and `finally_block` directly under `try_stmt`; each
        // `except_block` under the `except_block+` loop.
        let clause = self.level + 1;
        let handler = self.level + 2;
        self.advance();
        let body = self.parse_suite("'try' statement", line)?;
        let mut handlers = Vec::new();
        // The latest handler as `(is bare, first token, last token)`.
        let mut bare_handler: Option<(bool, usize, usize)> = None;
        while self.at_kw("except") {
            let except_line = self.line();
            let except_tok = self.pos;
            // A bare `except:` catches everything, so no handler may follow it.
            if let Some((true, from, to)) = bare_handler {
                self.note_compile_error("default 'except:' must be last", from, to);
            }
            self.advance();
            let star_tok = self.pos;
            let star = self.eat_op("*");
            let mixed = handlers
                .first()
                .is_some_and(|h: &ExceptHandler| h.star != star);
            if star && (self.at_op(":") || self.at_newline()) {
                // `invalid_except_star_stmt_indent`'s `'except' '*' (NEWLINE |
                // ':')`, raised at the token after the `*`; after a plain
                // `except` no `except*` rule is left to try, and pegen fails
                // at the `*`.
                return Err(if mixed {
                    self.err_span("invalid syntax", star_tok, star_tok)
                } else {
                    self.err_span("expected one or more exception types", self.pos, self.pos)
                });
            }
            let (typ, name) = if self.at_op(":") {
                (None, None)
            } else {
                let start = self.pos;
                let mut t = self.under(handler, Self::parse_expr)?;
                // PEP 758 (3.14): `except A, B:` catches either, as the
                // parenthesized tuple does — but with `as` the parentheses are
                // still required.
                if self.at_op(",") {
                    let mut types = vec![t];
                    while self.eat_op(",") && !self.at_op(":") && !self.at_kw("as") {
                        types.push(self.under(handler, Self::parse_expr)?);
                    }
                    if self.eat_kw("as") {
                        self.expect_name()?;
                        return Err(self.err_span(
                            "multiple exception types must be parenthesized when using 'as'",
                            start,
                            self.pos - 1,
                        ));
                    }
                    t = Expr::Tuple(types);
                }
                let n = if self.eat_kw("as") {
                    Some(self.expect_name()?)
                } else {
                    None
                };
                (Some(t), n)
            };
            if mixed && self.at_op(":") {
                // `invalid_try_stmt`: an `except*` after `except` blocks is
                // reported over `except *`, an `except` after `except*`
                // blocks at its keyword.
                let to = if star { star_tok } else { except_tok };
                return Err(self.err_span(
                    "cannot have both 'except' and 'except*' on the same 'try'",
                    except_tok,
                    to,
                ));
            }
            let outer = self.except_star;
            if star {
                self.except_star = Some(self.loop_depth);
            }
            let hbody = self.under(handler, |p| {
                p.parse_suite("'except' statement", except_line)
            });
            self.except_star = outer;
            let hbody = hbody?;
            if let Some(name) = &name {
                self.note_bound_name(name, except_tok, self.last_real_token());
            }
            bare_handler = Some((typ.is_none(), except_tok, self.last_real_token()));
            handlers.push(ExceptHandler {
                typ,
                name,
                body: hbody,
                star,
                span: Some(self.token_span(except_tok, self.last_real_token())),
            });
        }
        // A `try` block that catches nothing and cleans up nothing is not a
        // statement CPython's grammar admits; pythonrs used to parse it and run
        // the body. An `else` there does not help, and is where it is reported:
        // at whatever follows the body, or — at the end of the input — just
        // past the last line.
        if handlers.is_empty() && !self.at_kw("finally") {
            return Err(self.err_at_layout("SyntaxError", "expected 'except' or 'finally' block"));
        }
        let orelse = if self.at_kw("else") {
            let el = self.line();
            self.advance();
            self.under(clause, |p| p.parse_suite("'else' statement", el))?
        } else {
            Vec::new()
        };
        let finalbody = if self.at_kw("finally") {
            let fl = self.line();
            self.advance();
            self.under(clause, |p| p.parse_suite("'finally' statement", fl))?
        } else {
            Vec::new()
        };
        self.level = saved;
        out.push(Stmt::new(
            StmtKind::Try {
                body,
                handlers,
                orelse,
                finalbody,
            },
            line,
        ));
        Ok(())
    }

    // ── match / case (PEP 634) ────────────────────────────────────────────
    /// Disambiguate the soft keyword `match`: it starts a match statement only
    /// when the logical line has a top-level `:` immediately followed by
    /// `NEWLINE INDENT case`. Otherwise `match` is an ordinary identifier.
    fn looks_like_match(&self) -> bool {
        let mut i = self.pos + 1;
        // Must be followed by something that can begin the subject expression.
        match self.toks.get(i).map(|t| &t.tok) {
            Some(Tok::Op(o)) if o == "=" || o == ":" || o == "." || o == ";" || o == "," => {
                return false
            }
            Some(Tok::Newline) | Some(Tok::Eof) | None => return false,
            _ => {}
        }
        let mut depth = 0i32;
        while let Some(t) = self.toks.get(i) {
            match &t.tok {
                Tok::Op(o) if o == "(" || o == "[" || o == "{" => depth += 1,
                Tok::Op(o) if o == ")" || o == "]" || o == "}" => depth -= 1,
                Tok::Op(o) if o == ":" && depth == 0 => {
                    let a1 = self.toks.get(i + 1).map(|t| &t.tok);
                    let a2 = self.toks.get(i + 2).map(|t| &t.tok);
                    // A real match block is `: NEWLINE INDENT case`. A bare
                    // `match SUBJECT:` with no block (end of input, or a NEWLINE
                    // not followed by INDENT) is still a match header — CPython
                    // reports the missing block, so `parse_match` must own it.
                    let real_block = matches!(a1, Some(Tok::Newline))
                        && matches!(a2, Some(Tok::Indent))
                        && matches!(self.toks.get(i + 3).map(|t| &t.tok), Some(Tok::Name(n)) if n == "case");
                    let bare_header = matches!(a1, Some(Tok::Eof))
                        || (matches!(a1, Some(Tok::Newline)) && !matches!(a2, Some(Tok::Indent)));
                    return real_block || bare_header;
                }
                Tok::Newline | Tok::Eof => return false,
                _ => {}
            }
            i += 1;
        }
        false
    }

    /// `match_stmt`, under `compound_stmt`. The subject is `subject_expr` one
    /// level under it; each `case_block` is two, under `case_block+`'s loop,
    /// with its guard's `named_expression` under `guard` and its `block` one
    /// further.
    fn parse_match(&mut self, out: &mut Vec<Stmt>, line: u32) -> Result<(), String> {
        let saved = self.rule(2)?;
        let rule = self.level;
        self.advance(); // match
                        // `subject_expr` → `star_named_expression` → `named_expression`: its
                        // `expression` four levels under `match_stmt`, one deeper than
                        // `star_expressions` puts it.
        let subject = self.under(rule + 1, Self::parse_exprlist)?;
        self.expect_op(":")?;
        self.skip_newlines();
        if !matches!(self.cur(), Tok::Indent) {
            return Err(self.missing_block("'match' statement", line));
        }
        self.advance(); // Indent
        let mut cases = Vec::new();
        while self.at_kw("case") {
            let case_line = self.line();
            self.advance(); // case
                            // `case_block+`'s loop, then `case_block`.
            let case_block = rule + 2;
            let pattern = self.under(case_block, Self::parse_patterns)?;
            let guard = if self.eat_kw("if") {
                Some(self.under(case_block + 2, Self::parse_namedexpr)?)
            } else {
                None
            };
            let body = self.under(case_block, |p| p.parse_suite("'case' statement", case_line))?;
            self.skip_newlines();
            cases.push(MatchCase {
                pattern,
                guard,
                body,
            });
        }
        if matches!(self.cur(), Tok::Dedent) {
            self.advance();
        }
        self.level = saved;
        out.push(Stmt::new(StmtKind::Match { subject, cases }, line));
        Ok(())
    }

    /// Top-level pattern for a `case`: an open sequence (`case 1, 2`) or a single
    /// OR-pattern.
    fn parse_patterns(&mut self) -> Result<Pattern, String> {
        let start = self.pos;
        let first = self.parse_pattern()?;
        if self.at_op(",") {
            let mut elems = vec![first];
            while self.eat_op(",") {
                if self.at_op(":") || self.at_kw("if") {
                    break;
                }
                elems.push(self.parse_pattern()?);
            }
            Ok(self.sequence_pattern(elems, start))
        } else {
            Ok(first)
        }
    }

    /// A full pattern (PEP 634 `pattern`): an OR-pattern optionally followed by
    /// `as name`. `as` binds looser than `|`, so `1 | 2 as x` is `(1 | 2) as x`.
    fn parse_pattern(&mut self) -> Result<Pattern, String> {
        let start = self.pos;
        let p = self.parse_or_pattern()?;
        if self.eat_kw("as") {
            let name = self.expect_name()?;
            Ok(self.pattern(PatternKind::As(Box::new(p), name), start))
        } else {
            Ok(p)
        }
    }

    fn parse_or_pattern(&mut self) -> Result<Pattern, String> {
        let start = self.pos;
        let first = self.parse_closed_pattern()?;
        if self.at_op("|") {
            let mut alts = vec![first];
            while self.eat_op("|") {
                alts.push(self.parse_closed_pattern()?);
            }
            Ok(self.pattern(PatternKind::Or(alts), start))
        } else {
            Ok(first)
        }
    }

    fn parse_closed_pattern(&mut self) -> Result<Pattern, String> {
        let start = self.pos;
        // `*name` / `*_` (only valid inside a sequence, checked structurally).
        if self.eat_op("*") {
            let name = if self.at_kw("_") {
                self.advance();
                None
            } else {
                Some(self.expect_name()?)
            };
            return Ok(self.pattern(PatternKind::Star(name), start));
        }
        // Bracketed / parenthesized sequence pattern.
        if self.eat_op("[") {
            return self.parse_sequence_pattern("]", start);
        }
        if self.at_op("(") {
            self.advance();
            // A single parenthesized pattern is a group; commas make a sequence.
            if self.eat_op(")") {
                return Ok(self.sequence_pattern(vec![], start));
            }
            let first = self.parse_pattern()?;
            if self.at_op(",") {
                let mut elems = vec![first];
                while self.eat_op(",") {
                    if self.at_op(")") {
                        break;
                    }
                    elems.push(self.parse_pattern()?);
                }
                self.expect_op(")")?;
                return Ok(self.sequence_pattern(elems, start));
            }
            self.expect_op(")")?;
            // A group has no node of its own: `(p)` sits where `p` does.
            return Ok(first);
        }
        // Mapping pattern.
        if self.at_op("{") {
            return self.parse_mapping_pattern();
        }
        // Literal patterns.
        if let Some(p) = self.try_literal_pattern()? {
            return Ok(p);
        }
        // Name-based: capture, wildcard, dotted value, or class pattern.
        // Only the literal spelling `_` is the wildcard; `＿` captures `_`.
        let wildcard = self.at_kw("_");
        let name = self.expect_name()?;
        if wildcard {
            return Ok(self.pattern(PatternKind::Wildcard, start));
        }
        // Build a (possibly dotted) value expression.
        let mut expr = Expr::Name(name);
        let mut dotted = false;
        while self.eat_op(".") {
            let attr = self.expect_name()?;
            expr = Expr::Attribute(Box::new(expr), attr);
            dotted = true;
        }
        if self.at_op("(") {
            return self.parse_class_pattern(expr, start);
        }
        let kind = match (&expr, dotted) {
            (Expr::Name(n), false) => PatternKind::Capture(n.clone()),
            _ => PatternKind::Value(expr),
        };
        Ok(self.pattern(kind, start))
    }

    fn try_literal_pattern(&mut self) -> Result<Option<Pattern>, String> {
        let start = self.pos;
        // `signed_number`, or `signed_real_number ('+' | '-') imaginary_number`.
        let is_number = |t: &Tok| {
            matches!(
                t,
                Tok::Int(_) | Tok::BigInt(_) | Tok::Float(_) | Tok::Complex(_)
            )
        };
        if self.at_op("-") || is_number(self.cur()) {
            let negative = self.eat_op("-");
            if !is_number(self.cur()) {
                return Err(self.err_here("invalid syntax"));
            }
            let mut e = self.parse_atom()?;
            if negative {
                e = Expr::UnaryOp(UnOp::Neg, Box::new(e));
            }
            if self.at_op("+") || self.at_op("-") {
                let op = if self.at_op("+") {
                    BinOp::Add
                } else {
                    BinOp::Sub
                };
                self.advance();
                if !matches!(self.cur(), Tok::Complex(_)) {
                    return Err(self.err_here("imaginary number required in complex literal"));
                }
                let imag = self.parse_atom()?;
                e = Expr::BinOp(op, Box::new(e), Box::new(imag));
            }
            return Ok(Some(self.pattern(PatternKind::Value(e), start)));
        }
        if matches!(self.cur(), Tok::FString(..) | Tok::TString(..)) {
            let at = self.pos;
            self.parse_atom()?;
            return Err(self.err_span(
                "patterns may only match literals and attribute lookups",
                at,
                self.pos - 1,
            ));
        }
        let lit = match self.cur().clone() {
            Tok::Str(_) | Tok::Bytes(_) => Some(self.parse_atom()?),
            Tok::Name(n) if n == "None" || n == "True" || n == "False" => Some(self.parse_atom()?),
            _ => None,
        };
        Ok(lit.map(|e| self.pattern(PatternKind::Value(e), start)))
    }

    /// The `[...]` after its `[` (token `start`), up to and including `close`.
    fn parse_sequence_pattern(&mut self, close: &str, start: usize) -> Result<Pattern, String> {
        let mut elems = Vec::new();
        while !self.at_op(close) {
            elems.push(self.parse_pattern()?);
            if !self.eat_op(",") {
                break;
            }
        }
        self.expect_op(close)?;
        Ok(self.sequence_pattern(elems, start))
    }

    /// A sequence pattern over tokens `start` to the last one read.
    fn sequence_pattern(&mut self, elems: Vec<Pattern>, start: usize) -> Pattern {
        let mut stars = elems
            .iter()
            .enumerate()
            .filter(|(_, p)| matches!(p.kind, PatternKind::Star(_)));
        let star = stars.next().map(|(i, _)| i);
        if stars.next().is_some() {
            self.note_compile_error(
                "multiple starred names in sequence pattern",
                start,
                self.pos - 1,
            );
        }
        self.pattern(PatternKind::Sequence { elems, star }, start)
    }

    /// A pattern node over tokens `start` to the last one read.
    fn pattern(&mut self, kind: PatternKind, start: usize) -> Pattern {
        if let PatternKind::Capture(name)
        | PatternKind::As(_, name)
        | PatternKind::Star(Some(name))
        | PatternKind::Mapping {
            rest: Some(name), ..
        } = &kind
        {
            self.note_bound_name(name, start, self.pos - 1);
        }
        Pattern {
            kind,
            loc: self.loc(start, self.pos - 1),
        }
    }

    /// The [`Loc`] of tokens `from..=to`, as CPython's AST records a node
    /// built over them.
    fn loc(&self, from: usize, to: usize) -> Loc {
        let (a, b) = (&self.toks[from], &self.toks[to]);
        Loc {
            lineno: a.line,
            col_offset: self.byte_col(a.line, a.col),
            end_lineno: b.end_line,
            end_col_offset: self.byte_col(b.end_line, b.end_col),
        }
    }

    /// Character column `col` of `line` as a UTF-8 byte column.
    fn byte_col(&self, line: u32, col: u32) -> u32 {
        match (line as usize)
            .checked_sub(1)
            .and_then(|i| self.lines.get(i))
        {
            Some(text) => byte_column(text, col),
            None => col,
        }
    }

    fn parse_mapping_pattern(&mut self) -> Result<Pattern, String> {
        let start = self.pos;
        self.advance(); // {
        let mut keys = Vec::new();
        let mut rest = None;
        while !self.at_op("}") {
            if self.eat_op("**") {
                rest = Some(self.expect_name()?);
                let _ = self.eat_op(",");
                break;
            }
            // key is a literal or dotted value expression.
            let key = self.parse_or()?;
            self.expect_op(":")?;
            let pat = self.parse_pattern()?;
            keys.push((key, pat));
            if !self.eat_op(",") {
                break;
            }
        }
        self.expect_op("}")?;
        Ok(self.pattern(PatternKind::Mapping { keys, rest }, start))
    }

    /// `Cls(...)` after the class name, whose first token is `start`.
    fn parse_class_pattern(&mut self, cls: Expr, start: usize) -> Result<Pattern, String> {
        self.expect_op("(")?;
        let mut pos = Vec::new();
        let mut kw = Vec::new();
        // The token span of every positional sub-pattern that follows a keyword
        // one, for CPython's `invalid_class_pattern`.
        let mut late: Vec<(usize, usize)> = Vec::new();
        while !self.at_op(")") {
            let start = self.pos;
            // keyword sub-pattern: name=pattern
            if self.at_identifier()
                && matches!(&self.toks[self.pos + 1].tok, Tok::Op(o) if o == "=")
            {
                let kn = self.expect_name()?;
                self.expect_op("=")?;
                let value = self.pos;
                let pattern = self.parse_pattern()?;
                self.note_bound_name(&kn, value, self.pos - 1);
                kw.push((kn, pattern));
            } else {
                pos.push(self.parse_pattern()?);
                if !kw.is_empty() {
                    late.push((start, self.pos - 1));
                }
            }
            if !self.eat_op(",") {
                break;
            }
        }
        // `[positional ','] keyword_patterns ',' positional_patterns`: the
        // error spans the first run of positional sub-patterns after a keyword.
        if let Some(&(first, mut last)) = late.first() {
            for &(a, b) in &late[1..] {
                if a != last + 2 {
                    break;
                }
                last = b;
            }
            return Err(self.err_span("positional patterns follow keyword patterns", first, last));
        }
        self.expect_op(")")?;
        Ok(self.pattern(PatternKind::Class { cls, pos, kw }, start))
    }

    fn parse_raise(&mut self, out: &mut Vec<Stmt>, line: u32) -> Result<(), String> {
        let start = self.pos;
        self.advance();
        let (exc, cause) = if self.at_newline() || self.at_op(";") || matches!(self.cur(), Tok::Eof)
        {
            (None, None)
        } else {
            // `simple_stmt` → `raise_stmt` → `expression`, for both.
            let raise = self.level + 1;
            let e = self.under(raise, Self::parse_expr)?;
            let c = if self.eat_kw("from") {
                Some(self.under(raise, Self::parse_expr)?)
            } else {
                None
            };
            (Some(e), c)
        };
        // The extent is the traceback caret of a `raise` that does not fill
        // its line (`x = 1; raise E`).
        out.push(self.spanned_stmt(StmtKind::Raise { exc, cause }, line, start));
        Ok(())
    }

    fn parse_import(&mut self, out: &mut Vec<Stmt>, line: u32) -> Result<(), String> {
        let first = self.pos;
        self.advance();
        self.names_after_import()?;
        let mut names = Vec::new();
        loop {
            let start = self.pos;
            let mut name = self.expect_name()?;
            while self.eat_op(".") {
                name.push('.');
                name.push_str(&self.expect_name()?);
            }
            let asname = if self.eat_kw("as") {
                Some(self.expect_name()?)
            } else {
                None
            };
            names.push(Alias {
                name,
                asname,
                span: Some(self.token_span(start, self.pos - 1)),
            });
            if !self.eat_op(",") {
                break;
            }
        }
        out.push(self.spanned_stmt(StmtKind::Import(names), line, first));
        Ok(())
    }

    /// `import` with nothing after it on the line: CPython's
    /// `invalid_import`/`invalid_import_from_targets` wording, at the end of
    /// the line with no width.
    fn names_after_import(&self) -> Result<(), String> {
        if !matches!(self.cur(), Tok::Newline | Tok::Eof) {
            return Ok(());
        }
        let t = &self.toks[self.pos];
        Err(at_pos(
            "SyntaxError: Expected one or more names after 'import'",
            t.line,
            t.col as i64 + 1,
            t.line,
            t.col as i64 + 1,
        ))
    }

    fn parse_from_import(&mut self, out: &mut Vec<Stmt>, line: u32) -> Result<(), String> {
        let start = self.pos;
        self.advance(); // from
        let mut level = 0;
        while self.at_op(".") || self.at_op("...") {
            level += if self.at_op("...") { 3 } else { 1 };
            self.advance();
        }
        let module = if self.at_kw("import") {
            None
        } else {
            let mut m = self.expect_name()?;
            while self.eat_op(".") {
                m.push('.');
                m.push_str(&self.expect_name()?);
            }
            Some(m)
        };
        if !self.eat_kw("import") {
            return Err(self.err_here("invalid syntax"));
        }
        self.names_after_import()?;
        let mut names = Vec::new();
        if self.eat_op("*") {
            if self.nesting > 0 {
                self.note_compile_error(
                    "import * only allowed at module level",
                    self.pos - 1,
                    self.pos - 1,
                );
            }
            names.push(Alias {
                name: "*".into(),
                asname: None,
                span: Some(self.token_span(self.pos - 1, self.pos - 1)),
            });
        } else {
            let paren = self.eat_op("(");
            loop {
                let start = self.pos;
                let name = self.expect_name()?;
                let asname = if self.eat_kw("as") {
                    Some(self.expect_name()?)
                } else {
                    None
                };
                names.push(Alias {
                    name,
                    asname,
                    span: Some(self.token_span(start, self.pos - 1)),
                });
                if !self.eat_op(",") {
                    break;
                }
                if paren && self.at_op(")") {
                    break;
                }
            }
            if paren {
                self.expect_op(")")?;
            }
        }
        // Spanned for the symbol table's misplaced-`__future__` error.
        out.push(self.spanned_stmt(
            StmtKind::ImportFrom {
                module,
                names,
                level,
            },
            line,
            start,
        ));
        Ok(())
    }

    // ── expressions ───────────────────────────────────────────────────────

    /// Top-level expression list: builds a Tuple on a trailing/interior comma.
    /// `star_expressions`: one `star_expression`, or a comma-separated tuple of
    /// them. The first is read at `star_expressions` + 1; the rest under the
    /// `(',' star_expression)+` loop and its group, two levels deeper.
    fn parse_exprlist(&mut self) -> Result<Expr, String> {
        let saved = self.rule(1)?;
        let level = self.level;
        let first = self.under(level + 1, Self::parse_star_expression)?;
        let e = if self.at_op(",") {
            let mut items = vec![first];
            while self.eat_op(",") {
                if self.stop_exprlist() {
                    break;
                }
                items.push(self.under(level + 3, Self::parse_star_expression)?);
            }
            Expr::Tuple(items)
        } else {
            first
        };
        self.level = saved;
        Ok(e)
    }

    fn stop_exprlist(&self) -> bool {
        self.at_newline()
            || matches!(self.cur(), Tok::Eof)
            || self.at_op("=")
            || self.at_op(";")
            || self.at_op(":")
            || self.at_op(")")
            || self.at_op("]")
            || self.at_op("}")
    }

    /// `star_expression`, at its own level: `'*' bitwise_or`, or an
    /// `expression` one level up.
    ///
    /// The starred operand is a `bitwise_or`, not an expression: `*a or b`,
    /// `*a if b else c` and `*not a` are syntax errors in a display or an
    /// expression list (only a call argument takes `'*' expression`).
    fn parse_star_expression(&mut self) -> Result<Expr, String> {
        if self.eat_op("*") {
            return Ok(Expr::Starred(Box::new(self.parse_bitor()?)));
        }
        self.parse_ternary()
    }

    /// `star_named_expression`, at its own level: `'*' bitwise_or`, or a
    /// `named_expression` one level up.
    fn parse_star_named(&mut self) -> Result<Expr, String> {
        if self.eat_op("*") {
            return Ok(Expr::Starred(Box::new(self.parse_bitor()?)));
        }
        let level = self.level + 1;
        self.under(level, Self::parse_namedexpr)
    }

    /// Whether `e`, read from token `start`, is an unparenthesized `x := v`
    /// (one in parentheses is an `atom`, valid wherever an expression is).
    fn bare_named_expr(&self, e: &Expr, start: usize) -> bool {
        matches!(e.unspanned(), Expr::NamedExpr(..))
            && !matches!(&self.toks[start].tok, Tok::Op(o) if o == "(")
    }

    /// `named_expression`, called at its own level: `expression` one level up,
    /// and an `assignment_expression`'s value two.
    fn parse_namedexpr(&mut self) -> Result<Expr, String> {
        let start = self.pos;
        let e = self.parse_ternary()?;
        if self.at_op(":=") {
            if !self.is_bare_name(&e, start) {
                return Err(self.invalid_named_expression(&e, start));
            }
            return self.named_value(e, start);
        }
        Ok(e)
    }

    /// The `:= value` after the target `e`, which was read from token `start`.
    fn named_value(&mut self, e: Expr, start: usize) -> Result<Expr, String> {
        self.advance();
        let level = self.level + 1;
        let v = self.under(level, Self::parse_ternary)?;
        // Its extent locates the symbol table's errors.
        Ok(self.span_from(Expr::NamedExpr(Box::new(e), Box::new(v)), start))
    }

    /// Whether `e`, read from token `start`, is a name outside parentheses, the
    /// one thing `:=` can bind.
    fn is_bare_name(&self, e: &Expr, start: usize) -> bool {
        matches!(e.unspanned(), Expr::Name(_)) && self.pos == start + 1
    }

    /// `invalid_named_expression`: `:=`, the current token, after `e`, which was
    /// read from token `start` and cannot be its target.
    fn invalid_named_expression(&mut self, e: &Expr, start: usize) -> String {
        let walrus = self.pos;
        self.advance();
        if self.parse_ternary().is_err() {
            return self.err_span("invalid syntax", walrus, walrus);
        }
        let msg = format!(
            "cannot use assignment expressions with {}",
            expr_name(unspan(e))
        );
        let (from, to) = self.ungrouped((start, walrus - 1));
        self.err_span(&msg, from, to)
    }

    /// An operand of `assert`, with `invalid_assert_stmt`: an `=` or `:=` and an
    /// expression after it.
    fn parse_assert_operand(&mut self) -> Result<Expr, String> {
        let start = self.pos;
        let e = self.parse_expr()?;
        let is_walrus = self.at_op(":=");
        if !is_walrus && !self.at_op("=") {
            return Ok(e);
        }
        let op = self.pos;
        self.advance();
        let value = self.pos;
        if self.parse_expr().is_err() {
            return Err(self.err_span("invalid syntax", op, op));
        }
        let msg = if is_walrus {
            "cannot use named expression without parentheses here".to_string()
        } else {
            format!(
                "cannot assign to {} here. Maybe you meant '==' instead of '='?",
                expr_name(unspan(&e))
            )
        };
        let from = self.ungrouped((start, op - 1)).0;
        let to = self.ungrouped((value, self.pos - 1)).1;
        Err(self.err_span(&msg, from, to))
    }

    /// A call argument's or class base's `named_expression`. pegen reads it as
    /// `assignment_expression | expression !':='`, so a `:=` after anything but
    /// a name is just invalid syntax.
    fn parse_named_argument(&mut self) -> Result<Expr, String> {
        let start = self.pos;
        let e = self.parse_ternary()?;
        if !self.at_op(":=") {
            return Ok(e);
        }
        if !self.is_bare_name(&e, start) {
            return Err(self.err_here("invalid syntax"));
        }
        self.named_value(e, start)
    }

    /// `expression`: what most rules take where one (non-tuple) expression is
    /// wanted. An unparenthesized `:=` is not one (`with x := 1:` and
    /// `return x := 1` are `invalid syntax` at the `:=`); the rules that
    /// take a `named_expression` call [`Self::parse_namedexpr`].
    fn parse_expr(&mut self) -> Result<Expr, String> {
        self.parse_ternary()
    }

    /// `expression`: a conditional expression, a `disjunction` or a `lambdef`,
    /// each one level up; the `else` branch is another `expression`, so a chain
    /// of them costs one level per `else`.
    fn parse_ternary(&mut self) -> Result<Expr, String> {
        let start = self.pos;
        let e = self.parse_ternary_inner()?;
        if !self.without_invalid && self.starts_expression() {
            self.string_interrupted(start)?;
        }
        Ok(e)
    }

    /// The first alternative of CPython 3.14's `invalid_expression`:
    /// `STRING (!STRING expression_without_invalid)+ STRING` — an expression
    /// that opens with a string literal, runs into more expressions, and
    /// closes on another string, the shape of a quote typed inside a string
    /// (`'it's'`). Tried only where the expression read from `start` is
    /// followed by the start of another one, which no valid program has. It
    /// underlines the expressions between the two strings, each at its AST
    /// position (a parenthesized group at what it encloses); when the shape
    /// does not match, the parser is left where it was.
    fn string_interrupted(&mut self, start: usize) -> Result<(), String> {
        let is_string = |t: &Tok| matches!(t, Tok::Str(_) | Tok::Bytes(_));
        if !is_string(&self.toks[start].tok) {
            return Ok(());
        }
        let (saved_pos, saved_level) = (self.pos, self.level);
        self.pos = start + 1;
        self.without_invalid = true;
        let mut items: Vec<(usize, usize)> = Vec::new();
        while !is_string(self.cur()) && self.starts_expression() {
            let item_start = self.pos;
            if self.parse_ternary_inner().is_err() {
                break;
            }
            items.push((item_start, self.pos - 1));
        }
        self.without_invalid = false;
        let closed = is_string(self.cur());
        self.pos = saved_pos;
        self.level = saved_level;
        let (Some(&first), Some(&last), true) = (items.first(), items.last(), closed) else {
            return Ok(());
        };
        // `'a' (x) 'b'` underlines the `x`.
        Err(self.err_span(
            "invalid syntax. Is this intended to be part of the string?",
            self.ungrouped(first).0,
            self.ungrouped(last).1,
        ))
    }

    /// The tokens of the expression in `(from, to)` without the parentheses
    /// around it: a group has no node of its own.
    fn ungrouped(&self, (mut from, mut to): (usize, usize)) -> (usize, usize) {
        while matches!(self.groups.get(&from), Some(&(close, _, _)) if close == to) {
            from += 1;
            to -= 1;
        }
        (from, to)
    }

    fn parse_ternary_inner(&mut self) -> Result<Expr, String> {
        let saved = self.rule(1)?;
        if self.at_kw("lambda") {
            let e = self.parse_lambda()?;
            self.level = saved;
            return Ok(e);
        }
        let body_start = self.pos;
        let body = self.parse_or()?;
        if self.at_kw("if") {
            self.advance();
            let test = self.parse_or()?;
            if !self.eat_kw("else") {
                // The whole `body if test`, as CPython's `invalid_expression`
                // rule underlines it.
                return Err(self.err_span(
                    "expected 'else' after 'if' expression",
                    body_start,
                    self.pos - 1,
                ));
            }
            let orelse = self.parse_ternary()?;
            self.level = saved;
            return Ok(Expr::IfExp {
                test: Box::new(test),
                body: Box::new(body),
                orelse: Box::new(orelse),
            });
        }
        self.level = saved;
        Ok(body)
    }

    /// `lambdef`: one level, and its body an `expression` under it — two levels
    /// per `lambda` of a nested chain.
    fn parse_lambda(&mut self) -> Result<Expr, String> {
        let saved = self.rule(1)?;
        self.advance(); // lambda
        let params = self.parse_params(":")?;
        self.expect_op(":")?;
        // A lambda body is an expression, and an unparenthesized `yield` is not
        // one there.
        if self.at_kw("yield") {
            return Err(self.err_here("invalid syntax"));
        }
        let body = self.parse_ternary()?;
        self.level = saved;
        Ok(Expr::Lambda {
            params: Box::new(params),
            body: Box::new(body),
        })
    }

    /// `disjunction`: its first operand one level up, the rest under the
    /// `('or' conjunction)+` loop and its group, two levels further.
    fn parse_or(&mut self) -> Result<Expr, String> {
        let saved = self.rule(1)?;
        let level = self.level;
        let start = self.pos;
        let mut e = self.parse_and()?;
        if self.at_kw("or") {
            let mut items = vec![e];
            while self.eat_kw("or") {
                items.push(self.under(level + 2, Self::parse_and)?);
            }
            e = self.span_from(Expr::BoolOp(BoolOp::Or, items), start);
        }
        self.level = saved;
        Ok(e)
    }

    /// `conjunction`, laid out as `disjunction` is.
    fn parse_and(&mut self) -> Result<Expr, String> {
        let saved = self.rule(1)?;
        let level = self.level;
        let start = self.pos;
        let mut e = self.parse_not()?;
        if self.at_kw("and") {
            let mut items = vec![e];
            while self.eat_kw("and") {
                items.push(self.under(level + 2, Self::parse_not)?);
            }
            e = self.span_from(Expr::BoolOp(BoolOp::And, items), start);
        }
        self.level = saved;
        Ok(e)
    }

    /// `inversion`: one level, and one more per `not`.
    fn parse_not(&mut self) -> Result<Expr, String> {
        let saved = self.rule(1)?;
        let start = self.pos;
        let e = if self.eat_kw("not") {
            let operand = self.parse_not()?;
            self.span_from(Expr::UnaryOp(UnOp::Not, Box::new(operand)), start)
        } else {
            self.parse_comparison()?
        };
        self.level = saved;
        Ok(e)
    }

    /// `comparison`: the left operand one level up; each right operand under
    /// `compare_op_bitwise_or_pair+`, the pair and the operator's own rule
    /// (`lt_bitwise_or`, …), three levels further.
    fn parse_comparison(&mut self) -> Result<Expr, String> {
        let saved = self.rule(1)?;
        let right = self.level + 3;
        let (sl, sc) = (self.line(), self.col());
        let left = self.parse_bitor()?;
        let mut ops = Vec::new();
        loop {
            let op = if self.at_op("<") {
                CmpOp::Lt
            } else if self.at_op(">") {
                CmpOp::Gt
            } else if self.at_op("<=") {
                CmpOp::Le
            } else if self.at_op(">=") {
                CmpOp::Ge
            } else if self.at_op("==") {
                CmpOp::Eq
            } else if self.at_op("!=") {
                CmpOp::Ne
            } else if self.at_kw("in") {
                CmpOp::In
            } else if self.at_kw("is") {
                self.advance();
                if self.eat_kw("not") {
                    ops.push((CmpOp::IsNot, self.under(right, Self::parse_bitor)?));
                } else {
                    ops.push((CmpOp::Is, self.under(right, Self::parse_bitor)?));
                }
                continue;
            } else if self.at_kw("not") {
                // `not in`
                self.advance();
                if self.eat_kw("in") {
                    ops.push((CmpOp::NotIn, self.under(right, Self::parse_bitor)?));
                    continue;
                } else {
                    return Err(format!(
                        "SyntaxError: expected 'in' after 'not' (line {})",
                        self.line()
                    ));
                }
            } else {
                break;
            };
            self.advance();
            ops.push((op, self.under(right, Self::parse_bitor)?));
        }
        self.level = saved;
        if ops.is_empty() {
            Ok(left)
        } else {
            // CPython underlines a comparison with a plain `^` span (no `~^~`
            // operator anchor), so a bare `a < b` that spans the whole line is
            // hidden and `x = a < b` shows `^^^^^`.
            let e = Expr::Compare(Box::new(left), ops);
            Ok(self.spanned(e, (sl, sc), None))
        }
    }

    // `bitwise_or` down to `term` are left-recursive: two levels each (the
    // rule and its `_raw` body), and a chain of one operator grows in a loop at
    // that level rather than nesting.
    fn parse_bitor(&mut self) -> Result<Expr, String> {
        let saved = self.rule(2)?;
        let (sl, sc) = (self.line(), self.col());
        let mut e = self.parse_bitxor()?;
        while self.at_op("|") {
            e = self.binop_tail(e, BinOp::BitOr, (sl, sc), Self::parse_bitxor)?;
        }
        self.level = saved;
        Ok(e)
    }
    fn parse_bitxor(&mut self) -> Result<Expr, String> {
        let saved = self.rule(2)?;
        let (sl, sc) = (self.line(), self.col());
        let mut e = self.parse_bitand()?;
        while self.at_op("^") {
            e = self.binop_tail(e, BinOp::BitXor, (sl, sc), Self::parse_bitand)?;
        }
        self.level = saved;
        Ok(e)
    }
    fn parse_bitand(&mut self) -> Result<Expr, String> {
        let saved = self.rule(2)?;
        let (sl, sc) = (self.line(), self.col());
        let mut e = self.parse_shift()?;
        while self.at_op("&") {
            e = self.binop_tail(e, BinOp::BitAnd, (sl, sc), Self::parse_shift)?;
        }
        self.level = saved;
        Ok(e)
    }
    fn parse_shift(&mut self) -> Result<Expr, String> {
        let saved = self.rule(2)?;
        let (sl, sc) = (self.line(), self.col());
        let mut e = self.parse_arith()?;
        loop {
            let op = if self.at_op("<<") {
                BinOp::Shl
            } else if self.at_op(">>") {
                BinOp::Shr
            } else {
                break;
            };
            e = self.binop_tail(e, op, (sl, sc), Self::parse_arith)?;
        }
        self.level = saved;
        Ok(e)
    }
    fn parse_arith(&mut self) -> Result<Expr, String> {
        let saved = self.rule(2)?;
        let (sl, sc) = (self.line(), self.col());
        let mut e = self.parse_term()?;
        loop {
            let op = if self.at_op("+") {
                BinOp::Add
            } else if self.at_op("-") {
                BinOp::Sub
            } else {
                break;
            };
            e = self.binop_tail(e, op, (sl, sc), Self::parse_term)?;
        }
        self.level = saved;
        Ok(e)
    }
    fn parse_term(&mut self) -> Result<Expr, String> {
        let saved = self.rule(2)?;
        let (sl, sc) = (self.line(), self.col());
        let mut e = self.parse_unary()?;
        loop {
            let op = if self.at_op("*") {
                BinOp::Mul
            } else if self.at_op("/") {
                BinOp::Div
            } else if self.at_op("//") {
                BinOp::FloorDiv
            } else if self.at_op("%") {
                BinOp::Mod
            } else if self.at_op("@") {
                BinOp::MatMul
            } else {
                break;
            };
            e = self.binop_tail(e, op, (sl, sc), Self::parse_unary)?;
        }
        self.level = saved;
        Ok(e)
    }
    /// `factor`: one level, and one more per unary operator.
    fn parse_unary(&mut self) -> Result<Expr, String> {
        let saved = self.rule(1)?;
        let e = self.parse_factor()?;
        self.level = saved;
        Ok(e)
    }

    fn parse_factor(&mut self) -> Result<Expr, String> {
        let (sl, sc) = (self.line(), self.col());
        let unary = |p: &mut Self, op: UnOp| -> Result<Expr, String> {
            p.advance();
            let operand = p.parse_unary()?;
            let e = Expr::UnaryOp(op, Box::new(operand));
            Ok(p.spanned(e, (sl, sc), None))
        };
        if self.at_op("-") {
            return unary(self, UnOp::Neg);
        }
        if self.at_op("+") {
            return unary(self, UnOp::Pos);
        }
        if self.at_op("~") {
            return unary(self, UnOp::Invert);
        }
        self.parse_power()
    }
    /// `power`: one level; the exponent is a `factor` under it, so a `**` chain
    /// costs two levels per operator.
    fn parse_power(&mut self) -> Result<Expr, String> {
        let saved = self.rule(1)?;
        let (sl, sc) = (self.line(), self.col());
        let base = self.parse_await_postfix()?;
        if self.at_op("**") {
            let op = (self.line(), self.col());
            self.advance();
            let op_end = self.prev_end();
            let exp = self.parse_unary()?; // right-assoc, binds unary on the right
            self.level = saved;
            let e = Expr::BinOp(BinOp::Pow, Box::new(base), Box::new(exp));
            return Ok(self.spanned(e, (sl, sc), Some((op, op_end))));
        }
        self.level = saved;
        Ok(base)
    }

    /// `await_primary`: one level, over `'await' primary` or a bare `primary`.
    fn parse_await_postfix(&mut self) -> Result<Expr, String> {
        let saved = self.rule(1)?;
        let start = self.pos;
        let e = if self.eat_kw("await") {
            // The operand is a `primary` directly under this rule: read it one
            // level down so its own `await_primary` charge lands back here.
            let operand = self.under(self.level - 1, Self::parse_await_postfix)?;
            self.span_from(Expr::Await(Box::new(operand)), start)
        } else {
            self.parse_primary()?
        };
        self.level = saved;
        Ok(e)
    }

    /// `primary`: the rule and its left-recursive `_raw` body, two levels. The
    /// atom and every trailer's contents are read under `_raw`, and a chain of
    /// trailers grows in a loop there rather than nesting.
    ///
    /// A primary that leads its statement was read by pegen first as the
    /// `t_primary` of an assignment target, whose `_raw` sits higher than this
    /// one, and what that attempt parsed was memoised; its contents are read at
    /// that level instead (see [`Parser::lead`]).
    fn parse_primary(&mut self) -> Result<Expr, String> {
        let saved = self.rule(2)?;
        let raw = self.take_lead().unwrap_or(self.level);
        let e = self.under(raw, |p| {
            // Span of the whole postfix chain starts at the value's first
            // token; each trailer wraps its result so a call/subscript/attribute
            // that raises underlines from here to its closing bracket /
            // attribute name.
            let start = (p.line(), p.col());
            let atom = p.parse_atom()?;
            p.parse_trailers(atom, start)
        })?;
        self.level = saved;
        Ok(e)
    }

    /// The `t_primary_raw` level [`Parser::lead`] holds for a primary at the
    /// current token, if any. An entry for a token already passed is stale —
    /// the statement did not begin with a primary there after all.
    fn take_lead(&mut self) -> Option<u32> {
        let pos = self.pos;
        self.lead.retain(|&(at, _)| at >= pos);
        let i = self.lead.iter().position(|&(at, _)| at == pos)?;
        Some(self.lead.swap_remove(i).1)
    }

    /// The trailers after a primary's atom, each read under the primary's
    /// `_raw` rule (the current level).
    ///
    /// An attribute on a later line than its value is located at the attribute's
    /// name, and so is a call of it (codegen's
    /// `update_start_location_to_match_attr`): `callee` is where the last
    /// trailer, if an attribute, puts a call.
    fn parse_trailers(&mut self, mut e: Expr, start: Pos) -> Result<Expr, String> {
        let mut callee = start;
        loop {
            let here = (self.line(), self.col());
            if self.at_op("(") {
                // Anchor the call's `(...)` bracket region for the `~~~^^^` caret.
                e = self.parse_call(e)?;
                e = self.spanned(e, callee, Some((here, self.prev_end())));
                callee = start;
            } else if self.at_op("[") {
                self.advance();
                let sub = self.parse_subscript()?;
                self.expect_op("]")?;
                e = Expr::Subscript(Box::new(e), Box::new(sub));
                e = self.spanned(e, start, Some((here, self.prev_end())));
                callee = start;
            } else if self.at_op(".") {
                self.advance();
                let name = (self.line(), self.col());
                let attr = self.expect_name()?;
                callee = if name.0 == start.0 { start } else { name };
                e = self.spanned(Expr::Attribute(Box::new(e), attr), callee, None);
            } else {
                return Ok(e);
            }
        }
    }

    /// A call's parenthesized arguments, read under the primary's `_raw` rule
    /// (`R`, the current level).
    ///
    /// pegen tries the parentheses as a `genexp` first, whose `(assignment_expression
    /// | expression !':=')` group puts the first argument's `expression` at
    /// R+3. When that fails, `arguments` → `args` → its `_gather` reads a
    /// positional through two groups (`expression` at R+6 for the first, R+7
    /// under the gather's loop for the rest), and `kwargs` reads a keyword at
    /// R+6 — R+7 when positionals precede it, which puts `kwargs` under one more
    /// group — with each later keyword under its own gather's loop.
    /// A positional argument after a keyword is refused by pegen's
    /// `invalid_arguments` once the argument list has been read, so it is
    /// positioned at the token that ended the list.
    fn check_late_order(&self, late: Option<String>) -> Result<(), String> {
        match late {
            Some(msg) => {
                Err(self.err_span(msg.trim_start_matches("SyntaxError: "), self.pos, self.pos))
            }
            None => Ok(()),
        }
    }

    /// The `name=` of a keyword argument (`invalid_kwarg` when no value
    /// follows).
    fn keyword_name(&mut self) -> Result<String, String> {
        let start = self.pos;
        let name = self.expect_name()?;
        self.expect_op("=")?;
        if self.at_op(")") || self.at_op(",") {
            return Err(self.err_span("expected argument value expression", start, self.pos - 1));
        }
        Ok(name)
    }

    fn parse_call(&mut self, func: Expr) -> Result<Expr, String> {
        let raw = self.level;
        self.expect_op("(")?;
        let mut args = Vec::new();
        let mut keywords = Vec::new();
        let mut order = ArgOrder::default();
        // Where `kwargs`'s first element sits, once a keyword has been met.
        let mut late_order: Option<String> = None;
        let mut kwargs: Option<u32> = None;
        // A keyword-section element: the first at `kwargs`'s gather, every later
        // one under its loop.
        let kwarg_level = |kwargs: &mut Option<u32>, seen_positional: bool| match *kwargs {
            Some(base) => base + 1,
            None => {
                let base = raw + if seen_positional { 6 } else { 5 };
                *kwargs = Some(base);
                base
            }
        };
        if self.at_op(")") {
            // `genexp`'s group tried an `expression` at the `)`.
            self.reach_absent_expression(raw + 3)?;
        }
        while !self.at_op(")") {
            let first = args.is_empty() && keywords.is_empty();
            if self.eat_op("*") {
                order.star().map_err(|e| self.star_error_span(e))?;
                if self.at_op(")") {
                    return Err(self.err_here("Invalid star expression"));
                }
                let level = match kwargs {
                    Some(_) => kwarg_level(&mut kwargs, true),
                    None if first => raw + 5,
                    None => raw + 6,
                };
                args.push(Expr::Starred(Box::new(
                    self.under(level, Self::parse_expr)?,
                )));
            } else if self.eat_op("**") {
                order.kw_unpack = true;
                let level = kwarg_level(&mut kwargs, !first);
                let kw_start = self.pos - 1;
                let value = self.under(level, Self::parse_expr)?;
                keywords.push(Keyword {
                    name: None,
                    value,
                    span: Some(self.token_span(kw_start, self.pos - 1)),
                });
            } else if self.at_identifier()
                && matches!(&self.toks[self.pos + 1].tok, Tok::Op(o) if o == "=")
            {
                order.keyword = true;
                let level = kwarg_level(&mut kwargs, !first);
                let kw_start = self.pos;
                let kn = self.keyword_name()?;
                let start = self.pos;
                let value = self.under(level, Self::parse_expr)?;
                self.comma_hint(start)?;
                keywords.push(Keyword {
                    name: Some(kn),
                    value,
                    span: Some(self.token_span(kw_start, self.pos - 1)),
                });
            } else {
                late_order = late_order.or(order.positional().err());
                let start = self.pos;
                let level = if first { raw + 2 } else { raw + 6 };
                let e = self.under(level, Self::parse_named_argument)?;
                // Generator expression as sole argument: f(x for x in xs). With
                // anything else in the call it must have its own parentheses.
                if self.at_comp_for() {
                    // The `genexp` rule, directly under `_raw`.
                    let comps = self.under(raw + 1, Self::parse_comprehension_clauses)?;
                    let alone = args.is_empty() && keywords.is_empty() && self.at_op(")");
                    if !alone {
                        return Err(self.err_span(
                            "Generator expression must be parenthesized",
                            start,
                            self.pos - 1,
                        ));
                    }
                    // The expression's extent is that of the call's parentheses.
                    self.pos += 1;
                    args.push(self.span_from(Expr::GenExp(Box::new(e), comps), start - 1));
                    self.pos -= 1;
                } else {
                    self.comma_hint(start)?;
                    args.push(e);
                }
            }
            if !self.eat_op(",") {
                break;
            }
            if self.at_op(")") && kwargs.is_none() {
                // The positionals' gather tried one more item after the comma.
                self.reach_absent_expression(raw + 7)?;
            }
        }
        self.check_late_order(late_order)?;
        self.expect_op(")")?;
        Ok(Expr::Call {
            func: Box::new(func),
            args,
            keywords,
        })
    }

    /// A subscript — a slice, an index, or a tuple of these — read under the
    /// primary's `_raw` rule (`R`, the current level): `slices` at R+1 and its
    /// `slice` at R+2, whose bounds are `expression`s (the step under one more
    /// group); a tuple's later items are `slice`s three levels further, under
    /// the gather, its loop and their group.
    fn parse_subscript(&mut self) -> Result<Expr, String> {
        let raw = self.level;
        let parse_one = |p: &mut Self, slice: u32| -> Result<Expr, String> {
            // PEP 646: `a[*b]` and `a[1, *b]` unpack into the index tuple.
            if p.eat_op("*") {
                return Ok(Expr::Starred(Box::new(p.under(slice, Self::parse_expr)?)));
            }
            let lo_start = p.pos;
            // A missing bound is still an `expression` pegen tried.
            let lo = if p.at_op(":") {
                p.reach_absent_expression(slice + 1)?;
                None
            } else {
                // `slice: [expression] ':' … | named_expression`: a lone
                // index may be `y := 1`, a slice bound may not.
                let e = p.under(slice, Self::parse_namedexpr)?;
                if p.bare_named_expr(&e, lo_start) && p.at_op(":") {
                    return Err(p.err_here("invalid syntax"));
                }
                Some(Box::new(e))
            };
            if lo.is_some() {
                p.comma_hint(lo_start)?;
            }
            if p.at_op(":") {
                p.advance();
                let hi = if p.at_op(":") || p.at_op("]") || p.at_op(",") {
                    p.reach_absent_expression(slice + 1)?;
                    None
                } else {
                    Some(Box::new(p.under(slice, Self::parse_expr)?))
                };
                let step = if p.eat_op(":") {
                    if p.at_op("]") || p.at_op(",") {
                        p.reach_absent_expression(slice + 2)?;
                        None
                    } else {
                        Some(Box::new(p.under(slice + 1, Self::parse_expr)?))
                    }
                } else {
                    None
                };
                Ok(Expr::Slice { lo, hi, step })
            } else {
                Ok(*lo.unwrap())
            }
        };
        let first = parse_one(self, raw + 2)?;
        if self.at_op(",") {
            let mut items = vec![first];
            while self.eat_op(",") {
                if self.at_op("]") {
                    break;
                }
                items.push(parse_one(self, raw + 5)?);
            }
            Ok(Expr::Tuple(items))
        } else if matches!(first, Expr::Starred(_)) {
            // `a[*b]` indexes with the one-item tuple `(*b,)`.
            Ok(Expr::Tuple(vec![first]))
        } else {
            Ok(first)
        }
    }

    // ── atoms ─────────────────────────────────────────────────────────────
    /// `atom`: one level. Every token but a name, `True`, `False` and `None`
    /// is first tested by the `&(STRING|FSTRING_START|TSTRING_START)`
    /// lookahead, whose `_tmp` rule is one level further, and a string goes on
    /// through `strings`, its `_loop1` and their group to `string`, four.
    fn parse_atom(&mut self) -> Result<Expr, String> {
        let saved = self.rule(1)?;
        let probe = match self.cur() {
            Tok::Name(n) if !is_keyword(n) || matches!(n.as_str(), "True" | "False" | "None") => 0,
            Tok::Ident(_) => 0,
            Tok::Str(_) | Tok::FString(_, _) | Tok::TString(_, _) | Tok::Bytes(_) => 4,
            _ => 1,
        };
        self.reach(self.level + probe)?;
        let e = self.parse_atom_token()?;
        self.level = saved;
        Ok(e)
    }

    fn parse_atom_token(&mut self) -> Result<Expr, String> {
        let line = self.line();
        match self.cur().clone() {
            Tok::Int(n) => {
                self.advance();
                Ok(Expr::Int(n))
            }
            Tok::BigInt(s) => {
                self.advance();
                Ok(Expr::BigInt(s))
            }
            Tok::Float(f) => {
                self.advance();
                Ok(Expr::Float(f))
            }
            Tok::Complex(f) => {
                self.advance();
                Ok(Expr::Complex(f))
            }
            Tok::Str(_) | Tok::FString(_, _) | Tok::TString(_, _) | Tok::Bytes(_) => {
                self.parse_string_group()
            }
            Tok::Name(n) => {
                self.advance();
                match n.as_str() {
                    "None" => Ok(Expr::None),
                    "True" => Ok(Expr::True),
                    "False" => Ok(Expr::False),
                    "lambda" => {
                        self.pos -= 1;
                        self.parse_lambda()
                    }
                    "yield" => {
                        let start = self.pos - 1;
                        // `yield_expr`: where its context put it, else in a
                        // group — `(` `yield_expr` `)`, the group three levels
                        // under the parentheses' `atom`, whose own group is one
                        // further than this atom's.
                        let yield_expr = match self.yield_at.take() {
                            Some((pos, level)) if pos == start => level,
                            _ => self.level + 4,
                        };
                        let e = if self.eat_kw("from") {
                            Expr::YieldFrom(Box::new(self.under(yield_expr, Self::parse_expr)?))
                        } else if self.at_newline()
                            || self.at_op(")")
                            || self.at_op("=")
                            || self.at_op(";")
                            || matches!(self.cur(), Tok::Eof)
                        {
                            Expr::Yield(None)
                        } else {
                            let operand = self.under(yield_expr, Self::parse_exprlist)?;
                            Expr::Yield(Some(Box::new(operand)))
                        };
                        Ok(self.span_from(e, start))
                    }
                    // A reserved word where an atom was expected — a dangling
                    // `except:` / `else:` at statement level, `x = while`, or
                    // `print(pass)`. CPython names none of them: its parser has
                    // no rule left to try and reports the generic message. Every
                    // one of the 27 reserved words was checked against 3.14.6;
                    // all give exactly this.
                    // The keyword itself — already consumed — is what is wrong.
                    _ if is_keyword(&n) => {
                        let _ = line;
                        Err(self.err_span("invalid syntax", self.pos - 1, self.pos - 1))
                    }
                    // A bare name load carries its span so an undefined-name
                    // traceback underlines exactly the name.
                    _ => Ok(self.span_from(Expr::Name(n), self.pos - 1)),
                }
            }
            Tok::Ident(n) => {
                self.advance();
                Ok(self.span_from(Expr::Name(n), self.pos - 1))
            }
            Tok::Op(o) => match o.as_str() {
                "(" | "[" => {
                    let open = self.pos;
                    let e = if o == "(" {
                        self.parse_paren()?
                    } else {
                        self.parse_list()?
                    };
                    // Unpacking an element into the display can raise.
                    Ok(match &e {
                        Expr::Tuple(items) | Expr::List(items)
                            if items.iter().any(|i| matches!(i, Expr::Starred(_))) =>
                        {
                            self.span_from(e, open)
                        }
                        _ => e,
                    })
                }
                "{" => self.parse_brace(),
                "..." => {
                    self.advance();
                    Ok(Expr::Ellipsis)
                }
                // An operator where an atom was expected — CPython's catch-all
                // `invalid syntax` (the token/line live in the traceback header).
                _ => Err(self.err_here("invalid syntax")),
            },
            // Any other token (Newline, Op, keyword) where an atom was expected.
            _ => {
                let _ = line;
                Err(self.err_here("invalid syntax"))
            }
        }
    }

    /// Where the body of the f-string token under the cursor sits in the source,
    /// provided it reads `raw` there. Error positions and carets inside the
    /// string are measured from it.
    fn fstring_origin(&self, raw: &str) -> Option<Origin> {
        let tok = &self.toks[self.pos];
        let body: Vec<char> = raw.chars().collect();
        let breaks = body.iter().filter(|c| **c == '\n').count() as u32;
        let first_line = tok.line;
        let text: Vec<char> = self.lines.get(first_line as usize - 1)?.chars().collect();
        let start = if breaks == 0 {
            // `tok.col` is where the token (its prefix included) starts.
            let mut i = tok.col as usize;
            while text.get(i).is_some_and(char::is_ascii_alphabetic) {
                i += 1;
            }
            let quote = *text.get(i)?;
            let triple = text.get(i + 1) == Some(&quote) && text.get(i + 2) == Some(&quote);
            i + if triple { 3 } else { 1 }
        } else {
            // The body's first line runs to the end of its source line.
            let first: Vec<char> = body.iter().take_while(|c| **c != '\n').copied().collect();
            text.len().checked_sub(first.len())?
        };
        let first_end = body.iter().position(|c| *c == '\n').unwrap_or(body.len());
        (text.get(start..start + first_end)? == &body[..first_end])
            .then(|| Origin::new(first_line, start as u32, &body))
    }

    /// Adjacent string literals concatenate (`"a" "b"` -> `"ab"`).
    fn parse_string_group(&mut self) -> Result<Expr, String> {
        let mut parts: Vec<FStrPart> = Vec::new();
        let mut any_f = false;
        let mut any_t = false;
        let mut any_plain = false;
        let mut byte_acc: Option<Vec<u8>> = None;
        loop {
            match self.cur().clone() {
                Tok::Str(s) => {
                    self.advance();
                    any_plain = true;
                    parts.push(FStrPart::Lit(s));
                }
                Tok::Bytes(b) => {
                    self.advance();
                    byte_acc.get_or_insert_with(Vec::new).extend(b);
                }
                Tok::FString(raw, is_raw) => {
                    // The line the token ends on: its closing quotes.
                    let line = self.toks[self.pos].end_line;
                    let origin = self.fstring_origin(&raw);
                    self.advance();
                    any_f = true;
                    let mut sub =
                        self.parse_fstring(&raw, is_raw, Some(line), origin.as_ref(), 1)?;
                    parts.append(&mut sub);
                }
                Tok::TString(raw, is_raw) => {
                    // The line the token ends on: its closing quotes.
                    let line = self.toks[self.pos].end_line;
                    let origin = self.fstring_origin(&raw);
                    self.advance();
                    any_t = true;
                    let mut sub =
                        self.parse_fstring(&raw, is_raw, Some(line), origin.as_ref(), 1)?;
                    parts.append(&mut sub);
                }
                _ => break,
            }
        }
        // A group must be all-bytes or all-text, and a t-string joins only other
        // t-strings — the pieces produce different types, so there is nothing to
        // concatenate. Both messages are CPython 3.14.6's, and the t-string check
        // runs first because CPython reports `t'a' b'b'` as the t-string error.
        //
        // pythonrs used to accept every one of these silently and produce a
        // value: `'a' b'b'` evaluated to `b'b'` (the text half was dropped on the
        // floor by the early return below) and `t'a' f'b'` to a `Template`.
        if any_t && (any_f || any_plain || byte_acc.is_some()) {
            return Err(
                "SyntaxError: cannot mix t-string literals with string or bytes literals"
                    .to_string(),
            );
        }
        if byte_acc.is_some() && (any_plain || any_f || any_t) {
            return Err("SyntaxError: cannot mix bytes and nonbytes literals".to_string());
        }
        if let Some(b) = byte_acc {
            return Ok(Expr::Bytes(b));
        }
        if any_t {
            Ok(Expr::TString(parts))
        } else if any_f {
            Ok(Expr::FString(parts))
        } else {
            let mut s = String::new();
            for p in parts {
                if let FStrPart::Lit(l) = p {
                    s.push_str(&l);
                }
            }
            Ok(Expr::Str(s))
        }
    }

    /// Expand an f-string body into literal/expression parts.
    /// The pieces of an f-string body. `line` is the line the literal's
    /// closing quotes are on (`None` for a format spec): CPython decodes each
    /// literal piece against the `FSTRING_END` token, so an invalid escape's
    /// `SyntaxWarning` is reported on that line plus the newlines before the
    /// escape within its piece — a piece ending at a field or a doubled brace
    /// (`_PyPegen_decode_fstring_part`).
    fn parse_fstring(
        &self,
        raw: &str,
        is_raw: bool,
        line: Option<u32>,
        origin: Option<&Origin>,
        depth: u32,
    ) -> Result<Vec<FStrPart>, String> {
        let chars: Vec<char> = raw.chars().collect();
        let decode = |seg: &str| match line {
            Some(l) => crate::lexer::decode_escapes_at(seg, is_raw, l),
            None => crate::lexer::decode_escapes(seg, is_raw),
        };
        let mut parts = Vec::new();
        // The literal being built: the decoded pieces so far, and the raw text
        // of the piece in progress.
        let mut acc = String::new();
        let mut seg = String::new();
        let mut has_lit = false;
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if (c == '{' || c == '}') && chars.get(i + 1) == Some(&c) {
                // A doubled brace ends a tokenizer piece, the brace kept.
                seg.push(c);
                acc.push_str(&decode(&seg)?);
                seg.clear();
                has_lit = true;
                i += 2;
                continue;
            }
            if c == '}' {
                return Err(fstring_error("single '}' is not allowed", origin, i, i));
            }
            if c == '{' {
                // `\N{NAME}` named-Unicode escape: the braces belong to the escape,
                // not a replacement field. Absorb `{...}` into the literal so
                // `decode_escapes` resolves the name.
                if crate::lexer::ends_with_named_escape_lead(&seg, is_raw) {
                    seg.push('{');
                    i += 1;
                    while i < chars.len() && chars[i] != '}' {
                        seg.push(chars[i]);
                        i += 1;
                    }
                    if i < chars.len() {
                        seg.push('}');
                        i += 1;
                    }
                    continue;
                }
                if has_lit || !seg.is_empty() {
                    acc.push_str(&decode(&seg)?);
                    parts.push(FStrPart::Lit(std::mem::take(&mut acc)));
                    seg.clear();
                    has_lit = false;
                }
                let Some(close) = fstring_field_end(&chars, i + 1) else {
                    return Err(fstring_error(
                        "expecting '}'",
                        origin,
                        chars.len(),
                        chars.len(),
                    ));
                };
                let field_chars = &chars[i + 1..close];
                let field: String = field_chars.iter().collect();
                let field_origin = origin.map(|o| o.sub(i + 1, field_chars));
                parts.extend(self.build_fstring_field(
                    &field,
                    is_raw,
                    field_origin.as_ref(),
                    depth,
                )?);
                i = close + 1;
            } else {
                seg.push(c);
                i += 1;
            }
        }
        if has_lit || !seg.is_empty() {
            acc.push_str(&decode(&seg)?);
            parts.push(FStrPart::Lit(acc));
        }
        Ok(parts)
    }

    /// One replacement field's text (between its braces): `expr[=][!conv][:spec]`.
    /// `origin` is the (line, column) of its first character, for error
    /// positions; `depth` is how many fields enclose it, counting itself.
    fn build_fstring_field(
        &self,
        field: &str,
        is_raw: bool,
        origin: Option<&Origin>,
        depth: u32,
    ) -> Result<Vec<FStrPart>, String> {
        let chars: Vec<char> = field.chars().collect();
        let (bang, colon) = fstring_field_marks(&chars);
        let text = |a: usize, b: usize| chars[a..b].iter().collect::<String>();
        let expr_end = bang.or(colon).unwrap_or(chars.len());
        let expr0 = text(0, expr_end);

        // `{expr=}` debug form (PEP 501): the source text up to and including the
        // `=` (plus following whitespace) is emitted literally, then the value.
        // With neither a conversion nor a format spec the value uses `repr`.
        let mut debug_prefix: Option<String> = None;
        let mut expr_src: &str = &expr0;
        let mut debug_at = None;
        if let Some(eq) = find_debug_eq(&expr0) {
            if expr0[eq + 1..].trim().is_empty() {
                debug_prefix = Some(expr0.clone());
                expr_src = &expr0[..eq];
                debug_at = Some(expr0[..eq].chars().count());
            }
        }

        // The character that ended the (empty) expression, for the message.
        if expr_src.trim().is_empty() {
            let (at, ch) = match (debug_at, bang, colon) {
                (Some(i), _, _) => (i, '='),
                (_, Some(i), _) => (i, '!'),
                (_, _, Some(i)) => (i, ':'),
                _ => (chars.len(), '}'),
            };
            return Err(fstring_error(
                &format!("valid expression required before '{ch}'"),
                origin,
                at,
                at + 1,
            ));
        }

        let mut conv: Option<char> = None;
        if let Some(b) = bang {
            let after = text(b + 1, colon.unwrap_or(chars.len()));
            let named = after.trim_end();
            let n = named.chars().count();
            if after.is_empty() {
                return Err(fstring_error(
                    "missing conversion character",
                    origin,
                    b + 1,
                    b + 2,
                ));
            }
            if after.starts_with(char::is_whitespace) {
                return Err(fstring_error(
                    "conversion type must come right after the exclamation mark",
                    origin,
                    b,
                    b + 1 + n,
                ));
            }
            // The conversion is one NAME token. A NAME other than `s`/`r`/`a` is
            // refused as such whatever follows it; after a valid one, anything
            // but blanks must be the `:` or `}` the grammar expects next
            // (`{x!r=}`).
            let name_len = after
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .count();
            let name: String = after.chars().take(name_len).collect();
            if name_len > 0 && !matches!(name.as_str(), "s" | "r" | "a") {
                return Err(fstring_error(
                    &format!("invalid conversion character '{name}': expected 's', 'r', or 'a'"),
                    origin,
                    b + 1,
                    b + 1 + name_len,
                ));
            }
            if name_len > 0 {
                let blanks = after
                    .chars()
                    .skip(name_len)
                    .take_while(|c| c.is_whitespace())
                    .count();
                if name_len + blanks < after.chars().count() {
                    let at = b + 1 + name_len + blanks;
                    return Err(fstring_error("expecting ':' or '}'", origin, at, at + 1));
                }
            }
            conv = match named {
                "s" | "r" | "a" => named.chars().next(),
                _ => {
                    return Err(fstring_error(
                        &format!(
                            "invalid conversion character '{named}': expected 's', 'r', or 'a'"
                        ),
                        origin,
                        b + 1,
                        b + 1 + n,
                    ))
                }
            };
        }

        // The format spec is itself a mini joined-string, so a nested
        // replacement field (`{w}` in `{x:{w}.2f}`) is evaluated at run time and
        // spliced into the spec.
        let mut spec: Vec<FStrPart> = Vec::new();
        if let Some(cs) = colon {
            if depth >= 3 {
                return Err(fstring_error(
                    "expressions nested too deeply",
                    origin,
                    cs,
                    cs,
                ));
            }
            let spec_chars = &chars[cs + 1..];
            let spec_origin = origin.map(|o| o.sub(cs + 1, spec_chars));
            spec = self.parse_fstring(
                &text(cs + 1, chars.len()),
                is_raw,
                None,
                spec_origin.as_ref(),
                depth + 1,
            )?;
        }
        // A debug field with neither conversion nor format spec defaults to repr.
        if debug_prefix.is_some() && conv.is_none() && spec.is_empty() {
            conv = Some('r');
        }
        // A t-string's `Interpolation.expression` is the field's text as
        // written, surrounding whitespace included (`t"{ a = }"` gives `' a '`).
        let written = expr_src;
        let expr_src = expr_src.trim();
        // `lambda` ends at the first top-level `:`, which here starts the spec.
        if colon.is_some() && is_lambda_head(expr_src) {
            let start = expr0.chars().count() - expr0.trim_start().chars().count();
            return Err(fstring_error(
                "lambda expressions are not allowed without parentheses",
                origin,
                start,
                colon.map_or(start, |c| c + 1),
            ));
        }
        // pegen reads the field as `fstring_replacement_field` → `annotated_rhs`
        // → `star_expressions` → `star_expression` → `expression`, eleven levels
        // under the f-string's `atom` (the current level); read here as the
        // parenthesized statement `(field)`, the expression lands eighteen
        // levels under the module, so the module starts seven above the atom.
        // The parenthesized text is padded so every token lands on the line and
        // column it has in the source: spans and positions in it are then true
        // ones, and a runtime error in the expression carets the right place.
        let lead = expr0.chars().count() - expr0.trim_start().chars().count();
        // A comment in the expression runs to its line's end, so the closing
        // parenthesis goes on a line of its own.
        let close = if expr_src.contains('#') { "\n)" } else { ")" };
        let padded = match origin {
            Some(o) => {
                let (line, col) = o.locate(lead);
                format!(
                    "{}({}{expr_src}{close}",
                    "\n".repeat(line as usize - 1),
                    " ".repeat(col as usize - 1)
                )
            }
            None => format!("({expr_src}{close}"),
        };
        let sub = parse_source(&padded, self.level.saturating_sub(7))
            .map_err(|e| fstring_sub_error(e, origin, lead, expr_src))?;
        let expr = match sub.into_iter().next() {
            Some(Stmt {
                kind: StmtKind::Expr(e),
                ..
            }) => e,
            _ => return Err(format!("f-string: invalid expression {{{expr_src}}}")),
        };
        // `{` sits one column before the field's text, `}` one past its end.
        let span = origin.map_or(Span::NONE, |o| {
            let ((line, open), (end_line, close)) = (o.locate(0), o.locate(chars.len()));
            Span {
                line,
                end_line,
                start: open - 1,
                end: close + 1,
                ..Span::NONE
            }
        });
        let mut out = Vec::with_capacity(2);
        if let Some(pre) = debug_prefix {
            out.push(FStrPart::Lit(pre));
        }
        out.push(FStrPart::Expr {
            expr: Box::new(expr),
            src: written.to_string(),
            conv,
            spec,
            span,
        });
        Ok(out)
    }

    /// `(...)` — parenthesized expr, tuple, or generator expression.
    ///
    /// Read under the `atom` rule (`A`, the current level). pegen tries
    /// `tuple` first, through `(tuple | group | genexp)`'s group: its first
    /// item is a `star_named_expression` under one more group, at A+4, so the
    /// first item's `named_expression` is at A+5 whatever the parentheses turn
    /// out to hold; a tuple's second item is one level further (under
    /// `star_named_expressions`' gather) and the rest two (under its loop).
    fn parse_paren(&mut self) -> Result<Expr, String> {
        let atom = self.level;
        let open = self.pos;
        self.advance(); // (
        if self.eat_op(")") {
            // `tuple`'s first item, tried at the `)`.
            self.reach_absent_expression(atom + 6)?;
            return Ok(Expr::Tuple(Vec::new()));
        }
        let start = self.pos;
        if self.at_kw("yield") {
            // `group`'s `(yield_expr | named_expression)`.
            self.yield_at = Some((self.pos, atom + 4));
        }
        let first = self.under(atom + 4, Self::parse_star_named)?;
        let first_end = self.pos - 1;
        if self.at_comp_for() {
            // The `genexp` rule, under the group.
            let comps = self.under(atom + 2, Self::parse_comprehension_clauses)?;
            self.starred_comprehension_item(&first, start, first_end)?;
            self.expect_op(")")?;
            return Ok(self.span_from(Expr::GenExp(Box::new(first), comps), start - 1));
        }
        self.comma_hint(start)?;
        if self.at_op(",") {
            let mut items = vec![first];
            while self.eat_op(",") {
                let level = if items.len() == 1 { atom + 6 } else { atom + 7 };
                if self.at_op(")") {
                    self.reach_absent_expression(level + 2)?;
                    break;
                }
                let start = self.pos;
                items.push(self.under(level, Self::parse_star_named)?);
                self.comma_hint(start)?;
            }
            self.expect_op(")")?;
            return Ok(Expr::Tuple(items));
        }
        self.expect_op(")")?;
        let (line, col) = self.node_start(start, self.pos - 1);
        self.groups.insert(open, (self.pos - 1, line, col));
        Ok(first)
    }

    /// `[...]` — list display or list comprehension.
    ///
    /// Read under the `atom` rule (`A`): `(list | listcomp)`'s group at A+1,
    /// `list` at A+2, then `star_named_expressions` and its gather, so the
    /// first item's `named_expression` is at A+6 and the rest, under the
    /// gather's loop, at A+7.
    fn parse_list(&mut self) -> Result<Expr, String> {
        let atom = self.level;
        let open = self.pos;
        self.advance(); // [
        if self.eat_op("]") {
            self.reach_absent_expression(atom + 7)?;
            return Ok(Expr::List(Vec::new()));
        }
        let start = self.pos;
        let first = self.under(atom + 5, Self::parse_star_named)?;
        let first_end = self.pos - 1;
        if self.at_comp_for() {
            // The `listcomp` rule, under the group.
            let comps = self.under(atom + 2, Self::parse_comprehension_clauses)?;
            self.starred_comprehension_item(&first, start, first_end)?;
            self.expect_op("]")?;
            // Its extent locates the symbol table's errors.
            return Ok(self.span_from(Expr::ListComp(Box::new(first), comps), open));
        }
        self.comma_hint(start)?;
        let mut items = vec![first];
        while self.eat_op(",") {
            if self.at_op("]") {
                self.reach_absent_expression(atom + 8)?;
                break;
            }
            let start = self.pos;
            items.push(self.under(atom + 6, Self::parse_star_named)?);
            self.comma_hint(start)?;
        }
        self.expect_op("]")?;
        Ok(Expr::List(items))
    }

    /// `{...}` — dict/set display or comprehension, with the whole display as
    /// its caret span. A display raises on an unhashable element (`{[1]: 2}`),
    /// and CPython underlines the display; a comprehension raises from inside
    /// its own hidden function, so it is left unwrapped.
    fn parse_brace(&mut self) -> Result<Expr, String> {
        let open = self.pos;
        let e = self.parse_brace_display()?;
        Ok(match e {
            // A comprehension's extent locates the symbol table's errors.
            Expr::Dict(_) | Expr::Set(_) | Expr::DictComp(..) | Expr::SetComp(..) => {
                self.span_from(e, open)
            }
            other => other,
        })
    }

    /// Read under the `atom` rule (`A`). pegen tries `dict` first, through
    /// `(dict | set | dictcomp | setcomp)`'s group: `double_starred_kvpairs`,
    /// its gather, `double_starred_kvpair` and `kvpair` put the first key and
    /// value at A+7 (and a set's first item, read there as a would-be key);
    /// later pairs, under the gather's loop, at A+8. A set's later items are
    /// `set` → `star_named_expressions` → gather → loop, `named_expression`
    /// at A+7.
    fn parse_brace_display(&mut self) -> Result<Expr, String> {
        let atom = self.level;
        self.advance(); // {
        if self.eat_op("}") {
            // `kvpair`'s key, tried at the `}`.
            self.reach_absent_expression(atom + 7)?;
            return Ok(Expr::Dict(Vec::new()));
        }
        // `**mapping` spread implies dict.
        if self.eat_op("**") {
            let star = self.pos - 1;
            let v = self.under(atom + 5, Self::parse_expr)?;
            if self.at_comp_for() {
                self.under(atom + 2, Self::parse_comprehension_clauses)?;
                if self.at_op("}") {
                    return Err(self.err_span(
                        "dict unpacking cannot be used in dict comprehension",
                        star,
                        star,
                    ));
                }
            }
            let mut pairs = vec![(None, v)];
            while self.eat_op(",") {
                if self.at_op("}") {
                    break;
                }
                if self.eat_op("**") {
                    pairs.push((None, self.under(atom + 6, Self::parse_expr)?));
                } else {
                    let k = self.under(atom + 7, Self::parse_expr)?;
                    self.expect_op(":")?;
                    pairs.push((Some(k), self.under(atom + 7, Self::parse_expr)?));
                }
            }
            self.expect_op("}")?;
            return Ok(Expr::Dict(pairs));
        }
        let first_start = self.pos;
        let first = self.under(atom + 5, Self::parse_star_named)?;
        let first_end = self.pos - 1;
        if self.at_op(":") {
            // dict — whose key is an `expression`, never a bare `k := v`.
            if self.bare_named_expr(&first, first_start) {
                return Err(self.err_here("invalid syntax"));
            }
            self.advance();
            let v = self.under(atom + 6, Self::parse_expr)?;
            if self.at_comp_for() {
                // The `dictcomp` rule, under the group.
                let comps = self.under(atom + 2, Self::parse_comprehension_clauses)?;
                self.expect_op("}")?;
                return Ok(Expr::DictComp(Box::new(first), Box::new(v), comps));
            }
            let mut pairs = vec![(Some(first), v)];
            while self.eat_op(",") {
                if self.at_op("}") {
                    self.reach_absent_expression(atom + 8)?;
                    break;
                }
                if self.eat_op("**") {
                    pairs.push((None, self.under(atom + 6, Self::parse_expr)?));
                    continue;
                }
                let k_start = self.pos;
                let k = self.under(atom + 7, Self::parse_expr)?;
                if !self.at_op(":") {
                    // `invalid_double_starred_kvpairs`: a key with no value,
                    // located at the key with no end.
                    let t = &self.toks[k_start];
                    return Err(at_pos(
                        "SyntaxError: ':' expected after dictionary key",
                        t.line,
                        t.col as i64 + 1,
                        t.line,
                        0,
                    ));
                }
                self.advance();
                pairs.push((Some(k), self.under(atom + 7, Self::parse_expr)?));
            }
            self.expect_op("}")?;
            Ok(Expr::Dict(pairs))
        } else if self.at_comp_for() {
            // The `setcomp` rule, under the group.
            let comps = self.under(atom + 2, Self::parse_comprehension_clauses)?;
            self.starred_comprehension_item(&first, first_start, first_end)?;
            self.expect_op("}")?;
            Ok(Expr::SetComp(Box::new(first), comps))
        } else {
            self.comma_hint(first_start)?;
            let mut items = vec![first];
            while self.eat_op(",") {
                if self.at_op("}") {
                    self.reach_absent_expression(atom + 8)?;
                    break;
                }
                let start = self.pos;
                items.push(self.under(atom + 6, Self::parse_star_named)?);
                self.comma_hint(start)?;
            }
            self.expect_op("}")?;
            Ok(Expr::Set(items))
        }
    }

    /// Whether the cursor is at the start of a comprehension clause: a `for`, or
    /// an `async for` (an asynchronous comprehension).
    fn at_comp_for(&self) -> bool {
        self.at_kw("for") || self.at_kw("async")
    }

    /// The `for`/`if` clauses of a comprehension, read under the comprehension's
    /// own rule (`genexp`, `listcomp`, …; the current level `C`):
    /// `for_if_clauses` and its `_loop1` put each `for_if_clause` at C+3, whose
    /// iterable is a `disjunction` directly under it and whose conditions are
    /// `disjunction`s under the `('if' disjunction)*` loop and group.
    fn parse_comprehension_clauses(&mut self) -> Result<Vec<Comprehension>, String> {
        let clause = self.level + 3;
        let mut comps = Vec::new();
        while self.at_kw("for") || self.at_kw("async") {
            let is_async = self.eat_kw("async");
            self.advance(); // for
            let start = self.pos;
            let target = self.parse_target_tuple()?;
            self.check_for_target(&target, start, true)?;
            self.advance(); // in
            let iter = self.under(clause, Self::parse_or)?;
            let mut ifs = Vec::new();
            while self.at_kw("if") {
                self.advance();
                ifs.push(self.under(clause + 2, Self::parse_or)?);
            }
            comps.push(Comprehension {
                target: Box::new(target),
                iter: Box::new(iter),
                ifs,
                is_async,
            });
        }
        Ok(comps)
    }
}

/// Where an f-string body (or a piece of it) sits in the source: the line and
/// 0-based column of its first character, and where its own line breaks fall,
/// so any character index inside it can be located. Error positions and caret
/// spans inside an f-string are measured from it.
#[derive(Clone)]
struct Origin {
    line: u32,
    col: u32,
    breaks: Vec<usize>,
}

impl Origin {
    fn new(line: u32, col: u32, text: &[char]) -> Origin {
        let breaks = text
            .iter()
            .enumerate()
            .filter(|(_, c)| **c == '\n')
            .map(|(i, _)| i)
            .collect();
        Origin { line, col, breaks }
    }

    /// The (line, 0-based column) of character `idx`.
    fn locate(&self, idx: usize) -> (u32, u32) {
        let n = self.breaks.iter().take_while(|&&b| b < idx).count();
        if n == 0 {
            (self.line, self.col + idx as u32)
        } else {
            (self.line + n as u32, (idx - self.breaks[n - 1] - 1) as u32)
        }
    }

    /// The origin of `text`, which starts at character `idx` of this one.
    fn sub(&self, idx: usize, text: &[char]) -> Origin {
        let (line, col) = self.locate(idx);
        Origin::new(line, col, text)
    }
}

/// A positioned f-string syntax error. `from`/`to` are character indices into
/// the string body, whose first character sits at `origin`; `to` is the offset
/// one past the span's last character, as CPython's `end_offset` is.
fn fstring_error(msg: &str, origin: Option<&Origin>, from: usize, to: usize) -> String {
    let text = format!("SyntaxError: f-string: {msg}");
    match origin {
        Some(o) => {
            let (l1, c1) = o.locate(from);
            let (l2, c2) = o.locate(to);
            at_pos(&text, l1, c1 as i64 + 1, l2, c2 as i64 + 1)
        }
        None => text,
    }
}

/// Re-word and re-position a syntax error found parsing a field's expression
/// (read at its true source position, inside parentheses). `origin` is the
/// field's, `lead..lead + len` the expression's characters within it. CPython
/// words only some of these with the `f-string:` prefix, and says the field is
/// missing its `=`/`!`/`:`/`}` where the expression just stops making sense.
fn fstring_sub_error(err: String, origin: Option<&Origin>, lead: usize, expr: &str) -> String {
    let len = expr.chars().count();
    if err == TOO_COMPLEX {
        return err;
    }
    let (msg, pos) = split_syntax_error(&err);
    let inner = msg.strip_prefix("SyntaxError: ").unwrap_or(msg);
    let inner = if inner == "invalid syntax" {
        "f-string: expecting '=', or '!', or ':', or '}'".to_string()
    } else if inner.starts_with("unmatched '") {
        format!("f-string: {inner}")
    } else {
        inner.to_string()
    };
    let text = format!("SyntaxError: {inner}");
    let (Some(origin), Some(p)) = (origin, pos) else {
        return text;
    };
    // The wrapping `)` stands for the end of the expression, where CPython
    // points at the expression's last TOKEN: a one-character one, or an
    // operator such as the `!=` of `{x!=}`.
    let (end_line, end_col) = origin.locate(lead + len);
    if p.lineno == Some(end_line as i64) && p.offset == Some(end_col as i64 + 1) && len > 0 {
        const MULTI: &[&str] = &[
            "**=", "//=", ">>=", "<<=", "!=", "==", "<=", ">=", "**", "//", "<<", ">>", "->", ":=",
            "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "@=",
        ];
        let tok = MULTI
            .iter()
            .find(|op| expr.ends_with(*op))
            .map_or(1, |op| op.len());
        let (l, c) = origin.locate(lead + len - tok);
        let width = if inner.starts_with("f-string: unmatched") {
            0
        } else {
            tok
        };
        return at_pos(&text, l, c as i64 + 1, l, c as i64 + 1 + width as i64);
    }
    // A stray closer is a point, not a span.
    match (p.lineno, p.offset, p.end_lineno, p.end_offset) {
        (Some(l), Some(o), Some(el), Some(eo)) if inner.starts_with("f-string: unmatched") => {
            let _ = (el, eo);
            at_pos(&text, l as u32, o, l as u32, o)
        }
        (Some(l), Some(o), Some(el), Some(eo)) => at_pos(&text, l as u32, o, el as u32, eo),
        _ => text,
    }
}

/// Whether `expr` begins with the `lambda` keyword.
fn is_lambda_head(expr: &str) -> bool {
    expr.strip_prefix("lambda")
        .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
}

/// Skip the string literal opening at `chars[i]`, returning the index just
/// past its closing quote, or `None` if it never closes.
fn skip_string_literal(chars: &[char], mut i: usize) -> Option<usize> {
    let q = chars[i];
    let triple = chars.get(i + 1) == Some(&q) && chars.get(i + 2) == Some(&q);
    let n = if triple { 3 } else { 1 };
    i += n;
    loop {
        match chars.get(i)? {
            '\\' => i += 2,
            &d if d == q
                && (!triple || (chars.get(i + 1) == Some(&q) && chars.get(i + 2) == Some(&q))) =>
            {
                return Some(i + n)
            }
            _ => i += 1,
        }
    }
}

/// The index of the `}` closing the replacement field whose text starts at
/// `start` (just past its `{`). Strings in the expression are skipped whole and
/// brackets nest; after the top-level `:` the rest is a format spec, where
/// quotes are plain characters and a `{` opens a nested field.
fn fstring_field_end(chars: &[char], start: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut in_spec = false;
    let mut i = start;
    while i < chars.len() {
        let c = chars[i];
        if !in_spec && (c == '\'' || c == '"') {
            i = skip_string_literal(chars, i)?;
            continue;
        }
        if !in_spec && c == '#' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        match c {
            '(' | '[' if !in_spec => depth += 1,
            ')' | ']' if !in_spec => depth -= 1,
            '{' if in_spec => i = fstring_field_end(chars, i + 1)?,
            '{' => depth += 1,
            '}' if !in_spec && depth > 0 => depth -= 1,
            '}' => return Some(i),
            ':' if !in_spec && depth == 0 => in_spec = true,
            _ => {}
        }
        i += 1;
    }
    None
}

/// The character indices of a field's top-level `!` (a conversion, not `!=`)
/// and of the `:` that starts its format spec.
fn fstring_field_marks(chars: &[char]) -> (Option<usize>, Option<usize>) {
    let mut depth = 0i32;
    let mut bang = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' || c == '"' {
            match skip_string_literal(chars, i) {
                Some(next) => {
                    i = next;
                    continue;
                }
                None => break,
            }
        }
        if c == '#' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            '!' if depth == 0 && bang.is_none() && chars.get(i + 1) != Some(&'=') => bang = Some(i),
            ':' if depth == 0 => return (bang, Some(i)),
            _ => {}
        }
        i += 1;
    }
    (bang, None)
}

/// Locate the `=` debug marker in an f-string field: the first top-level
/// standalone `=` that is not part of `==`/`!=`/`<=`/`>=`/`:=` and appears
/// before any top-level `:` (format spec). Tracks bracket depth and string
/// literals so a `=`/`:` inside `f(a=1)`, `d[i:j]`, or `"a=b"` is ignored.
fn find_debug_eq(field: &str) -> Option<usize> {
    let bytes = field.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match c {
            b'\'' | b'"' => quote = Some(c),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            // A top-level `:` starts the format spec; a debug `=` must precede it.
            b':' if depth == 0 => return None,
            b'=' if depth == 0 => {
                let next = bytes.get(i + 1).copied();
                let prev = if i > 0 {
                    bytes.get(i - 1).copied()
                } else {
                    None
                };
                let is_eqeq = next == Some(b'=');
                let is_cmp = matches!(
                    prev,
                    Some(b'=') | Some(b'!') | Some(b'<') | Some(b'>') | Some(b':')
                );
                if !is_eqeq && !is_cmp {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn augassign_op(o: &str) -> Option<BinOp> {
    Some(match o {
        "+=" => BinOp::Add,
        "-=" => BinOp::Sub,
        "*=" => BinOp::Mul,
        "/=" => BinOp::Div,
        "//=" => BinOp::FloorDiv,
        "%=" => BinOp::Mod,
        "**=" => BinOp::Pow,
        "&=" => BinOp::BitAnd,
        "|=" => BinOp::BitOr,
        "^=" => BinOp::BitXor,
        "<<=" => BinOp::Shl,
        ">>=" => BinOp::Shr,
        "@=" => BinOp::MatMul,
        _ => return None,
    })
}

/// `e` without the source-span wrapper the parser puts on some expressions.
fn unspan(e: &Expr) -> &Expr {
    match e {
        Expr::Spanned(inner, _) => unspan(inner),
        other => other,
    }
}

/// What CPython calls an expression in a message (`_PyPegen_get_expr_name`).
fn expr_name(e: &Expr) -> &'static str {
    match unspan(e) {
        Expr::None => "None",
        Expr::True => "True",
        Expr::False => "False",
        Expr::Ellipsis => "ellipsis",
        Expr::Int(_)
        | Expr::BigInt(_)
        | Expr::Float(_)
        | Expr::Complex(_)
        | Expr::Str(_)
        | Expr::Bytes(_) => "literal",
        Expr::FString(_) => "f-string expression",
        Expr::TString(_) => "t-string expression",
        Expr::Name(_) => "name",
        Expr::List(_) => "list",
        Expr::Tuple(_) => "tuple",
        Expr::Set(_) => "set display",
        Expr::Dict(_) => "dict literal",
        Expr::Starred(_) => "starred",
        Expr::Compare(..) => "comparison",
        Expr::IfExp { .. } => "conditional expression",
        Expr::Call { .. } => "function call",
        Expr::Attribute(..) => "attribute",
        Expr::Subscript(..) => "subscript",
        Expr::Slice { .. } => "slice",
        Expr::Lambda { .. } => "lambda",
        Expr::ListComp(..) => "list comprehension",
        Expr::SetComp(..) => "set comprehension",
        Expr::DictComp(..) => "dict comprehension",
        Expr::GenExp(..) => "generator expression",
        Expr::Yield(_) | Expr::YieldFrom(_) => "yield expression",
        Expr::Await(_) => "await expression",
        Expr::NamedExpr(..) => "named expression",
        _ => "expression",
    }
}
