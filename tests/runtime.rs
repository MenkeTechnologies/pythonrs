//! Headless tests for the Tier-0 runtime surface: `sys.argv`, `__name__`/
//! `__file__`, `sys.exit`/`SystemExit` exit codes, the `sys` module completeness,
//! and uncaught-exception tracebacks. Expected values are what CPython 3.14
//! produces for the same program/invocation.

use pythonrs::{eval_str, host, run_program_report};

/// Run `src` as a top-level program with the given argv, then return the `repr`
/// of global `name`.
fn g_with_argv(src: &str, argv: &[&str], name: &str) -> String {
    let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
    let r = run_program_report(src, argv, None, "<string>", true);
    assert_eq!(
        r.exit_code, 0,
        "program should exit 0, got stderr {:?}",
        r.stderr
    );
    host::with_host(|h| {
        let v = h
            .read_global(name)
            .unwrap_or_else(|| panic!("global {name} unbound"));
        h.repr_of(&v)
    })
}

/// Run `src`, then return the `repr` of global `name`.
fn g(src: &str, name: &str) -> String {
    eval_str(src).expect("program should run without error");
    host::with_host(|h| {
        let v = h
            .read_global(name)
            .unwrap_or_else(|| panic!("global {name} unbound"));
        h.repr_of(&v)
    })
}

#[test]
fn sys_argv_command_form() {
    // `python -c '…' a b` → sys.argv == ['-c', 'a', 'b'].
    assert_eq!(
        g_with_argv("import sys\nx = sys.argv", &["-c", "a", "b"], "x"),
        "['-c', 'a', 'b']"
    );
}

#[test]
fn sys_argv_script_form() {
    // `python script.py x y` → sys.argv[0] is the path as typed.
    assert_eq!(
        g_with_argv("import sys\nx = sys.argv", &["script.py", "x", "y"], "x"),
        "['script.py', 'x', 'y']"
    );
}

#[test]
fn name_is_main_at_top_level() {
    assert_eq!(g("n = __name__", "n"), "'__main__'");
}

#[test]
fn name_main_guard_runs() {
    // The canonical entry idiom must fire at the top level.
    assert_eq!(
        g(
            "ran = False\nif __name__ == '__main__':\n    ran = True",
            "ran"
        ),
        "True"
    );
}

#[test]
fn file_global_set_for_file_run() {
    let r = run_program_report(
        "x = __file__",
        vec!["s.py".into()],
        Some("/tmp/s.py".into()),
        "/tmp/s.py",
        true,
    );
    assert_eq!(r.exit_code, 0);
    let repr = host::with_host(|h| h.repr_of(&h.read_global("x").unwrap()));
    assert_eq!(repr, "'/tmp/s.py'");
}

#[test]
fn sys_exit_int_sets_exit_code() {
    let r = run_program_report(
        "import sys\nsys.exit(3)",
        vec![String::new()],
        None,
        "<string>",
        true,
    );
    assert_eq!(r.exit_code, 3);
    assert_eq!(r.stderr, None);
}

#[test]
fn sys_exit_string_writes_message_exit_1() {
    let r = run_program_report(
        "import sys\nsys.exit('bad')",
        vec![String::new()],
        None,
        "<string>",
        true,
    );
    assert_eq!(r.exit_code, 1);
    assert_eq!(r.stderr.as_deref(), Some("bad\n"));
}

#[test]
fn sys_exit_none_is_zero() {
    let r = run_program_report(
        "import sys\nsys.exit()",
        vec![String::new()],
        None,
        "<string>",
        true,
    );
    assert_eq!(r.exit_code, 0);
    assert_eq!(r.stderr, None);
}

#[test]
fn builtin_exit_int_sets_exit_code() {
    // `exit(2)` (site.Quitter) is equivalent to `sys.exit(2)`.
    let r = run_program_report("exit(2)", vec![String::new()], None, "<string>", true);
    assert_eq!(r.exit_code, 2);
    assert_eq!(r.stderr, None);
}

#[test]
fn builtin_quit_none_is_zero() {
    let r = run_program_report("quit()", vec![String::new()], None, "<string>", true);
    assert_eq!(r.exit_code, 0);
    assert_eq!(r.stderr, None);
}

#[test]
fn builtin_exit_string_writes_message_exit_1() {
    let r = run_program_report("exit('bad')", vec![String::new()], None, "<string>", true);
    assert_eq!(r.exit_code, 1);
    assert_eq!(r.stderr.as_deref(), Some("bad\n"));
}

#[test]
fn raise_system_exit_with_code() {
    let r = run_program_report(
        "raise SystemExit(5)",
        vec![String::new()],
        None,
        "<string>",
        true,
    );
    assert_eq!(r.exit_code, 5);
    assert_eq!(r.stderr, None);
}

#[test]
fn system_exit_is_catchable() {
    // `except SystemExit as e: e.code` sees the exit argument.
    assert_eq!(
        g(
            "import sys\ntry:\n    sys.exit(2)\nexcept SystemExit as e:\n    c = e.code",
            "c"
        ),
        "2"
    );
}

#[test]
fn sys_version_info_namedtuple() {
    assert_eq!(
        g("import sys\nv = sys.version_info", "v"),
        "sys.version_info(major=3, minor=14, micro=6, releaselevel='final', serial=0)"
    );
    assert_eq!(
        g("import sys\nv = tuple(sys.version_info)", "v"),
        "(3, 14, 6, 'final', 0)"
    );
    assert_eq!(g("import sys\nv = sys.version_info[0]", "v"), "3");
}

#[test]
fn sys_scalars_present() {
    assert_eq!(g("import sys\nx = sys.maxsize", "x"), "9223372036854775807");
    assert_eq!(g("import sys\nx = type(sys.path).__name__", "x"), "'list'");
    assert_eq!(g("import sys\nx = sys.getrecursionlimit()", "x"), "1000");
    // sys.version reports the emulated CPython, not pythonrs's crate version.
    assert_eq!(g("import sys\nx = sys.version[:6]", "x"), "'3.14.6'");
}

/// One helper: run `src` as `/t.py`, expect exit 1, return the traceback.
fn traceback_of(src: &str) -> String {
    let r = run_program_report(
        src,
        vec!["t.py".into()],
        Some("/t.py".into()),
        "/t.py",
        true,
    );
    assert_eq!(r.exit_code, 1);
    r.stderr.expect("expected a traceback on stderr")
}

/// CPython's `ast.BinOp` anchor runs one character past a one-character
/// operator when the next character precedes the right operand's AST position,
/// which happens only for a parenthesized group: the group has no node, so the
/// position is inside the parentheses. A tuple display or a group followed by
/// more of the operand keeps the bare operator.
#[test]
fn binop_anchor_reaches_into_a_parenthesized_right_operand() {
    let caret_rows = |src: &str| {
        let tb = traceback_of(src);
        let lines: Vec<&str> = tb.lines().collect();
        format!("{}\n{}", lines[2], lines[3])
    };
    assert_eq!(
        caret_rows("x = 1+(\"a\")\n"),
        "    x = 1+(\"a\")\n        ~^^~~~~"
    );
    assert_eq!(
        caret_rows("x = 1 -((\"a\"))\n"),
        "    x = 1 -((\"a\"))\n        ~~^^~~~~~~"
    );
    assert_eq!(
        caret_rows("x = 1+(\"a\",)\n"),
        "    x = 1+(\"a\",)\n        ~^~~~~~~"
    );
    assert_eq!(
        caret_rows("x = 1+(\"a\")*2\n"),
        "    x = 1+(\"a\")*2\n        ~^~~~~~~~"
    );
}

/// A method call whose callee lookup fails carets the attribute (`recv.name`),
/// never omitted, where a failure in the call itself carets the whole call —
/// whether the lookup ran before the arguments or fused into the call, and for
/// a call spanning lines. Byte-for-byte CPython 3.14.
#[test]
fn a_failed_method_lookup_carets_the_attribute() {
    let caret_rows = |src: &str| {
        let tb = traceback_of(src);
        let lines: Vec<&str> = tb.lines().collect();
        format!("{}\n{}", lines[lines.len() - 3], lines[lines.len() - 2])
    };
    let k = "class K: pass\nk = K()\n";
    assert_eq!(
        caret_rows(&format!("{k}k.missing()\n")),
        "    k.missing()\n    ^^^^^^^^^"
    );
    assert_eq!(
        caret_rows(&format!("{k}x = k.missing()\n")),
        "    x = k.missing()\n        ^^^^^^^^^"
    );
    assert_eq!(
        caret_rows(&format!("{k}x = 1\nprint(k.missing(x+1, 2))\n")),
        "    print(k.missing(x+1, 2))\n          ^^^^^^^^^"
    );
    assert_eq!(
        caret_rows("print([].nope(1))\n"),
        "    print([].nope(1))\n          ^^^^^^^"
    );
    assert_eq!(
        caret_rows(&format!("{k}print(k.missing(\n   1))\n")),
        "    print(k.missing(\n          ^^^^^^^^^"
    );
    // A failure INSIDE the method still carets the call.
    assert_eq!(
        caret_rows("print([].index(1))\n"),
        "    print([].index(1))\n          ~~~~~~~~^^^"
    );
}

#[test]
fn caret_anchor_shapes() {
    // CPython 3.11+ fine-grained caret anchors, byte-for-byte:
    // a subscript underlines its brackets (`~^^^`), a binary op its operator
    // (`~~^~~`), and an attribute error whose span covers the whole displayed
    // line draws no caret at all.
    assert_eq!(
        traceback_of("x = [1, 2]\nprint(x[9])\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 2, in <module>\n",
            "    print(x[9])\n",
            "          ~^^^\n",
            "IndexError: list index out of range\n",
        )
    );
    assert_eq!(
        traceback_of("a = 1\nb = \"z\"\nc = a + b\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 3, in <module>\n",
            "    c = a + b\n",
            "        ~~^~~\n",
            "TypeError: unsupported operand type(s) for +: 'int' and 'str'\n",
        )
    );
    // Whole-line attribute span → caret omitted (matches CPython).
    assert_eq!(
        traceback_of("v = None\nv.attr\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 2, in <module>\n",
            "    v.attr\n",
            "AttributeError: 'NoneType' object has no attribute 'attr'\n",
        )
    );
}

#[test]
fn caret_call_value_suppressed() {
    // CPython omits the caret when an `x = f(...)` / `return f(...)` call raises;
    // the same `int("z")` inside a bare expression IS anchored.
    assert_eq!(
        traceback_of("y = int(\"z\")\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 1, in <module>\n",
            "    y = int(\"z\")\n",
            "ValueError: invalid literal for int() with base 10: 'z'\n",
        )
    );
    assert_eq!(
        traceback_of("int(\"z\")\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 1, in <module>\n",
            "    int(\"z\")\n",
            "    ~~~^^^^^\n",
            "ValueError: invalid literal for int() with base 10: 'z'\n",
        )
    );
}

#[test]
fn uncaught_traceback_shape() {
    // A nested-call uncaught exception prints the CPython traceback block: header,
    // one `File "…", line N, in <scope>` + source line + caret per frame
    // (outermost first), then `ErrorType: message`. The `a()`/`b()` call sites get
    // the `~^^` call anchor; the bare `raise` line has no caret.
    let src = "def a():\n    b()\n\ndef b():\n    raise ValueError(\"boom\")\n\na()\n";
    let r = run_program_report(
        src,
        vec!["t.py".into()],
        Some("/t.py".into()),
        "/t.py",
        true,
    );
    assert_eq!(r.exit_code, 1);
    let tb = r.stderr.expect("expected a traceback on stderr");
    let expected = concat!(
        "Traceback (most recent call last):\n",
        "  File \"/t.py\", line 7, in <module>\n",
        "    a()\n",
        "    ~^^\n",
        "  File \"/t.py\", line 2, in a\n",
        "    b()\n",
        "    ~^^\n",
        "  File \"/t.py\", line 5, in b\n",
        "    raise ValueError(\"boom\")\n",
        "ValueError: boom\n",
    );
    assert_eq!(tb, expected);
}

#[test]
fn uncaught_traceback_explicit_cause_chain() {
    // `raise X from Y` renders both blocks: the cause first (its own frames), the
    // CPython connector line, then the raising exception. The `int("bad")` call
    // carries the `~~~^^^^^^^` caret; the `raise … from e` line has none.
    let src = "try:\n    int(\"bad\")\nexcept ValueError as e:\n    raise RuntimeError(\"wrapped\") from e\n";
    let r = run_program_report(
        src,
        vec!["t.py".into()],
        Some("/t.py".into()),
        "/t.py",
        true,
    );
    assert_eq!(r.exit_code, 1);
    let tb = r.stderr.expect("expected a traceback on stderr");
    let expected = concat!(
        "Traceback (most recent call last):\n",
        "  File \"/t.py\", line 2, in <module>\n",
        "    int(\"bad\")\n",
        "    ~~~^^^^^^^\n",
        "ValueError: invalid literal for int() with base 10: 'bad'\n",
        "\n",
        "The above exception was the direct cause of the following exception:\n",
        "\n",
        "Traceback (most recent call last):\n",
        "  File \"/t.py\", line 4, in <module>\n",
        "    raise RuntimeError(\"wrapped\") from e\n",
        "RuntimeError: wrapped\n",
    );
    assert_eq!(tb, expected);
}

#[test]
fn uncaught_traceback_implicit_context_chain() {
    // An exception raised while handling another (no `from`) chains via
    // `__context__` with the "During handling …" connector, including the frames
    // of the function where the original exception was raised. The `parse("xyz")`
    // call gets the `~~~~~^^^^^^^` caret; `return int(s)` is caret-suppressed (a
    // `return call()` value), matching CPython.
    let src = "def parse(s):\n    return int(s)\n\ntry:\n    parse(\"xyz\")\nexcept ValueError:\n    raise RuntimeError(\"handler failed\")\n";
    let r = run_program_report(
        src,
        vec!["t.py".into()],
        Some("/t.py".into()),
        "/t.py",
        true,
    );
    assert_eq!(r.exit_code, 1);
    let tb = r.stderr.expect("expected a traceback on stderr");
    let expected = concat!(
        "Traceback (most recent call last):\n",
        "  File \"/t.py\", line 5, in <module>\n",
        "    parse(\"xyz\")\n",
        "    ~~~~~^^^^^^^\n",
        "  File \"/t.py\", line 2, in parse\n",
        "    return int(s)\n",
        "ValueError: invalid literal for int() with base 10: 'xyz'\n",
        "\n",
        "During handling of the above exception, another exception occurred:\n",
        "\n",
        "Traceback (most recent call last):\n",
        "  File \"/t.py\", line 7, in <module>\n",
        "    raise RuntimeError(\"handler failed\")\n",
        "RuntimeError: handler failed\n",
    );
    assert_eq!(tb, expected);
}

#[test]
fn uncaught_traceback_from_none_suppresses_context() {
    // `raise X from None` sets `__suppress_context__`, so the implicit context is
    // hidden — only the raising exception's block prints.
    let src =
        "try:\n    int(\"bad\")\nexcept ValueError:\n    raise RuntimeError(\"clean\") from None\n";
    let r = run_program_report(
        src,
        vec!["t.py".into()],
        Some("/t.py".into()),
        "/t.py",
        true,
    );
    assert_eq!(r.exit_code, 1);
    let tb = r.stderr.expect("expected a traceback on stderr");
    let expected = concat!(
        "Traceback (most recent call last):\n",
        "  File \"/t.py\", line 4, in <module>\n",
        "    raise RuntimeError(\"clean\") from None\n",
        "RuntimeError: clean\n",
    );
    assert_eq!(tb, expected);
}

#[test]
fn stdin_traceback_omits_source_lines() {
    // Source text is unavailable for stdin, so only the frame headers show.
    let r = run_program_report(
        "raise KeyError(7)\n",
        vec![String::new()],
        None,
        "<stdin>",
        false,
    );
    assert_eq!(r.exit_code, 1);
    assert_eq!(
        r.stderr.as_deref(),
        Some("Traceback (most recent call last):\n  File \"<stdin>\", line 1, in <module>\nKeyError: 7\n")
    );
}

#[test]
fn print_to_stderr_does_not_error() {
    // `print(..., file=sys.stderr)` routes off stdout without raising.
    let r = run_program_report(
        "import sys\nprint('x', file=sys.stderr)\nok = True",
        vec![String::new()],
        None,
        "<string>",
        true,
    );
    assert_eq!(r.exit_code, 0);
    assert_eq!(r.stderr, None);

    // The two assertions above say only "no exception was raised" — `r.stderr`
    // is the traceback slot, not captured output, so they are equally satisfied
    // by a `print` that wrote the bytes NOWHERE. Re-run out of process, where
    // the two streams are real file descriptors, and pin which one got what.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_python"))
        .args([
            "-c",
            "import sys\n\
             print('to-out')\n\
             print('to-err', file=sys.stderr)\n\
             print('err-no-newline', file=sys.stderr, end='')\n\
             sys.stderr.write('|direct')\n",
        ])
        .output()
        .expect("spawn python binary");
    assert!(out.status.success(), "exited {:?}", out.status.code());
    // Byte-checked against `python3 -c` with the same program.
    assert_eq!(String::from_utf8_lossy(&out.stdout), "to-out\n");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "to-err\nerr-no-newline|direct"
    );
}

#[test]
fn main_module_dunders_are_bound() {
    // CPython binds `__doc__`/`__package__`/`__spec__` in `__main__` before the
    // body runs; reading one must not raise `NameError`. `__file__` exists only
    // when there IS a script file, and CPython 3.15 no longer binds
    // `__cached__` at all.
    assert_eq!(
        g("x = (__name__, __doc__, __package__, __spec__)", "x"),
        "('__main__', None, None, None)"
    );
    assert_eq!(
        g("x = '__file__' in globals()", "x"),
        "False",
        "`python -c` has no script file, so no __file__"
    );
    let r = run_program_report(
        "x = ('__cached__' in globals(), __file__)",
        vec!["prog.py".to_string()],
        Some("prog.py".to_string()),
        "prog.py",
        true,
    );
    assert_eq!(r.exit_code, 0, "stderr {:?}", r.stderr);
    assert_eq!(
        host::with_host(|h| {
            let v = h.read_global("x").expect("x unbound");
            h.repr_of(&v)
        }),
        "(False, 'prog.py')"
    );
}

#[test]
fn module_docstring_binds_dunder_doc() {
    // A body opening with a string literal stores it as `__doc__` — and a body
    // that does NOT open with one leaves `__doc__` alone (CPython emits the
    // store only when a docstring is present).
    assert_eq!(g("'''Mod doc.'''\nx = __doc__", "x"), "'Mod doc.'");
    assert_eq!(g("y = 1\nx = __doc__", "x"), "None");
}

/// `__debug__` is a builtin CONSTANT, not a module global: it resolves in every
/// scope of every module without being bound anywhere, and it is False exactly
/// when the interpreter is optimized. `if __debug__:` is the ordinary spelling
/// of a debug-only block, so leaving it unbound made that a `NameError`.
#[test]
fn dunder_debug_is_bound_in_every_scope() {
    assert_eq!(g("x = __debug__", "x"), "True");
    assert_eq!(g("def f(): return __debug__\nx = f()", "x"), "True");
    assert_eq!(g("class C:\n    v = __debug__\nx = C.v", "x"), "True");
    assert_eq!(
        g("x = 'off'\nif __debug__:\n    x = 'on'", "x"),
        "'on'",
        "the guard must fire in an unoptimized interpreter"
    );
    // The value tracks `sys.flags.optimize`, whose CLI spelling (`-O`/`-OO`) the
    // binary folds into `PYTHONOPTIMIZE`. CPython's parse is lax: empty is level
    // 0, an integer is that integer, and any other non-empty value is 1.
    for (env, want) in [
        (None, 0),
        (Some(""), 0),
        (Some("0"), 0),
        (Some("1"), 1),
        (Some("2"), 2),
        (Some("x"), 1),
    ] {
        // SAFETY: single-threaded test, and the read below is in this process.
        unsafe {
            match env {
                Some(v) => std::env::set_var("PYTHONOPTIMIZE", v),
                None => std::env::remove_var("PYTHONOPTIMIZE"),
            }
        }
        assert_eq!(
            pythonrs::host::optimize_level(),
            want,
            "for PYTHONOPTIMIZE={env:?}"
        );
    }
    unsafe { std::env::remove_var("PYTHONOPTIMIZE") };
}

/// CPython's `Did you mean: 'x'?` hint on an uncaught `NameError`/
/// `AttributeError`. Every expectation is CPython 3.14.6's, byte-checked
/// against `python3` on the same program, except the `AttributeError` hint's
/// wording, which is 3.15.0's.
#[test]
fn did_you_mean_suggestions() {
    // A module global, a frame-slotted function local, and a builtin.
    assert_eq!(
        traceback_of("value = 1\nvalu\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 2, in <module>\n",
            "    valu\n",
            "NameError: name 'valu' is not defined. Did you mean: 'value'?\n",
        )
    );
    assert!(
        traceback_of("def f():\n    counter = 1\n    return countr\nf()\n")
            .ends_with("NameError: name 'countr' is not defined. Did you mean: 'counter'?\n")
    );
    assert!(traceback_of("leng([1])\n")
        .ends_with("NameError: name 'leng' is not defined. Did you mean: 'len'?\n"));
    // `st` is equally close to `set` and `str`; CPython answers `set`, which is
    // only reproducible with `suggestions.c`'s tie-breaking (its Python fallback
    // in `traceback.py` finds neither).
    assert!(traceback_of("st\n")
        .ends_with("NameError: name 'st' is not defined. Did you mean: 'set'?\n"));
    // Attributes: an instance attribute, a method call (whose miss `LOAD_METHOD`
    // raises before the arguments run), and a builtin type.
    assert!(
        traceback_of("class C:\n    def __init__(s):\n        s.value = 1\nC().valu\n").ends_with(
            "AttributeError: 'C' object has no attribute 'valu'. Did you mean '.value' instead of '.valu'?\n"
        )
    );
    assert!(
        traceback_of("class C:\n    def total(s):\n        return 1\nC().totl()\n").ends_with(
            "AttributeError: 'C' object has no attribute 'totl'. Did you mean '.total' instead of '.totl'?\n"
        )
    );
    assert!(traceback_of("x = [1]\nx.appendd(2)\n").ends_with(
        "AttributeError: 'list' object has no attribute 'appendd'. Did you mean '.append' instead of '.appendd'?\n"
    ));
    // Nothing close enough gets no hint at all.
    assert!(traceback_of("value = 1\nqqqqqqqqqq\n")
        .ends_with("NameError: name 'qqqqqqqqqq' is not defined\n"));
    assert!(traceback_of("x = [1]\nx.zzzzzzzz\n")
        .ends_with("AttributeError: 'list' object has no attribute 'zzzzzzzz'\n"));
    // The hint belongs to the rendered traceback, never to the exception: CPython's
    // `str(e)` and `e.args` carry the bare message.
    assert_eq!(
        g(
            "value = 1\n\
             try:\n\
             \x20   valu\n\
             except NameError as e:\n\
             \x20   x = (str(e), e.args)",
            "x"
        ),
        "(\"name 'valu' is not defined\", (\"name 'valu' is not defined\",))"
    );
    assert_eq!(
        g(
            "xs = [1]\n\
             try:\n\
             \x20   xs.appendd\n\
             except AttributeError as e:\n\
             \x20   x = str(e)",
            "x"
        ),
        "\"'list' object has no attribute 'appendd'\""
    );
}

/// The hints 3.15's `TracebackException` appends that 3.14's did not, or
/// worded differently: an `AttributeError` near miss names both attributes;
/// a name from another language, or a mutating method on an immutable type,
/// gets `_CROSS_LANGUAGE_HINTS`' advice (checked with `isinstance`, so a
/// `list` subclass gets it too) instead of a near miss; a non-ASCII
/// suggestion is followed by its `ascii()` spelling; and a `from M import x`
/// miss is an `ImportError` whose candidates are `M`'s public names (private
/// ones too when `x` is private). Every expectation is CPython 3.15.0's,
/// byte-checked against `python3` on the same program.
#[test]
fn traceback_hints_follow_3_15() {
    let last_line = |src: &str| {
        let tb = traceback_of(src);
        tb.lines().last().expect("a final line").to_string()
    };
    let cases = [
        (
            "from sys import exitt\n",
            "ImportError: cannot import name 'exitt' from 'sys' (unknown location). Did you mean: 'exit'?",
        ),
        (
            "from sys import _getframee\n",
            "ImportError: cannot import name '_getframee' from 'sys' (unknown location). Did you mean: '_getframe'?",
        ),
        (
            "from sys import qqqqqqqq\n",
            "ImportError: cannot import name 'qqqqqqqq' from 'sys' (unknown location)",
        ),
        (
            "[1].push(2)\n",
            "AttributeError: 'list' object has no attribute 'push'. Did you mean '.append'?",
        ),
        (
            "[1].contains(2)\n",
            "AttributeError: 'list' object has no attribute 'contains'. Use 'x in list'.",
        ),
        (
            "frozenset().add(1)\n",
            "AttributeError: 'frozenset' object has no attribute 'add'. Did you mean to use a 'set' object?",
        ),
        (
            "(1, 2).append(3)\n",
            "AttributeError: 'tuple' object has no attribute 'append'. Did you mean to use a 'list' object?",
        ),
        (
            "{}.put(1, 2)\n",
            "AttributeError: 'dict' object has no attribute 'put'. Use d[k] = v.",
        ),
        (
            "(1.5).__or__\n",
            "AttributeError: 'float' object has no attribute '__or__'. Did you mean to use an 'int' object? \
             Bitwise operators are not supported by 'float'.",
        ),
        (
            "class L(list): pass\nL().push(1)\n",
            "AttributeError: 'L' object has no attribute 'push'. Did you mean '.append'?",
        ),
        (
            "import collections\ncollections.OrderedDictt\n",
            "AttributeError: module 'collections' has no attribute 'OrderedDictt'. \
             Did you mean '.OrderedDict' instead of '.OrderedDictt'?",
        ),
        (
            "café = 1\nprint(cafe)\n",
            r"NameError: name 'cafe' is not defined. Did you mean: 'café' ('caf\xe9')?",
        ),
        (
            "class C:\n    naïve = 1\nC().naive\n",
            r"AttributeError: 'C' object has no attribute 'naive'. Did you mean '.naïve' ('na\xefve') instead of '.naive' ('naive')?",
        ),
    ];
    for (src, want) in cases {
        assert_eq!(last_line(src), want, "for {src:?}");
    }
}

#[test]
fn container_display_and_subscript_store_carry_a_line_and_caret() {
    // A set/dict display and a subscript STORE emitted line 0, so an unhashable
    // key rendered `File "…", line 0, in <module>` with no source line and no
    // carets — the traceback named nothing at all. They now carry the
    // statement's line and the expression's span, matching CPython's frame.
    //
    // The four messages below were `unhashable type: 'list'` when this test was
    // written, which recorded pythonrs's own wording rather than CPython's.
    // Every one is verbatim from `python3` 3.14.7 run on the same source: the
    // outer clause names the type the container was HANDED, the inner one the
    // type that failed to hash, and a set display says "a set element" where a
    // dict says "a dict key".
    assert_eq!(
        traceback_of("d = {[1]: 5}\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 1, in <module>\n",
            "    d = {[1]: 5}\n",
            "        ^^^^^^^^\n",
            "TypeError: cannot use 'list' as a dict key (unhashable type: 'list')\n",
        )
    );
    assert_eq!(
        traceback_of("s = {[1]}\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 1, in <module>\n",
            "    s = {[1]}\n",
            "        ^^^^^\n",
            "TypeError: cannot use 'list' as a set element (unhashable type: 'list')\n",
        )
    );
    // The store anchors its bracket region, so the receiver renders `~`.
    assert_eq!(
        traceback_of("d = {}\nd[[1]] = 2\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 2, in <module>\n",
            "    d[[1]] = 2\n",
            "    ~^^^^^\n",
            "TypeError: cannot use 'list' as a dict key (unhashable type: 'list')\n",
        )
    );
    // A `{**a, …}` merge takes a different lowering path with the same gap.
    assert_eq!(
        traceback_of("a = {}\nd = {**a, [1]: 2}\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 2, in <module>\n",
            "    d = {**a, [1]: 2}\n",
            "        ^^^^^^^^^^^^^\n",
            "TypeError: cannot use 'list' as a dict key (unhashable type: 'list')\n",
        )
    );
}

#[test]
fn attribute_store_and_delete_carry_a_line_and_caret() {
    // The attribute STORE and both DELETE forms emitted line 0, so every
    // traceback from a rejected `obj.attr = v` / `del obj.attr` / `del obj[k]`
    // said `line 0` with no source line and no carets. `__slots__` rejection is
    // the everyday way to reach the store path.
    assert_eq!(
        traceback_of("class S:\n    __slots__ = ()\ns = S()\ns.x = 1\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 4, in <module>\n",
            "    s.x = 1\n",
            "    ^^^\n",
            "AttributeError: 'S' object has no attribute 'x' and no __dict__ \
             for setting new attributes\n",
        )
    );
    // `del obj.attr` underlines the whole target, `del obj[k]` anchors its
    // bracket region — the same shapes CPython draws for the stores.
    assert_eq!(
        traceback_of("class A: pass\na = A()\ndel a.__class__\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 3, in <module>\n",
            "    del a.__class__\n",
            "        ^^^^^^^^^^^\n",
            "TypeError: can't delete __class__ attribute\n",
        )
    );
    assert_eq!(
        traceback_of("d = {}\ndel d[1]\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 2, in <module>\n",
            "    del d[1]\n",
            "        ~^^^\n",
            "KeyError: 1\n",
        )
    );
}

// ── PYTHONHASHSEED (subprocess: the secret is a process-wide OnceLock) ────────

/// Run `python -c <code>` with `PYTHONHASHSEED` set to `seed`, returning
/// `(stdout, stderr, exit code)`. A subprocess is required: the hash secret
/// latches once per process, so an in-process test could only ever observe the
/// seed the test runner itself was started with.
fn run_with_hash_seed(seed: &str, code: &str) -> (String, String, i32) {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_python"))
        .env("PYTHONHASHSEED", seed)
        .args(["-c", code])
        .output()
        .expect("spawn python binary");
    (
        String::from_utf8_lossy(&out.stdout).trim().to_string(),
        String::from_utf8_lossy(&out.stderr).trim().to_string(),
        out.status.code().unwrap_or(-1),
    )
}

/// A pinned `PYTHONHASHSEED` reproduces CPython's `str`/`bytes` hashes for that
/// seed, not just for seed 0.
///
/// The expected numbers are CPython 3.14.6's, measured as
/// `PYTHONHASHSEED=<seed> python3 -c 'print(hash("abc"), hash(b"xyz"), hash("héllo"))'`.
/// Before `_Py_HashRandomization_Init` was ported, every seed produced the
/// seed-0 row, so only the first case here would have passed.
#[test]
fn pinned_hash_seed_matches_cpython_for_every_seed() {
    let cases = [
        (
            "0",
            "-4594863902769663758 9013747392277146282 6395329678795984700",
        ),
        (
            "1",
            "-4667308735975688587 -5634034666027049350 4627783765987660535",
        ),
        (
            "42",
            "3869580338025362921 -4491887112347156947 -4058713343194919257",
        ),
        (
            "4294967295",
            "-6122489556238538401 2562532176708456890 3491461287047953188",
        ),
    ];
    for (seed, expect) in cases {
        let (out, err, code) =
            run_with_hash_seed(seed, r#"print(hash("abc"), hash(b"xyz"), hash("héllo"))"#);
        assert_eq!(code, 0, "seed {seed}: exited {code}, stderr {err}");
        assert_eq!(out, expect, "seed {seed}");
    }
}

/// An unset or `random` seed draws per-process entropy, as CPython does, so two
/// runs disagree. This is the behavior that makes the dict-collision mitigation
/// real; a fixed default would be a security regression against CPython, not
/// just a cosmetic one.
///
/// The empty string is CPython's "unset" (`_Py_GetEnv` maps it to `NULL`), and
/// `hash("")` is 0 under every key — so the run that varies and the value that
/// cannot vary are asserted together, which is what distinguishes "randomized"
/// from "crashed".
#[test]
fn unpinned_hash_seed_varies_per_process() {
    for seed in ["random", ""] {
        let code = r#"print(hash("abc"), hash(""))"#;
        let (a, _, ca) = run_with_hash_seed(seed, code);
        let (b, _, cb) = run_with_hash_seed(seed, code);
        assert_eq!((ca, cb), (0, 0), "seed {seed:?} should run");
        assert_ne!(a, b, "seed {seed:?} should randomize across processes");
        assert!(
            a.ends_with(" 0") && b.ends_with(" 0"),
            "hash('') must stay 0"
        );
    }
}

/// A `PYTHONHASHSEED` CPython refuses is refused here, with CPython's own
/// pre-initialization message and exit code — accepting it would let a program
/// run under pythonrs that aborts under `python3`.
#[test]
fn invalid_hash_seed_is_the_cpython_fatal_error() {
    // strtoul semantics: trailing text (including a space), a non-decimal base,
    // and anything outside [0, 4294967295].
    for seed in ["abc", "-1", "4294967296", "0x10", "42 ", "1e3", " "] {
        let (out, err, code) = run_with_hash_seed(seed, "print(1)");
        assert_eq!(code, 1, "seed {seed:?} should be fatal, stdout {out:?}");
        assert_eq!(out, "", "seed {seed:?} must not run the program");
        assert_eq!(
            err,
            "Fatal Python error: config_init_hash_seed: PYTHONHASHSEED must be \"random\" \
             or an integer in range [0; 4294967295]\nPython runtime state: preinitialized",
            "seed {seed:?}"
        );
    }
    // …and the forms strtoul DOES accept still run: leading space, leading
    // zeros, an explicit sign.
    for seed in [" 42", "007", "+7", "-0"] {
        let (_, err, code) = run_with_hash_seed(seed, "print(1)");
        assert_eq!(code, 0, "seed {seed:?} should be accepted, stderr {err}");
    }
}

/// A program's OWN modules resolve from `sys.path` and run on pythonrs.
///
/// CPython seeds `sys.path[0]` with the script's directory (`""`, the current
/// directory, for `-c`/`-m`/stdin) and its importer searches it before the
/// stdlib. pythonrs exposed that `sys.path` but no resolver read it: on the
/// default `stdlib-ffi` build every unknown name went straight to the embedded
/// libpython, whose `sys.path` contains the CPython stdlib and nothing of the
/// running program, so `import <sibling>` raised `ModuleNotFoundError` for a
/// file sitting next to the script.
///
/// Each case is pinned to what `python3` prints for the identical tree, and the
/// class-identity case is the one that fails if the module is resolved but run
/// over the bridge instead of natively: a CPython-side class comes back as a
/// `Foreign` handle, which `raise` rejects with `TypeError: exceptions must
/// derive from BaseException`.
#[test]
fn a_program_imports_its_own_sibling_modules_and_packages() {
    let dir = std::env::temp_dir().join(format!("pythonrs-userimport-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("upkg")).expect("create fixture tree");
    std::fs::write(
        dir.join("usib.py"),
        "V = 7\nclass UErr(ValueError):\n    pass\n",
    )
    .expect("write sibling module");
    std::fs::write(dir.join("upkg/__init__.py"), "P = 'pkg'\n").expect("write package init");
    std::fs::write(dir.join("upkg/sub.py"), "S = 'sub'\n").expect("write submodule");
    std::fs::write(
        dir.join("main.py"),
        "import usib, upkg.sub\n\
         print(usib.V, upkg.P, upkg.sub.S)\n\
         try:\n\
        \x20   raise usib.UErr('boom')\n\
         except ValueError as e:\n\
        \x20   print(type(e).__name__, e)\n\
         print(usib.__name__, upkg.sub.__name__)\n",
    )
    .expect("write main script");

    let run = |args: &[&std::ffi::OsStr], cwd: &std::path::Path| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_python"))
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("spawn python binary");
        assert!(
            out.status.success(),
            "python exited {:?}\nstderr:\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout)
            .trim()
            .replace("\r\n", "\n")
    };

    // What CPython 3.14.6 prints for this tree, verified as
    // `cd <dir> && python3 main.py`.
    let expected = "7 pkg sub\nUErr boom\nusib upkg.sub";

    // Script form: `sys.path[0]` is the SCRIPT's directory, so the import works
    // from any working directory, not just the script's own.
    let script = dir.join("main.py");
    assert_eq!(
        run(
            &[script.as_os_str()],
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        ),
        expected,
        "script-form import must resolve against the script directory"
    );

    // `-c` form: `sys.path[0]` is `""` — the current directory.
    assert_eq!(
        run(
            &[
                std::ffi::OsStr::new("-c"),
                std::ffi::OsStr::new(
                    "import usib, upkg.sub\n\
                     print(usib.V, upkg.P, upkg.sub.S)\n\
                     try:\n    raise usib.UErr('boom')\n\
                     except ValueError as e:\n    print(type(e).__name__, e)\n\
                     print(usib.__name__, upkg.sub.__name__)\n"
                ),
            ],
            &dir
        ),
        expected,
        "-c form import must resolve against the current directory"
    );

    // A path the PROGRAM inserts at run time is honored too — the resolver reads
    // the live `sys.path`, not a snapshot taken at startup.
    let inserted = format!(
        "import sys\nsys.path.insert(0, {:?})\nimport usib\nprint(usib.V)\n",
        dir.to_string_lossy()
    );
    assert_eq!(
        run(
            &[
                std::ffi::OsStr::new("-c"),
                std::ffi::OsStr::new(inserted.as_str())
            ],
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        ),
        "7",
        "a run-time sys.path.insert must feed the importer"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Binary-mode file I/O.
///
/// Every read path decoded UTF-8 unconditionally, so `open(p, 'rb').read()`
/// answered a `str` and a file holding a byte that is not valid UTF-8 failed
/// with `OSError: stream did not contain valid UTF-8` where CPython returns the
/// bytes. BUGS.md listed binary `open()` as working, which it was not.
///
/// Driven through the built binary because it writes with `print`. Every
/// expectation is byte-checked against `LC_ALL=C TZ=UTC python3 <the same file>`
/// on CPython 3.14.6.
#[test]
fn binary_mode_reads_answer_bytes_and_survive_non_utf8() {
    let dir = std::env::temp_dir().join(format!("pythonrs-binio-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create fixture dir");
    let blob = dir.join("blob.bin");
    let prog = dir.join("prog.py");
    std::fs::write(
        &prog,
        format!(
            "p = {:?}\n\
             with open(p, 'wb') as f:\n\
            \x20   print('wrote', f.write(b'\\x00\\x01\\xff\\xfe ab\\nc\\n'))\n\
             with open(p, 'rb') as f:\n\
            \x20   d = f.read()\n\
            \x20   print(type(d).__name__, repr(d))\n\
             with open(p, 'rb') as f:\n\
            \x20   print(repr(f.read(3)), repr(f.readline()))\n\
             with open(p, 'rb') as f:\n\
            \x20   print(f.readlines())\n\
             with open(p, 'rb') as f:\n\
            \x20   print([repr(l) for l in f])\n\
             try:\n\
            \x20   open(p, 'wb').write('txt')\n\
             except TypeError as e:\n\
            \x20   print('TypeError:', e)\n\
             try:\n\
            \x20   open(p, 'w').write(b'bin')\n\
             except TypeError as e:\n\
            \x20   print('TypeError:', e)\n",
            blob.to_string_lossy()
        ),
    )
    .expect("write program");

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_python"))
        .arg(&prog)
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .expect("spawn python binary");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        stdout,
        "wrote 10\n\
         bytes b'\\x00\\x01\\xff\\xfe ab\\nc\\n'\n\
         b'\\x00\\x01\\xff' b'\\xfe ab\\n'\n\
         [b'\\x00\\x01\\xff\\xfe ab\\n', b'c\\n']\n\
         [\"b'\\\\x00\\\\x01\\\\xff\\\\xfe ab\\\\n'\", \"b'c\\\\n'\"]\n\
         TypeError: a bytes-like object is required, not 'str'\n\
         TypeError: write() argument must be str, not bytes\n",
        "stderr={stderr}"
    );

    // Text mode is unchanged: a multi-byte character still reads as one char.
    let tprog = dir.join("t.py");
    let txt = dir.join("t.txt");
    std::fs::write(
        &tprog,
        format!(
            "p = {:?}\n\
             with open(p, 'w') as f:\n\
            \x20   f.write('h\\u00e9llo\\nworld\\n')\n\
             with open(p) as f:\n\
            \x20   print(repr(f.read(3)), repr(f.readline()))\n\
             with open(p) as f:\n\
            \x20   print(f.readlines())\n",
            txt.to_string_lossy()
        ),
    )
    .expect("write text program");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_python"))
        .arg(&tprog)
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .expect("spawn python binary");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "'h\u{e9}l' 'lo\\n'\n['h\u{e9}llo\\n', 'world\\n']\n",
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `sys.get_int_max_str_digits()` bounds every BASE-TEN int conversion: `int(str)`
/// (digits counted without sign or underscores, checked only once the literal is
/// valid, naming the count), `str`/`repr`/`%d`/`,`/`__str__` (not naming it), an
/// over-long decimal literal (a `SyntaxError`), an `int` subclass without its own
/// `__str__` — while hex, octal and binary in either direction stay unbounded.
/// `set_int_max_str_digits` validates its argument and shows through
/// `sys.flags`. A bad `int()` literal reprs the argument cut at 200 characters,
/// CPython's `%.200R`. Expected output recorded from CPython 3.14.7.
#[test]
fn int_max_str_digits_bounds_decimal_conversions() {
    let src = r##"import sys
def e(f):
    try:
        r = f()
    except (ValueError, SyntaxError, TypeError, OverflowError) as x:
        return type(x).__name__ + ': ' + str(x)
    return r if isinstance(r, (bool, int)) and not isinstance(r, bool) and r < 10**20 or isinstance(r, bool) else ('len', len(r) if isinstance(r, str) else r.bit_length())
print(sys.get_int_max_str_digits(), sys.flags.int_max_str_digits, sys.int_info.default_max_str_digits)
big = 10 ** 4300
print(e(lambda: int('9' * 4301)))
print(e(lambda: int(' -1_000' + '0' * 4300)))
print(e(lambda: int('1' * 5000 + 'x')))
print(e(lambda: int('1' * 5000, 36)))
print(e(lambda: int('f' * 5000, 16)), e(lambda: int('0x' + 'f' * 5000, 0)), e(lambda: int(b'1' * 4300)))
print(e(lambda: str(big)), e(lambda: str(big // 10)))
print(e(lambda: repr([big])))
print(e(lambda: '%d' % big))
print(e(lambda: f'{big:,}'))
print(e(lambda: big.__str__()))
print(e(lambda: format(big, 'x')), e(lambda: '%x' % big))
class I(int): pass
class J(int):
    def __str__(self): return 'J'
print(e(lambda: str(I(big))), str(J(big)))
try: eval('1' * 4301)
except SyntaxError as x: print(type(x).__name__)
print(e(lambda: eval('0x' + 'f' * 5000)))
print(e(lambda: sys.set_int_max_str_digits(639)))
print(e(lambda: sys.set_int_max_str_digits('9')))
print(e(lambda: sys.set_int_max_str_digits()))
sys.set_int_max_str_digits(maxdigits=640)
print(sys.get_int_max_str_digits(), sys.flags.int_max_str_digits)
print(e(lambda: str(10 ** 640)), e(lambda: str(10 ** 639)))
sys.set_int_max_str_digits(0)
print(e(lambda: str(10 ** 9999)), e(lambda: int('7' * 9999)))
for s in ['x' * 300, b'y' * 300, "ab'c" * 100]:
    print(e(lambda: int(s)))
"##;
    let (result, out) = pythonrs::eval_str_captured(src, &[]);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        out,
        r##"4300 4300 4300
ValueError: Exceeds the limit (4300 digits) for integer string conversion: value has 4301 digits; use sys.set_int_max_str_digits() to increase the limit
ValueError: Exceeds the limit (4300 digits) for integer string conversion: value has 4304 digits; use sys.set_int_max_str_digits() to increase the limit
ValueError: invalid literal for int() with base 10: '1111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111
ValueError: Exceeds the limit (4300 digits) for integer string conversion: value has 5000 digits; use sys.set_int_max_str_digits() to increase the limit
('len', 20000) ('len', 20000) ('len', 14282)
ValueError: Exceeds the limit (4300 digits) for integer string conversion; use sys.set_int_max_str_digits() to increase the limit ('len', 4300)
ValueError: Exceeds the limit (4300 digits) for integer string conversion; use sys.set_int_max_str_digits() to increase the limit
ValueError: Exceeds the limit (4300 digits) for integer string conversion; use sys.set_int_max_str_digits() to increase the limit
ValueError: Exceeds the limit (4300 digits) for integer string conversion; use sys.set_int_max_str_digits() to increase the limit
ValueError: Exceeds the limit (4300 digits) for integer string conversion; use sys.set_int_max_str_digits() to increase the limit
('len', 3572) ('len', 3572)
ValueError: Exceeds the limit (4300 digits) for integer string conversion; use sys.set_int_max_str_digits() to increase the limit J
SyntaxError
('len', 20000)
ValueError: maxdigits must be >= 640 or 0 for unlimited
TypeError: 'str' object cannot be interpreted as an integer
TypeError: set_int_max_str_digits() missing required argument 'maxdigits' (pos 1)
640 640
ValueError: Exceeds the limit (640 digits) for integer string conversion; use sys.set_int_max_str_digits() to increase the limit ('len', 640)
('len', 10000) ('len', 33216)
ValueError: invalid literal for int() with base 10: 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx
ValueError: invalid literal for int() with base 10: b'yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy
ValueError: invalid literal for int() with base 10: "ab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'cab'
"##
    );
}

/// Setting an attribute on an instance of a builtin type, which has no
/// `__dict__` (`PyObject_GenericSetAttr`): a method is read-only, a data
/// attribute like `int.real` is not writable, and a new name has nowhere to
/// go — all `AttributeError`, where pythonrs raised `TypeError: … attribute
/// assignment unsupported`. A bare `object()` has no `__dict__` either, and
/// used to accept the assignment. Expected values are CPython 3.14.7's.
#[test]
fn builtin_instances_refuse_attribute_assignment_as_cpython_does() {
    let src = r#"
out = []
cases = [([1], "b"), (1, "b"), (1, "real"), ([], "append"), ("s", "upper"),
         (object(), "x"), (len, "x"), ((1,), "x"), (1.5, "imag")]
for obj, name in cases:
    try:
        setattr(obj, name, 1)
    except AttributeError as e:
        out.append(str(e))
has_dict = hasattr(object(), "__dict__")
"#;
    assert_eq!(
        g(src, "out"),
        "[\"'list' object has no attribute 'b' and no __dict__ for setting new attributes\", \
         \"'int' object has no attribute 'b' and no __dict__ for setting new attributes\", \
         \"attribute 'real' of 'int' objects is not writable\", \
         \"'list' object attribute 'append' is read-only\", \
         \"'str' object attribute 'upper' is read-only\", \
         \"'object' object has no attribute 'x' and no __dict__ for setting new attributes\", \
         \"'builtin_function_or_method' object has no attribute 'x' and no __dict__ for setting new attributes\", \
         \"'tuple' object has no attribute 'x' and no __dict__ for setting new attributes\", \
         \"attribute 'imag' of 'float' objects is not writable\"]"
    );
    assert_eq!(g(src, "has_dict"), "False");
}

/// A wrong-length unpack (assignment and `for` target), a failed `assert` and a
/// `del` of an unbound name rendered `line 0` with no source line: their ops
/// carried no line. CPython positions each on the target / asserted test.
#[test]
fn unpack_assert_and_del_are_positioned() {
    assert_eq!(
        traceback_of("a, b = [1]\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 1, in <module>\n",
            "    a, b = [1]\n",
            "    ^^^^\n",
            "ValueError: not enough values to unpack (expected 2, got 1)\n",
        )
    );
    assert_eq!(
        traceback_of("def g(x):\n    assert x > 1\ng(0)\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 3, in <module>\n",
            "    g(0)\n",
            "    ~^^^\n",
            "  File \"/t.py\", line 2, in g\n",
            "    assert x > 1\n",
            "           ^^^^^\n",
            "AssertionError\n",
        )
    );
    assert_eq!(
        traceback_of("del undefined_x\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 1, in <module>\n",
            "    del undefined_x\n",
            "        ^^^^^^^^^^^\n",
            "NameError: name 'undefined_x' is not defined\n",
        )
    );
    assert_eq!(
        traceback_of("for a, b in [[1]]: pass\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 1, in <module>\n",
            "    for a, b in [[1]]: pass\n",
            "        ^^^^\n",
            "ValueError: not enough values to unpack (expected 2, got 1)\n",
        )
    );
}

/// A list/set/dict comprehension runs as a hidden function here, but CPython
/// 3.12+ inlines it (PEP 709): no `<comp>` frame, and its caller shows the
/// failing line and caret.
#[test]
fn comprehension_frame_is_inlined() {
    assert_eq!(
        traceback_of("def f():\n    return [y.z for y in [1]]\nf()\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 3, in <module>\n",
            "    f()\n",
            "    ~^^\n",
            "  File \"/t.py\", line 2, in f\n",
            "    return [y.z for y in [1]]\n",
            "            ^^^\n",
            "AttributeError: 'int' object has no attribute 'z'\n",
        )
    );
}

/// An exception escaping a generator body names the generator's frame (by its
/// code name, not the defining class), and a `for` loop's advance is
/// positioned on its iterable.
#[test]
fn generator_frames_appear_in_tracebacks() {
    assert_eq!(
        traceback_of("def g():\n    yield 1/0\nfor v in g():\n    pass\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 3, in <module>\n",
            "    for v in g():\n",
            "             ~^^\n",
            "  File \"/t.py\", line 2, in g\n",
            "    yield 1/0\n",
            "          ~^~\n",
            "ZeroDivisionError: division by zero\n",
        )
    );
    assert_eq!(
        traceback_of("print(list(1/x for x in [0]))\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 1, in <module>\n",
            "    print(list(1/x for x in [0]))\n",
            "          ~~~~^^^^^^^^^^^^^^^^^^\n",
            "  File \"/t.py\", line 1, in <genexpr>\n",
            "    print(list(1/x for x in [0]))\n",
            "               ~^~\n",
            "ZeroDivisionError: division by zero\n",
        )
    );
    assert_eq!(
        traceback_of("class C:\n    def g(self):\n        yield 1\n        raise KeyError(5)\nlist(C().g())\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 5, in <module>\n",
            "    list(C().g())\n",
            "    ~~~~^^^^^^^^^\n",
            "  File \"/t.py\", line 4, in g\n",
            "    raise KeyError(5)\n",
            "KeyError: 5\n",
        )
    );
}

/// PEP 479: the `StopIteration` keeps the generator's frame; the
/// `RuntimeError` replacing it starts at the resumer.
#[test]
fn pep479_stopiteration_keeps_the_generator_frame() {
    assert_eq!(
        traceback_of("def g():\n    raise StopIteration\n    yield\nnext(g())\n"),
        concat!(
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 2, in g\n",
            "    raise StopIteration\n",
            "StopIteration\n",
            "\n",
            "The above exception was the direct cause of the following exception:\n",
            "\n",
            "Traceback (most recent call last):\n",
            "  File \"/t.py\", line 4, in <module>\n",
            "    next(g())\n",
            "    ~~~~^^^^^\n",
            "RuntimeError: generator raised StopIteration\n",
        )
    );
}

/// Run the binary with stdout AND stderr on one file — `python … > log 2>&1` —
/// and return the log. `home` keeps the bytecode cache out of the real `~`.
fn merged_output(args: &[&str], stdin: &str, home: &std::path::Path) -> String {
    use std::io::Write;
    let log = home.join(format!("merged-{}.log", args.len()));
    let out = std::fs::File::create(&log).expect("create log");
    let err = out.try_clone().expect("dup log handle");
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_python"))
        .args(args)
        .env("HOME", home)
        .env_remove("PYTHONUNBUFFERED")
        .stdin(std::process::Stdio::piped())
        .stdout(out)
        .stderr(err)
        .spawn()
        .expect("spawn python binary");
    child
        .stdin
        .take()
        .expect("stdin pipe")
        .write_all(stdin.as_bytes())
        .expect("feed stdin");
    child.wait().expect("wait for python binary");
    std::fs::read_to_string(&log).expect("read log")
}

/// A fresh scratch directory for one test.
fn scratch_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("pythonrs-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

/// `stdout` is block-buffered on a file and `stderr` line-buffered, as
/// `create_stdio` sets them up, so a merged log is ordered by FLUSH, not by
/// program order. Every expectation is python3.14's output for the same
/// invocation redirected the same way.
#[test]
fn merged_streams_order_by_cpython_buffering() {
    let dir = scratch_dir("stdio");
    let script = dir.join("prog.py");
    std::fs::write(
        &script,
        "import sys\nprint('out1'); sys.stderr.write('err1\\n')\nprint('out2'); sys.stderr.write('err2\\n')\n",
    )
    .expect("write script");
    let script = script.to_str().expect("utf-8 path");

    // Buffered stdout reaches the file at exit, after both stderr lines.
    assert_eq!(
        merged_output(&[script], "", &dir),
        "err1\nerr2\nout1\nout2\n"
    );
    // `-u` makes both streams write-through: program order.
    assert_eq!(
        merged_output(&["-u", script], "", &dir),
        "out1\nerr1\nout2\nerr2\n"
    );
    // `-c` prints the traceback before shutdown flushes stdout...
    assert_eq!(
        merged_output(&["-c", "print('a'); 1/0"], "", &dir),
        "Traceback (most recent call last):\n  File \"<string>\", line 1, in <module>\n    \
         print('a'); 1/0\n                ~^~\nZeroDivisionError: division by zero\na\n"
    );
    // ...while a script file flushes first (`_PyRun_SimpleFile`'s `flush_io`).
    let failing = dir.join("fail.py");
    std::fs::write(&failing, "print('a')\nraise SystemExit('bye')\n").expect("write script");
    assert_eq!(
        merged_output(&[failing.to_str().expect("utf-8 path")], "", &dir),
        "a\nbye\n"
    );
    // `stderr` holds a partial line until its newline.
    assert_eq!(
        merged_output(
            &[
                "-c",
                "import sys; sys.stderr.write('e'); print('a'); sys.stderr.write('f\\n')"
            ],
            "",
            &dir
        ),
        "ef\na\n"
    );
    // `os._exit` skips the flush, so buffered output is lost.
    assert_eq!(
        merged_output(
            &["-c", "print('kept', end=''); import os; os._exit(0)"],
            "",
            &dir
        ),
        ""
    );
    // An `atexit` callback prints after the traceback.
    assert_eq!(
        merged_output(
            &[
                "-c",
                "import atexit; atexit.register(print, 'x'); raise SystemExit('bye')"
            ],
            "",
            &dir
        ),
        "bye\nx\n"
    );
    // `input()` flushes stdout before it blocks, prompt included.
    assert_eq!(
        merged_output(
            &[
                "-c",
                "print('a', end=''); x = input('name? '); print('got', x)\n\
                 import sys; sys.stderr.write('E\\n'); print('z')"
            ],
            "bob\n",
            &dir
        ),
        "aname? E\ngot bob\nz\n"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The block size is `io.open`'s: 128 KiB (`DEFAULT_BUFFER_SIZE`) for a regular
/// file, filled in `_CHUNK_SIZE` hand-offs from the text layer. With 100-byte
/// lines the text layer passes 82 lines (8200 bytes) at a time, so the first
/// write to the file is 15 such chunks — 1230 lines — when the 16th does not
/// fit, after the 1311th stderr line. The layout is python3.14's.
#[test]
fn block_buffered_stdout_flushes_at_cpython_chunk_boundaries() {
    let dir = scratch_dir("stdio-block");
    let log = merged_output(
        &[
            "-c",
            "import sys\nfor i in range(3000):\n    sys.stdout.write('%04d' % i + 'x' * 95 + '\\n')\n    sys.stderr.write('E%d\\n' % i)\n",
        ],
        "",
        &dir,
    );
    let out = |r: std::ops::Range<usize>| r.map(|i| format!("{i:04}{}\n", "x".repeat(95)));
    let err = |r: std::ops::Range<usize>| r.map(|i| format!("E{i}\n"));
    let want: String = err(0..1311)
        .chain(out(0..1230))
        .chain(err(1311..2541))
        .chain(out(1230..2460))
        .chain(err(2541..3000))
        .chain(out(2460..3000))
        .collect();
    assert!(log == want, "first divergence at byte {}", {
        log.bytes()
            .zip(want.bytes())
            .take_while(|(a, b)| a == b)
            .count()
    });
    let _ = std::fs::remove_dir_all(&dir);
}

/// `print` is one `write` per piece — each separator, each `str(arg)`, then
/// `end` — then `flush()` when asked, and nothing at all when `sys.stdout` is
/// `None` (`builtin_print_impl`). A `__str__` that raises leaves the pieces
/// before it written. Expected list is python3.14's.
#[test]
fn print_writes_each_piece_and_honours_flush() {
    assert_eq!(
        g(
            "calls = []\n\
             class W:\n\
            \x20   def write(self, s): calls.append(s)\n\
            \x20   def flush(self): calls.append('<flush>')\n\
             print(1, 'b', 3.5, sep='-', end='!', file=W())\n\
             print(file=W(), flush=True)\n\
             print('x', file=W(), flush=False)\n\
             class Bad:\n\
            \x20   def __str__(self): raise ValueError('no')\n\
             try:\n\
            \x20   print('ok', Bad(), file=W())\n\
             except ValueError:\n\
            \x20   calls.append('<raised>')\n\
             import sys\n\
             sys.stdout = None\n\
             print('dropped')\n\
             sys.stdout = sys.__stdout__\n",
            "calls"
        ),
        "['1', '-', 'b', '-', '3.5', '!', '\\n', '<flush>', 'x', '\\n', 'ok', ' ', '<raised>']"
    );
}

/// `-O` compiles every `assert` away (neither test nor message runs) and `-OO`
/// also drops docstrings; `sys.flags.optimize` reports the level. The same
/// script is run at each level against ONE bytecode cache, so a chunk compiled
/// at one level being served to another shows up as a wrong line. Expected
/// lines are python3.14's.
#[test]
fn optimize_levels_strip_asserts_and_docstrings() {
    let dir = scratch_dir("optimize");
    let script = dir.join("opt.py");
    std::fs::write(
        &script,
        "\"\"\"M\"\"\"\n\
         import sys\n\
         class C:\n\
        \x20   \"\"\"cd\"\"\"\n\
         def f():\n\
        \x20   \"\"\"fd\"\"\"\n\
        \x20   assert False, side('fmsg')\n\
         log = []\n\
         def side(x):\n\
        \x20   log.append(x)\n\
        \x20   return x\n\
         try:\n\
        \x20   assert False, side('boom')\n\
        \x20   a = 'kept'\n\
         except AssertionError as e:\n\
        \x20   a = repr(e)\n\
         try:\n\
        \x20   f(); b = 'kept'\n\
         except AssertionError as e:\n\
        \x20   b = repr(e)\n\
         print(sys.flags.optimize, __doc__, C.__doc__, f.__doc__, a, b, log, __debug__)\n",
    )
    .expect("write script");
    let run = |flag: Option<&str>| {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_python"));
        cmd.env("HOME", &dir).env_remove("PYTHONOPTIMIZE");
        if let Some(f) = flag {
            cmd.arg(f);
        }
        let out = cmd.arg(&script).output().expect("spawn python binary");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let plain = "0 M cd fd AssertionError('boom') AssertionError('fmsg') ['boom', 'fmsg'] True\n";
    assert_eq!(run(None), plain);
    assert_eq!(run(Some("-O")), "1 M cd fd kept kept [] False\n");
    assert_eq!(run(Some("-OO")), "2 None None None kept kept [] False\n");
    assert_eq!(
        run(None),
        plain,
        "a cached -OO chunk was served to an unoptimized run"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `-X int_max_str_digits=N` (read after `PYTHONINTMAXSTRDIGITS`, the first
/// such option winning, its value a whole `wcstol`) sets the limit, is listed
/// in `sys._xoptions` with the other `-X` options (a later duplicate replacing
/// the value there, a bare option `True`), and a refused value stops the
/// interpreter in pre-initialization. Expected output is python3.14's.
#[test]
fn dash_x_options_and_the_int_max_str_digits_limit() {
    let run = |args: &[&str], env: &[(&str, &str)]| {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_python"));
        cmd.args(args).env_remove("PYTHONINTMAXSTRDIGITS");
        for (k, v) in env {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("spawn python");
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code(),
        )
    };
    let show = "import sys; print(sys.get_int_max_str_digits(), sys._xoptions, sys.flags.int_max_str_digits)";
    let x = [
        "-X",
        "foo=bar",
        "-X",
        "dev",
        "-X",
        "int_max_str_digits=800",
        "-X",
        "int_max_str_digits=900",
        "-c",
        show,
    ];
    assert_eq!(
        run(&x, &[]),
        (
            "800 {'foo': 'bar', 'dev': True, 'int_max_str_digits': '900'} 800\n".to_string(),
            String::new(),
            Some(0)
        )
    );
    assert_eq!(
        run(
            &["-X", "int_max_str_digits=", "-c", show],
            &[("PYTHONINTMAXSTRDIGITS", "900")]
        )
        .0,
        "0 {'int_max_str_digits': ''} 0\n"
    );
    let refused = "Fatal Python error: config_init_int_max_str_digits: -X int_max_str_digits: invalid \
                   limit; must be >= 640 or 0 for unlimited.\nPython runtime state: preinitialized\n\n";
    for opt in [
        "int_max_str_digits=100",
        "int_max_str_digits",
        "int_max_str_digits=7x",
    ] {
        assert_eq!(
            run(&["-X", opt, "-c", "print(1)"], &[]),
            (String::new(), refused.to_string(), Some(1))
        );
    }
}

/// The limit pythonrs converts with is the one the embedded interpreter
/// converts with, so `json` (CPython's) refuses what `int()` refuses, after a
/// `sys.set_int_max_str_digits` and from `PYTHONINTMAXSTRDIGITS`. Expected
/// output is python3.14's.
#[test]
fn the_bridge_converts_with_the_same_int_max_str_digits() {
    let src = "import sys, json\nsys.set_int_max_str_digits(1000)\n\
               try:\n    json.loads('1' * 1001)\nexcept ValueError as e:\n    print(str(e)[:52])\n\
               try:\n    json.dumps(10 ** 1200)\nexcept ValueError as e:\n    print(str(e)[:52])\n";
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_python"))
        .args(["-c", src])
        .env_remove("PYTHONINTMAXSTRDIGITS")
        .output()
        .expect("spawn python");
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.contains("ModuleNotFoundError") {
        eprintln!("skipping: stdlib bridge unavailable ({stderr})");
        return;
    }
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Exceeds the limit (1000 digits) for integer string c\n\
         Exceeds the limit (1000 digits) for integer string c\n",
        "stderr={stderr}"
    );
}

/// `-X dev` (or `PYTHONDEVMODE`) is development mode: `sys.flags.dev_mode` is
/// `True` and `sys.warnoptions` starts with `default`; the `-W` options follow
/// the `PYTHONWARNINGS` items, and the filters are built from them in that
/// order. Expected output is python3.14's.
#[test]
fn dev_mode_and_warnoptions_follow_the_command_line() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_python"))
        .args(["-X", "dev", "-W", "error", "-c"])
        .arg("import sys, warnings; print(sys.flags.dev_mode, sys.flags.safe_path, sys.warnoptions, \
              [f[0] for f in warnings.filters[:4]])")
        .env("PYTHONWARNINGS", "ignore::UserWarning,always")
        .env_remove("PYTHONDEVMODE")
        .output()
        .expect("spawn python");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "True False ['default', 'ignore::UserWarning', 'always', 'error'] \
         ['error', 'always', 'ignore', 'default']\n",
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
}
