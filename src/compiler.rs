//! Lower the Python AST to `fusevm::Chunk`.
//!
//! Native fusevm ops carry arithmetic (`+ - *`), comparisons and boolean
//! short-circuit so the JIT can trace them; the strict numeric hook (host)
//! supplies Python semantics for non-numeric operands (str/list concat, bignum
//! promotion). Everything Python-specific — name access, attribute/item access,
//! calls, object construction, iteration — lowers to a `CallBuiltin` that lands
//! in `builtins.rs`.
//!
//! Conditions are normalized through the `TRUTHY` builtin before a native
//! `JumpIfFalse`, because Python truthiness (empty containers, `None`, `0`, `""`
//! are falsy) differs from fusevm's default numeric truthiness. Compiler-internal
//! name strings (variable/attribute/method names) travel as native `Value::Str`
//! constants; Python-level `str` values are always heap `PyObj::Str` built by
//! `MKSTR`.

use crate::ast::*;
use crate::host::{binop as bop, iop, ops, unop, FuncDef, HandlerDef, TryDef};
use fusevm::{Chunk, ChunkBuilder, Op, Value};
use std::collections::{HashMap, HashSet};

/// A compiled program: the top-level chunk plus the def/lambda/class-body
/// template table (indexed by def id) and the try-block table.
#[derive(Default)]
pub struct Program {
    pub main: Chunk,
    pub functions: Vec<(String, FuncDef)>,
    pub procs: Vec<FuncDef>,
    pub tries: Vec<TryDef>,
    /// Compile-time `SyntaxWarning`s to emit to stderr before running (e.g.
    /// `'return' in a 'finally' block`). `(line, keyword)`; carried through the
    /// bytecode cache so a cache hit warns identically to a fresh compile.
    pub warnings: Vec<(u32, String)>,
    /// Traceback-caret position tables: `(chunk op_hash, op-index → span)` for the
    /// main chunk and every function/block chunk. Registered into the host's
    /// position registry at run time (`load_merged`) and carried through the
    /// bytecode cache so a cache hit draws identical carets.
    pub positions: Vec<(u64, Vec<Span>)>,
}

/// Rebase every func-id and try-id reference in `prog` so its ids sit above the
/// ids already loaded on the host. Func ids appear as the `LoadInt` immediately
/// before a `CallBuiltin(MKFUNC|MKLAMBDA, _)`; try ids as the `LoadInt` before
/// `CallBuiltin(TRY, 1)`. A no-op for the common single-run case (both offsets
/// 0), needed only for the REPL and `import`.
pub fn rebase_program(prog: &mut Program, func_off: usize, try_off: usize) {
    if func_off == 0 && try_off == 0 {
        return;
    }
    rebase_chunk(&mut prog.main, func_off, try_off);
    for (_, f) in &mut prog.functions {
        rebase_chunk(&mut f.chunk, func_off, try_off);
    }
    for t in &mut prog.tries {
        rebase_chunk(&mut t.body, func_off, try_off);
        for h in &mut t.handlers {
            let (tc, hb) = (&mut h.typ, &mut h.body);
            if let Some(tc) = tc {
                rebase_chunk(tc, func_off, try_off);
            }
            rebase_chunk(hb, func_off, try_off);
        }
        if let Some(e) = &mut t.orelse {
            rebase_chunk(e, func_off, try_off);
        }
        if let Some(f) = &mut t.finalbody {
            rebase_chunk(f, func_off, try_off);
        }
    }
}

fn rebase_chunk(chunk: &mut Chunk, func_off: usize, try_off: usize) {
    for i in 1..chunk.ops.len() {
        let off = match chunk.ops[i] {
            Op::CallBuiltin(id, _) if id == ops::MKFUNC || id == ops::MKLAMBDA => func_off,
            Op::CallBuiltin(id, 1) if id == ops::TRY || id == ops::LOOP_BODY => try_off,
            _ => continue,
        };
        if off == 0 {
            continue;
        }
        if let Op::LoadInt(v) = &mut chunk.ops[i - 1] {
            *v += off as i64;
        }
    }
    for sub in &mut chunk.sub_chunks {
        rebase_chunk(sub, func_off, try_off);
    }
}

/// `body`'s ops as they read once copied into `dst` at op index `base`: jump
/// targets moved by `base`, constant indices moved into `dst`'s pool.
///
/// `None` leaves the function unlinked. That happens when an op is not one this
/// relocation knows to be position-independent, so a new op that does carry an
/// index costs a link, never a wrong jump, or when `dst`'s constant pool is full
/// (the constants a refused body already added stay in the pool, unread).
fn relocate_body(body: &Chunk, dst: &mut ChunkBuilder, base: usize) -> Option<Vec<Op>> {
    if !body.sub_entries.is_empty() || !body.block_ranges.is_empty() || !body.sub_chunks.is_empty()
    {
        return None;
    }
    let mut consts: Vec<Option<u16>> = vec![None; body.constants.len()];
    body.ops
        .iter()
        .map(|op| {
            Some(match op {
                Op::LoadConst(i) => {
                    let i = *i as usize;
                    let moved = match consts.get(i)? {
                        Some(j) => *j,
                        None => dst.try_add_constant(body.constants[i].clone())?,
                    };
                    consts[i] = Some(moved);
                    Op::LoadConst(moved)
                }
                Op::Jump(t) => Op::Jump(t + base),
                Op::JumpIfTrue(t) => Op::JumpIfTrue(t + base),
                Op::JumpIfFalse(t) => Op::JumpIfFalse(t + base),
                Op::JumpIfTrueKeep(t) => Op::JumpIfTrueKeep(t + base),
                Op::JumpIfFalseKeep(t) => Op::JumpIfFalseKeep(t + base),
                Op::CallBuiltin(..)
                | Op::LoadInt(_)
                | Op::LoadFloat(_)
                | Op::LoadTrue
                | Op::LoadFalse
                | Op::LoadUndef
                | Op::Pop
                | Op::Dup
                | Op::Swap
                | Op::Rot
                | Op::GetSlot(_)
                | Op::SetSlot(_)
                | Op::Add
                | Op::Sub
                | Op::Mul
                | Op::Div
                | Op::Mod
                | Op::Pow
                | Op::Negate
                | Op::LogNot
                | Op::BitAnd
                | Op::BitOr
                | Op::BitXor
                | Op::Shl
                | Op::Shr
                | Op::NumEq
                | Op::NumNe
                | Op::NumLt
                | Op::NumLe
                | Op::NumGt
                | Op::NumGe
                | Op::MulModFloor
                | Op::MulAddModFloor => op.clone(),
                _ => return None,
            })
        })
        .collect()
}

/// Break/continue jump fixups for a native loop. When `signal` is set the loop
/// body runs as a `LOOP_BODY` sub-chunk, so `break`/`continue` emit control
/// signals instead of in-chunk jumps (they must cross a `try`/`with` boundary);
/// the `breaks`/`continues` fixup lists stay empty in that mode.
struct LoopCtx {
    breaks: Vec<usize>,
    continues: Vec<usize>,
    signal: bool,
}

#[derive(Default)]
pub struct Compiler {
    functions: Vec<(String, FuncDef)>,
    tries: Vec<TryDef>,
    loops: Vec<LoopCtx>,
    /// Active only while lowering the body of a *native* integer for-range loop
    /// (see `try_compile_native_range_for`): maps each loop-local Python name to a
    /// fusevm frame slot so `Name` loads/stores become `GetSlot`/`SetSlot` (direct
    /// Vec indexing) instead of `CallBuiltin(GETLOCAL/SETLOCAL)` (builtin dispatch
    /// and a string-keyed env dict). The hot loop then contains only native ops,
    /// which the interpreter runs far faster and the AOT/JIT native tier can
    /// lower.
    native_slots: Option<HashMap<String, u16>>,
    /// Next free fusevm slot index to hand out for a loop bound while emitting a
    /// native for-range nest (names take slots `0..k`; each loop's `stop` bound
    /// takes the next slot). Meaningful only while `native_slots` is `Some`.
    native_next_slot: u16,
    /// Frame slots for the FUNCTION currently being compiled: every local that
    /// can live in a `Vec<Value>` index instead of being hashed by name against
    /// the host's environment chain on every access.
    ///
    /// This is the ordinary path for an eligible function, unlike `native_slots`
    /// which covers one loop. A read of a name in here is `GetSlot`; a name that
    /// is NOT in here (a closure variable, a `global`, anything a nested scope can
    /// see) keeps the name-resolved path unchanged, so eligibility is decided per
    /// NAME and a partially-slotted function is normal.
    fn_slots: HashMap<String, u16>,
    /// Names in `fn_slots` whose every read is dominated by an assignment, so the
    /// read needs no `CHECK_BOUND`.
    fn_slots_bound: HashSet<String>,
    tmp: usize,
    debug: bool,
    /// The source line of the statement currently being lowered. Call ops carry
    /// it so an uncaught exception's traceback can name each call-site frame's
    /// line (expression ops otherwise emit line 0).
    cur_line: u32,
    /// Number of enclosing real scopes (`def`/`lambda`/class body) — comprehension
    /// hidden functions do NOT count. Decides whether a walrus (`:=`) inside a
    /// comprehension leaks to module scope (`global`, depth 0) or the enclosing
    /// function (`nonlocal`, depth > 0), per PEP 572.
    fn_depth: usize,
    /// Bound-name set of each enclosing *function* scope (`def`/`lambda`/
    /// comprehension), innermost last. A class body is NOT pushed — `nonlocal`
    /// resolution skips class scope. Used to validate `nonlocal` targets at
    /// compile time (CPython raises `SyntaxError` for an unbound / module-level
    /// `nonlocal`).
    func_scopes: Vec<HashSet<String>>,
    /// The dotted prefix for the `__qualname__` of an entity defined at the
    /// current point: `""` at module level, `"outer.<locals>."` inside a
    /// function `outer`, `"C."` inside class `C`. Appended with the entity name
    /// to form its qualified name (CPython's `co_qualname`).
    qual_prefix: String,
    /// The names the scope being lowered declares `global`: a function or class
    /// bound to one is qualified as if defined at module level.
    scope_globals: HashSet<String>,
    /// Compile-time `SyntaxWarning`s collected while lowering (see `Program`).
    warnings: Vec<(u32, String)>,
    /// Interactive ("single") compile mode: a top-level (`fn_depth == 0`)
    /// expression statement is routed through `sys.displayhook` (`ops::DISPLAYHOOK`)
    /// instead of being discarded, so the REPL echoes `repr(value)` for non-`None`
    /// results. Off for ordinary script compiles.
    interactive: bool,
    /// The interpreter's optimization level (`sys.flags.optimize`, set by
    /// `-O`/`-OO`/`PYTHONOPTIMIZE`). Level 1 drops every `assert`; level 2 also
    /// drops docstrings — CPython's `codegen_assert` and the `c_optimize < 2`
    /// docstring guard in `codegen.c`.
    optimize: u8,
    /// True while lowering a class body's own statements (not a nested def/class):
    /// a simple annotation (`x: int`) there records `x` into the class's
    /// `__annotations__` dict, so `dataclass`/`typing.NamedTuple` and
    /// `Cls.__annotations__` see the fields.
    in_class_body: bool,
    /// How many enclosing `def`/`lambda` scopes the code being lowered sits in.
    ///
    /// `return`, `yield` and `yield from` are only legal inside one. A CLASS
    /// body resets this to zero rather than inheriting it: CPython rejects
    /// `def f(): class C: return 1` exactly as it rejects a bare module-level
    /// `return`. Comprehensions lower through `ScopeKind::Function`, which is
    /// right — their synthetic bodies really do `return` the accumulator.
    def_depth: usize,
    /// Whether `await` is legal at the current point (see [`AwaitScope`]). A
    /// comprehension inherits it from its enclosing function; a `def`/`lambda`
    /// and a class body replace it.
    await_scope: AwaitScope,
    /// `from __future__ import annotations` (PEP 563): every annotation is
    /// compiled as the string [`crate::unparse::expr_as_unicode`] makes of it.
    future_annotations: bool,
    /// The current scope is an asynchronous generator (`async def` whose own
    /// body yields): a `return` with a value there is a compile-time error.
    async_generator: bool,
    /// True while lowering a comprehension's hidden body. An illegal `await`
    /// there is reported as an asynchronous *comprehension* outside an async
    /// function, which is the message CPython uses.
    in_comprehension: bool,
    /// The free variables (`co_freevars`) of the function being lowered. A
    /// read of one that has no value is `NameError: cannot access free
    /// variable ...`, not the plain `name ... is not defined`.
    cur_freevars: HashSet<String>,
    /// The extent of the outermost list/set/dict comprehension being lowered
    /// in the nearest non-comprehension scope, where CPython's symbol table
    /// reports an asynchronous comprehension outside an async function.
    comp_span: Span,
    /// The source span of the caret-bearing expression currently being lowered,
    /// peeled from its `Expr::Spanned` wrapper. Recorded against the raising op's
    /// index so an uncaught exception can underline the exact sub-expression
    /// (CPython 3.11+ traceback carets). `Span::NONE` for synthetic nodes.
    node_span: Span,
    /// The extent of the statement being lowered, when the parser recorded it.
    stmt_span: Option<(u32, u32, u32, u32)>,
    /// The source span of the `yield`/`yield from`/`await` being lowered, from
    /// its `Expr::Spanned` wrapper; `Span::NONE` when it has none.
    suspend_span: Span,
    /// Set before lowering the direct call value of an `x = f(...)` / `return
    /// f(...)` statement; consumed by the outermost `Spanned` peel to mark that
    /// call's span `suppress` (CPython omits the caret when such a call raises).
    suppress_hint: bool,
    /// Per-chunk table of op-index → span, mirroring the currently-building
    /// `ChunkBuilder`. A stack because function/loop bodies build nested chunks;
    /// each frame is registered under its chunk's `op_hash` when the chunk is
    /// finished (see `begin_chunk`/`finish_chunk`).
    positions: Vec<Vec<Span>>,
    /// Finished per-chunk position tables paired with their chunk `op_hash`,
    /// accumulated as each chunk is built and handed to `Program.positions`.
    collected_positions: Vec<(u64, Vec<Span>)>,
    /// Def ids whose body can run as a fusevm frame on the main chunk's VM:
    /// a plain function whose body never leaves its chunk ([`stays_in_chunk`]).
    /// `link_functions` copies each one into the main chunk.
    linkable: Vec<usize>,
    /// Whether a name the current scope neither slots nor closes over is a
    /// global or a builtin, which it is in the body of a slot-safe function: its
    /// every local is a slot and every free variable reads through `GETFREE`.
    /// Such a read is `GETGLOBAL` (CPython's `LOAD_GLOBAL`) rather than a walk
    /// of the environment chain that can only end at the module.
    names_global: bool,
    /// Set by `build_annotation_scope` for the scope it is about to build when
    /// that scope sits directly in a class body and so reads the class
    /// namespace (`FuncDef::sees_class_scope`) before the globals.
    next_sees_class_scope: bool,
    /// Inside a function nested (at any depth) in a class body, with no class
    /// body in between: where a read of `__class__` names the class being
    /// defined (CPython's implicit `__class__` cell).
    in_method_scope: bool,
    /// Whether the method being compiled — the function directly in a class
    /// body — or a function nested in it reads `__class__`, so its calls bind
    /// it (`FuncDef::binds_class_cell`).
    method_reads_class: bool,
}

/// The kind of scope a hidden function represents, controlling whether it is a
/// `nonlocal` resolution target (class bodies are transparent to `nonlocal`).
#[derive(Clone, Copy, PartialEq)]
enum ScopeKind {
    /// A `def`/`lambda`: a real function scope for `nonlocal`.
    Function,
    /// A comprehension's hidden function. A real function scope for `nonlocal`
    /// and `return`, but TRANSPARENT to `await`: `[await x for x in xs]` is
    /// legal exactly where its enclosing function makes `await` legal, so the
    /// comprehension inherits the enclosing `AwaitScope` instead of opening a
    /// synchronous one.
    Comprehension,
    /// A class body: names resolve dynamically and it is skipped by `nonlocal`.
    ClassBody,
    /// The function holding a generic definition's type parameters
    /// (`compile_generic`): a function scope, invisible to `__qualname__` and
    /// to whether the definition stands in a class body.
    TypeParams,
}

/// What a generic definition is stored under in the scope of its type
/// parameters: this prefix, then its name (`compile_generic`).
const GENERIC_PREFIX: &str = ".generic ";
/// The tuple of type parameters, in that scope.
const TYPE_PARAMS: &str = ".type_params";
/// `Generic[type parameters]`, the base a generic class gets, in that scope.
const GENERIC_BASE: &str = ".generic_base";

/// The name a definition carries, without [`GENERIC_PREFIX`].
fn defined_name(name: &str) -> &str {
    name.strip_prefix(GENERIC_PREFIX).unwrap_or(name)
}

/// The statement `name = value`.
fn assign_name(name: &str, value: Expr) -> Stmt {
    Stmt::from(StmtKind::Assign {
        targets: vec![Expr::Name(name.to_string())],
        value,
    })
}

impl ScopeKind {
    /// Whether this scope is a real function scope (`nonlocal` target, own
    /// locals/freevars/slots) — everything except a class body.
    fn is_function(self) -> bool {
        self != ScopeKind::ClassBody
    }
}

/// Where the code being lowered sits with respect to `await`. CPython rejects
/// `await` at compile time outside any function (`'await' outside function`)
/// and inside a non-`async` one (`'await' outside async function`).
#[derive(Clone, Copy, PartialEq, Default)]
enum AwaitScope {
    /// Module level or a class body — `await` here is "outside function".
    #[default]
    Module,
    /// A plain `def`/`lambda`.
    Sync,
    /// An `async def`, and any comprehension lowered inside one.
    Async,
}

thread_local! {
    static EXPR_LINE_SHIFT: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// While alive, expression lines are numbered this many lines up: `eval`
/// compiles its source inside a wrapper that pushes it one line down.
pub struct ExprLineShift(u32);

impl ExprLineShift {
    pub fn set(shift: u32) -> ExprLineShift {
        ExprLineShift(EXPR_LINE_SHIFT.with(|s| s.replace(shift)))
    }
}

impl Drop for ExprLineShift {
    fn drop(&mut self) {
        EXPR_LINE_SHIFT.with(|s| s.set(self.0));
    }
}

/// Compile a parsed program. `debug` enables per-statement DAP line markers.
pub fn compile(stmts: &[Stmt], debug: bool) -> Result<Program, String> {
    compile_ex(stmts, debug, false)
}

/// Compile with the interactive ("single") flag set: top-level expression
/// statements echo their value via `sys.displayhook`. Used only by the REPL.
pub fn compile_interactive(stmts: &[Stmt]) -> Result<Program, String> {
    compile_ex(stmts, false, true)
}

fn compile_ex(stmts: &[Stmt], debug: bool, interactive: bool) -> Result<Program, String> {
    // Every walk checks the native stack (`_Py_EnterRecursiveCall(" during
    // compilation")`). One that cannot return an error records it and stops
    // descending; the error it recorded is raised in place of whatever the
    // compile went on to produce, which was built from a partial answer.
    crate::stack::clear_pending();
    let compiled = crate::stack::with_frontend_stack(|| compile_checked(stmts, debug, interactive));
    match crate::stack::take_pending() {
        Some(overflow) => Err(overflow),
        None => compiled,
    }
}

fn compile_checked(stmts: &[Stmt], debug: bool, interactive: bool) -> Result<Program, String> {
    // Private-name mangling: `self.__x` inside `class C` is `self._C__x`.
    // CPython does this in the compiler, not the parser, and so does pythonrs —
    // `ast.parse` must keep showing the name as written, and it reaches the same
    // `parser::parse` without ever coming through here.
    //
    // `"_"` as the outermost class name mangles nothing (a class name that is
    // all underscores has no prefix left to disambiguate with, so `mangle`
    // declines), which is exactly right for module scope; the pass switches to
    // the real name at each `ClassDef` it walks into.
    let mut owned;
    let stmts = if crate::mangle::has_class(stmts) {
        owned = stmts.to_vec();
        crate::mangle::mangle_body("_", &mut owned);
        &owned[..]
    } else {
        stmts
    };
    // CPython builds the whole symbol table before it generates code, so its
    // declaration errors win over every error codegen raises.
    let future = crate::symtable::check(stmts)?;
    let mut c = Compiler {
        future_annotations: future.annotations,
        debug,
        interactive,
        optimize: crate::host::optimize_level(),
        ..Default::default()
    };
    let mut b = ChunkBuilder::new();
    c.begin_chunk();
    // PEP 563: an annotated module keeps its annotation strings in an eager
    // `__annotations__` dict (`SETUP_ANNOTATIONS`), set up before anything runs.
    if c.future_annotations && stmts.iter().any(is_ann_assign) {
        let setup = Stmt::from(StmtKind::Assign {
            targets: vec![Expr::Name("__annotations__".to_string())],
            value: Expr::Dict(Vec::new()),
        });
        c.compile_stmts(&mut b, std::slice::from_ref(&setup))?;
    }
    // CPython stores a module's docstring as `__doc__` before running the body,
    // and emits that store ONLY when the body actually opens with a string
    // literal (`exec("x=1", g)` leaves `g` without a `__doc__`).
    if let Some(doc) = c.docstring(stmts) {
        let store = Stmt::from(StmtKind::Assign {
            targets: vec![Expr::Name("__doc__".to_string())],
            value: Expr::Str(doc),
        });
        c.compile_stmts(&mut b, std::slice::from_ref(&store))?;
    }
    c.compile_stmts(&mut b, stmts)?;
    c.link_functions(&mut b);
    let main = c.finish_chunk(b);
    Ok(Program {
        main,
        functions: c.functions,
        procs: Vec::new(),
        tries: c.tries,
        warnings: c.warnings,
        positions: c.collected_positions,
    })
}

fn argc(n: usize) -> Result<u8, String> {
    u8::try_from(n).map_err(|_| "too many arguments (>255) for one call".to_string())
}

/// The namespace plumbing a native for-range loop needs around its body: which
/// Python names to seed into frame slots on entry (`loads`), which to write back
/// to the namespace on exit (`writebacks`), and which slots need a type guard
/// because a namespace value could be a non-int. Grouped so `emit_loop_core`
/// takes one parameter for the whole concern rather than three parallel slices.
/// The counted range a native for-range loop walks: the slot holding the
/// induction variable, the slot holding the (already-evaluated) stop bound, and
/// the step. Grouped so the three always travel together.
#[derive(Clone, Copy)]
struct NativeLoopRange {
    target_slot: u16,
    stop_slot: u16,
    step: i64,
}

#[derive(Clone, Copy)]
struct NativeLoopNs<'a> {
    loads: &'a [(String, u16)],
    writebacks: &'a [(String, u16)],
    guard_slots: &'a [u16],
}

impl NativeLoopNs<'static> {
    /// A loop that seeds nothing, writes back nothing, and guards nothing.
    const EMPTY: Self = Self {
        loads: &[],
        writebacks: &[],
        guard_slots: &[],
    };
}

impl Compiler {
    // ── traceback-caret position tables ──────────────────────────────────
    /// Open a fresh position frame for a chunk about to be built. Pair with
    /// `finish_chunk` so the frame is registered and popped in balance.
    fn begin_chunk(&mut self) {
        self.positions.push(Vec::new());
    }
    /// Finalize `b` into a `Chunk` and register the open position frame under the
    /// chunk's `op_hash` (stable across the clones made per call), padded to the
    /// op count. `record_err_line` looks the table up at raise time.
    fn finish_chunk(&mut self, mut b: ChunkBuilder) -> Chunk {
        // A native `+`/`-`/`*` that makes a NaN hands it to the numeric hook,
        // which mints it as a new float object (`builtins::new_object_result`):
        // CPython's `inf - inf` is a fresh object with an identity of its own.
        b.set_nan_result_hook(true);
        let mut frame = self.positions.pop().unwrap_or_default();
        // Position tables are looked up by the chunk's `op_hash` (ops and
        // constants), so two chunks with identical ops at different places in
        // the source would share one table and draw each other's carets. A
        // constant derived from the spans keeps their hashes apart.
        {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for sp in &frame {
                (
                    sp.line,
                    sp.end_line,
                    sp.start,
                    sp.end,
                    (sp.anchor_line, sp.anchor_start),
                    (sp.anchor_end_line, sp.anchor_end),
                )
                    .hash(&mut h);
                sp.suppress.hash(&mut h);
            }
            // A main chunk whose pool the linker filled goes without the salt
            // rather than failing the compile.
            let _ = b.try_add_constant(Value::Int((h.finish() >> 1) as i64));
        }
        let c = b.build();
        frame.resize(c.ops.len(), Span::NONE);
        // Collect rather than register: `load_merged` registers the whole set at
        // run time, so a cache-loaded program (which skips compilation) registers
        // identically from `Program.positions`.
        self.collected_positions.push((c.op_hash, frame));
        c
    }
    /// Copy each [`Compiler::linkable`] function body to the end of the main
    /// chunk `b` and record where it starts in [`FuncDef::linked`].
    ///
    /// A call made by code on the main chunk's VM then enters the copy as a
    /// fusevm frame on that same VM (`host::enter_linked`), where any other
    /// caller still runs the function's own chunk on a VM of its own. The main
    /// code jumps over the copies, and each copy ends in a `return None` for
    /// the body that falls off its end.
    fn link_functions(&mut self, b: &mut ChunkBuilder) {
        if self.linkable.is_empty() {
            return;
        }
        let exit = b.emit(Op::Jump(0), 0);
        for id in std::mem::take(&mut self.linkable) {
            let body = &self.functions[id].1.chunk;
            let Some(ops) = relocate_body(body, b, b.current_pos()) else {
                continue;
            };
            let lines = body.lines.clone();
            let spans = self
                .collected_positions
                .iter()
                .find(|(hash, _)| *hash == body.op_hash)
                .map(|(_, table)| table.clone())
                .unwrap_or_default();
            let entry = b.current_pos();
            for (i, op) in ops.into_iter().enumerate() {
                let idx = b.emit(op, lines.get(i).copied().unwrap_or(0));
                if let Some(&sp) = spans.get(i).filter(|sp| sp.is_some()) {
                    let frame = self.positions.last_mut().expect("main position frame");
                    frame.resize(frame.len().max(idx + 1), Span::NONE);
                    frame[idx] = sp;
                }
            }
            b.emit(Op::LoadUndef, 0);
            b.emit(Op::CallBuiltin(ops::SIG_RETURN, 1), 0);
            self.functions[id].1.linked = Some(entry as u32);
        }
        let end = b.current_pos();
        b.patch_jump(exit, end);
    }

    /// Record `self.node_span` (the caret-bearing expr being lowered) against the
    /// raising op at `idx` in the current chunk's position frame.
    fn record_span(&mut self, idx: usize) {
        let sp = self.node_span;
        if !sp.is_some() {
            return;
        }
        if let Some(frame) = self.positions.last_mut() {
            if frame.len() <= idx {
                frame.resize(idx + 1, Span::NONE);
            }
            frame[idx] = sp;
        }
    }

    /// The source line of a span's line in the text that was parsed.
    fn source_line(line: u32) -> u32 {
        line.saturating_sub(EXPR_LINE_SHIFT.with(|s| s.get()))
            .max(1)
    }

    /// Emit an op that can raise, positioned at the expression being lowered.
    fn emit_here(&mut self, b: &mut ChunkBuilder, op: Op) -> usize {
        let idx = b.emit(op, self.cur_line);
        self.record_span(idx);
        idx
    }

    /// Emit an op that can raise, positioned at its operand `e`.
    fn emit_at(&mut self, b: &mut ChunkBuilder, op: Op, e: &Expr) -> usize {
        let sp = e.span();
        let line = if sp.is_some() {
            Self::source_line(sp.line)
        } else {
            self.cur_line
        };
        let idx = b.emit(op, line);
        let prev = std::mem::replace(&mut self.node_span, sp);
        self.record_span(idx);
        self.node_span = prev;
        idx
    }

    /// Give op `idx` a statement's extent as its caret span (CPython underlines a
    /// whole `raise` statement). `span` is the parser's 1-based `(lineno, offset,
    /// end_lineno, end_offset)`.
    fn record_stmt_span(&mut self, idx: usize, span: Option<(u32, u32, u32, u32)>) {
        let Some((line, offset, end_line, end_offset)) = span else {
            return;
        };
        let sp = Span {
            line,
            end_line,
            start: offset - 1,
            end: end_offset - 1,
            ..Span::NONE
        };
        let prev = std::mem::replace(&mut self.node_span, sp);
        self.record_span(idx);
        self.node_span = prev;
    }

    // ── emit helpers ─────────────────────────────────────────────────────
    fn name_const(&self, b: &mut ChunkBuilder, s: &str) {
        let k = b.add_constant(Value::str(s));
        b.emit(Op::LoadConst(k), 0);
    }
    fn strlit(&self, b: &mut ChunkBuilder, s: &str) {
        let k = b.add_constant(Value::str(s));
        b.emit(Op::LoadConst(k), 0);
        b.emit(Op::CallBuiltin(ops::MKSTR, 1), 0);
    }

    fn compile_stmts(&mut self, b: &mut ChunkBuilder, stmts: &[Stmt]) -> Result<(), String> {
        for s in stmts {
            self.compile_stmt(b, s)?;
        }
        Ok(())
    }

    fn compile_stmt(&mut self, b: &mut ChunkBuilder, s: &Stmt) -> Result<(), String> {
        crate::stack::enter_compile()?;
        if s.line != 0 {
            self.cur_line = s.line;
        }
        self.stmt_span = s.span;
        if self.debug && s.line != 0 {
            b.emit(Op::LoadInt(s.line as i64), s.line);
            b.emit(Op::CallBuiltin(ops::DBG_LINE, 1), s.line);
            b.emit(Op::Pop, s.line);
        }
        let line = s.line;
        match &s.kind {
            StmtKind::Expr(e) => {
                self.compile_expr(b, e)?;
                // Interactive REPL: echo a top-level expression's value through
                // `sys.displayhook` (CPython "single" mode). Nested scopes
                // (`def`/`lambda`/class body, `fn_depth > 0`) discard as normal.
                if self.interactive && self.fn_depth == 0 {
                    b.emit(Op::CallBuiltin(ops::DISPLAYHOOK, 1), line);
                    b.emit(Op::Pop, line);
                } else {
                    b.emit(Op::Pop, line);
                }
            }
            StmtKind::Pass => {}
            StmtKind::Assign { targets, value } => {
                // CPython omits the caret when a single `name = call(...)`'s call
                // raises; flag the value's call span so the renderer hides it.
                self.suppress_hint = targets.len() == 1
                    && matches!(targets[0].unspanned(), Expr::Name(_))
                    && matches!(value.unspanned(), Expr::Call { .. });
                self.compile_expr(b, value)?;
                self.suppress_hint = false;
                // Store to every target (dup for all but the last).
                for (i, t) in targets.iter().enumerate() {
                    if i + 1 < targets.len() {
                        b.emit(Op::Dup, line);
                    }
                    self.compile_assign(b, t)?;
                }
            }
            StmtKind::AnnAssign {
                target,
                annotation,
                value,
            } => {
                if value.is_none() {
                    self.compile_unassigned_target(b, target)?;
                }
                // In a class body, a *simple* (bare-name) annotation records
                // `__annotations__[name] = <annotation>` so dataclass /
                // typing.NamedTuple and `Cls.__annotations__` see the field.
                // PEP 563: the value is assigned first, then the annotation's
                // string is stored, in a class body or at module level alike
                // (`codegen_annassign`). Nothing is evaluated.
                if self.future_annotations && self.def_depth == 0 {
                    if let Some(v) = value {
                        self.compile_expr(b, v)?;
                        self.compile_assign(b, target)?;
                    }
                    if let Expr::Name(n) = target.unspanned() {
                        let text = crate::unparse::expr_as_unicode(annotation);
                        self.compile_expr(b, &Expr::Str(text))?;
                        let slot = Expr::Subscript(
                            Box::new(Expr::Name("__annotations__".into())),
                            Box::new(Expr::Str(n.clone())),
                        );
                        self.compile_assign(b, &slot)?;
                    }
                    return Ok(());
                }
                if self.in_class_body {
                    if let Expr::Name(n) = target.unspanned() {
                        // The annotation is compiled as a thunk so a forward
                        // reference (`x: SomeLaterName`) does not abort the class
                        // body — `TRY_ANNOTATION` records `__annotations__[key] =
                        // thunk()` and skips the entry on a NameError.
                        self.name_const(b, "__annotations__");
                        b.emit(Op::CallBuiltin(ops::GETLOCAL, 1), self.cur_line); // [dict]
                        self.strlit(b, n); // [dict, key]
                        let ann_body = vec![Stmt::from(StmtKind::Return(Some(annotation.clone())))];
                        let empty = Params::default();
                        self.fn_depth += 1;
                        let thunk_id = self.build_annotation_scope("<annotate>", &empty, &ann_body);
                        self.fn_depth -= 1;
                        self.emit_make_func(b, thunk_id?, &empty)?; // [dict, key, thunk]
                        b.emit(Op::CallBuiltin(ops::TRY_ANNOTATION, 3), 0);
                    }
                }
                if let Some(v) = value {
                    self.compile_expr(b, v)?;
                    self.compile_assign(b, target)?;
                }
            }
            StmtKind::AugAssign { target, op, value } => {
                self.compile_augassign(b, target, *op, value)?;
            }
            StmtKind::If { test, body, orelse } => {
                self.compile_if(b, test, body, orelse)?;
            }
            StmtKind::While { test, body, orelse } => {
                self.compile_while(b, test, body, orelse)?;
            }
            StmtKind::For {
                target,
                iter,
                body,
                orelse,
                is_async,
            } => {
                if *is_async {
                    self.compile_async_for(b, target, iter, body, orelse)?;
                } else {
                    self.compile_for(b, target, iter, body, orelse)?;
                }
            }
            StmtKind::FuncDef { type_params, .. } | StmtKind::ClassDef { type_params, .. }
                if !type_params.is_empty() =>
            {
                self.compile_generic(b, s)?;
            }
            StmtKind::FuncDef {
                name,
                params,
                body,
                decorators,
                is_async,
                ..
            } => {
                self.compile_funcdef(b, name, params, body, decorators, *is_async)?;
            }
            StmtKind::ClassDef {
                name,
                bases,
                keywords,
                body,
                decorators,
                ..
            } => {
                self.compile_classdef(b, name, bases, keywords, body, decorators)?;
            }
            StmtKind::BindTypeParams { params, for_class } => {
                self.compile_bind_type_params(b, params, *for_class)?;
            }
            StmtKind::TypeAlias {
                name,
                params,
                value,
            } => self.compile_type_alias(b, name, params, value)?,
            StmtKind::Return(e) => {
                // A module-level (or class-body) `return` is a compile-time
                // SyntaxError in CPython. pythonrs used to lower it and run it,
                // so `return 1` as a whole program simply succeeded.
                if self.def_depth == 0 {
                    return Err("SyntaxError: 'return' outside function".to_string());
                }
                // `codegen_return`: an asynchronous generator cannot return a
                // value, not even an explicit `None`.
                if e.is_some() && self.async_generator {
                    return Err(compiler_error(
                        "'return' with value in async generator",
                        s.span,
                    ));
                }
                match e {
                    Some(e) => {
                        // CPython omits the caret when `return name(...)`'s call
                        // raises (value is a `Call` on a bare `Name` func).
                        self.suppress_hint = matches!(
                            e.unspanned(),
                            Expr::Call { func, .. } if matches!(func.unspanned(), Expr::Name(_))
                        );
                        self.compile_expr(b, e)?;
                        self.suppress_hint = false;
                    }
                    None => {
                        b.emit(Op::LoadUndef, line);
                    }
                }
                b.emit(Op::CallBuiltin(ops::SIG_RETURN, 1), line);
            }
            StmtKind::Break => {
                let lc = self
                    .loops
                    .last_mut()
                    .ok_or("SyntaxError: 'break' outside loop")?;
                if lc.signal {
                    b.emit(Op::CallBuiltin(ops::SIG_BREAK, 0), line);
                    b.emit(Op::Pop, line);
                } else {
                    let j = b.emit(Op::Jump(0), line);
                    self.loops.last_mut().unwrap().breaks.push(j);
                }
            }
            StmtKind::Continue => {
                let lc = self
                    .loops
                    .last_mut()
                    .ok_or("SyntaxError: 'continue' not properly in loop")?;
                if lc.signal {
                    b.emit(Op::CallBuiltin(ops::SIG_CONTINUE, 0), line);
                    b.emit(Op::Pop, line);
                } else {
                    let j = b.emit(Op::Jump(0), line);
                    self.loops.last_mut().unwrap().continues.push(j);
                }
            }
            StmtKind::Delete(targets) => {
                for t in targets {
                    self.compile_delete(b, t)?;
                }
            }
            StmtKind::Global(names) => {
                for n in names {
                    self.name_const(b, n);
                    b.emit(Op::CallBuiltin(ops::DECLARE_GLOBAL, 1), line);
                    b.emit(Op::Pop, line);
                }
            }
            StmtKind::Nonlocal(names) => {
                for n in names {
                    self.check_nonlocal_binding(n).map_err(|e| match s.span {
                        Some(span) => crate::symtable::symtable_error(&e, span),
                        None => e,
                    })?;
                    self.name_const(b, n);
                    b.emit(Op::CallBuiltin(ops::DECLARE_NONLOCAL, 1), line);
                    b.emit(Op::Pop, line);
                }
            }
            StmtKind::Match { subject, cases } => {
                self.compile_match(b, subject, cases)?;
            }
            StmtKind::Raise { exc, cause } => match exc {
                Some(e) => match cause {
                    Some(c) => {
                        // `raise E from C`: push cause then exc; b_raise(2) pops
                        // exc first, then cause, and wires `__cause__`.
                        self.compile_expr(b, c)?;
                        self.compile_expr(b, e)?;
                        let op = b.emit(Op::CallBuiltin(ops::RAISE, 2), line);
                        self.record_stmt_span(op, s.span);
                    }
                    None => {
                        self.compile_expr(b, e)?;
                        let op = b.emit(Op::CallBuiltin(ops::RAISE, 1), line);
                        self.record_stmt_span(op, s.span);
                    }
                },
                None => {
                    b.emit(Op::CallBuiltin(ops::RERAISE, 0), line);
                    b.emit(Op::Pop, line);
                }
            },
            StmtKind::Try {
                body,
                handlers,
                orelse,
                finalbody,
            } => {
                self.compile_try(b, body, handlers, orelse, finalbody)?;
            }
            StmtKind::With {
                items,
                body,
                is_async,
            } => {
                self.compile_with(b, items, body, *is_async)?;
            }
            StmtKind::Assert { test, msg } => {
                self.compile_assert(b, test, msg)?;
            }
            StmtKind::Import(aliases) => {
                for a in aliases {
                    match &a.asname {
                        // `import a.b.c as x` binds the LEAF submodule to `x`.
                        Some(asname) => {
                            self.strlit(b, &a.name);
                            let op = b.emit(Op::CallBuiltin(ops::IMPORT, 1), line);
                            self.record_stmt_span(op, s.span);
                            self.store_name(b, asname);
                        }
                        // `import a.b.c` imports the whole chain (each level bound
                        // on its parent) but binds only the TOP package `a` — so
                        // `a.b.c` is then reached by attribute access. CPython's
                        // IMPORT_NAME returns the top module when fromlist is empty.
                        None => {
                            let top = a.name.split('.').next().unwrap_or(&a.name).to_string();
                            self.strlit(b, &a.name);
                            let op = b.emit(Op::CallBuiltin(ops::IMPORT, 1), line);
                            self.record_stmt_span(op, s.span);
                            if top != a.name {
                                // Discard the leaf, import the top package for the binding.
                                b.emit(Op::Pop, 0);
                                self.strlit(b, &top);
                                let op = b.emit(Op::CallBuiltin(ops::IMPORT, 1), line);
                                self.record_stmt_span(op, s.span);
                            }
                            self.store_name(b, &top);
                        }
                    }
                }
            }
            StmtKind::ImportFrom {
                module,
                names,
                level,
            } => {
                let m = module.clone().unwrap_or_default();
                for a in names {
                    // A relative import (`from . import x`, `from ..pkg import y`)
                    // resolves at runtime against the module's `__package__`, since
                    // the leading dots' meaning depends on where the module lives.
                    if *level > 0 {
                        if a.name == "*" {
                            b.emit(Op::LoadInt(*level as i64), line);
                            self.strlit(b, &m);
                            self.strlit(b, "*");
                            let op = b.emit(Op::CallBuiltin(ops::IMPORT_RELATIVE, 3), line);
                            self.record_stmt_span(op, s.span);
                            let op = b.emit(Op::CallBuiltin(ops::IMPORT_STAR, 1), line);
                            self.record_stmt_span(op, s.span);
                            b.emit(Op::Pop, 0);
                            continue;
                        }
                        b.emit(Op::LoadInt(*level as i64), line);
                        self.strlit(b, &m);
                        self.strlit(b, &a.name);
                        let op = b.emit(Op::CallBuiltin(ops::IMPORT_RELATIVE, 3), line);
                        self.record_stmt_span(op, s.span);
                        let bind = a.asname.clone().unwrap_or_else(|| a.name.clone());
                        self.store_name(b, &bind);
                        continue;
                    }
                    // `from m import *`: import the module, then bind all of its
                    // public names in one op (which leaves an `Undef` to pop).
                    if a.name == "*" {
                        self.strlit(b, &m);
                        let op = b.emit(Op::CallBuiltin(ops::IMPORT, 1), line);
                        self.record_stmt_span(op, s.span);
                        let op = b.emit(Op::CallBuiltin(ops::IMPORT_STAR, 1), line);
                        self.record_stmt_span(op, s.span);
                        b.emit(Op::Pop, 0);
                        continue;
                    }
                    self.strlit(b, &m);
                    let op = b.emit(Op::CallBuiltin(ops::IMPORT, 1), line);
                    self.record_stmt_span(op, s.span);
                    self.strlit(b, &a.name);
                    let op = b.emit(Op::CallBuiltin(ops::IMPORT_FROM, 2), line);
                    self.record_stmt_span(op, s.span);
                    let bind = a.asname.clone().unwrap_or_else(|| a.name.clone());
                    self.store_name(b, &bind);
                }
            }
        }
        Ok(())
    }

    /// The frame slot holding `name`, if it has one. A loop-local promotion
    /// (`native_slots`) wins over the function-wide table so the native loop
    /// lowering keeps its own numbering.
    fn slot_of(&self, name: &str) -> Option<u16> {
        if let Some(s) = self.native_slots.as_ref().and_then(|m| m.get(name)) {
            return Some(*s);
        }
        self.fn_slots.get(name).copied()
    }

    fn store_name(&self, b: &mut ChunkBuilder, name: &str) {
        // stack: [value] -> SETLOCAL([name, value]) -> value ; pop
        // Push name UNDER value: emit name then swap.
        if let Some(slot) = self.slot_of(name) {
            b.emit(Op::SetSlot(slot), 0); // consumes the value on top of stack
            return;
        }
        self.name_const(b, name);
        b.emit(Op::Swap, 0);
        b.emit(Op::CallBuiltin(ops::SETLOCAL, 2), 0);
        b.emit(Op::Pop, 0);
    }

    fn compile_assign(&mut self, b: &mut ChunkBuilder, target: &Expr) -> Result<(), String> {
        crate::stack::enter_compile()?;
        // Value is on top of stack. Peel the parser's span wrapper so a target
        // like `x`, `a.b`, or `a[i]` (all `Spanned`) matches structurally —
        // keeping it as the active `node_span`, because a subscript STORE can
        // raise (`d[[1]] = 2`) and its traceback caret comes from that span.
        if let Expr::Spanned(inner, sp) = target {
            let prev = std::mem::replace(&mut self.node_span, *sp);
            let r = self.compile_assign(b, inner);
            self.node_span = prev;
            return r;
        }
        let target = target.unspanned();
        match target {
            Expr::Name(n) => {
                if let Some(slot) = self.slot_of(n) {
                    b.emit(Op::SetSlot(slot), 0); // consumes the value on top
                } else {
                    self.name_const(b, n);
                    b.emit(Op::Swap, 0);
                    b.emit(Op::CallBuiltin(ops::SETLOCAL, 2), 0);
                    b.emit(Op::Pop, 0);
                }
            }
            // Like the subscript store below, an attribute store raises on its
            // own (`__slots__` rejection, a `property` with no setter, a
            // read-only builtin attribute), so the op carries the line and the
            // target's span or the traceback renders `line 0` with no carets.
            Expr::Attribute(recv, attr) => {
                // stack: [value]; need [recv, name, value]
                self.compile_expr(b, recv)?; // [value, recv]
                self.name_const(b, attr); // [value, recv, name]
                b.emit(Op::Rot, 0); // rotate value to top: [recv, name, value]
                let op = b.emit(Op::CallBuiltin(ops::SETATTR, 3), self.cur_line);
                self.record_span(op);
                b.emit(Op::Pop, 0);
            }
            // The store op carries the statement's line and the target's span:
            // `d[[1]] = 2` raises on the unhashable key, and with line 0 that
            // traceback rendered `line 0` with no source line and no carets.
            Expr::Subscript(recv, idx) => {
                self.compile_expr(b, recv)?; // [value, recv]
                self.compile_subscript_index(b, idx)?; // [value, recv, idx]
                b.emit(Op::Rot, 0); // [recv, idx, value]
                let op = b.emit(Op::CallBuiltin(ops::SETITEM, 3), self.cur_line);
                self.record_span(op);
                b.emit(Op::Pop, 0);
            }
            Expr::Tuple(items) | Expr::List(items) => {
                self.compile_unpack_assign(b, items)?;
            }
            Expr::Starred(inner) => self.compile_assign(b, inner)?,
            _ => return Err("SyntaxError: cannot assign to this expression".into()),
        }
        Ok(())
    }

    fn compile_unpack_assign(
        &mut self,
        b: &mut ChunkBuilder,
        items: &[Expr],
    ) -> Result<(), String> {
        let star_idx = items
            .iter()
            .position(|e| matches!(e, Expr::Starred(_)))
            .map(|i| i as i64)
            .unwrap_or(-1);
        // stack [iterable] -> UNPACK pushes items with items[0] on top.
        b.emit(Op::LoadInt(items.len() as i64), 0);
        b.emit(Op::LoadInt(star_idx), 0);
        // A wrong item count raises here, so the op carries the line and the
        // target's span (`a, b = [1]` carets `a, b`), as CPython's UNPACK_SEQUENCE.
        let op = b.emit(Op::CallBuiltin(ops::UNPACK, 3), self.cur_line);
        self.record_span(op);
        for t in items {
            self.compile_assign(b, t)?;
        }
        Ok(())
    }

    /// `codegen_annassign` for `target: ann` without a value: nothing is
    /// assigned, but the object of an attribute or subscript target and the index
    /// are evaluated.
    fn compile_unassigned_target(
        &mut self,
        b: &mut ChunkBuilder,
        target: &Expr,
    ) -> Result<(), String> {
        let (object, index) = match target.unspanned() {
            Expr::Attribute(object, _) => (object, None),
            Expr::Subscript(object, index) => (object, Some(index)),
            _ => return Ok(()),
        };
        self.compile_discarded(b, object)?;
        index.map_or(Ok(()), |index| self.compile_discarded_index(b, index))
    }

    /// `codegen_check_ann_subscr`: evaluate the parts of an index one by one.
    fn compile_discarded_index(&mut self, b: &mut ChunkBuilder, e: &Expr) -> Result<(), String> {
        match e.unspanned() {
            Expr::Slice { lo, hi, step } => [lo, hi, step]
                .into_iter()
                .flatten()
                .try_for_each(|part| self.compile_discarded(b, part)),
            Expr::Tuple(items) => items
                .iter()
                .try_for_each(|item| self.compile_discarded_index(b, item)),
            _ => self.compile_discarded(b, e),
        }
    }

    fn compile_discarded(&mut self, b: &mut ChunkBuilder, e: &Expr) -> Result<(), String> {
        self.compile_expr(b, e)?;
        b.emit(Op::Pop, 0);
        Ok(())
    }

    fn compile_delete(&mut self, b: &mut ChunkBuilder, target: &Expr) -> Result<(), String> {
        crate::stack::enter_compile()?;
        // `del a.b` / `del a[i]` raise as often as the matching stores do, and
        // the caret comes from the target's span — so keep the wrapper active
        // instead of peeling it, exactly as `compile_assign` does.
        if let Expr::Spanned(inner, sp) = target {
            let prev = std::mem::replace(&mut self.node_span, *sp);
            let r = self.compile_delete(b, inner);
            self.node_span = prev;
            return r;
        }
        let target = target.unspanned();
        match target {
            Expr::Name(n) => {
                self.name_const(b, n);
                // An unbound name raises `NameError` here, caret on the name.
                let op = b.emit(Op::CallBuiltin(ops::DELNAME, 1), self.cur_line);
                self.record_span(op);
                b.emit(Op::Pop, 0);
            }
            Expr::Subscript(recv, idx) => {
                self.compile_expr(b, recv)?;
                self.compile_subscript_index(b, idx)?;
                let op = b.emit(Op::CallBuiltin(ops::DELITEM, 2), self.cur_line);
                self.record_span(op);
                b.emit(Op::Pop, 0);
            }
            Expr::Attribute(recv, attr) => {
                self.compile_expr(b, recv)?;
                self.name_const(b, attr);
                let op = b.emit(Op::CallBuiltin(ops::DELATTR, 2), self.cur_line);
                self.record_span(op);
                b.emit(Op::Pop, 0);
            }
            _ => return Err("SyntaxError: cannot delete this expression".into()),
        }
        Ok(())
    }

    /// The `ops::iop` tag for an augmented-assignment operator.
    fn iop_tag(op: BinOp) -> i64 {
        use iop::*;
        match op {
            BinOp::Add => ADD,
            BinOp::Sub => SUB,
            BinOp::Mul => MUL,
            BinOp::Div => DIV,
            BinOp::FloorDiv => FLOORDIV,
            BinOp::Mod => MOD,
            BinOp::Pow => POW,
            BinOp::MatMul => MATMUL,
            BinOp::BitAnd => BITAND,
            BinOp::BitOr => BITOR,
            BinOp::BitXor => BITXOR,
            BinOp::Shl => SHL,
            BinOp::Shr => SHR,
        }
    }

    /// `t op= v`: apply the in-place protocol (`INPLACE`) and rebind. `INPLACE`
    /// tries `type(t).__i<op>__(t, v)` — mutating `t` in place and preserving its
    /// identity for the mutable built-ins (`list`, `set`, `dict`, `bytearray`) and
    /// user `__iadd__`/… — falling back to `t = t <op> v` otherwise. The receiver
    /// and index of a subscript/attribute target are evaluated EXACTLY ONCE
    /// (CPython semantics) by binding them to synthetic temps first.
    fn compile_augassign(
        &mut self,
        b: &mut ChunkBuilder,
        target: &Expr,
        op: BinOp,
        value: &Expr,
    ) -> Result<(), String> {
        let tag = Self::iop_tag(op);
        let span = self.stmt_span;
        // Peel for structural matching; the `Name` arm still lowers the original
        // (wrapped) `target` so its load records a caret span.
        match target.unspanned() {
            Expr::Name(n) => {
                // Native for-range loop body: a slot-local int target with `+`/`-`/`*`
                // lowers to GetSlot; <value>; Add/Sub/Mul; SetSlot — all native, no
                // INPLACE dispatch. (The interpreter still routes the arithmetic op
                // through pythonrs's numeric hook, so bignum promotion is preserved.)
                if let (Some(slot), Some(nop)) = (
                    self.native_slots.as_ref().and_then(|m| m.get(n).copied()),
                    native_arith_op(op),
                ) {
                    self.compile_expr(b, target)?; // GetSlot(slot)
                    self.compile_expr(b, value)?;
                    b.emit(nop, self.cur_line);
                    b.emit(Op::SetSlot(slot), 0);
                    return Ok(());
                }
                // A name target has no receiver side effect: load, apply, store.
                b.emit(Op::LoadInt(tag), 0);
                self.compile_expr(b, target)?;
                self.compile_expr(b, value)?;
                let op = b.emit(Op::CallBuiltin(ops::INPLACE, 3), self.cur_line);
                self.record_stmt_span(op, span);
                self.compile_assign(b, target)?;
            }
            Expr::Attribute(recv, attr) => {
                // `recv.attr op= v`: evaluate `recv` once into a temp.
                let rt = format!(".aug{}", self.tmp);
                self.tmp += 1;
                self.compile_expr(b, recv)?;
                self.compile_assign(b, &Expr::Name(rt.clone()))?;
                let lval = Expr::Attribute(Box::new(Expr::Name(rt.clone())), attr.clone());
                // The rebuilt target keeps the original's span, so a failing
                // load or store carets `recv.attr` as CPython does.
                let lval = Expr::Spanned(Box::new(lval), target.span());
                b.emit(Op::LoadInt(tag), 0);
                self.compile_expr(b, &lval)?;
                self.compile_expr(b, value)?;
                let op = b.emit(Op::CallBuiltin(ops::INPLACE, 3), self.cur_line);
                self.record_stmt_span(op, span);
                self.compile_assign(b, &lval)?;
            }
            Expr::Subscript(recv, idx) => {
                // `recv[idx] op= v`: evaluate `recv` and `idx` once into temps
                // (a slice index materializes to a slice object, still once).
                let rt = format!(".aug{}", self.tmp);
                self.tmp += 1;
                let it = format!(".aug{}", self.tmp);
                self.tmp += 1;
                self.compile_expr(b, recv)?;
                self.compile_assign(b, &Expr::Name(rt.clone()))?;
                self.compile_subscript_index(b, idx)?;
                self.compile_assign(b, &Expr::Name(it.clone()))?;
                let lval = Expr::Subscript(
                    Box::new(Expr::Name(rt.clone())),
                    Box::new(Expr::Name(it.clone())),
                );
                let lval = Expr::Spanned(Box::new(lval), target.span());
                b.emit(Op::LoadInt(tag), 0);
                self.compile_expr(b, &lval)?;
                self.compile_expr(b, value)?;
                let op = b.emit(Op::CallBuiltin(ops::INPLACE, 3), self.cur_line);
                self.record_stmt_span(op, span);
                self.compile_assign(b, &lval)?;
            }
            _ => return Err("SyntaxError: cannot assign to this expression".into()),
        }
        Ok(())
    }

    // ── control flow ─────────────────────────────────────────────────────
    fn compile_condition(&mut self, b: &mut ChunkBuilder, e: &Expr) -> Result<(), String> {
        self.compile_expr(b, e)?;
        self.emit_at(b, Op::CallBuiltin(ops::TRUTHY, 1), e);
        Ok(())
    }

    fn compile_if(
        &mut self,
        b: &mut ChunkBuilder,
        test: &Expr,
        body: &[Stmt],
        orelse: &[Stmt],
    ) -> Result<(), String> {
        self.compile_condition(b, test)?;
        let jfalse = b.emit(Op::JumpIfFalse(0), 0);
        self.compile_stmts(b, body)?;
        if orelse.is_empty() {
            let end = b.current_pos();
            b.patch_jump(jfalse, end);
        } else {
            let jend = b.emit(Op::Jump(0), 0);
            let else_start = b.current_pos();
            b.patch_jump(jfalse, else_start);
            self.compile_stmts(b, orelse)?;
            let end = b.current_pos();
            b.patch_jump(jend, end);
        }
        Ok(())
    }

    fn compile_while(
        &mut self,
        b: &mut ChunkBuilder,
        test: &Expr,
        body: &[Stmt],
        orelse: &[Stmt],
    ) -> Result<(), String> {
        // Native fast path: a slot-safe integer `while` (no else) lowers to a
        // native loop over fusevm slots (native comparison + Add/Sub/Mul). Like
        // the counted loop it type-guards the values it seeds slots with, and the
        // code below doubles as the generic version those guards fall back to.
        let mut versioned: Option<NativeForPlan> = None;
        if orelse.is_empty() {
            if let Some(plan) = self.try_compile_native_while(b, test, body)? {
                if plan.skip_generic.is_none() {
                    return Ok(());
                }
                let generic_start = b.current_pos();
                for j in &plan.guard_jumps {
                    b.patch_jump(*j, generic_start);
                }
                versioned = Some(plan);
            }
        }
        if loop_needs_signal(body) {
            return self.compile_while_signal(b, test, body, orelse);
        }
        let start = b.current_pos();
        self.compile_condition(b, test)?;
        let jfalse = b.emit(Op::JumpIfFalse(0), 0);
        self.loops.push(LoopCtx {
            breaks: Vec::new(),
            continues: Vec::new(),
            signal: false,
        });
        self.compile_stmts(b, body)?;
        b.emit(Op::Jump(start), 0);
        let ctx = self.loops.pop().unwrap();
        for c in ctx.continues {
            b.patch_jump(c, start);
        }
        let after_cond = b.current_pos();
        b.patch_jump(jfalse, after_cond);
        if !orelse.is_empty() {
            self.compile_stmts(b, orelse)?;
        }
        let end = b.current_pos();
        for br in ctx.breaks {
            b.patch_jump(br, end);
        }
        if let Some(plan) = versioned {
            if let Some(j) = plan.skip_generic {
                let after_generic = b.current_pos();
                b.patch_jump(j, after_generic);
            }
        }
        Ok(())
    }

    /// Try to lower `for <name> in range(...): <body>` as a native counted loop
    /// over fusevm frame slots (no iterator protocol, no per-name env-dict
    /// dispatch, native `Add`/`Sub`/`Mul`). Returns `Ok(true)` if it emitted the
    /// native form, `Ok(false)` if the pattern didn't qualify (caller falls back
    /// to the general iterator loop). Applies only when: the target is a plain
    /// name; the iterable is `range(a)`/`range(a,b)`/`range(a,b,1)` with `range`
    /// unshadowed in an enclosing function scope; and every body statement is a
    /// slot-safe integer assign/aug-assign (`analyze_native_body`) that does not
    /// rebind the loop variable. Semantics preserved: the loop var is left bound
    /// to its last value (and unbound on an empty range — all write-backs sit
    /// behind the entry guard), and arithmetic stays bignum-correct because the
    /// interpreter runs `Add`/`Sub`/`Mul` through pythonrs's numeric hook (and the
    /// chunk is marked `int_overflow_deopt` so native compilation deopts on i64
    /// overflow rather than wrapping).
    fn try_compile_native_range_for(
        &mut self,
        b: &mut ChunkBuilder,
        target: &Expr,
        iter: &Expr,
        body: &[Stmt],
    ) -> Result<Option<NativeForPlan>, String> {
        // Only the OUTERMOST loop of a nest reaches here (nested loops are emitted
        // directly by `emit_native_range_loop`), so `native_slots` must be inactive.
        if self.native_slots.is_some() {
            return Ok(None);
        }
        let target_name = match target.unspanned() {
            Expr::Name(n) => n.clone(),
            _ => return Ok(None),
        };
        let (start_expr, stop_expr, step) = match native_range_call(iter) {
            Some(b) => b,
            None => return Ok(None),
        };
        // A locally-rebound `range` is not the builtin — bail (rare). The check is
        // scope-wide, so it covers every `range(...)` in the nest.
        if self.func_scopes.iter().any(|s| s.contains("range")) {
            return Ok(None);
        }

        // Validate + collect the whole nest. `loop_vars` are bound by loops (get
        // their value from the loop, not the namespace); `reads` need a pre-loop
        // load; `writes` (accumulators + loop vars) are stored back afterward.
        let mut loop_vars = vec![target_name.clone()];
        let mut reads: Vec<String> = Vec::new();
        let mut writes = vec![target_name.clone()];
        // The outer bounds are evaluated before any loop variable is bound, so no
        // name is provably an integer there (`int_names` is empty).
        if let Some(e) = start_expr {
            if !native_safe_value(e, &mut reads, IntNames::Only(&[])) {
                return Ok(None);
            }
        }
        if !native_safe_value(stop_expr, &mut reads, IntNames::Only(&[])) {
            return Ok(None);
        }
        // The body runs behind the preamble's `IS_INT` guards, so every name it
        // reads is an integer there (`IntNames::All`) — the bounds above, which
        // are evaluated before those guards, get no such assumption.
        if !analyze_native_tree(body, &mut loop_vars, &mut reads, &mut writes, IntNames::All) {
            return Ok(None);
        }
        // Namespace loads = names read before being written (definite-assignment).
        let mut defined = vec![target_name.clone()];
        let mut load_names: Vec<String> = Vec::new();
        collect_ns_loads(body, &mut defined, &mut load_names);
        // For-range write-backs sit behind the empty-range guard, so an
        // unconditionally-`defined` name is valid too.
        if !native_writebacks_valid(&writes, &load_names, &defined, &loop_vars, true) {
            return Ok(None);
        }

        // Slot assignment: every distinct local name gets a slot; loop `stop`
        // bounds take slots above them (`native_next_slot`, per loop).
        // A name the FUNCTION already holds in a slot keeps that slot: the two
        // tables address the same `Vec<Value>`, so giving the loop its own
        // numbering would alias one name onto another's storage. Fresh loop
        // temporaries are allocated above the function's range.
        let mut slots: HashMap<String, u16> = HashMap::new();
        let mut next: u16 = self.fn_slots.values().copied().max().map_or(0, |m| m + 1);
        for name in loop_vars.iter().chain(reads.iter()).chain(writes.iter()) {
            if !slots.contains_key(name) {
                match self.fn_slots.get(name) {
                    Some(s) => {
                        slots.insert(name.clone(), *s);
                    }
                    None => {
                        slots.insert(name.clone(), next);
                        next += 1;
                    }
                }
            }
        }
        let target_slot = slots[&target_name];
        let outer_stop_slot = next;
        next += 1;

        // Namespace boundary: seed read-before-write locals; write back every
        // modified name (accumulators + all loop vars, deduped) once, at the end.
        // A name already living in a function slot needs neither: its slot IS the
        // variable, so seeding it from the (now stale) environment would clobber
        // it, and writing it back is redundant.
        let ns_loads: Vec<(String, u16)> = load_names
            .iter()
            .filter(|n| !self.fn_slots.contains_key(*n))
            .map(|n| (n.clone(), slots[n]))
            .collect();
        // Every value entering the loop from outside is guarded, seeded or not.
        let guard_slots: Vec<u16> = load_names.iter().map(|n| slots[n]).collect();
        let mut wb: Vec<(String, u16)> = Vec::new();
        for name in writes.iter().filter(|n| !self.fn_slots.contains_key(*n)) {
            if !wb.iter().any(|(w, _)| w == name) {
                wb.push((name.clone(), slots[name]));
            }
        }

        b.set_int_overflow_deopt(true);

        // Outer bounds are evaluated on the normal namespace path (before slot
        // redirection is active), then the nest runs with `native_slots` on.
        match start_expr {
            Some(e) => self.compile_expr(b, e)?,
            None => {
                b.emit(Op::LoadInt(0), 0);
            }
        }
        b.emit(Op::SetSlot(target_slot), 0);
        self.compile_expr(b, stop_expr)?;
        b.emit(Op::SetSlot(outer_stop_slot), 0);

        self.native_slots = Some(slots);
        self.native_next_slot = next;
        let mut guard_jumps = Vec::new();
        let res = self.emit_loop_core(
            b,
            NativeLoopRange {
                target_slot,
                stop_slot: outer_stop_slot,
                step,
            },
            body,
            NativeLoopNs {
                loads: &ns_loads,
                writebacks: &wb,
                guard_slots: &guard_slots,
            },
            &mut guard_jumps,
        );
        self.native_slots = None;
        res?;
        // Guards were emitted: the caller must follow this with a generic copy of
        // the loop for them to land in, and patch `skip_generic` past it.
        let skip_generic = if guard_jumps.is_empty() {
            None
        } else {
            Some(b.emit(Op::Jump(0), 0))
        };
        Ok(Some(NativeForPlan {
            guard_jumps,
            skip_generic,
        }))
    }

    /// Emit a nested native range loop (called only while `native_slots` is
    /// active). Its bounds are evaluated through slot redirection (so they may
    /// reference enclosing loop variables), then the shared loop core runs with no
    /// namespace load/write-back — the outermost loop owns that boundary.
    fn emit_native_range_loop(
        &mut self,
        b: &mut ChunkBuilder,
        target_name: &str,
        start_expr: Option<&Expr>,
        stop_expr: &Expr,
        step: i64,
        body: &[Stmt],
    ) -> Result<(), String> {
        let target_slot = self.native_slots.as_ref().unwrap()[target_name];
        let stop_slot = self.native_next_slot;
        self.native_next_slot += 1;
        match start_expr {
            Some(e) => self.compile_expr(b, e)?,
            None => {
                b.emit(Op::LoadInt(0), 0);
            }
        }
        b.emit(Op::SetSlot(target_slot), 0);
        self.compile_expr(b, stop_expr)?;
        b.emit(Op::SetSlot(stop_slot), 0);
        self.emit_loop_core(
            b,
            NativeLoopRange {
                target_slot,
                stop_slot,
                step,
            },
            body,
            NativeLoopNs::EMPTY,
            &mut Vec::new(),
        )
    }

    /// The shared counted-loop body: entry guard (empty range skips everything),
    /// optional post-guard namespace loads, the loop body (nested range loops
    /// recurse; other statements lower through slot redirection), induction +
    /// continue test, last-value restore, and optional namespace write-backs. The
    /// target/stop slots must already hold the evaluated bounds.
    fn emit_loop_core(
        &mut self,
        b: &mut ChunkBuilder,
        range: NativeLoopRange,
        body: &[Stmt],
        ns: NativeLoopNs<'_>,
        guard_jumps: &mut Vec<usize>,
    ) -> Result<(), String> {
        let NativeLoopRange {
            target_slot,
            stop_slot,
            step,
        } = range;
        let NativeLoopNs {
            loads: ns_loads,
            writebacks: ns_writebacks,
            guard_slots,
        } = ns;
        // Ascending ranges test `i < stop`, descending `i > stop`.
        let cmp = if step > 0 { Op::NumLt } else { Op::NumGt };
        b.emit(Op::GetSlot(target_slot), 0);
        b.emit(Op::GetSlot(stop_slot), 0);
        b.emit(cmp.clone(), 0);
        let jskip = b.emit(Op::JumpIfFalse(0), 0);

        for (name, slot) in ns_loads {
            self.name_const(b, name);
            b.emit(Op::CallBuiltin(ops::GETLOCAL, 1), 0);
            b.emit(Op::SetSlot(*slot), 0);
        }
        // Type guards on the seeded slots, once, in the preamble. Everything the
        // body does assumes those values are integers — that is what lets the
        // arithmetic lower to native ops at all — and nothing about a namespace
        // read proves it. A failing guard jumps to the generic copy of the loop
        // the caller emits (`compile_for`), so the fast path can assume ints
        // instead of the compiler having to prove them (see `IntNames::All`).
        // Guarded independently of the seed: a name the FUNCTION already keeps in
        // a slot needs no load, but the body still assumes it is an integer, so
        // it still has to be checked.
        for slot in guard_slots {
            b.emit(Op::GetSlot(*slot), 0);
            b.emit(Op::CallBuiltin(ops::IS_INT, 1), 0);
            guard_jumps.push(b.emit(Op::JumpIfFalse(0), 0));
        }

        let top = b.current_pos();
        self.emit_native_body(b, body)?;

        b.emit(Op::GetSlot(target_slot), 0);
        b.emit(Op::LoadInt(step), 0);
        b.emit(Op::Add, 0);
        b.emit(Op::SetSlot(target_slot), 0);
        b.emit(Op::GetSlot(target_slot), 0);
        b.emit(Op::GetSlot(stop_slot), 0);
        b.emit(cmp, 0);
        b.emit(Op::JumpIfTrue(top), 0);
        // Fell out one step past the last value; restore to last body value.
        b.emit(Op::GetSlot(target_slot), 0);
        b.emit(Op::LoadInt(step), 0);
        b.emit(Op::Sub, 0);
        b.emit(Op::SetSlot(target_slot), 0);

        // Write slots back to the Python namespace. Emit the store RAW (not via
        // `store_name`) because `native_slots` is still active here and would
        // otherwise redirect the store right back into the slot.
        for (name, slot) in ns_writebacks {
            b.emit(Op::GetSlot(*slot), 0); // [value]
            self.name_const(b, name); // [value, name]
            b.emit(Op::Swap, 0); // [name, value]
            b.emit(Op::CallBuiltin(ops::SETLOCAL, 2), 0);
            b.emit(Op::Pop, 0);
        }

        let after = b.current_pos();
        b.patch_jump(jskip, after);
        Ok(())
    }

    /// Emit the statements of a native loop/branch body (slot redirection already
    /// active): nested range-fors, native `while`s, and native `if`s recurse into
    /// their own emitters; every other statement (slot-safe assign/aug-assign/
    /// pass) lowers through the normal path with `native_slots` on.
    fn emit_native_body(&mut self, b: &mut ChunkBuilder, body: &[Stmt]) -> Result<(), String> {
        for stmt in body {
            match &stmt.kind {
                StmtKind::For {
                    target,
                    iter,
                    body: inner,
                    ..
                } => {
                    let tname = match target.unspanned() {
                        Expr::Name(n) => n.clone(),
                        _ => unreachable!("native nest validated"),
                    };
                    let (istart, istop, istep) =
                        native_range_call(iter).expect("native nest validated");
                    self.emit_native_range_loop(b, &tname, istart, istop, istep, inner)?;
                }
                StmtKind::While {
                    test, body: wbody, ..
                } => {
                    self.emit_native_while(b, test, wbody)?;
                }
                StmtKind::If {
                    test,
                    body: tb,
                    orelse,
                } => {
                    // Branchless fast path for conditional accumulation:
                    //   `if cond: acc += v`  ->  `acc += (cond & 1) * v`
                    //   `if cond: acc -= v`  ->  `acc -= (cond & 1) * v`
                    // (no else, single aug-add/sub to a slot). This keeps the hot
                    // path branch-free so the tracing JIT compiles it, instead of
                    // an `if` whose forward branch would break the trace. `& 1`
                    // turns the comparison's bool into an Int (arithmetic on a bool
                    // deopts; BitAnd accepts it). cond and v are side-effect-free,
                    // so evaluating them unconditionally is safe.
                    if let Some((target_slot, nop, value)) = self.branchless_accum(tb, orelse) {
                        b.emit(Op::GetSlot(target_slot), 0);
                        self.emit_native_cond(b, test)?;
                        b.emit(Op::LoadInt(1), 0);
                        b.emit(Op::BitAnd, 0);
                        self.compile_expr(b, value)?;
                        b.emit(Op::Mul, 0);
                        b.emit(nop, 0);
                        b.emit(Op::SetSlot(target_slot), 0);
                    } else {
                        self.emit_native_if(b, test, tb, orelse)?;
                    }
                }
                _ => self.compile_stmts(b, std::slice::from_ref(stmt))?,
            }
        }
        Ok(())
    }

    /// Recognize `if cond: acc += v` / `if cond: acc -= v` (single aug-add/sub to
    /// a slot-local, no `else`), returning `(slot, Add|Sub, value)` so the caller
    /// can emit it branchlessly. The returned value expression borrows `then_body`,
    /// not `self`, so the caller may still take `&mut self` to emit.
    fn branchless_accum<'a>(
        &self,
        then_body: &'a [Stmt],
        else_body: &[Stmt],
    ) -> Option<(u16, Op, &'a Expr)> {
        if !else_body.is_empty() || then_body.len() != 1 {
            return None;
        }
        if let StmtKind::AugAssign { target, op, value } = &then_body[0].kind {
            if let Expr::Name(n) = target.unspanned() {
                let nop = match op {
                    BinOp::Add => Op::Add,
                    BinOp::Sub => Op::Sub,
                    _ => return None,
                };
                let slot = self.native_slots.as_ref()?.get(n).copied()?;
                return Some((slot, nop, value));
            }
        }
        None
    }

    /// Emit `<dividend> % <k>` as native ops instead of the `BINOP`/`MOD` host
    /// call, for a compile-time integer literal `k` (`|k| >= 2`, see
    /// `native_mod_divisor`). `Op::Mod` is C-style truncating (`-7 % 3 == -1`)
    /// where Python floors (`-7 % 3 == 2`), so the remainder is corrected
    /// BRANCHLESSLY — `r + (r sign-disagrees-with k) * k` — keeping the loop body
    /// free of forward branches so the tracing JIT still records it.
    ///
    /// Correct on all three paths `Op::Mod` can take:
    /// - two native ints: `checked_rem` (truncating) + the correction == Python;
    /// - an operand outside `i64` (a bignum from an overflowed accumulator): the
    ///   op delegates to pythonrs's numeric hook, which already returns the
    ///   floored result — in `[0,k)` for `k > 0` — so the correction adds `0`;
    /// - a float dividend: Rust's `%` truncates like C, and the same correction
    ///   floors it. The correction's `+ 0` also normalizes `-0.0` to `0.0`,
    ///   matching CPython's `-4.0 % 2 == 0.0`.
    ///
    /// `|k| >= 2` excludes `k == 0` (`Op::Mod` yields `0` natively but Python
    /// raises `ZeroDivisionError`) and `|k| == 1` (whose result is always `0`,
    /// and whose native `srem(i64::MIN, -1)` would trap in the JIT).
    /// A product reduced by a literal — `(a * b) % k` — fuses into `Op::MulMod`,
    /// which takes the product in `i128`. Python's `%` reduces the EXACT product,
    /// so an `a * b` that leaves `i64` would otherwise have to build a bignum
    /// (and, in a hot loop, take the JIT's overflow bail and blacklist the trace)
    /// only for the remainder to fit `i64` again. Fusing keeps the whole thing
    /// native: `(i * i * i) % 1000000007` over 1.2M iterations goes from 386ms to
    /// 12ms. The floor correction below is unchanged — `MulMod` truncates exactly
    /// like `Mod`.
    fn emit_native_mod(
        &mut self,
        b: &mut ChunkBuilder,
        dividend: &Expr,
        k: i64,
    ) -> Result<(), String> {
        // The fused ops floor by themselves, so they need none of the correction
        // below and are emitted with a bare `return`.
        match dividend.unspanned() {
            // `(a * b + c) % k` — the linear-congruential / rolling-hash shape.
            // Matched before the bare product so `(seed * A + C) % M` fuses whole.
            Expr::BinOp(BinOp::Add, sum_l, sum_r) if mul_operands(sum_l).is_some() => {
                let (ml, mr) = mul_operands(sum_l).unwrap();
                self.compile_expr(b, ml)?;
                self.compile_expr(b, mr)?;
                self.compile_expr(b, sum_r)?;
                b.emit(Op::LoadInt(k), 0);
                let idx = b.emit(Op::MulAddModFloor, self.cur_line);
                self.record_span(idx);
                return Ok(());
            }
            // `(c + a * b) % k` — the same expression written the other way.
            Expr::BinOp(BinOp::Add, sum_l, sum_r) if mul_operands(sum_r).is_some() => {
                let (ml, mr) = mul_operands(sum_r).unwrap();
                self.compile_expr(b, ml)?;
                self.compile_expr(b, mr)?;
                self.compile_expr(b, sum_l)?;
                b.emit(Op::LoadInt(k), 0);
                let idx = b.emit(Op::MulAddModFloor, self.cur_line);
                self.record_span(idx);
                return Ok(());
            }
            Expr::BinOp(BinOp::Mul, l, r) => {
                self.compile_expr(b, l)?;
                self.compile_expr(b, r)?;
                b.emit(Op::LoadInt(k), 0);
                let idx = b.emit(Op::MulModFloor, self.cur_line);
                self.record_span(idx);
                return Ok(());
            }
            _ => {
                self.compile_expr(b, dividend)?;
                b.emit(Op::LoadInt(k), 0);
                let idx = b.emit(Op::Mod, self.cur_line);
                self.record_span(idx);
            }
        }
        // [r] -> [r, r] -> [r, r <sign-disagrees> 0] -> [r, 0|1] -> [r, 0|k] -> [r']
        b.emit(Op::Dup, 0);
        b.emit(Op::LoadInt(0), 0);
        b.emit(if k > 0 { Op::NumLt } else { Op::NumGt }, 0);
        b.emit(Op::LoadInt(1), 0); // bool -> Int (arithmetic on a Kind::Bool deopts)
        b.emit(Op::BitAnd, 0);
        b.emit(Op::LoadInt(k), 0);
        b.emit(Op::Mul, 0);
        b.emit(Op::Add, 0);
        Ok(())
    }

    /// Push a native boolean for a validated native condition (see
    /// `native_safe_cond`): a single arithmetic comparison (`NumLt`/`NumEq`/…), or
    /// the truthiness of an integer expression (`x != 0`). No `TRUTHY` builtin, so
    /// the branch stays lowerable.
    fn emit_native_cond(&mut self, b: &mut ChunkBuilder, test: &Expr) -> Result<(), String> {
        match test.unspanned() {
            Expr::Compare(lhs, rest) if rest.len() == 1 && native_cmp_op(rest[0].0).is_some() => {
                self.compile_expr(b, lhs)?;
                self.compile_expr(b, &rest[0].1)?;
                b.emit(native_cmp_op(rest[0].0).unwrap(), 0);
            }
            other => {
                // Integer truthiness: `x != 0`.
                self.compile_expr(b, other)?;
                b.emit(Op::LoadInt(0), 0);
                b.emit(Op::NumNe, 0);
            }
        }
        Ok(())
    }

    /// Emit a native `if`/`else` inside a native loop body (no `TRUTHY`).
    fn emit_native_if(
        &mut self,
        b: &mut ChunkBuilder,
        test: &Expr,
        then_body: &[Stmt],
        else_body: &[Stmt],
    ) -> Result<(), String> {
        self.emit_native_cond(b, test)?;
        let jelse = b.emit(Op::JumpIfFalse(0), 0);
        self.emit_native_body(b, then_body)?;
        if else_body.is_empty() {
            let end = b.current_pos();
            b.patch_jump(jelse, end);
        } else {
            let jend = b.emit(Op::Jump(0), 0);
            let else_start = b.current_pos();
            b.patch_jump(jelse, else_start);
            self.emit_native_body(b, else_body)?;
            let end = b.current_pos();
            b.patch_jump(jend, end);
        }
        Ok(())
    }

    /// Emit a native `while <cond>:` inside a native loop body (the enclosing
    /// range loop owns the namespace boundary; the condition is re-tested each
    /// iteration through slot reads).
    fn emit_native_while(
        &mut self,
        b: &mut ChunkBuilder,
        test: &Expr,
        body: &[Stmt],
    ) -> Result<(), String> {
        // Bottom-tested: an entry guard checks the condition once, then the hot
        // path is `body; cond; JumpIfTrue(top)` — a single backward branch and no
        // forward exit branch, so the tracing JIT records the whole iteration
        // (a top-tested `JumpIfFalse` exit in the hot path would break the trace).
        self.emit_native_cond(b, test)?;
        let jskip = b.emit(Op::JumpIfFalse(0), 0);
        let top = b.current_pos();
        self.emit_native_body(b, body)?;
        self.emit_native_cond(b, test)?;
        b.emit(Op::JumpIfTrue(top), 0);
        let end = b.current_pos();
        b.patch_jump(jskip, end);
        Ok(())
    }

    /// Try to lower a standalone `while <cond>: <body>` as a native loop over
    /// fusevm slots. Qualifies only when the condition and body are native-safe
    /// (`native_safe_cond` / `analyze_native_tree`) AND every assigned name is
    /// also read (so its slot is always loaded from the namespace and the
    /// write-back is valid — a `while` has no counted-loop init to seed a
    /// write-only slot). Returns `Ok(true)` if it emitted the native form.
    fn try_compile_native_while(
        &mut self,
        b: &mut ChunkBuilder,
        test: &Expr,
        body: &[Stmt],
    ) -> Result<Option<NativeForPlan>, String> {
        if self.native_slots.is_some() || loop_needs_signal(body) {
            return Ok(None);
        }
        if self.func_scopes.iter().any(|s| s.contains("range")) {
            return Ok(None);
        }
        let mut loop_vars: Vec<String> = Vec::new();
        let mut reads: Vec<String> = Vec::new();
        let mut writes: Vec<String> = Vec::new();
        // The condition is re-tested INSIDE the guarded region, so it may assume
        // integers too — the guards run before the first test.
        if !native_safe_cond(test, &mut reads, IntNames::All) {
            return Ok(None);
        }
        // Behind the same `IS_INT` preamble guards the counted loop uses, so the
        // body may assume every name it reads is an integer.
        if !analyze_native_tree(body, &mut loop_vars, &mut reads, &mut writes, IntNames::All) {
            return Ok(None);
        }
        // A `while` has no guard-gated write-back (it can run zero times), so every
        // written name must be read-before-write — loaded before the loop — for its
        // write-back to be valid. Condition reads come first, then the body.
        let mut defined: Vec<String> = Vec::new();
        let mut load_names: Vec<String> = Vec::new();
        reads_needing_load(test, &defined, &mut load_names);
        collect_ns_loads(body, &mut defined, &mut load_names);
        if !native_writebacks_valid(&writes, &load_names, &defined, &loop_vars, false) {
            return Ok(None);
        }

        // Same rule as the counted loop: a function-slotted name keeps its slot,
        // and loop temporaries are allocated above the function's range.
        let mut slots: HashMap<String, u16> = HashMap::new();
        let mut next: u16 = self.fn_slots.values().copied().max().map_or(0, |m| m + 1);
        for name in reads.iter().chain(writes.iter()) {
            if !slots.contains_key(name) {
                match self.fn_slots.get(name) {
                    Some(s) => {
                        slots.insert(name.clone(), *s);
                    }
                    None => {
                        slots.insert(name.clone(), next);
                        next += 1;
                    }
                }
            }
        }
        // A name already living in a function slot needs neither: its slot IS the
        // variable, so seeding it from the (now stale) environment would clobber
        // it, and writing it back is redundant.
        let ns_loads: Vec<(String, u16)> = load_names
            .iter()
            .filter(|n| !self.fn_slots.contains_key(*n))
            .map(|n| (n.clone(), slots[n]))
            .collect();
        // Every value entering the loop from outside is guarded, seeded or not.
        let _guard_slots: Vec<u16> = load_names.iter().map(|n| slots[n]).collect();
        let mut wb: Vec<(String, u16)> = Vec::new();
        for name in writes.iter().filter(|n| !self.fn_slots.contains_key(*n)) {
            if !wb.iter().any(|(w, _)| w == name) {
                wb.push((name.clone(), slots[name]));
            }
        }

        b.set_int_overflow_deopt(true);
        self.native_slots = Some(slots);
        self.native_next_slot = next;

        // Load reads once, loop with the condition re-tested each iteration, then
        // write every modified name back (emitted raw — native_slots still on).
        for (name, slot) in &ns_loads {
            self.name_const(b, name);
            b.emit(Op::CallBuiltin(ops::GETLOCAL, 1), 0);
            b.emit(Op::SetSlot(*slot), 0);
        }
        // Type-guard the seeded slots, exactly as the counted loop does; a
        // failure jumps to the generic copy `compile_while` emits after this.
        let mut guard_jumps = Vec::new();
        for (_, slot) in &ns_loads {
            b.emit(Op::GetSlot(*slot), 0);
            b.emit(Op::CallBuiltin(ops::IS_INT, 1), 0);
            guard_jumps.push(b.emit(Op::JumpIfFalse(0), 0));
        }
        let res = self.emit_native_while(b, test, body);
        if res.is_ok() {
            for (name, slot) in &wb {
                b.emit(Op::GetSlot(*slot), 0);
                self.name_const(b, name);
                b.emit(Op::Swap, 0);
                b.emit(Op::CallBuiltin(ops::SETLOCAL, 2), 0);
                b.emit(Op::Pop, 0);
            }
        }
        self.native_slots = None;
        res?;
        let skip_generic = if guard_jumps.is_empty() {
            None
        } else {
            Some(b.emit(Op::Jump(0), 0))
        };
        Ok(Some(NativeForPlan {
            guard_jumps,
            skip_generic,
        }))
    }

    /// Mark a loop target as bound for the duration of its body, returning the
    /// names to un-mark afterwards.
    ///
    /// The loop assigns the target before every execution of the body, so a read
    /// there needs no `CHECK_BOUND` — but a read AFTER the loop still does, since
    /// an empty iterable leaves the name unbound. Scoping the promise to the body
    /// is what makes `for i in ...: s += i` cost a bare `GetSlot` per access.
    fn bind_loop_target(&mut self, target: &Expr) -> Vec<String> {
        let mut added = Vec::new();
        let mut mark = |c: &mut Self, n: &str| {
            if c.fn_slots.contains_key(n) && c.fn_slots_bound.insert(n.to_string()) {
                added.push(n.to_string());
            }
        };
        match target.unspanned() {
            Expr::Name(n) => mark(self, n),
            Expr::Tuple(xs) | Expr::List(xs) => {
                for x in xs {
                    if let Expr::Name(n) = x.unspanned() {
                        mark(self, n);
                    }
                }
            }
            _ => {}
        }
        added
    }

    fn unbind_loop_target(&mut self, added: Vec<String>) {
        for n in added {
            self.fn_slots_bound.remove(&n);
        }
    }

    fn compile_for(
        &mut self,
        b: &mut ChunkBuilder,
        target: &Expr,
        iter: &Expr,
        body: &[Stmt],
        orelse: &[Stmt],
    ) -> Result<(), String> {
        let bound_target = self.bind_loop_target(target);
        // The body is compiled before the iteration ops in some lowerings and
        // moves `cur_line`; those ops belong to the `for` line.
        let line = self.cur_line;
        let r = self.compile_for_inner(b, target, iter, body, orelse, line);
        self.unbind_loop_target(bound_target);
        r
    }

    /// Emit a `for` loop's `GETITER` / `FORITER` op. Either one raises (`for x
    /// in 5`, an exception from `__next__` or a generator body), and CPython
    /// positions both on the iterable expression of the `for` line.
    fn emit_loop_iter_op(&mut self, b: &mut ChunkBuilder, op: Op, iter: &Expr, line: u32) -> usize {
        let idx = b.emit(op, line);
        if let Expr::Spanned(_, sp) = iter {
            let prev = std::mem::replace(&mut self.node_span, *sp);
            self.record_span(idx);
            self.node_span = prev;
        }
        idx
    }

    fn compile_for_inner(
        &mut self,
        b: &mut ChunkBuilder,
        target: &Expr,
        iter: &Expr,
        body: &[Stmt],
        orelse: &[Stmt],
        line: u32,
    ) -> Result<(), String> {
        // Fast path: a `for i in range(...)` whose body is slot-safe integer
        // arithmetic lowers to a native counted loop (fusevm slots + Add/Sub/Mul),
        // no iterator protocol and no per-name env-dict dispatch. Only when there
        // is no `else` clause and no signal-crossing body.
        //
        // When that loop seeds slots from the namespace it guards their types,
        // and the code below doubles as the generic version those guards fall
        // back to (loop versioning) — so this returns early only when the native
        // form needed no guards at all.
        let mut versioned: Option<NativeForPlan> = None;
        if orelse.is_empty() && !loop_needs_signal(body) {
            if let Some(plan) = self.try_compile_native_range_for(b, target, iter, body)? {
                if plan.skip_generic.is_none() {
                    return Ok(());
                }
                let generic_start = b.current_pos();
                for j in &plan.guard_jumps {
                    b.patch_jump(*j, generic_start);
                }
                versioned = Some(plan);
            }
        }
        if loop_needs_signal(body) {
            return self.compile_for_signal(b, target, iter, body, orelse, line);
        }
        self.compile_iterable(b, iter)?;
        self.emit_loop_iter_op(b, Op::CallBuiltin(ops::GETITER, 1), iter, line); // [iterator]
        let start = b.current_pos();
        self.emit_loop_iter_op(b, Op::CallBuiltin(ops::FORITER, 0), iter, line); // [iterator, value, has_next]
        let jdone = b.emit(Op::JumpIfFalse(0), 0); // pops has_next
                                                   // [iterator, value] — assign to target.
        self.compile_assign(b, target)?; // pops value -> [iterator]
        self.loops.push(LoopCtx {
            breaks: Vec::new(),
            continues: Vec::new(),
            signal: false,
        });
        self.compile_stmts(b, body)?;
        b.emit(Op::Jump(start), 0);
        let ctx = self.loops.pop().unwrap();
        for c in ctx.continues {
            b.patch_jump(c, start);
        }
        // Normal exhaustion: [iterator] -> pop, run else.
        let done = b.current_pos();
        b.patch_jump(jdone, done);
        b.emit(Op::Pop, 0); // drop iterator
        if !orelse.is_empty() {
            self.compile_stmts(b, orelse)?;
        }
        let jafter = b.emit(Op::Jump(0), 0);
        // break target: [iterator] -> pop.
        let break_target = b.current_pos();
        b.emit(Op::Pop, 0);
        let end = b.current_pos();
        b.patch_jump(jafter, end);
        for br in ctx.breaks {
            b.patch_jump(br, break_target);
        }
        // Land the native version's skip-jump past this generic copy.
        if let Some(plan) = versioned {
            if let Some(j) = plan.skip_generic {
                let after_generic = b.current_pos();
                b.patch_jump(j, after_generic);
            }
        }
        Ok(())
    }

    /// Compile `body` (in signal mode) into a sub-chunk and register it in the
    /// try table, returning its id for a `LOOP_BODY` op. `break`/`continue` in
    /// `body` emit control signals (they cross a `try`/`with` boundary).
    ///
    /// A `yield` inside `body` suspends correctly through the `LOOP_BODY` sub-chunk
    /// (the coroutine yielder is thread-published, not chunk-scoped), so this path
    /// serves generators too — the signal lowering is chosen purely on whether a
    /// `break`/`continue` crosses a `try`/`with`, independent of `yield`. (A loop
    /// with `yield` AND such a crossing must use this path: the native jump-patch
    /// path would try to patch a `continue` compiled into a try-handler's own
    /// chunk, panicking `patch_jump on non-jump op`.)
    fn register_loop_body(&mut self, body: &[Stmt]) -> Result<usize, String> {
        self.loops.push(LoopCtx {
            breaks: Vec::new(),
            continues: Vec::new(),
            signal: true,
        });
        let chunk = self.compile_block_chunk(body);
        self.loops.pop();
        let chunk = chunk?;
        let id = self.tries.len();
        self.tries.push(TryDef {
            body: chunk,
            handlers: Vec::new(),
            orelse: None,
            finalbody: None,
        });
        Ok(id)
    }

    /// `while` whose body `break`/`continue` cross a `try`/`with` boundary: the
    /// body runs as a `LOOP_BODY` sub-chunk that returns `0` (next iteration) or
    /// `1` (break); a `return` inside is propagated by the op itself.
    fn compile_while_signal(
        &mut self,
        b: &mut ChunkBuilder,
        test: &Expr,
        body: &[Stmt],
        orelse: &[Stmt],
    ) -> Result<(), String> {
        let id = self.register_loop_body(body)?;
        let start = b.current_pos();
        self.compile_condition(b, test)?;
        let jfalse = b.emit(Op::JumpIfFalse(0), 0);
        b.emit(Op::LoadInt(id as i64), 0);
        b.emit(Op::CallBuiltin(ops::LOOP_BODY, 1), 0); // [code]
        let jbreak = b.emit(Op::JumpIfTrue(0), 0); // pops code; 1 -> break
        b.emit(Op::Jump(start), 0); // 0 -> re-test
        let after_cond = b.current_pos();
        b.patch_jump(jfalse, after_cond);
        if !orelse.is_empty() {
            self.compile_stmts(b, orelse)?;
        }
        let end = b.current_pos();
        b.patch_jump(jbreak, end);
        Ok(())
    }

    /// `for` counterpart of `compile_while_signal`.
    fn compile_for_signal(
        &mut self,
        b: &mut ChunkBuilder,
        target: &Expr,
        iter: &Expr,
        body: &[Stmt],
        orelse: &[Stmt],
        line: u32,
    ) -> Result<(), String> {
        let id = self.register_loop_body(body)?;
        self.compile_iterable(b, iter)?;
        self.emit_loop_iter_op(b, Op::CallBuiltin(ops::GETITER, 1), iter, line); // [iterator]
        let start = b.current_pos();
        self.emit_loop_iter_op(b, Op::CallBuiltin(ops::FORITER, 0), iter, line); // [iterator, value, has_next] | [iterator, false]
        let jdone = b.emit(Op::JumpIfFalse(0), 0); // pops has_next
        self.compile_assign(b, target)?; // pops value -> [iterator]
        b.emit(Op::LoadInt(id as i64), 0);
        b.emit(Op::CallBuiltin(ops::LOOP_BODY, 1), 0); // [iterator, code]
        let jbreak = b.emit(Op::JumpIfTrue(0), 0); // pops code; 1 -> break; [iterator]
        b.emit(Op::Jump(start), 0); // 0 -> next iteration
        let done = b.current_pos();
        b.patch_jump(jdone, done);
        b.emit(Op::Pop, 0); // drop iterator on exhaustion
        if !orelse.is_empty() {
            self.compile_stmts(b, orelse)?;
        }
        let jafter = b.emit(Op::Jump(0), 0);
        let break_target = b.current_pos();
        b.emit(Op::Pop, 0); // drop iterator on break
        let end = b.current_pos();
        b.patch_jump(jafter, end);
        b.patch_jump(jbreak, break_target);
        Ok(())
    }

    /// `async for target in aiter: body [else: orelse]` — desugar to the CPython
    /// protocol: `_it = aiter.__aiter__()` then a loop driving
    /// `await _it.__anext__()`, breaking on `StopAsyncIteration`. A `.run` flag
    /// routes normal exhaustion through the `while ... else` so the `else` clause
    /// fires on exhaustion but not on a body `break`.
    fn compile_async_for(
        &mut self,
        b: &mut ChunkBuilder,
        target: &Expr,
        iter: &Expr,
        body: &[Stmt],
        orelse: &[Stmt],
    ) -> Result<(), String> {
        // `_run` flag routes exhaustion through `while ... else` (so `else` fires
        // on `StopAsyncIteration` but not on a body `break`). The except handler
        // only clears `_run` — no `break`/`continue` crosses the try boundary (a
        // handler body compiles to its own chunk, so a jump out would dangle);
        // an `if _run:` guard then gates the loop body.
        let ait = format!(".aiter{}", self.tmp);
        let run = format!(".arun{}", self.tmp);
        let val = format!(".aval{}", self.tmp);
        self.tmp += 1;
        let mut pre: Vec<Stmt> = Vec::new();
        // _it = aiter.__aiter__()
        pre.push(
            StmtKind::Assign {
                targets: vec![Expr::Name(ait.clone())],
                value: Expr::Call {
                    func: Box::new(Expr::Attribute(Box::new(iter.clone()), "__aiter__".into())),
                    args: vec![],
                    keywords: vec![],
                },
            }
            .into(),
        );
        // _run = True
        pre.push(
            StmtKind::Assign {
                targets: vec![Expr::Name(run.clone())],
                value: Expr::True,
            }
            .into(),
        );
        // try: _val = await _it.__anext__()  except StopAsyncIteration: _run=False
        let anext = Expr::Await(Box::new(Expr::Call {
            func: Box::new(Expr::Attribute(
                Box::new(Expr::Name(ait)),
                "__anext__".into(),
            )),
            args: vec![],
            keywords: vec![],
        }));
        let try_stmt: Stmt = StmtKind::Try {
            body: vec![StmtKind::Assign {
                targets: vec![Expr::Name(val.clone())],
                value: anext,
            }
            .into()],
            handlers: vec![ExceptHandler {
                typ: Some(Expr::Name("StopAsyncIteration".into())),
                name: None,
                body: vec![StmtKind::Assign {
                    targets: vec![Expr::Name(run.clone())],
                    value: Expr::False,
                }
                .into()],
                star: false,
                span: None,
            }],
            orelse: vec![],
            finalbody: vec![],
        }
        .into();
        // if _run: <target> = _val; <body>
        let mut guarded: Vec<Stmt> = vec![StmtKind::Assign {
            targets: vec![target.clone()],
            value: Expr::Name(val),
        }
        .into()];
        guarded.extend_from_slice(body);
        let loop_body: Vec<Stmt> = vec![
            try_stmt,
            StmtKind::If {
                test: Expr::Name(run.clone()),
                body: guarded,
                orelse: vec![],
            }
            .into(),
        ];
        pre.push(
            StmtKind::While {
                test: Expr::Name(run),
                body: loop_body,
                orelse: orelse.to_vec(),
            }
            .into(),
        );
        self.compile_stmts(b, &pre)
    }

    /// The docstring this compile keeps for a module/class/function body: none
    /// at all under `-OO`, where CPython emits no `__doc__` store and leaves
    /// `co_consts[0]` without the text.
    fn docstring(&self, body: &[Stmt]) -> Option<String> {
        if self.optimize >= 2 {
            return None;
        }
        docstring(body)
    }

    fn compile_assert(
        &mut self,
        b: &mut ChunkBuilder,
        test: &Expr,
        msg: &Option<Expr>,
    ) -> Result<(), String> {
        // `-O`: CPython compiles an `assert` to nothing at all (`codegen_assert`
        // returns before emitting the test), so neither the test nor the
        // message is evaluated.
        if self.optimize > 0 {
            return Ok(());
        }
        self.compile_condition(b, test)?;
        let jok = b.emit(Op::JumpIfTrue(0), 0);
        match msg {
            Some(m) => self.compile_expr(b, m)?,
            None => {
                b.emit(Op::LoadUndef, 0);
            }
        }
        // The raise carries the statement's line and the TEST's span: CPython
        // carets the asserted expression, not the message.
        let op = b.emit(Op::CallBuiltin(ops::ASSERT_FAIL, 1), self.cur_line);
        if let Expr::Spanned(_, sp) = test {
            let prev = std::mem::replace(&mut self.node_span, *sp);
            self.record_span(op);
            self.node_span = prev;
        }
        let ok = b.current_pos();
        b.patch_jump(jok, ok);
        Ok(())
    }

    // ── functions / classes ──────────────────────────────────────────────
    fn compile_funcdef(
        &mut self,
        b: &mut ChunkBuilder,
        name: &str,
        params: &Params,
        body: &[Stmt],
        decorators: &[Expr],
        is_async: bool,
    ) -> Result<(), String> {
        self.emit_decorators(b, decorators)?;
        self.fn_depth += 1;
        let (target, name) = (name, defined_name(name));
        let def_id = self.build_function_ex(name, params, body, is_async, ScopeKind::Function);
        self.fn_depth -= 1;
        let def_id = def_id?;
        self.emit_make_func(b, def_id, params)?;
        self.apply_decorators(b, decorators);
        self.store_name(b, target);
        Ok(())
    }

    /// Push the values of `decorators`, in source order. They are evaluated
    /// before anything of the definition is: its defaults, its bases.
    fn emit_decorators(&mut self, b: &mut ChunkBuilder, decorators: &[Expr]) -> Result<(), String> {
        decorators.iter().try_for_each(|d| self.compile_expr(b, d))
    }

    /// Apply what [`Self::emit_decorators`] pushed, innermost first, to the
    /// function or class above it on the stack.
    fn apply_decorators(&mut self, b: &mut ChunkBuilder, decorators: &[Expr]) {
        for d in decorators.iter().rev() {
            let op = b.emit(Op::CallBuiltin(ops::CALL_VALUE, 2), d.span().line);
            let prev = std::mem::replace(&mut self.node_span, d.span());
            self.record_span(op);
            self.node_span = prev;
        }
    }

    /// A generic `def f[T](…)` or `class C[T](…)` (PEP 695), lowered as
    /// CPython's `codegen_function`/`codegen_class` do: the definition is made
    /// by a function of its own, which holds the type parameters, and that
    /// function is called at once. Defaults are evaluated outside it and passed
    /// in; decorators apply to what it returns.
    ///
    /// ```text
    /// def <generic parameters of f>(.default0, …):
    ///     T = <TypeVar>; .type_params = (T,)
    ///     def f(…, x=.default0): …
    ///     f.__type_params__ = .type_params
    ///     return f
    /// ```
    ///
    /// The inner definition is stored under a name of its own
    /// ([`GENERIC_PREFIX`]), so `f` read in its body is the name the statement
    /// binds outside — decorated, and declared `global` where it was.
    fn compile_generic(&mut self, b: &mut ChunkBuilder, s: &Stmt) -> Result<(), String> {
        let mut inner = s.clone();
        let mut outer = Params::default();
        let mut passed = Vec::new();
        let (name, decorators) = match &mut inner.kind {
            StmtKind::FuncDef {
                name,
                params,
                decorators,
                ..
            } => {
                let slots = params
                    .defaults
                    .iter_mut()
                    .chain(params.kwonly_defaults.iter_mut().flatten());
                for (i, default) in slots.enumerate() {
                    let arg = format!(".default{i}");
                    passed.push(std::mem::replace(default, Expr::Name(arg.clone())));
                    outer.names.push(arg);
                }
                (name, decorators)
            }
            StmtKind::ClassDef {
                name,
                bases,
                decorators,
                ..
            } => {
                bases.push(Expr::Name(GENERIC_BASE.into()));
                (name, decorators)
            }
            _ => unreachable!("only a def or a class has type parameters"),
        };
        let decorators = std::mem::take(decorators);
        self.emit_decorators(b, &decorators)?;
        let plain = name.clone();
        *name = format!("{GENERIC_PREFIX}{plain}");
        let made = Expr::Name(name.clone());
        let (StmtKind::FuncDef { type_params, .. } | StmtKind::ClassDef { type_params, .. }) =
            &mut inner.kind
        else {
            unreachable!("matched above")
        };
        let type_params = std::mem::take(type_params);
        let for_class = matches!(inner.kind, StmtKind::ClassDef { .. });
        let mut body = vec![Stmt::from(StmtKind::BindTypeParams {
            params: type_params,
            for_class,
        })];
        body.push(inner);
        if !for_class {
            body.push(Stmt::from(StmtKind::Assign {
                targets: vec![Expr::Attribute(
                    Box::new(made.clone()),
                    "__type_params__".into(),
                )],
                value: Expr::Name(TYPE_PARAMS.into()),
            }));
        }
        body.push(Stmt::from(StmtKind::Return(Some(made))));
        self.fn_depth += 1;
        let in_class_body = self.in_class_body;
        let scope = format!("<generic parameters of {plain}>");
        self.next_sees_class_scope = in_class_body;
        let def_id =
            self.build_function_qn(&scope, &scope, &outer, &body, false, ScopeKind::TypeParams);
        self.fn_depth -= 1;
        let def_id = def_id?;
        self.functions[def_id].1.sees_class_scope = in_class_body;
        self.emit_make_func(b, def_id, &outer)?;
        // CPython passes the defaults as one tuple, whatever their number.
        self.build_chunked(
            b,
            ops::MKLIST,
            ops::EXTEND_LIST,
            passed.len(),
            1,
            |c, b, i| c.compile_expr(b, &passed[i]),
        )?;
        b.emit(Op::CallBuiltin(ops::MKDICT, 0), 0);
        b.emit(Op::CallBuiltin(ops::CALL_VALUE_EX, 3), self.cur_line);
        self.apply_decorators(b, &decorators);
        self.store_name(b, &plain);
        Ok(())
    }

    /// See [`StmtKind::BindTypeParams`].
    fn compile_bind_type_params(
        &mut self,
        b: &mut ChunkBuilder,
        params: &[TypeParam],
        for_class: bool,
    ) -> Result<(), String> {
        if self.in_class_body {
            // What a function made here closes over skips the class namespace
            // (`PyHost::env_capture_for`).
            b.emit(Op::LoadTrue, 0);
            self.store_name(b, crate::host::CLASS_DICT);
        }
        self.emit_type_param_specs(b, params)?;
        b.emit(Op::CallBuiltin(ops::TYPE_PARAMS, 1), self.cur_line);
        self.store_name(b, TYPE_PARAMS);
        let names = params.iter().map(|p| Expr::Name(p.name.clone())).collect();
        self.compile_stmts(
            b,
            &[Stmt::from(StmtKind::Assign {
                targets: vec![Expr::Tuple(names)],
                value: Expr::Name(TYPE_PARAMS.into()),
            })],
        )?;
        if for_class {
            self.compile_expr(b, &Expr::Name(TYPE_PARAMS.into()))?;
            b.emit(Op::CallBuiltin(ops::GENERIC_BASE, 1), self.cur_line);
            self.store_name(b, GENERIC_BASE);
        }
        Ok(())
    }

    /// Push the list describing `params`: `name, kind, bound, default` for
    /// each. A bound (or constraint tuple) and a default are functions of all
    /// the parameters, evaluated when first read, or `None`.
    fn emit_type_param_specs(
        &mut self,
        b: &mut ChunkBuilder,
        params: &[TypeParam],
    ) -> Result<(), String> {
        self.build_chunked(
            b,
            ops::MKLIST,
            ops::EXTEND_LIST,
            params.len(),
            4,
            |c, b, i| {
                let p = &params[i];
                c.strlit(b, &p.name);
                let constrained = p
                    .bound
                    .as_ref()
                    .is_some_and(|e| matches!(e.unspanned(), Expr::Tuple(_)));
                let kind = match p.kind {
                    TypeParamKind::TypeVar if constrained => 3,
                    TypeParamKind::TypeVar => 0,
                    TypeParamKind::TypeVarTuple => 1,
                    TypeParamKind::ParamSpec => 2,
                };
                b.emit(Op::LoadInt(kind), 0);
                for lazy in [&p.bound, &p.default] {
                    match lazy {
                        Some(e) => c.emit_type_evaluator(b, &p.name, params, e)?,
                        None => {
                            b.emit(Op::LoadUndef, 0);
                        }
                    }
                }
                Ok(())
            },
        )
    }

    /// Push the function of `params` that evaluates `value`, named `name`: an
    /// annotation scope.
    fn emit_type_evaluator(
        &mut self,
        b: &mut ChunkBuilder,
        name: &str,
        params: &[TypeParam],
        value: &Expr,
    ) -> Result<(), String> {
        let fparams = Params {
            names: params.iter().map(|p| p.name.clone()).collect(),
            ..Params::default()
        };
        let body = vec![Stmt::from(StmtKind::Return(Some(value.clone())))];
        self.fn_depth += 1;
        let id = self.build_annotation_scope(name, &fparams, &body);
        self.fn_depth -= 1;
        self.emit_make_func(b, id?, &Params::default())
    }

    /// Emit the `MKFUNC` sequence for `def_id`: push the `__annotations__` dict
    /// (bottom, evaluated at def time), the evaluated positional defaults, then the
    /// keyword-only defaults, a count of them, and the func id (kept immediately
    /// below `MKFUNC` so id-rebasing still finds it). Assumes nothing this call
    /// needs is already on the stack.
    fn emit_make_func(
        &mut self,
        b: &mut ChunkBuilder,
        def_id: usize,
        params: &Params,
    ) -> Result<(), String> {
        // `__annotations__` — the deepest arg, so it does not disturb the func-id
        // `LoadInt` that must stay right below `MKFUNC`. With annotations present,
        // emit a THUNK that builds the `{name: value, …}` dict instead of building
        // it inline: `MKFUNC` evaluates the thunk with any forward-reference
        // `NameError` caught, so a self-referential annotation (`def m(self) ->
        // IO[AnyStr]`, or a package's forward-ref type alias) no longer aborts the
        // definition. An unannotated function keeps its plain empty dict.
        if params.annotations.is_empty() {
            b.emit(Op::CallBuiltin(ops::MKDICT, 0), 0);
        } else {
            let annotate_id = self.build_annotate(def_id, &params.annotations)?;
            self.emit_make_func(b, annotate_id, &Params::default())?; // pushes `__annotate__`
        }
        let kwonly: Vec<&Expr> = params.kwonly_defaults.iter().flatten().collect();
        let total = 1 + params.defaults.len() + kwonly.len() + 2; // annotations + defaults + count + func id
        if total <= 255 {
            for d in &params.defaults {
                self.compile_expr(b, d)?;
            }
            for e in &kwonly {
                self.compile_expr(b, e)?;
            }
            b.emit(Op::LoadInt(kwonly.len() as i64), 0); // keyword-only default count
            b.emit(Op::LoadInt(def_id as i64), 0); // func id (immediately below MKFUNC)
            b.emit(Op::CallBuiltin(ops::MKFUNC, total as u8), 0);
        } else {
            // Too many defaults for the u8 `argc`: each group travels as one
            // list, flagged by a count of -1 (CPython's MAKE_FUNCTION always
            // takes its defaults as a tuple).
            let defaults = &params.defaults;
            self.build_chunked(
                b,
                ops::MKLIST,
                ops::EXTEND_LIST,
                defaults.len(),
                1,
                |c, b, i| c.compile_expr(b, &defaults[i]),
            )?;
            self.build_chunked(
                b,
                ops::MKLIST,
                ops::EXTEND_LIST,
                kwonly.len(),
                1,
                |c, b, i| c.compile_expr(b, kwonly[i]),
            )?;
            b.emit(Op::LoadInt(-1), 0);
            b.emit(Op::LoadInt(def_id as i64), 0); // func id (immediately below MKFUNC)
            b.emit(Op::CallBuiltin(ops::MKFUNC, 5), 0);
        }
        Ok(())
    }

    /// What an annotation compiles to: the expression itself, or under PEP 563
    /// the string it unparses to.
    fn annotation_value(&self, ann: &Expr) -> Expr {
        if self.future_annotations {
            Expr::Str(crate::unparse::expr_as_unicode(ann))
        } else {
            ann.clone()
        }
    }

    /// Compile the PEP 649 `__annotate__` function of the function `def_id`,
    /// the way CPython 3.14's `codegen_annotations` does:
    ///
    /// ```text
    /// def __annotate__(format, /):
    ///     if format > 2:            # VALUE_WITH_FAKE_GLOBALS
    ///         raise NotImplementedError
    ///     return {"x": <ann>, ..., "return": <ann>}
    /// ```
    ///
    /// Its `__qualname__` is the owner's plus `.__annotate__` (no `<locals>`).
    /// The parameter is spelled `.format`, CPython's own symtable name for it,
    /// so an annotation that mentions `format` still reaches the enclosing scope
    /// (`def f(x: format)` annotates with the builtin) rather than the argument.
    /// The code object still reports it as `format` (`FuncDef::is_annotate`).
    fn build_annotate(
        &mut self,
        def_id: usize,
        annotations: &[(String, Expr)],
    ) -> Result<usize, String> {
        const FORMAT: &str = ".format";
        // `Format.VALUE_WITH_FAKE_GLOBALS`, the highest format the compiler's
        // annotate function answers.
        const VALUE_WITH_FAKE_GLOBALS: i64 = 2;
        let dict_expr = Expr::Dict(
            annotations
                .iter()
                .map(|(name, ann)| (Some(Expr::Str(name.clone())), self.annotation_value(ann)))
                .collect(),
        );
        let too_new = Expr::Compare(
            Box::new(Expr::Name(FORMAT.into())),
            vec![(CmpOp::Gt, Expr::Int(VALUE_WITH_FAKE_GLOBALS))],
        );
        let raise = Stmt::from(StmtKind::Raise {
            exc: Some(Expr::Name("NotImplementedError".into())),
            cause: None,
        });
        let body = vec![
            Stmt::from(StmtKind::If {
                test: too_new,
                body: vec![raise],
                orelse: vec![],
            }),
            Stmt::from(StmtKind::Return(Some(dict_expr))),
        ];
        let params = Params {
            names: vec![FORMAT.into()],
            posonly: 1,
            ..Params::default()
        };
        let owner = self.functions[def_id].1.qualname.clone();
        let saved_prefix = std::mem::replace(&mut self.qual_prefix, format!("{owner}."));
        self.fn_depth += 1;
        let id = self.build_annotation_scope("__annotate__", &params, &body);
        self.fn_depth -= 1;
        self.qual_prefix = saved_prefix;
        let id = id?;
        self.functions[id].1.is_annotate = true;
        Ok(id)
    }

    /// Build an annotation scope (PEP 649/695): a function that, defined
    /// directly in a class body, reads the class namespace (see
    /// `FuncDef::sees_class_scope`); anywhere else an ordinary function.
    fn build_annotation_scope(
        &mut self,
        name: &str,
        params: &Params,
        body: &[Stmt],
    ) -> Result<usize, String> {
        let in_class_body = self.in_class_body;
        self.next_sees_class_scope = in_class_body;
        let id = self.build_function(name, params, body)?;
        self.functions[id].1.sees_class_scope = in_class_body;
        Ok(id)
    }

    fn build_function(
        &mut self,
        name: &str,
        params: &Params,
        body: &[Stmt],
    ) -> Result<usize, String> {
        self.build_function_ex(name, params, body, false, ScopeKind::Function)
    }

    /// A `yield`/`await` in a scope that cannot hold it, positioned at the
    /// expression when the parser spanned it (`sp`, else `Span::NONE`). The
    /// compiler raises the `yield` forms (`args` carry a position tuple with no
    /// text); the symbol table raises the `await` forms (`symtable`: `args ==
    /// (msg,)`).
    fn misplaced(msg: &str, symtable: bool, sp: Span) -> String {
        if !sp.is_some() {
            return format!("SyntaxError: {msg}");
        }
        let pos = (sp.line, sp.start + 1, sp.end_line, sp.end + 1);
        if symtable {
            return crate::symtable::symtable_error(&format!("SyntaxError: {msg}"), pos);
        }
        compiler_error(msg, Some(pos))
    }

    /// Validate a `nonlocal name` declaration at compile time, mirroring CPython:
    /// if no enclosing function scope binds `name` it is `no binding for
    /// nonlocal`. A `nonlocal` at module level never gets here — the parser
    /// reports it.
    fn check_nonlocal_binding(&self, name: &str) -> Result<(), String> {
        // In a function, `func_scopes.last()` is that function, and a `nonlocal`
        // targets an ENCLOSING one, so it is excluded from the search. A class
        // body is never pushed, so there every entry encloses it.
        let enclosing = match self.func_scopes.split_last() {
            Some((_, outer)) if !self.in_class_body => outer,
            _ => &self.func_scopes[..],
        };
        match enclosing.iter().rev().find(|s| s.contains(name)) {
            None => Err(format!(
                "SyntaxError: no binding for nonlocal '{name}' found"
            )),
            Some(scope) if scope.contains(TYPE_PARAMS) => Err(format!(
                "SyntaxError: nonlocal binding not allowed for type parameter '{name}'"
            )),
            Some(_) => Ok(()),
        }
    }

    fn build_function_ex(
        &mut self,
        name: &str,
        params: &Params,
        body: &[Stmt],
        is_async: bool,
        kind: ScopeKind,
    ) -> Result<usize, String> {
        self.build_function_qn(name, name, params, body, is_async, kind)
    }

    /// The `__qualname__` of `name` defined at the current point.
    fn qualify(&self, name: &str) -> String {
        if self.scope_globals.contains(name) {
            return name.to_string();
        }
        format!("{}{name}", self.qual_prefix)
    }

    /// As [`build_function_ex`], but `qual_name` (the entity's user-facing name)
    /// drives `__qualname__` and the nested prefix independently of `name` (the
    /// chunk/traceback name). They differ for a class body, whose chunk name is
    /// `<class C>` while its qualname component is `C`.
    fn build_function_qn(
        &mut self,
        name: &str,
        qual_name: &str,
        params: &Params,
        body: &[Stmt],
        is_async: bool,
        kind: ScopeKind,
    ) -> Result<usize, String> {
        // `__qualname__`: the dotted path to this entity. Its own name is joined
        // to the enclosing prefix; its body then defines nested entities under an
        // extended prefix (`.<locals>.` for a function, `.` for a class body).
        // The statement line of the `def` (or `lambda`) being built.
        let firstlineno = self.cur_line;
        let qualname = match kind {
            ScopeKind::Comprehension => format!("{}{qual_name}", self.qual_prefix),
            _ => self.qualify(qual_name),
        };
        let saved_prefix = self.qual_prefix.clone();
        self.qual_prefix = match kind {
            ScopeKind::ClassBody => format!("{qualname}."),
            // CPython names what it defines as if this scope were not there.
            ScopeKind::TypeParams => saved_prefix.clone(),
            _ => format!("{qualname}.<locals>."),
        };
        let mut globals = HashSet::new();
        for s in body {
            collect_scope_decls_stmt(s, &mut globals, &mut HashSet::new());
        }
        let saved_globals = match kind {
            ScopeKind::TypeParams => self.scope_globals.clone(),
            _ => std::mem::replace(&mut self.scope_globals, globals),
        };
        // The scope's local names: everything assigned in the body, minus names
        // it declares `global`/`nonlocal`. Reading one before it is bound is an
        // `UnboundLocalError` at runtime. A class body resolves names dynamically,
        // so it carries no local set (unbound reads there are `NameError`).
        let locals = if kind == ScopeKind::ClassBody {
            Vec::new()
        } else {
            scope_locals(body)
        };
        // Free variables (`co_freevars`) — computed against the ENCLOSING function
        // scopes, before this scope is pushed. Class bodies form no closure.
        let freevars = if kind.is_function() {
            scope_freevars(params, body, &self.func_scopes)
        } else {
            Vec::new()
        };
        // Push this scope's bound names (locals + params) so a nested `nonlocal`
        // can resolve against it. Class bodies are transparent to `nonlocal`.
        let mut pushed = false;
        if kind.is_function() {
            let mut bound: HashSet<String> = locals.iter().cloned().collect();
            for p in param_names(params) {
                bound.insert(p);
            }
            self.func_scopes.push(bound);
            pushed = true;
        }
        // Frame slots for this function's locals. Every access to a slotted name
        // becomes a `Vec<Value>` index instead of a string hashed against the
        // host environment chain; a name that does not qualify keeps the old
        // path, so this is decided per NAME and a partly-slotted function is
        // normal. Saved and restored so a nested function gets its own table.
        let saved_slots = std::mem::take(&mut self.fn_slots);
        let saved_bound = std::mem::take(&mut self.fn_slots_bound);
        let sees_class_scope = std::mem::take(&mut self.next_sees_class_scope);
        let is_gen_or_async = is_async || body_has_yield(body);
        // A `--dap` compile keeps every local in the environment, where the
        // debugger's `variables`/`evaluate` read the paused frame by name.
        let slot_safe = kind.is_function()
            && kind != ScopeKind::TypeParams
            && !is_gen_or_async
            && !self.debug
            && fn_slots_allowed(body);
        let saved_names_global =
            std::mem::replace(&mut self.names_global, slot_safe && !sees_class_scope);
        if slot_safe {
            let mut next: u16 = 0;
            let mut table: HashMap<String, u16> = HashMap::new();
            // Parameters first, in `param_names` order: the call binds each
            // argument straight into its slot (`bind_param_slots`).
            for p in param_names(params) {
                table.entry(p).or_insert_with(|| {
                    let s = next;
                    next += 1;
                    s
                });
            }
            for l in &locals {
                // A free variable is resolved through the environment chain by
                // whatever closes over it, so it cannot move into a slot.
                if freevars.contains(l) {
                    continue;
                }
                table.entry(l.clone()).or_insert_with(|| {
                    let s = next;
                    next += 1;
                    s
                });
            }
            let mut proven = provably_bound_locals(body);
            for p in param_names(params) {
                proven.insert(p);
            }
            self.fn_slots = table;
            self.fn_slots_bound = proven;
        }
        let mut fb = ChunkBuilder::new();
        self.begin_chunk();
        // A slotted function takes its arguments in slots `0..n`
        // (`FuncDef::params_in_slots`): the call binds them there directly.
        let params_in_slots = !self.fn_slots.is_empty();
        // Prologue: seed each non-parameter slot with the never-assigned marker
        // so a premature read still raises.
        if params_in_slots {
            let params_set: HashSet<String> = param_names(params).into_iter().collect();
            let mut entries: Vec<(&String, &u16)> = self.fn_slots.iter().collect();
            entries.sort_by_key(|(_, s)| **s);
            let proven = self.fn_slots_bound.clone();
            for (name, slot) in entries {
                if params_set.contains(name) {
                    continue;
                } else if proven.contains(name) {
                    // Assigned before any read, so the marker would never be
                    // observed — and leaving the prologue empty keeps the chunk
                    // free of opaque builtin calls the JIT would have to bail on.
                    continue;
                } else {
                    fb.emit(Op::CallBuiltin(ops::UNBOUND, 0), 0);
                }
                fb.emit(Op::SetSlot(*slot), 0);
            }
        }
        // A class body captures its simple annotations into `__annotations__`; a
        // nested def/class resets the flag so its own annotations don't leak into
        // the enclosing class's dict.
        let saved_icb = self.in_class_body;
        let is_method = kind == ScopeKind::Function && saved_icb;
        let in_method_scope = match kind {
            ScopeKind::ClassBody => false,
            _ => is_method || self.in_method_scope,
        };
        let saved_ims = std::mem::replace(&mut self.in_method_scope, in_method_scope);
        let saved_mrc = if is_method {
            std::mem::replace(&mut self.method_reads_class, false)
        } else {
            self.method_reads_class
        };
        let saved_fs = self.def_depth;
        self.def_depth = match kind {
            ScopeKind::ClassBody => 0,
            _ => self.def_depth + 1,
        };
        // `await` legality follows the scope: a class body is "outside function"
        // even inside an `async def`, a `def`/`lambda` opens a synchronous scope,
        // and a comprehension is transparent (it inherits).
        let saved_aw = self.await_scope;
        let saved_ag = std::mem::replace(
            &mut self.async_generator,
            kind == ScopeKind::Function && is_async && body_has_yield(body),
        );
        let saved_inc = self.in_comprehension;
        let saved_free = std::mem::replace(
            &mut self.cur_freevars,
            if kind == ScopeKind::ClassBody {
                HashSet::new()
            } else {
                freevars.iter().cloned().collect()
            },
        );
        self.await_scope = match kind {
            ScopeKind::ClassBody => AwaitScope::Module,
            ScopeKind::Comprehension => saved_aw,
            ScopeKind::Function if is_async => AwaitScope::Async,
            ScopeKind::Function | ScopeKind::TypeParams => AwaitScope::Sync,
        };
        self.in_comprehension = kind == ScopeKind::Comprehension;
        self.in_class_body = match kind {
            ScopeKind::ClassBody => true,
            // A generic method is still defined in the class.
            ScopeKind::TypeParams => saved_icb,
            _ => false,
        };
        if kind == ScopeKind::ClassBody && body.iter().any(is_ann_assign) {
            // `__annotations__ = {}` at the top of the class body.
            fb.emit(Op::CallBuiltin(ops::MKDICT, 0), 0);
            self.name_const(&mut fb, "__annotations__");
            fb.emit(Op::Swap, 0);
            fb.emit(Op::CallBuiltin(ops::SETLOCAL, 2), 0);
            fb.emit(Op::Pop, 0);
        }
        let compiled = self.compile_stmts(&mut fb, body);
        self.fn_slots = saved_slots;
        self.names_global = saved_names_global;
        self.fn_slots_bound = saved_bound;
        self.in_class_body = saved_icb;
        self.in_method_scope = saved_ims;
        let binds_class_cell = is_method && self.method_reads_class;
        if is_method {
            self.method_reads_class = saved_mrc;
        }
        self.def_depth = saved_fs;
        self.await_scope = saved_aw;
        self.async_generator = saved_ag;
        self.in_comprehension = saved_inc;
        self.cur_freevars = saved_free;
        if pushed {
            self.func_scopes.pop();
        }
        self.qual_prefix = saved_prefix;
        self.scope_globals = saved_globals;
        compiled?;
        let is_generator = body_has_yield(body);
        let def = FuncDef {
            name: name.to_string(),
            qualname,
            params: params.names.clone(),
            posonly: params.posonly,
            ndefaults: params.defaults.len(),
            star: params.star.clone(),
            kwonly: params.kwonly.clone(),
            kwonly_required: params.kwonly_defaults.iter().map(|d| d.is_none()).collect(),
            kwargs: params.kwargs.clone(),
            chunk: self.finish_chunk(fb),
            locals,
            is_generator,
            is_async,
            doc: self.docstring(body),
            freevars,
            sees_class_scope: false,
            is_annotate: false,
            params_in_slots,
            linked: None,
            unit: 0,
            binds_class_cell,
            firstlineno,
        };
        self.functions.push((name.to_string(), def));
        if kind.is_function() && !is_gen_or_async && !self.debug && stays_in_chunk(body) {
            self.linkable.push(self.functions.len() - 1);
        }
        Ok(self.functions.len() - 1)
    }

    fn compile_classdef(
        &mut self,
        b: &mut ChunkBuilder,
        name: &str,
        bases: &[Expr],
        keywords: &[Keyword],
        body: &[Stmt],
        decorators: &[Expr],
    ) -> Result<(), String> {
        // Class body compiles as a parameterless function that assigns members
        // into its local env; BUILD_CLASS captures that env as the namespace.
        self.emit_decorators(b, decorators)?;
        let (target, name) = (name, defined_name(name));
        let class_line = self.cur_line;
        let class_span = self.stmt_span;
        let empty = Params::default();
        let body = self.class_body_with_dunders(body, decorators, class_line, target != name);
        self.fn_depth += 1;
        let def_id = self.build_function_qn(
            &format!("<class {name}>"),
            name,
            &empty,
            &body,
            false,
            ScopeKind::ClassBody,
        );
        self.fn_depth -= 1;
        let def_id = def_id?;
        validate_keywords(keywords)?;
        // The bases list is built exactly as a list display is: a `*iterable`
        // base spreads at run time and an oversized base list is chunked.
        self.compile_expr(b, &Expr::List(bases.to_vec()))?; // [bases]
        self.name_const(b, name); // [bases, name]
        self.emit_make_func(b, def_id, &empty)?; // [bases, name, bodyfunc]

        // The keywords, `metaclass` among them: BUILD_CLASS takes that one out.
        self.compile_kw_spread(b, keywords)?; // [bases, name, bodyfunc, kwargs]

        // The class statement's line: `type.__new__`'s refusals (an
        // inconsistent MRO, a duplicate base) and `__init_subclass__` raise here.
        let op = b.emit(Op::CallBuiltin(ops::BUILD_CLASS, 4), class_line); // -> class value
        self.record_stmt_span(op, class_span);
        self.apply_decorators(b, decorators);
        self.store_name(b, target);
        Ok(())
    }

    /// A class body as CPython's `codegen_class_body` emits it: the stores of
    /// `__firstlineno__` (the first decorator's line, else the `class` line),
    /// the `__type_params__` of a `generic` class and the docstring as
    /// `__doc__` open it, and `__static_attributes__` -- the sorted names
    /// stored as `self.<name>` in the functions the body defines -- closes it.
    /// `__module__` comes first of all, seeded by `run_class_body`.
    fn class_body_with_dunders(
        &self,
        body: &[Stmt],
        decorators: &[Expr],
        class_line: u32,
        generic: bool,
    ) -> Vec<Stmt> {
        let first_line = decorators
            .first()
            .map(|d| d.span().line)
            .filter(|&l| l > 0)
            .unwrap_or(class_line);
        let mut out = Vec::with_capacity(body.len() + 3);
        out.push(assign_name(
            "__firstlineno__",
            Expr::Int(i64::from(first_line)),
        ));
        if generic {
            out.push(assign_name(
                "__type_params__",
                Expr::Name(TYPE_PARAMS.into()),
            ));
        }
        if let Some(doc) = self.docstring(body) {
            out.push(assign_name("__doc__", Expr::Str(doc)));
        }
        out.extend(body.iter().cloned());
        let mut attrs = Vec::new();
        static_attrs_stmts(body, false, &mut attrs);
        attrs.sort();
        attrs.dedup();
        let attrs = attrs.into_iter().map(Expr::Str).collect();
        out.push(assign_name("__static_attributes__", Expr::Tuple(attrs)));
        out
    }

    /// `type NAME[params] = value` (PEP 695). The value compiles into a
    /// function of the type parameters, named after the alias as CPython's
    /// evaluate function is; `TYPE_ALIAS` builds the `TypeAliasType` and its
    /// parameters (`typeparams::alias`), and the value is computed by calling
    /// that function on the first `__value__` read.
    fn compile_type_alias(
        &mut self,
        b: &mut ChunkBuilder,
        name: &str,
        params: &[TypeParam],
        value: &Expr,
    ) -> Result<(), String> {
        let qualname = self.qualify(name);
        self.strlit(b, &qualname); // [qualname]
        self.emit_type_evaluator(b, name, params, value)?; // [qualname, evaluate]
        self.emit_type_param_specs(b, params)?; // [qualname, evaluate, params]
        b.emit(Op::CallBuiltin(ops::TYPE_ALIAS, 3), self.cur_line);
        self.store_name(b, name);
        Ok(())
    }

    // ── try / with ───────────────────────────────────────────────────────
    fn compile_try(
        &mut self,
        b: &mut ChunkBuilder,
        body: &[Stmt],
        handlers: &[ExceptHandler],
        orelse: &[Stmt],
        finalbody: &[Stmt],
    ) -> Result<(), String> {
        // CPython's `SyntaxWarning: '<kw>' in a 'finally' block` for a
        // `return`/`break`/`continue` that would jump out of THIS `finally`.
        if !finalbody.is_empty() {
            collect_finally_escapes(finalbody, &mut self.warnings);
        }
        check_except_star(handlers)?;
        let body_chunk = self.compile_block_chunk(body)?;
        let mut hs = Vec::new();
        for h in handlers {
            let type_chunk = match &h.typ {
                Some(t) => Some(self.compile_caught_type(t, h)?),
                None => None,
            };
            let hbody = self.compile_block_chunk(&h.body)?;
            hs.push(HandlerDef {
                typ: type_chunk,
                name: h.name.clone(),
                body: hbody,
                star: h.star,
            });
        }
        let else_chunk = if orelse.is_empty() {
            None
        } else {
            Some(self.compile_block_chunk(orelse)?)
        };
        let final_chunk = if finalbody.is_empty() {
            None
        } else {
            Some(self.compile_block_chunk(finalbody)?)
        };
        let id = self.tries.len();
        self.tries.push(TryDef {
            body: body_chunk,
            handlers: hs,
            orelse: else_chunk,
            finalbody: final_chunk,
        });
        b.emit(Op::LoadInt(id as i64), 0);
        b.emit(Op::CallBuiltin(ops::TRY, 1), 0);
        b.emit(Op::Pop, 0);
        Ok(())
    }

    /// Compile a suite into a standalone chunk that runs in the current scope.
    fn compile_block_chunk(&mut self, stmts: &[Stmt]) -> Result<Chunk, String> {
        let mut cb = ChunkBuilder::new();
        self.begin_chunk();
        self.compile_stmts(&mut cb, stmts)?;
        Ok(self.finish_chunk(cb))
    }

    /// Compile the type an `except` clause names into a chunk leaving it on the
    /// stack, checked.
    fn compile_caught_type(&mut self, typ: &Expr, h: &ExceptHandler) -> Result<Chunk, String> {
        let mut cb = ChunkBuilder::new();
        self.begin_chunk();
        self.compile_expr(&mut cb, typ)?;
        if h.star {
            cb.emit(Op::LoadTrue, 0);
        }
        let line = h.span.map_or(self.cur_line, |s| Self::source_line(s.0));
        let op = cb.emit(
            Op::CallBuiltin(ops::CHECK_CATCH, 1 + u8::from(h.star)),
            line,
        );
        self.record_stmt_span(op, h.span);
        Ok(self.finish_chunk(cb))
    }

    fn compile_with(
        &mut self,
        b: &mut ChunkBuilder,
        items: &[WithItem],
        body: &[Stmt],
        is_async: bool,
    ) -> Result<(), String> {
        // `with A, B: BODY` nests each manager independently (B inside A), so an
        // inner manager suppressing an exception hides it from the outer one —
        // exactly CPython's semantics. Fold from the innermost item outward.
        let mut cur: Vec<Stmt> = body.to_vec();
        for it in items.iter().rev() {
            cur = self.desugar_with_single(it, cur, is_async, self.cur_line);
        }
        self.compile_stmts(b, &cur)
    }

    /// Desugar a single `with item as VAR: body` to the CPython protocol:
    /// ```text
    /// .ctx = <context expr>            # evaluated EXACTLY once
    /// VAR  = .ctx.__enter__()
    /// .hit = False
    /// try:
    ///     body
    /// except BaseException as .exc:
    ///     .hit = True
    ///     if not .ctx.__exit__(type(.exc), .exc, .exc.__traceback__):
    ///         raise                                        # truthy → suppressed
    /// finally:
    ///     if not .hit:
    ///         .ctx.__exit__(None, None, None)              # normal exit, once
    /// ```
    /// `async with` drives `__aenter__`/`__aexit__` through `await`. The third
    /// argument is the exception's `__traceback__`, as CPython's `WITH_EXCEPT_START`
    /// passes it.
    fn desugar_with_single(
        &mut self,
        it: &WithItem,
        body: Vec<Stmt>,
        is_async: bool,
        line: u32,
    ) -> Vec<Stmt> {
        // The ENTRY call goes through a dot-prefixed sentinel so
        // `host::call_method` runs CPython's protocol check first: `__exit__` is
        // looked up before `__enter__`, so a manager missing its exit half is
        // rejected with a TypeError instead of running its `__enter__` (and the
        // whole body) and only failing on the way out.
        let (enter_m, exit_m) = if is_async {
            (".__aenter__", "__aexit__")
        } else {
            (".__enter__", "__exit__")
        };
        // The protocol calls run at the manager's expression: `codegen_with`
        // gives them the location of `item->context_expr`.
        let at_manager = |e: Expr| -> Expr {
            match &it.context {
                Expr::Spanned(_, sp) => Expr::Spanned(Box::new(e), *sp),
                _ => e,
            }
        };
        let awaited = |e: Expr| -> Expr {
            let e = at_manager(e);
            if is_async {
                at_manager(Expr::Await(Box::new(e)))
            } else {
                e
            }
        };
        let ctx = format!(".with{}", self.tmp);
        self.tmp += 1;
        let hit = format!(".withhit{}", self.tmp);
        self.tmp += 1;
        let exc = format!(".withexc{}", self.tmp);
        self.tmp += 1;

        let call = |recv: &str, method: &str, args: Vec<Expr>| -> Expr {
            Expr::Call {
                func: Box::new(Expr::Attribute(
                    Box::new(Expr::Name(recv.into())),
                    method.into(),
                )),
                args,
                keywords: vec![],
            }
        };

        let mut out: Vec<Stmt> = Vec::new();
        // .ctx = <context expr>   (once)
        out.push(
            StmtKind::Assign {
                targets: vec![Expr::Name(ctx.clone())],
                value: it.context.clone(),
            }
            .into(),
        );
        // VAR = [await] .ctx.__enter__()   (or eval for effect if no `as`)
        let enter = awaited(call(&ctx, enter_m, vec![]));
        match &it.vars {
            Some(v) => out.push(
                StmtKind::Assign {
                    targets: vec![v.clone()],
                    value: enter,
                }
                .into(),
            ),
            None => out.push(StmtKind::Expr(enter).into()),
        }
        // .hit = False
        out.push(
            StmtKind::Assign {
                targets: vec![Expr::Name(hit.clone())],
                value: Expr::False,
            }
            .into(),
        );
        // except handler body: .hit = True; if not .ctx.__exit__(type(.exc), .exc, .exc.__traceback__): raise
        let exit_exc = awaited(call(
            &ctx,
            exit_m,
            vec![
                Expr::Call {
                    func: Box::new(Expr::Name("type".into())),
                    args: vec![Expr::Name(exc.clone())],
                    keywords: vec![],
                },
                Expr::Name(exc.clone()),
                Expr::Attribute(Box::new(Expr::Name(exc.clone())), "__traceback__".into()),
            ],
        ));
        let handler_body: Vec<Stmt> = vec![
            StmtKind::Assign {
                targets: vec![Expr::Name(hit.clone())],
                value: Expr::True,
            }
            .into(),
            Stmt::new(
                StmtKind::If {
                    test: Expr::UnaryOp(UnOp::Not, Box::new(exit_exc)),
                    body: vec![StmtKind::Raise {
                        exc: None,
                        cause: None,
                    }
                    .into()],
                    orelse: vec![],
                },
                line,
            ),
        ];
        // finally: if not .hit: .ctx.__exit__(None, None, None)
        let exit_none = awaited(call(&ctx, exit_m, vec![Expr::None, Expr::None, Expr::None]));
        let finalbody: Vec<Stmt> = vec![StmtKind::If {
            test: Expr::UnaryOp(UnOp::Not, Box::new(Expr::Name(hit.clone()))),
            body: vec![Stmt::new(StmtKind::Expr(exit_none), line)],
            orelse: vec![],
        }
        .into()];
        out.push(
            StmtKind::Try {
                body,
                handlers: vec![ExceptHandler {
                    typ: None,
                    name: Some(exc),
                    body: handler_body,
                    star: false,
                    span: None,
                }],
                orelse: vec![],
                finalbody,
            }
            .into(),
        );
        out
    }

    // ── expressions ──────────────────────────────────────────────────────
    fn compile_expr(&mut self, b: &mut ChunkBuilder, e: &Expr) -> Result<(), String> {
        crate::stack::enter_compile()?;
        // Peel the parser's span wrapper: set it as the active `node_span` while
        // lowering the inner node, so the raising op (name load / binop / subscript
        // / call / attribute / unary) records it. Children save/restore around
        // themselves, so when this node emits its op, `node_span` still holds this
        // node's span. The suppress hint (assign/return direct call value) is
        // consumed by the outermost peel only.
        if let Expr::Spanned(inner, sp) = e {
            // A `yield`/`await` span locates a misplaced one (see
            // `misplaced`); it is not a raising op's caret, so the ops it
            // emits keep the enclosing span.
            if matches!(
                inner.unspanned(),
                Expr::Yield(_) | Expr::YieldFrom(_) | Expr::Await(_)
            ) {
                // Read (and cleared) by the `yield`/`await` arm itself, so an
                // unspanned one nested in its operand never inherits it.
                self.suspend_span = *sp;
                return self.compile_expr(b, inner);
            }
            // An assignment expression's or a comprehension's span locates
            // the symbol table's errors only; neither is a raising op's caret.
            match inner.unspanned() {
                Expr::NamedExpr(..) => return self.compile_expr(b, inner),
                Expr::ListComp(..) | Expr::SetComp(..) | Expr::DictComp(..) => {
                    // An asynchronous comprehension is blamed on the outermost
                    // comprehension of the nearest non-comprehension scope.
                    if self.in_comprehension {
                        return self.compile_expr(b, inner);
                    }
                    let prev = std::mem::replace(&mut self.comp_span, *sp);
                    let r = self.compile_expr(b, inner);
                    self.comp_span = prev;
                    return r;
                }
                _ => {}
            }
            let mut sp = *sp;
            if std::mem::take(&mut self.suppress_hint)
                && matches!(inner.unspanned(), Expr::Call { .. })
            {
                sp.suppress = true;
            }
            let prev = std::mem::replace(&mut self.node_span, sp);
            // An instruction's line is its node's (`LOCATION` in codegen), not
            // its statement's: `y = a + \` / `b / c` fails on the second line.
            let prev_line = self.cur_line;
            if sp.line != 0 {
                self.cur_line = Self::source_line(sp.line);
            }
            let r = self.compile_expr(b, inner);
            self.cur_line = prev_line;
            self.node_span = prev;
            return r;
        }
        self.compile_expr_node(b, e)
    }

    /// Lower one expression node, its span (if it had one) already active.
    ///
    /// Kept apart from [`Compiler::compile_expr`]'s span handling so that a
    /// chain of spanned nodes — `a.b.c…`, `f()()…`, `1+1+1…`, one `Spanned`
    /// per link — costs one large frame per link rather than two, which is
    /// what decides how long a chain fits the stack before the compile raises
    /// `RecursionError`.
    fn compile_expr_node(&mut self, b: &mut ChunkBuilder, e: &Expr) -> Result<(), String> {
        match e {
            Expr::Spanned(_, _) => unreachable!("peeled above"),
            Expr::None => {
                b.emit(Op::LoadUndef, 0);
            }
            Expr::True => {
                b.emit(Op::LoadTrue, 0);
            }
            Expr::False => {
                b.emit(Op::LoadFalse, 0);
            }
            Expr::Int(n) => {
                b.emit(Op::LoadInt(*n), 0);
            }
            Expr::Float(f) => {
                b.emit(Op::LoadFloat(*f), 0);
            }
            Expr::BigInt(s) => {
                // int("<hex digits>", 16) — the builtin promotes past i64 into a
                // BigInt. Handed over in HEX because a base-ten conversion is
                // bounded by `sys.get_int_max_str_digits()`, and a literal the
                // lexer accepted (a huge `0x…`, or a decimal the limit allowed
                // when it was lexed) must not fail when it runs.
                let hex = num_bigint::BigInt::parse_bytes(s.as_bytes(), 10)
                    .map_or_else(|| s.clone(), |n| n.to_str_radix(16));
                self.name_const(b, "int");
                self.strlit(b, &hex);
                b.emit(Op::LoadInt(16), 0);
                b.emit(Op::CallBuiltin(ops::CALL_INTRINSIC, 3), 0);
            }
            Expr::Complex(f) => {
                // complex(0.0, imag)
                self.name_const(b, "complex");
                b.emit(Op::LoadFloat(0.0), 0);
                b.emit(Op::LoadFloat(*f), 0);
                b.emit(Op::CallBuiltin(ops::CALL_INTRINSIC, 3), 0);
            }
            Expr::Ellipsis => {
                b.emit(Op::CallBuiltin(ops::ELLIPSIS, 0), 0);
            }
            Expr::Str(s) => self.strlit(b, s),
            Expr::Bytes(bytes) => {
                // Pack the bytes into a latin-1 string constant (one code point
                // per byte); `MKBYTES` unpacks it back to raw bytes at runtime.
                let packed: String = bytes.iter().map(|&byte| byte as char).collect();
                let k = b.add_constant(Value::str(&packed));
                b.emit(Op::LoadConst(k), 0);
                b.emit(Op::CallBuiltin(ops::MKBYTES, 1), 0);
            }
            Expr::FString(parts) => self.compile_fstring(b, parts)?,
            Expr::TString(parts) => self.compile_tstring(b, parts)?,
            Expr::Name(n) => {
                if let Some(slot) = self.slot_of(n) {
                    b.emit(Op::GetSlot(slot), self.cur_line);
                    // A read the compiler could not prove is dominated by an
                    // assignment still has to raise `UnboundLocalError` rather
                    // than hand back the never-assigned marker.
                    if self.fn_slots.contains_key(n) && !self.fn_slots_bound.contains(n) {
                        self.name_const(b, n);
                        b.emit(Op::Swap, 0);
                        // CPython carets the name (`LOAD_FAST_CHECK`'s location).
                        let idx = b.emit(Op::CallBuiltin(ops::CHECK_BOUND, 2), self.cur_line);
                        self.record_span(idx);
                    }
                } else {
                    self.name_const(b, n);
                    let class_cell = n == "__class__" && self.in_method_scope;
                    if class_cell {
                        self.method_reads_class = true;
                    }
                    let op = if self.cur_freevars.contains(n) {
                        ops::GETFREE
                    } else if self.names_global && !class_cell && !n.starts_with('.') {
                        // A `.`-named compiler temporary lives in the call
                        // environment, never in the module, and so does the
                        // `__class__` a method's call binds.
                        ops::GETGLOBAL
                    } else {
                        ops::GETLOCAL
                    };
                    let idx = b.emit(Op::CallBuiltin(op, 1), self.cur_line);
                    self.record_span(idx);
                }
            }
            Expr::List(items) => {
                if items.iter().any(|e| matches!(e, Expr::Starred(_))) {
                    // BUILD_ARGS already yields a flat `list`.
                    self.compile_arg_spread(b, items)?;
                } else {
                    self.build_chunked(
                        b,
                        ops::MKLIST,
                        ops::EXTEND_LIST,
                        items.len(),
                        1,
                        |c, b, i| c.compile_expr(b, &items[i]),
                    )?;
                }
            }
            Expr::Tuple(items) => {
                if items.iter().any(|e| matches!(e, Expr::Starred(_))) {
                    // Flatten to a list, then convert to a tuple.
                    self.name_const(b, "tuple");
                    self.compile_arg_spread(b, items)?;
                    b.emit(Op::CallBuiltin(ops::CALL_INTRINSIC, 2), 0);
                } else {
                    self.build_chunked(
                        b,
                        ops::MKTUPLE,
                        ops::EXTEND_TUPLE,
                        items.len(),
                        1,
                        |c, b, i| c.compile_expr(b, &items[i]),
                    )?;
                }
            }
            Expr::Set(items) => {
                if items.iter().any(|e| matches!(e, Expr::Starred(_))) {
                    // CPython builds `{a, b, *c, d}` from the leading run (a
                    // `BUILD_SET`, folded like any constant display), then a
                    // `SET_UPDATE` per starred element and a `SET_ADD` per plain
                    // one. A set or dict spread is therefore a presized merge,
                    // exactly as `set.update` does it.
                    let lead = items
                        .iter()
                        .take_while(|e| !matches!(e, Expr::Starred(_)))
                        .count();
                    let mk = if is_constant_set_display(&items[..lead]) {
                        ops::MKSET_CONST
                    } else {
                        ops::MKSET
                    };
                    self.build_chunked(b, mk, ops::EXTEND_SET, lead, 1, |c, b, i| {
                        c.compile_expr(b, &items[i])
                    })?;
                    for item in &items[lead..] {
                        let (method, arg) = match item {
                            Expr::Starred(x) => ("update", &**x),
                            plain => ("add", plain),
                        };
                        b.emit(Op::Dup, 0);
                        self.name_const(b, method);
                        self.compile_expr(b, arg)?;
                        let idx = b.emit(Op::CallBuiltin(ops::CALL_METHOD, 3), self.cur_line);
                        self.record_span(idx);
                        b.emit(Op::Pop, 0);
                    }
                } else {
                    // A display CPython folds to a constant frozenset is a presized
                    // merge of it; any other is built element by element.
                    let mk = if is_constant_set_display(items) {
                        ops::MKSET_CONST
                    } else {
                        ops::MKSET
                    };
                    self.build_chunked(b, mk, ops::EXTEND_SET, items.len(), 1, |c, b, i| {
                        c.compile_expr(b, &items[i])
                    })?;
                }
            }
            Expr::Dict(pairs) => {
                if pairs.iter().any(|(k, _)| k.is_none()) {
                    // `{**a, "k": v, **b}` — each entry is (tag, a, b): tag 1 =
                    // `**` spread of `a` (b unused), tag 0 = plain (key a, val b).
                    // Carries the line/span for the same reason `build_chunked`
                    // does: `{**a, [1]: 2}` raises on the unhashable key.
                    let line = self.cur_line;
                    let idx = self.emit_flat_build(
                        b,
                        ops::MKDICT_EX,
                        line,
                        pairs.len(),
                        3,
                        |c, b, i| {
                            let (k, v) = &pairs[i];
                            match k {
                                Some(k) => {
                                    b.emit(Op::LoadInt(0), 0);
                                    c.compile_expr(b, k)?;
                                    c.compile_expr(b, v)
                                }
                                None => {
                                    b.emit(Op::LoadInt(1), 0);
                                    c.compile_expr(b, v)?;
                                    b.emit(Op::LoadUndef, 0);
                                    Ok(())
                                }
                            }
                        },
                    )?;
                    self.record_span(idx);
                } else {
                    // This branch is reached only when every key is `Some`
                    // (the `**`-spread case took the arm above), so each pair
                    // contributes exactly two stack slots.
                    self.build_chunked(
                        b,
                        ops::MKDICT,
                        ops::EXTEND_DICT,
                        pairs.len(),
                        2,
                        |c, b, i| {
                            let (k, v) = &pairs[i];
                            c.compile_expr(b, k.as_ref().expect("plain dict key"))?;
                            c.compile_expr(b, v)
                        },
                    )?;
                }
            }
            Expr::Starred(inner) => self.compile_expr(b, inner)?,
            Expr::BoolOp(op, values) => self.compile_boolop(b, *op, values)?,
            Expr::UnaryOp(op, e) => self.compile_unaryop(b, *op, e)?,
            Expr::BinOp(op, l, r) => self.compile_binop(b, *op, l, r)?,
            Expr::Compare(left, ops) => self.compile_compare(b, left, ops)?,
            Expr::IfExp { test, body, orelse } => {
                self.compile_condition(b, test)?;
                let jf = b.emit(Op::JumpIfFalse(0), 0);
                self.compile_expr(b, body)?;
                let je = b.emit(Op::Jump(0), 0);
                let els = b.current_pos();
                b.patch_jump(jf, els);
                self.compile_expr(b, orelse)?;
                let end = b.current_pos();
                b.patch_jump(je, end);
            }
            Expr::Call {
                func,
                args,
                keywords,
            } => self.compile_call(b, func, args, keywords)?,
            Expr::Attribute(recv, attr) => {
                self.compile_expr(b, recv)?;
                self.name_const(b, attr);
                let idx = b.emit(Op::CallBuiltin(ops::GETATTR, 2), self.cur_line);
                self.record_span(idx);
            }
            Expr::Subscript(recv, idx) => {
                // CPython `SyntaxWarning` for a literal sequence subscripted by a
                // compile-time value that cannot index one (a likely missing
                // comma between two elements).
                if let (Some(ct), Some(it)) = (literal_container_type(recv), bad_index_type(idx)) {
                    self.warnings.push((
                        self.cur_line,
                        format!(
                            "{ct} indices must be integers or slices, not {it}; \
                             perhaps you missed a comma?"
                        ),
                    ));
                }
                self.compile_expr(b, recv)?;
                self.compile_subscript_index(b, idx)?;
                let op_idx = b.emit(Op::CallBuiltin(ops::GETITEM, 2), self.cur_line);
                self.record_span(op_idx);
            }
            Expr::Slice { lo, hi, step } => {
                self.compile_opt(b, lo)?;
                self.compile_opt(b, hi)?;
                self.compile_opt(b, step)?;
                b.emit(Op::CallBuiltin(ops::MKSLICE, 3), 0);
            }
            Expr::Lambda { params, body } => {
                let bodystmt = vec![Stmt::from(StmtKind::Return(Some((**body).clone())))];
                self.fn_depth += 1;
                let def_id = self.build_function("<lambda>", params, &bodystmt);
                self.fn_depth -= 1;
                let def_id = def_id?;
                self.emit_make_func(b, def_id, params)?;
            }
            Expr::ListComp(elt, comps) => {
                check_comprehension_walrus(&[elt], comps, &[], self.in_class_body)?;
                self.compile_comprehension(b, CompKind::List, elt, None, comps)?
            }
            Expr::SetComp(elt, comps) => {
                check_comprehension_walrus(&[elt], comps, &[], self.in_class_body)?;
                self.compile_comprehension(b, CompKind::Set, elt, None, comps)?
            }
            Expr::GenExp(elt, comps) => {
                check_comprehension_walrus(&[elt], comps, &[], self.in_class_body)?;
                self.compile_genexp(b, elt, comps)?
            }
            Expr::DictComp(k, v, comps) => {
                check_comprehension_walrus(&[k, v], comps, &[], self.in_class_body)?;
                self.compile_comprehension(b, CompKind::Dict, k, Some(v), comps)?
            }
            Expr::NamedExpr(target, value) => {
                self.compile_expr(b, value)?;
                b.emit(Op::Dup, 0);
                self.compile_assign(b, target)?;
            }
            Expr::Yield(val) => {
                let sp = std::mem::take(&mut self.suspend_span);
                // Outside any `def`/`lambda`, `yield` is a compile-time
                // SyntaxError in CPython. pythonrs used to lower it and let the
                // VM raise `TypeError: 'yield' outside a generator` at run time,
                // so the program's own output could precede the failure.
                if self.def_depth == 0 {
                    return Err(Self::misplaced("'yield' outside function", false, sp));
                }
                match val {
                    Some(e) => self.compile_expr(b, e)?,
                    None => {
                        b.emit(Op::LoadUndef, 0);
                    }
                }
                // YIELDV suspends and leaves the value sent by `.send()`/`next`
                // on the stack (None for plain iteration).
                // A `.throw()` / `.close()` raises AT this yield, so it carries the
                // line and the yield's span.
                self.emit_suspend(b, ops::YIELDV, sp);
            }
            Expr::YieldFrom(inner) => {
                let sp = std::mem::take(&mut self.suspend_span);
                if self.def_depth == 0 {
                    return Err(Self::misplaced("'yield from' outside function", false, sp));
                }
                // A comprehension inherits `Async`, but cannot yield at all
                // (the symbol table has refused that already).
                if self.await_scope == AwaitScope::Async && !self.in_comprehension {
                    return Err(Self::misplaced(
                        "'yield from' inside async function",
                        false,
                        sp,
                    ));
                }
                // `yield from E` — iterate E, yielding each item. The delegating
                // expression value (the sub-generator's return) is None here.
                self.compile_expr(b, inner)?;
                self.emit_suspend(b, ops::YIELD_FROM, sp); // [iterable] -> retval
            }
            Expr::Await(inner) => {
                let sp = std::mem::take(&mut self.suspend_span);
                // Outside an `async def`, `await` is a compile-time SyntaxError in
                // CPython — the module-level form used to lower and fail at run
                // time with a `TypeError`, after the program's own output had been printed,
                // and `def f(): await 1` was accepted outright.
                match self.await_scope {
                    AwaitScope::Async => {}
                    // Inside a comprehension the awaitable is what makes the
                    // comprehension asynchronous, so CPython blames the
                    // comprehension rather than the `await`.
                    _ if self.in_comprehension => {
                        return Err(node_error(
                            "SyntaxError: asynchronous comprehension outside of an asynchronous function",
                            self.comp_span,
                        ))
                    }
                    AwaitScope::Module => {
                        return Err(Self::misplaced("'await' outside function", true, sp))
                    }
                    AwaitScope::Sync => {
                        return Err(Self::misplaced("'await' outside async function", true, sp))
                    }
                }
                // `await E` — evaluate the awaitable, then drive it: the AWAIT op
                // suspends the running coroutine (yielding up to the event loop)
                // until the awaitable settles, then leaves its result.
                self.compile_expr(b, inner)?;
                self.emit_suspend(b, ops::AWAIT, sp);
            }
        }
        Ok(())
    }

    /// `yield from iterable` — full PEP 380 delegation. The single `YIELD_FROM`
    /// op drives the sub-iterator in the host: it re-yields each value, forwards
    /// `.send()` values / `.throw()` exceptions / `.close()` into the
    /// sub-iterator, and leaves the sub-iterator's return value
    /// (its `StopIteration.value`) on the stack.
    /// Emit the op a `yield`, `yield from` or `await` expression at `sp`
    /// suspends on. What is thrown in there, or comes out of what it delegates
    /// to, is raised at that expression.
    fn emit_suspend(&mut self, b: &mut ChunkBuilder, op: u16, sp: Span) {
        let op = b.emit(Op::CallBuiltin(op, 1), self.cur_line);
        let prev = std::mem::replace(&mut self.node_span, sp);
        self.record_span(op);
        self.node_span = prev;
    }

    fn compile_opt(&mut self, b: &mut ChunkBuilder, e: &Option<Box<Expr>>) -> Result<(), String> {
        match e {
            Some(e) => self.compile_expr(b, e)?,
            None => {
                b.emit(Op::LoadUndef, 0);
            }
        }
        Ok(())
    }

    fn compile_seq(&mut self, b: &mut ChunkBuilder, items: &[Expr]) -> Result<(), String> {
        for it in items {
            self.compile_expr(b, it)?;
        }
        Ok(())
    }

    /// Emit a collection literal whose element count may exceed the u8 `argc`
    /// cap of `CallBuiltin`. `slots` is the stack slots per element (2 for dict
    /// k,v pairs, else 1). When the whole literal fits one chunk it lowers to a
    /// single `mk`; otherwise the first chunk builds the accumulator with `mk`
    /// and each further chunk folds in via `extend` ([acc, items...]) — the same
    /// shape CPython uses for oversized literals (LIST_EXTEND/DICT_UPDATE/…).
    /// `emit(self, b, i)` pushes element `i`'s `slots` values.
    /// Compile an expression whose only use is to be iterated (`for x in e`, a
    /// comprehension's outermost `in e`).
    ///
    /// A constant set display there is NOT the presized merge it is elsewhere:
    /// CPython's flowgraph sees `GET_ITER` after the `BUILD_SET` and loads the
    /// folded frozenset itself, which was built element by element — so
    /// `for x in {100, 200, 300, 400, 500, 600}` walks the elements in
    /// one-at-a-time order while `list({…})` sees the presized table's.
    fn compile_iterable(&mut self, b: &mut ChunkBuilder, e: &Expr) -> Result<(), String> {
        match e.unspanned() {
            Expr::Set(items) if is_constant_set_display(items) => {
                for item in items {
                    self.compile_expr(b, item)?;
                }
                let idx = b.emit(
                    Op::CallBuiltin(ops::MKSET, argc(items.len())?),
                    self.cur_line,
                );
                self.record_span(idx);
                Ok(())
            }
            _ => self.compile_expr(b, e),
        }
    }

    fn build_chunked(
        &mut self,
        b: &mut ChunkBuilder,
        mk: u16,
        extend: u16,
        count: usize,
        slots: usize,
        mut emit: impl FnMut(&mut Self, &mut ChunkBuilder, usize) -> Result<(), String>,
    ) -> Result<(), String> {
        // Whole elements per chunk: the `mk` chunk fills all 255 slots; an
        // `extend` chunk reserves 1 slot for the accumulator beneath it.
        let mk_cap = 255 / slots;
        let ext_cap = (255 - 1) / slots;
        // The build op carries the statement's line and the literal's span: a
        // set/dict display raises on an unhashable element, and with line 0 that
        // traceback rendered `line 0` with no source line and no carets.
        let line = self.cur_line;
        if count <= mk_cap {
            for i in 0..count {
                emit(self, b, i)?;
            }
            let idx = b.emit(Op::CallBuiltin(mk, (count * slots) as u8), line);
            self.record_span(idx);
            return Ok(());
        }
        for i in 0..mk_cap {
            emit(self, b, i)?;
        }
        let idx = b.emit(Op::CallBuiltin(mk, (mk_cap * slots) as u8), line);
        self.record_span(idx);
        let mut i = mk_cap;
        while i < count {
            let n = ext_cap.min(count - i);
            for j in 0..n {
                emit(self, b, i + j)?;
            }
            let idx = b.emit(Op::CallBuiltin(extend, (1 + n * slots) as u8), line);
            self.record_span(idx);
            i += n;
        }
        Ok(())
    }

    fn compile_subscript_index(&mut self, b: &mut ChunkBuilder, idx: &Expr) -> Result<(), String> {
        self.compile_expr(b, idx)
    }

    fn compile_fstring(&mut self, b: &mut ChunkBuilder, parts: &[FStrPart]) -> Result<(), String> {
        // Each part pushes exactly one string slot (a literal constant, or a
        // FORMAT result). `build_chunked` keeps a >255-part f-string within the
        // u8 argc cap by folding extra parts in with EXTEND_STR.
        self.build_chunked(b, ops::MKSTR, ops::EXTEND_STR, parts.len(), 1, |c, b, i| {
            match &parts[i] {
                FStrPart::Lit(s) => {
                    let k = b.add_constant(Value::str(s));
                    b.emit(Op::LoadConst(k), 0);
                }
                FStrPart::Expr {
                    expr,
                    conv,
                    spec,
                    span,
                    ..
                } => {
                    c.compile_expr(b, expr)?;
                    let conv_i = match conv {
                        Some('s') => 1,
                        Some('r') => 2,
                        Some('a') => 3,
                        _ => 0,
                    };
                    b.emit(Op::LoadInt(conv_i), 0);
                    c.compile_fstring_spec(b, spec)?;
                    // The op raises on a bad spec or a failing `__format__`, so it
                    // carries the field's line and span (else `line 0`, no carets).
                    let line = if span.is_some() {
                        span.line
                    } else {
                        c.cur_line
                    };
                    let op = b.emit(Op::CallBuiltin(ops::FORMAT, 3), line);
                    let prev = std::mem::replace(&mut c.node_span, *span);
                    c.record_span(op);
                    c.node_span = prev;
                }
            }
            Ok(())
        })
    }

    /// PEP 750 `t"..."` — builds a `string.templatelib.Template` rather than
    /// concatenating to a str. Each segment is pushed as either a literal string
    /// or an `Interpolation` (value, source text, conversion, format spec), and
    /// `TEMPLATE` assembles them; the interpolations are NOT formatted here, which
    /// is the whole point — the consumer decides what to do with each value.
    fn compile_tstring(&mut self, b: &mut ChunkBuilder, parts: &[FStrPart]) -> Result<(), String> {
        self.build_chunked(
            b,
            ops::MKLIST,
            ops::EXTEND_LIST,
            parts.len(),
            1,
            |c, b, i| {
                match &parts[i] {
                    FStrPart::Lit(s) => {
                        let k = b.add_constant(Value::str(s));
                        b.emit(Op::LoadConst(k), 0);
                    }
                    FStrPart::Expr {
                        expr,
                        src,
                        conv,
                        spec,
                        ..
                    } => {
                        c.compile_expr(b, expr)?;
                        let k = b.add_constant(Value::str(src));
                        b.emit(Op::LoadConst(k), 0);
                        let conv_i = match conv {
                            Some('s') => 1,
                            Some('r') => 2,
                            Some('a') => 3,
                            _ => 0,
                        };
                        b.emit(Op::LoadInt(conv_i), 0);
                        c.compile_fstring_spec(b, spec)?;
                        b.emit(Op::CallBuiltin(ops::INTERPOLATION, 4), 0);
                    }
                }
                Ok(())
            },
        )?;
        b.emit(Op::CallBuiltin(ops::TEMPLATE, 1), 0);
        Ok(())
    }

    /// Push an f-string field's format spec onto the stack as a string. The
    /// common case (no spec, or a purely-literal spec) folds to a single
    /// constant; a spec carrying a nested replacement field (`{w}` in
    /// `{x:{w}.2f}`) is emitted as its own joined-string, evaluated at runtime.
    fn compile_fstring_spec(
        &mut self,
        b: &mut ChunkBuilder,
        spec: &[FStrPart],
    ) -> Result<(), String> {
        if spec.iter().any(|p| matches!(p, FStrPart::Expr { .. })) {
            return self.compile_fstring(b, spec);
        }
        let mut s = String::new();
        for p in spec {
            if let FStrPart::Lit(l) = p {
                s.push_str(l);
            }
        }
        let k = b.add_constant(Value::str(s));
        b.emit(Op::LoadConst(k), 0);
        Ok(())
    }

    fn compile_boolop(
        &mut self,
        b: &mut ChunkBuilder,
        op: BoolOp,
        values: &[Expr],
    ) -> Result<(), String> {
        // Left-assoc fold with short-circuit; result is the deciding operand's
        // value (Python semantics), not a coerced bool.
        self.compile_expr(b, &values[0])?;
        let mut ends = Vec::new();
        for v in &values[1..] {
            b.emit(Op::Dup, 0);
            self.emit_here(b, Op::CallBuiltin(ops::TRUTHY, 1));
            let jump = match op {
                BoolOp::And => b.emit(Op::JumpIfFalse(0), 0),
                BoolOp::Or => b.emit(Op::JumpIfTrue(0), 0),
            };
            ends.push(jump);
            b.emit(Op::Pop, 0);
            self.compile_expr(b, v)?;
        }
        let end = b.current_pos();
        for j in ends {
            b.patch_jump(j, end);
        }
        Ok(())
    }

    fn compile_unaryop(&mut self, b: &mut ChunkBuilder, op: UnOp, e: &Expr) -> Result<(), String> {
        match op {
            UnOp::Neg => {
                self.compile_expr(b, e)?;
                // The raising op carries its statement's line, as a binary op
                // does: with 0 the traceback named `line 0` and showed no source.
                let idx = b.emit(Op::Negate, self.cur_line);
                self.record_span(idx);
            }
            UnOp::Not => {
                self.compile_expr(b, e)?;
                self.emit_here(b, Op::CallBuiltin(ops::TRUTHY, 1));
                b.emit(Op::LogNot, 0);
            }
            UnOp::Invert => {
                b.emit(Op::LoadInt(unop::INVERT), 0);
                self.compile_expr(b, e)?;
                let idx = b.emit(Op::CallBuiltin(ops::UNARY, 2), self.cur_line);
                self.record_span(idx);
            }
            UnOp::Pos => {
                b.emit(Op::LoadInt(unop::POS), 0);
                self.compile_expr(b, e)?;
                let idx = b.emit(Op::CallBuiltin(ops::UNARY, 2), self.cur_line);
                self.record_span(idx);
            }
        }
        Ok(())
    }

    fn compile_binop(
        &mut self,
        b: &mut ChunkBuilder,
        op: BinOp,
        l: &Expr,
        r: &Expr,
    ) -> Result<(), String> {
        // Native `%` by an integer literal, inside a native slot loop only — the
        // loop's analysis (`native_safe_value`) has proved the dividend is an
        // integer there, which the branchless floor correction below requires.
        if matches!(op, BinOp::Mod) && self.native_slots.is_some() {
            if let Some(k) = native_mod_divisor(r) {
                self.emit_native_mod(b, l, k)?;
                return Ok(());
            }
        }
        // Native fast path for + - * (JIT-traceable); everything else dispatches.
        let tag = match op {
            BinOp::Add => {
                self.compile_expr(b, l)?;
                self.compile_expr(b, r)?;
                let idx = b.emit(Op::Add, self.cur_line);
                self.record_span(idx);
                return Ok(());
            }
            BinOp::Sub => {
                self.compile_expr(b, l)?;
                self.compile_expr(b, r)?;
                let idx = b.emit(Op::Sub, self.cur_line);
                self.record_span(idx);
                return Ok(());
            }
            BinOp::Mul => {
                self.compile_expr(b, l)?;
                self.compile_expr(b, r)?;
                let idx = b.emit(Op::Mul, self.cur_line);
                self.record_span(idx);
                return Ok(());
            }
            BinOp::Div => bop::DIV,
            BinOp::FloorDiv => bop::FLOORDIV,
            BinOp::Mod => bop::MOD,
            BinOp::Pow => bop::POW,
            BinOp::MatMul => bop::MATMUL,
            BinOp::BitAnd => bop::BITAND,
            BinOp::BitOr => bop::BITOR,
            BinOp::BitXor => bop::BITXOR,
            BinOp::Shl => bop::SHL,
            BinOp::Shr => bop::SHR,
        };
        b.emit(Op::LoadInt(tag), 0);
        self.compile_expr(b, l)?;
        self.compile_expr(b, r)?;
        let idx = b.emit(Op::CallBuiltin(ops::BINOP, 3), self.cur_line);
        self.record_span(idx);
        Ok(())
    }

    fn compile_compare(
        &mut self,
        b: &mut ChunkBuilder,
        left: &Expr,
        ops_list: &[(CmpOp, Expr)],
    ) -> Result<(), String> {
        if ops_list.len() == 1 {
            self.emit_single_compare(b, left, ops_list[0].0, &ops_list[0].1)?;
            return Ok(());
        }
        // Chained: `a<b<c` -> `(a<b) and (b<c)`, but each INTERIOR operand is
        // evaluated EXACTLY ONCE (CPython semantics). Bind each interior operand
        // to a synthetic temp with a walrus (`:=`) inside the link that first
        // reads it; the next link reads the temp. Because the conjunction folds
        // through `compile_boolop`'s short-circuit, a later operand's walrus is
        // never reached once an earlier link is False — so short-circuit
        // evaluation is preserved (the operand is not evaluated at all).
        let n = ops_list.len();
        let mut conj: Vec<Expr> = Vec::new();
        let mut prev = left.clone();
        for (i, (op, rhs)) in ops_list.iter().enumerate() {
            if i + 1 < n {
                let t = format!(".cmp{}", self.tmp);
                self.tmp += 1;
                // `prev op (t := rhs)`
                let walrus =
                    Expr::NamedExpr(Box::new(Expr::Name(t.clone())), Box::new(rhs.clone()));
                conj.push(Expr::Compare(Box::new(prev), vec![(*op, walrus)]));
                prev = Expr::Name(t);
            } else {
                conj.push(Expr::Compare(Box::new(prev), vec![(*op, rhs.clone())]));
                prev = rhs.clone();
            }
        }
        let _ = prev;
        self.compile_boolop(b, BoolOp::And, &conj)
    }

    fn emit_single_compare(
        &mut self,
        b: &mut ChunkBuilder,
        left: &Expr,
        op: CmpOp,
        rhs: &Expr,
    ) -> Result<(), String> {
        match op {
            CmpOp::Eq => {
                self.compile_expr(b, left)?;
                self.compile_expr(b, rhs)?;
                let idx = b.emit(Op::NumEq, self.cur_line);
                self.record_span(idx);
            }
            CmpOp::Ne => {
                self.compile_expr(b, left)?;
                self.compile_expr(b, rhs)?;
                let idx = b.emit(Op::NumNe, self.cur_line);
                self.record_span(idx);
            }
            CmpOp::Lt => {
                self.compile_expr(b, left)?;
                self.compile_expr(b, rhs)?;
                let idx = b.emit(Op::NumLt, self.cur_line);
                self.record_span(idx);
            }
            CmpOp::Le => {
                self.compile_expr(b, left)?;
                self.compile_expr(b, rhs)?;
                let idx = b.emit(Op::NumLe, self.cur_line);
                self.record_span(idx);
            }
            CmpOp::Gt => {
                self.compile_expr(b, left)?;
                self.compile_expr(b, rhs)?;
                let idx = b.emit(Op::NumGt, self.cur_line);
                self.record_span(idx);
            }
            CmpOp::Ge => {
                self.compile_expr(b, left)?;
                self.compile_expr(b, rhs)?;
                let idx = b.emit(Op::NumGe, self.cur_line);
                self.record_span(idx);
            }
            CmpOp::Is => {
                if let Some(t) = const_literal_type(left).or_else(|| const_literal_type(rhs)) {
                    self.warnings.push((
                        self.cur_line,
                        format!("\"is\" with '{t}' literal. Did you mean \"==\"?"),
                    ));
                }
                self.compile_expr(b, left)?;
                self.compile_expr(b, rhs)?;
                b.emit(Op::CallBuiltin(ops::IS, 2), 0);
            }
            CmpOp::IsNot => {
                if let Some(t) = const_literal_type(left).or_else(|| const_literal_type(rhs)) {
                    self.warnings.push((
                        self.cur_line,
                        format!("\"is not\" with '{t}' literal. Did you mean \"!=\"?"),
                    ));
                }
                self.compile_expr(b, left)?;
                self.compile_expr(b, rhs)?;
                b.emit(Op::CallBuiltin(ops::IS, 2), 0);
                b.emit(Op::LogNot, 0);
            }
            CmpOp::In => {
                self.compile_expr(b, left)?;
                self.compile_expr(b, rhs)?;
                self.emit_here(b, Op::CallBuiltin(ops::CONTAINS, 2));
            }
            CmpOp::NotIn => {
                self.compile_expr(b, left)?;
                self.compile_expr(b, rhs)?;
                self.emit_here(b, Op::CallBuiltin(ops::CONTAINS, 2));
                b.emit(Op::LogNot, 0);
            }
        }
        Ok(())
    }

    fn compile_call(
        &mut self,
        b: &mut ChunkBuilder,
        func: &Expr,
        args: &[Expr],
        keywords: &[Keyword],
    ) -> Result<(), String> {
        validate_keywords(keywords)?;
        // CPython `SyntaxWarning` for CALLING a literal. Every type a literal or
        // display can have is non-callable, so knowing the callee's type at
        // compile time is itself the whole test — `None()` and `[1, 2](3)` are
        // almost always a comma left out between two elements of a display.
        // Emitted before the `*args`/`**kwargs` handoff so it fires whichever
        // call shape the arguments take.
        if let Some(t) = compile_time_type(func) {
            self.warnings.push((
                self.cur_line,
                format!("'{t}' object is not callable; perhaps you missed a comma?"),
            ));
        }
        let has_star = args.iter().any(|a| matches!(a, Expr::Starred(_)));
        let has_kwsplat = keywords.iter().any(|k| k.name.is_none());
        // The direct call ops name every argument slot in their u8 `argc`
        // (at most callee + name + kwargs + args). A larger call gathers its
        // arguments into a list and dict as the EX path does.
        let oversized = 3 + args.len() > 255 || keywords.len() * 2 > 255;
        if has_star || has_kwsplat || oversized {
            return self.compile_call_ex(b, func, args, keywords);
        }
        let named: Vec<&Keyword> = keywords.iter().collect();
        let build_kw = |c: &mut Self, b: &mut ChunkBuilder| -> Result<(), String> {
            for kw in &named {
                let n = kw.name.as_ref().unwrap();
                c.strlit(b, n);
                c.compile_expr(b, &kw.value)?;
            }
            b.emit(Op::CallBuiltin(ops::MKDICT, argc(named.len() * 2)?), 0);
            Ok(())
        };
        // The call's own span (set by the enclosing `Spanned` peel) is recorded
        // against whichever CALL op is emitted, so a call that raises underlines
        // `func(...)` with the CPython `~~~^^^` bracket anchor. `func` is peeled
        // so the parser's span wrapper does not defeat the method-call fast path.
        let span_idx;
        match func.unspanned() {
            // Arguments that can neither act nor fail cannot observe whether the
            // callee was resolved before them, so the lookup stays fused into the
            // call: no separate op, and no bound method for a native one.
            Expr::Attribute(recv, attr)
                if args.iter().all(|a| self.is_inert(a))
                    && named.iter().all(|k| self.is_inert(&k.value)) =>
            {
                self.compile_expr(b, recv)?;
                self.name_const(b, attr);
                self.compile_seq(b, args)?;
                if named.is_empty() {
                    span_idx = b.emit(
                        Op::CallBuiltin(ops::CALL_METHOD, argc(2 + args.len())?),
                        self.cur_line,
                    );
                } else {
                    build_kw(self, b)?;
                    span_idx = b.emit(
                        Op::CallBuiltin(ops::CALL_METHOD_KW, argc(3 + args.len())?),
                        self.cur_line,
                    );
                }
            }
            Expr::Attribute(recv, attr) => {
                self.compile_load_method(b, func, recv, attr)?;
                self.compile_seq(b, args)?;
                if named.is_empty() {
                    span_idx = b.emit(
                        Op::CallBuiltin(ops::CALL_LOADED, argc(3 + args.len())?),
                        self.cur_line,
                    );
                } else {
                    build_kw(self, b)?;
                    span_idx = b.emit(
                        Op::CallBuiltin(ops::CALL_LOADED_KW, argc(4 + args.len())?),
                        self.cur_line,
                    );
                }
            }
            // Everything else — including a BARE NAME callee, which used to push
            // the name as a constant and let `CALL` resolve it after the
            // arguments were on the stack. That inverted CPython's order, so
            // `aa(bb)` blamed `bb`; resolving the name here restores it. The
            // by-name `CALL`/`CALL_KW` ops stay for `compile_call_ex`.
            _ => {
                self.compile_expr(b, func)?;
                self.compile_seq(b, args)?;
                if named.is_empty() {
                    span_idx = b.emit(
                        Op::CallBuiltin(ops::CALL_VALUE, argc(1 + args.len())?),
                        self.cur_line,
                    );
                } else {
                    build_kw(self, b)?;
                    span_idx = b.emit(
                        Op::CallBuiltin(ops::CALL_VALUE_KW, argc(2 + args.len())?),
                        self.cur_line,
                    );
                }
            }
        }
        self.record_span(span_idx);
        Ok(())
    }

    /// Emit a flat-operand build op (`BUILD_ARGS`, `BUILD_KWARGS`, `MKDICT_EX`)
    /// over `count` entries of `slots` stack values each, the op carrying `line`. Within the u8 `argc`
    /// cap the entries go straight onto the stack; past it they are gathered
    /// into one list by [`Self::build_chunked`] and the op runs with `argc` 1,
    /// which its handler reads as that list (see `builtins::pop_flat`) — the
    /// shape CPython gets from `LIST_EXTEND`/`DICT_MERGE` for an oversized call.
    fn emit_flat_build(
        &mut self,
        b: &mut ChunkBuilder,
        op: u16,
        line: u32,
        count: usize,
        slots: usize,
        mut emit: impl FnMut(&mut Self, &mut ChunkBuilder, usize) -> Result<(), String>,
    ) -> Result<usize, String> {
        if count * slots <= 255 {
            for i in 0..count {
                emit(self, b, i)?;
            }
            return Ok(b.emit(Op::CallBuiltin(op, (count * slots) as u8), line));
        }
        self.build_chunked(b, ops::MKLIST, ops::EXTEND_LIST, count, slots, emit)?;
        Ok(b.emit(Op::CallBuiltin(op, 1), line))
    }

    /// Emit the positional-args list for a call/literal that contains `*spread`
    /// elements: each element is `(tag, value)` where tag 1 means spread. The
    /// `BUILD_ARGS` handler flattens spreads and returns a `list`.
    fn compile_arg_spread(&mut self, b: &mut ChunkBuilder, items: &[Expr]) -> Result<(), String> {
        let line = self.cur_line;
        let idx =
            self.emit_flat_build(
                b,
                ops::BUILD_ARGS,
                line,
                items.len(),
                2,
                |c, b, i| match &items[i] {
                    Expr::Starred(inner) => {
                        b.emit(Op::LoadInt(1), 0);
                        c.compile_expr(b, inner)
                    }
                    it => {
                        b.emit(Op::LoadInt(0), 0);
                        c.compile_expr(b, it)
                    }
                },
            )?;
        self.record_span(idx);
        Ok(())
    }

    /// Emit the kwargs dict for a call with `name=v` and `**mapping` keywords:
    /// each entry is `(key, value)` where a `None`-key (Undef) is a `**` spread.
    fn compile_kw_spread(&mut self, b: &mut ChunkBuilder, kws: &[Keyword]) -> Result<(), String> {
        let line = self.cur_line;
        let idx = self.emit_flat_build(b, ops::BUILD_KWARGS, line, kws.len(), 2, |c, b, i| {
            let kw = &kws[i];
            match &kw.name {
                Some(n) => c.strlit(b, n),
                None => {
                    b.emit(Op::LoadUndef, 0);
                }
            }
            c.compile_expr(b, &kw.value)
        })?;
        self.record_span(idx);
        Ok(())
    }

    /// Whether evaluating `e` has no effect, cannot raise, and cannot see the
    /// effect of anything else: a literal constant, or a read of a frame-slot
    /// local that every path has assigned (no other scope can rebind one).
    fn is_inert(&self, e: &Expr) -> bool {
        match e.unspanned() {
            Expr::None
            | Expr::True
            | Expr::False
            | Expr::Ellipsis
            | Expr::Int(_)
            | Expr::BigInt(_)
            | Expr::Float(_)
            | Expr::Complex(_)
            | Expr::Str(_)
            | Expr::Bytes(_) => true,
            Expr::Name(n) => {
                self.slot_of(n).is_some()
                    && (!self.fn_slots.contains_key(n) || self.fn_slots_bound.contains(n))
            }
            _ => false,
        }
    }

    /// Resolve the callee of `recv.attr(...)` BEFORE its arguments, as CPython's
    /// `LOAD_ATTR` method form does: leaves `[self_or_none, name, callee_or_none]`
    /// for a `CALL_LOADED*` op. A failed lookup raises here, so its caret
    /// underlines the attribute (`func`'s span) rather than the whole call.
    fn compile_load_method(
        &mut self,
        b: &mut ChunkBuilder,
        func: &Expr,
        recv: &Expr,
        attr: &str,
    ) -> Result<(), String> {
        self.compile_expr(b, recv)?;
        self.name_const(b, attr);
        let attr_span = match func {
            Expr::Spanned(_, sp) => *sp,
            _ => self.node_span,
        };
        let prev = std::mem::replace(&mut self.node_span, attr_span);
        let idx = b.emit(Op::CallBuiltin(ops::LOAD_METHOD, 2), self.cur_line);
        self.record_span(idx);
        self.node_span = prev;
        Ok(())
    }

    /// Lower a call with `*args`/`**kwargs` unpacking through the EX ops.
    fn compile_call_ex(
        &mut self,
        b: &mut ChunkBuilder,
        func: &Expr,
        args: &[Expr],
        keywords: &[Keyword],
    ) -> Result<(), String> {
        match func.unspanned() {
            Expr::Attribute(recv, attr) => {
                self.compile_load_method(b, func, recv, attr)?;
                self.compile_arg_spread(b, args)?;
                self.compile_kw_spread(b, keywords)?;
                let idx = b.emit(Op::CallBuiltin(ops::CALL_LOADED_EX, 5), self.cur_line);
                self.record_span(idx);
            }
            // Same as the plain call: a slotted callee is pushed as a value.
            Expr::Name(n) if self.slot_of(n).is_some() => {
                self.compile_expr(b, func)?;
                self.compile_arg_spread(b, args)?;
                self.compile_kw_spread(b, keywords)?;
                let idx = b.emit(Op::CallBuiltin(ops::CALL_VALUE_EX, 3), self.cur_line);
                self.record_span(idx);
            }
            Expr::Name(n) => {
                self.name_const(b, n);
                self.compile_arg_spread(b, args)?;
                self.compile_kw_spread(b, keywords)?;
                let idx = b.emit(Op::CallBuiltin(ops::CALL_EX, 3), self.cur_line);
                self.record_span(idx);
            }
            _ => {
                self.compile_expr(b, func)?;
                self.compile_arg_spread(b, args)?;
                self.compile_kw_spread(b, keywords)?;
                let idx = b.emit(Op::CallBuiltin(ops::CALL_VALUE_EX, 3), self.cur_line);
                self.record_span(idx);
            }
        }
        Ok(())
    }

    // ── comprehensions ───────────────────────────────────────────────────
    //
    // Python 3 runs a comprehension in its OWN function scope: the loop variable
    // never leaks to the enclosing scope, and enclosing variables are read via
    // the closure. So a comprehension lowers to a hidden nullary-ish function
    // whose single parameter `.0` is the outermost iterable (evaluated in the
    // enclosing scope, matching CPython), and whose body builds and returns the
    // container. This gives own-scope and no-leak for free.
    fn compile_comprehension(
        &mut self,
        b: &mut ChunkBuilder,
        kind: CompKind,
        elt: &Expr,
        val: Option<&Expr>,
        comps: &[Comprehension],
    ) -> Result<(), String> {
        let acc = ".result";
        // Accumulator init + append/add/insert element.
        let empty = match kind {
            CompKind::List => Expr::List(vec![]),
            CompKind::Set => Expr::Set(vec![]),
            CompKind::Dict => Expr::Dict(vec![]),
        };
        let add_stmt: Stmt = match kind {
            CompKind::List => StmtKind::Expr(Expr::Call {
                func: Box::new(Expr::Attribute(
                    Box::new(Expr::Name(acc.into())),
                    "append".into(),
                )),
                args: vec![elt.clone()],
                keywords: vec![],
            })
            .into(),
            CompKind::Set => StmtKind::Expr(Expr::Call {
                func: Box::new(Expr::Attribute(
                    Box::new(Expr::Name(acc.into())),
                    "add".into(),
                )),
                args: vec![elt.clone()],
                keywords: vec![],
            })
            .into(),
            CompKind::Dict => StmtKind::Assign {
                targets: vec![Expr::Subscript(
                    Box::new(Expr::Name(acc.into())),
                    Box::new(elt.clone()),
                )],
                value: val.unwrap().clone(),
            }
            .into(),
        };
        let mut inner = vec![add_stmt];
        inner = wrap_comp_clauses(inner, comps);
        let mut body = vec![StmtKind::Assign {
            targets: vec![Expr::Name(acc.into())],
            value: empty,
        }
        .into()];
        // A walrus (`:=`) inside a comprehension binds in the nearest enclosing
        // non-comprehension scope, not the hidden comp function (PEP 572). Inject
        // a `global`/`nonlocal` for each such target so the assignment leaks out.
        for decl in self.comp_walrus_decls(elt, val, comps) {
            body.insert(0, decl);
        }
        body.extend(inner);
        body.push(StmtKind::Return(Some(Expr::Name(acc.into()))).into());
        // An asynchronous comprehension (`[x async for x in ag()]` / an `await` in
        // any clause) runs the hidden function as a coroutine that the enclosing
        // (necessarily async) scope awaits.
        let run = if comps.iter().any(|c| c.is_async) {
            CompRun::Awaited
        } else {
            CompRun::Sync
        };
        self.emit_comp_call(b, "<comp>", body, &comps[0], run)
    }

    /// Build the `global`/`nonlocal` declarations for every walrus (`:=`) target
    /// appearing in a comprehension's element, value, and `if` clauses (but NOT
    /// its iterables, which run in the enclosing scope already). At module level
    /// (`fn_depth == 0`) the target is a `global`; inside a function it is a
    /// `nonlocal`, so the binding lands in the enclosing scope, not the hidden
    /// comprehension function.
    fn comp_walrus_decls(
        &self,
        elt: &Expr,
        val: Option<&Expr>,
        comps: &[Comprehension],
    ) -> Vec<Stmt> {
        let mut names: Vec<String> = Vec::new();
        collect_walrus_targets(elt, &mut names);
        if let Some(v) = val {
            collect_walrus_targets(v, &mut names);
        }
        for c in comps {
            for cond in &c.ifs {
                collect_walrus_targets(cond, &mut names);
            }
        }
        names.dedup();
        if names.is_empty() {
            return vec![];
        }
        let kind = if self.fn_depth == 0 {
            StmtKind::Global(names)
        } else {
            StmtKind::Nonlocal(names)
        };
        vec![kind.into()]
    }

    /// A generator expression `(elt for target in iter ...)` — lazy: a hidden
    /// generator function that yields each element.
    fn compile_genexp(
        &mut self,
        b: &mut ChunkBuilder,
        elt: &Expr,
        comps: &[Comprehension],
    ) -> Result<(), String> {
        let yield_stmt: Stmt = StmtKind::Expr(Expr::Yield(Some(Box::new(elt.clone())))).into();
        let body = wrap_comp_clauses(vec![yield_stmt], comps);
        // An `async for` or an `await` makes it an asynchronous generator
        // expression, legal in any scope: calling it builds an async
        // generator, which is not awaited.
        let run = if genexp_is_async(elt, comps) {
            CompRun::AsyncGen
        } else {
            CompRun::Sync
        };
        self.emit_comp_call(b, "<genexpr>", body, &comps[0], run)
    }

    /// Build the hidden comprehension/genexpr function `def name(.0): body` and
    /// emit code to call it with the outermost iterable — the shared tail of
    /// both comprehension and genexpr lowering.
    fn emit_comp_call(
        &mut self,
        b: &mut ChunkBuilder,
        name: &str,
        body: Vec<Stmt>,
        outer: &Comprehension,
        run: CompRun,
    ) -> Result<(), String> {
        let params = Params {
            names: vec![".0".into()],
            ..Params::default()
        };
        let is_async = !matches!(run, CompRun::Sync);
        let (outer_iter, outer_is_async) = (&*outer.iter, outer.is_async);
        // An asynchronous generator expression is an async scope of its own,
        // whatever encloses it; a comprehension inherits its scope's.
        let saved_aw = self.await_scope;
        if matches!(run, CompRun::AsyncGen) {
            self.await_scope = AwaitScope::Async;
        }
        let def_id =
            self.build_function_ex(name, &params, &body, is_async, ScopeKind::Comprehension);
        self.await_scope = saved_aw;
        let def_id = def_id?;
        self.emit_make_func(b, def_id, &params)?; // [func]
        self.compile_iterable(b, outer_iter)?; // [func, iterable]
        if !outer_is_async {
            // `GET_ITER` runs here, before the comprehension or generator starts.
            let get_iter = Op::CallBuiltin(ops::GETITER, 1);
            match name {
                "<genexpr>" => self.emit_here(b, get_iter),
                _ => self.emit_at(b, get_iter, outer_iter),
            };
        }
        b.emit(Op::CallBuiltin(ops::CALL_VALUE, 2), 0); // [result|coroutine]
        if matches!(run, CompRun::Awaited) {
            // The hidden coroutine is awaited in the enclosing async scope.
            b.emit(Op::CallBuiltin(ops::AWAIT, 1), 0);
        }
        Ok(())
    }

    // ── match / case (PEP 634 structural pattern matching) ────────────────
    fn compile_match(
        &mut self,
        b: &mut ChunkBuilder,
        subject: &Expr,
        cases: &[MatchCase],
    ) -> Result<(), String> {
        // Compile-time structural validation (PEP 634): reject before running,
        // matching CPython which raises SyntaxError for the whole module.
        //
        // `allow_irrefutable` is CPython's `pattern_context.allow_irrefutable`
        // (compile.c `compiler_match_inner`): a case may end in a pattern that
        // matches everything only if nothing can follow it — it is the last
        // case, or it carries a guard that can still send control onward.
        for (i, case) in cases.iter().enumerate() {
            let mut names = Vec::new();
            let allow_irrefutable = case.guard.is_some() || i == cases.len() - 1;
            validate_pattern(&case.pattern, &mut names, allow_irrefutable)?;
        }
        let subj = format!(".match{}", self.tmp);
        self.tmp += 1;
        self.compile_expr(b, subject)?;
        self.store_name(b, &subj);
        let mut end_jumps = Vec::new();
        for case in cases {
            let mut fails = Vec::new();
            // Load the subject fresh for this case's pattern test.
            self.load_local(b, &subj);
            self.compile_pattern(b, &case.pattern, &mut fails)?;
            if let Some(g) = &case.guard {
                self.compile_condition(b, g)?;
                let jf = b.emit(Op::JumpIfFalse(0), 0);
                fails.push(jf);
            }
            self.compile_stmts(b, &case.body)?;
            end_jumps.push(b.emit(Op::Jump(0), 0));
            let next = b.current_pos();
            for f in fails {
                b.patch_jump(f, next);
            }
        }
        let end = b.current_pos();
        for j in end_jumps {
            b.patch_jump(j, end);
        }
        Ok(())
    }

    fn load_local(&self, b: &mut ChunkBuilder, name: &str) {
        self.name_const(b, name);
        b.emit(Op::CallBuiltin(ops::GETLOCAL, 1), 0);
    }

    /// Compile one pattern. The value to match is on TOP of the stack and is
    /// consumed whether the pattern matches (fall through) or fails (a jump is
    /// pushed onto `fails`). This invariant keeps the operand stack balanced at
    /// every fail label.
    fn compile_pattern(
        &mut self,
        b: &mut ChunkBuilder,
        pat: &Pattern,
        fails: &mut Vec<usize>,
    ) -> Result<(), String> {
        crate::stack::enter_compile()?;
        match &pat.kind {
            PatternKind::Wildcard => {
                b.emit(Op::Pop, 0);
            }
            PatternKind::Capture(name) => {
                self.compile_assign(b, &Expr::Name(name.clone()))?;
            }
            PatternKind::Value(e) => {
                self.compile_expr(b, e)?; // [v, e]
                                          // Singleton patterns (None/True/False) match by identity (`is`),
                                          // every other literal/value pattern by equality (`==`) — PEP 634.
                if matches!(e, Expr::None | Expr::True | Expr::False) {
                    b.emit(Op::CallBuiltin(ops::IS, 2), 0); // [bool]
                } else {
                    b.emit(Op::NumEq, 0); // [bool]
                }
                let jf = b.emit(Op::JumpIfFalse(0), 0);
                fails.push(jf);
            }
            PatternKind::As(inner, name) => {
                // Bind name to the whole value, then re-match inner against it.
                self.compile_assign(b, &Expr::Name(name.clone()))?;
                self.load_local(b, name);
                self.compile_pattern(b, inner, fails)?;
            }
            PatternKind::Or(alts) => {
                let orv = format!(".or{}", self.tmp);
                self.tmp += 1;
                self.store_name(b, &orv);
                let mut succ = Vec::new();
                for alt in alts {
                    self.load_local(b, &orv);
                    let mut altfails = Vec::new();
                    self.compile_pattern(b, alt, &mut altfails)?;
                    succ.push(b.emit(Op::Jump(0), 0));
                    let here = b.current_pos();
                    for f in altfails {
                        b.patch_jump(f, here);
                    }
                }
                fails.push(b.emit(Op::Jump(0), 0));
                let after = b.current_pos();
                for j in succ {
                    b.patch_jump(j, after);
                }
            }
            PatternKind::Star(_) => {
                // A bare star is only meaningful inside a sequence pattern, which
                // handles it directly; reaching here means a stray value.
                b.emit(Op::Pop, 0);
            }
            PatternKind::Sequence { elems, star } => {
                self.compile_seq_pattern(b, elems, *star, fails)?;
            }
            PatternKind::Mapping { keys, rest } => {
                self.compile_map_pattern(b, keys, rest, fails)?;
            }
            PatternKind::Class { cls, pos, kw } => {
                self.compile_class_pattern(b, cls, pos, kw, fails)?;
            }
        }
        Ok(())
    }

    fn compile_seq_pattern(
        &mut self,
        b: &mut ChunkBuilder,
        elems: &[Pattern],
        star: Option<usize>,
        fails: &mut Vec<usize>,
    ) -> Result<(), String> {
        // [subject] on top.
        b.emit(Op::LoadInt(elems.len() as i64), 0);
        b.emit(Op::LoadInt(star.map(|i| i as i64).unwrap_or(-1)), 0);
        b.emit(Op::CallBuiltin(ops::MATCH_SEQ, 3), 0); // [list, bool] | [bool(false)]
        let jf = b.emit(Op::JumpIfFalse(0), 0);
        fails.push(jf);
        let seqv = format!(".seq{}", self.tmp);
        self.tmp += 1;
        self.store_name(b, &seqv); // consume the destructured list
        for (k, sub) in elems.iter().enumerate() {
            self.load_local(b, &seqv);
            b.emit(Op::LoadInt(k as i64), 0);
            b.emit(Op::CallBuiltin(ops::GETITEM, 2), 0); // [element]
            match &sub.kind {
                PatternKind::Star(Some(name)) => {
                    self.compile_assign(b, &Expr::Name(name.clone()))?;
                }
                PatternKind::Star(None) => {
                    b.emit(Op::Pop, 0);
                }
                _ => self.compile_pattern(b, sub, fails)?,
            }
        }
        Ok(())
    }

    fn compile_map_pattern(
        &mut self,
        b: &mut ChunkBuilder,
        keys: &[(Expr, Pattern)],
        rest: &Option<String>,
        fails: &mut Vec<usize>,
    ) -> Result<(), String> {
        // [subject] on top.
        let mapv = format!(".map{}", self.tmp);
        self.tmp += 1;
        self.store_name(b, &mapv);
        self.load_local(b, &mapv);
        b.emit(Op::CallBuiltin(ops::MATCH_MAP_CHECK, 1), 0); // [bool]
        let jf = b.emit(Op::JumpIfFalse(0), 0);
        fails.push(jf);
        for (keyexpr, sub) in keys {
            self.load_local(b, &mapv);
            self.compile_expr(b, keyexpr)?; // [subject, key]
            b.emit(Op::CallBuiltin(ops::MATCH_KEY, 2), 0); // [value, bool] | [bool(false)]
            let jf = b.emit(Op::JumpIfFalse(0), 0);
            fails.push(jf);
            self.compile_pattern(b, sub, fails)?;
        }
        if let Some(rname) = rest {
            self.load_local(b, &mapv);
            self.build_chunked(
                b,
                ops::MKLIST,
                ops::EXTEND_LIST,
                keys.len(),
                1,
                |c, b, i| c.compile_expr(b, &keys[i].0),
            )?;
            b.emit(Op::CallBuiltin(ops::MATCH_MAP_REST, 2), 0); // [rest_dict]
            self.compile_assign(b, &Expr::Name(rname.clone()))?;
        }
        Ok(())
    }

    fn compile_class_pattern(
        &mut self,
        b: &mut ChunkBuilder,
        cls: &Expr,
        pos: &[Pattern],
        kw: &[(String, Pattern)],
        fails: &mut Vec<usize>,
    ) -> Result<(), String> {
        // [subject] on top.
        self.compile_expr(b, cls)?; // [subject, class]
        b.emit(Op::LoadInt(pos.len() as i64), 0);
        if 3 + kw.len() <= 255 {
            for (name, _) in kw {
                self.strlit(b, name);
            }
            b.emit(Op::CallBuiltin(ops::MATCH_CLASS, (3 + kw.len()) as u8), 0); // [list, bool] | [bool]
        } else {
            // Too many keyword names for the u8 `argc`: they travel as one
            // list (CPython's MATCH_CLASS always takes them as a tuple).
            self.build_chunked(b, ops::MKLIST, ops::EXTEND_LIST, kw.len(), 1, |c, b, i| {
                c.strlit(b, &kw[i].0);
                Ok(())
            })?;
            b.emit(Op::CallBuiltin(ops::MATCH_CLASS, 4), 0);
        }
        let jf = b.emit(Op::JumpIfFalse(0), 0);
        fails.push(jf);
        let clsv = format!(".cls{}", self.tmp);
        self.tmp += 1;
        self.store_name(b, &clsv);
        let subs: Vec<&Pattern> = pos.iter().chain(kw.iter().map(|(_, p)| p)).collect();
        for (k, sub) in subs.iter().enumerate() {
            self.load_local(b, &clsv);
            b.emit(Op::LoadInt(k as i64), 0);
            b.emit(Op::CallBuiltin(ops::GETITEM, 2), 0); // [element]
            self.compile_pattern(b, sub, fails)?;
        }
        Ok(())
    }
}

/// PEP 634 compile-time pattern checks (CPython raises these as `SyntaxError`
/// for the whole module, before any case runs). `bound` accumulates the capture
/// names bound so far in the current case pattern. Rejects: a name bound twice,
/// a duplicate mapping key, a repeated class-keyword attribute, OR alternatives
/// that bind different name sets, and an irrefutable pattern in a position that
/// makes what follows it unreachable.
///
/// `allow_irrefutable` is CPython's `pattern_context.allow_irrefutable`. It is
/// false wherever a further pattern could still be tried, so a bare `_` or a
/// bare capture there is rejected rather than silently shadowing the rest:
///
///   * an OR alternative that is not the last one (`case 1 | _ | 2`),
///   * a case that is neither last nor guarded (`case _:` above `case 1:`),
///   * inherited THROUGH `p as n` — `case _ as z` is as irrefutable as `_`.
///
/// A sub-pattern of a sequence/mapping/class pattern resets it to true
/// (CPython's `compiler_pattern_subpattern`): the surrounding pattern is what
/// can fail, so `case [x]` binds `x` without shadowing anything.
///
/// Each error is raised at the node CPython's `codegen_pattern_*` passes to
/// `_PyCompile_Error` (see [`pattern_error`]): the irrefutable capture or
/// wildcard itself, the node that binds a name a second time (the whole
/// mapping pattern for its `**rest`), the whole mapping pattern for a
/// duplicate key, the sub-pattern of a repeated class keyword, and the whole
/// or-pattern for alternatives that bind different names.
fn validate_pattern(
    pat: &Pattern,
    bound: &mut Vec<String>,
    allow_irrefutable: bool,
) -> Result<(), String> {
    crate::stack::enter_compile()?;
    match &pat.kind {
        PatternKind::Value(_) | PatternKind::Star(None) => Ok(()),
        PatternKind::Wildcard => {
            if !allow_irrefutable {
                return Err(pattern_error(
                    "wildcard makes remaining patterns unreachable",
                    pat.loc,
                ));
            }
            Ok(())
        }
        PatternKind::Capture(name) => {
            if !allow_irrefutable {
                return Err(pattern_error(
                    &format!("name capture '{name}' makes remaining patterns unreachable"),
                    pat.loc,
                ));
            }
            bind_pattern_name(name, pat.loc, bound)
        }
        PatternKind::Star(Some(name)) => bind_pattern_name(name, pat.loc, bound),
        PatternKind::As(inner, name) => {
            validate_pattern(inner, bound, allow_irrefutable)?;
            bind_pattern_name(name, pat.loc, bound)
        }
        PatternKind::Sequence { elems, .. } => {
            for e in elems {
                validate_pattern(e, bound, true)?;
            }
            Ok(())
        }
        PatternKind::Mapping { keys, rest } => {
            for i in 0..keys.len() {
                for j in 0..i {
                    if keys[i].0 == keys[j].0 {
                        return Err(pattern_error(
                            &format!(
                                "mapping pattern checks duplicate key ({})",
                                pattern_key_repr(&keys[i].0)
                            ),
                            pat.loc,
                        ));
                    }
                }
            }
            for (_, p) in keys {
                validate_pattern(p, bound, true)?;
            }
            if let Some(r) = rest {
                bind_pattern_name(r, pat.loc, bound)?;
            }
            Ok(())
        }
        PatternKind::Class { pos, kw, .. } => {
            for i in 0..kw.len() {
                for j in 0..i {
                    if kw[i].0 == kw[j].0 {
                        return Err(pattern_error(
                            &format!("attribute name repeated in class pattern: {}", kw[i].0),
                            kw[i].1.loc,
                        ));
                    }
                }
            }
            for p in pos {
                validate_pattern(p, bound, true)?;
            }
            for (_, p) in kw {
                validate_pattern(p, bound, true)?;
            }
            Ok(())
        }
        PatternKind::Or(alts) => {
            // Each alternative must bind an identical set of names. Only the
            // LAST alternative may be irrefutable, and only if the or-pattern
            // itself sits in a position that allows one — CPython validates each
            // alternative as it goes, so an irrefutable early alternative is
            // reported before any name-set mismatch further along.
            let last = alts.len().saturating_sub(1);
            let base = bound.len();
            let mut expected: Option<Vec<String>> = None;
            for (i, alt) in alts.iter().enumerate() {
                let mut alt_bound = bound.clone();
                validate_pattern(alt, &mut alt_bound, allow_irrefutable && i == last)?;
                let mut added: Vec<String> = alt_bound[base..].to_vec();
                added.sort();
                match &expected {
                    None => expected = Some(added),
                    Some(exp) if *exp != added => {
                        return Err(pattern_error(
                            "alternative patterns bind different names",
                            pat.loc,
                        ))
                    }
                    _ => {}
                }
            }
            if let Some(exp) = expected {
                bound.extend(exp);
            }
            Ok(())
        }
    }
}

fn bind_pattern_name(name: &str, loc: Loc, bound: &mut Vec<String>) -> Result<(), String> {
    if bound.iter().any(|n| n == name) {
        return Err(pattern_error(
            &format!("multiple assignments to name '{name}' in pattern"),
            loc,
        ));
    }
    bound.push(name.to_string());
    Ok(())
}

/// A compiler `SyntaxError` at `loc`, as `_PyCompile_Error` raises it: `offset`
/// and `end_offset` are the node's UTF-8 byte columns plus one, and no source
/// text is attached (`text` is read back from the file only when one exists).
fn pattern_error(msg: &str, loc: Loc) -> String {
    format!(
        "{}{}nosrc=1",
        crate::parser::at_pos(
            &format!("SyntaxError: {msg}"),
            loc.lineno,
            loc.col_offset as i64 + 1,
            loc.end_lineno,
            loc.end_col_offset as i64 + 1,
        ),
        crate::parser::SYNTAX_FIELD
    )
}

/// CPython-style repr of a mapping-pattern key for the duplicate-key error.
fn pattern_key_repr(e: &Expr) -> String {
    let e = e.unspanned();
    match e {
        Expr::Str(s) => format!("'{s}'"),
        Expr::Int(n) => n.to_string(),
        Expr::BigInt(s) => s.clone(),
        Expr::Float(f) => f.to_string(),
        Expr::None => "None".into(),
        Expr::True => "True".into(),
        Expr::False => "False".into(),
        _ => "...".into(),
    }
}

/// Wrap `inner` statements in the comprehension's `for`/`if` clauses. The first
/// clause's iterable is replaced by the injected parameter `.0` (the outermost
/// iterable is evaluated in the enclosing scope and passed in).
fn wrap_comp_clauses(mut inner: Vec<Stmt>, comps: &[Comprehension]) -> Vec<Stmt> {
    for (i, comp) in comps.iter().enumerate().rev() {
        // Innermost-out: apply guards, then the `for`.
        for cond in comp.ifs.iter().rev() {
            inner = vec![StmtKind::If {
                test: cond.clone(),
                body: inner,
                orelse: vec![],
            }
            .into()];
        }
        let iter = if i == 0 {
            Expr::Name(".0".into())
        } else {
            (*comp.iter).clone()
        };
        inner = vec![StmtKind::For {
            target: (*comp.target).clone(),
            iter,
            body: inner,
            orelse: vec![],
            is_async: comp.is_async,
        }
        .into()];
    }
    inner
}

/// The parameter names a `def`/`lambda` binds (positional, `*args`, keyword-only,
/// `**kwargs`), skipping the bare-`*` keyword-only marker (`Some("")`).
/// The CPython type name of an immutable *constant* literal (`int`/`float`/
/// `complex`/`str`/`bytes`, or a `tuple` of such), used for the `SyntaxWarning`
/// on `x is <literal>`. `None` for names, containers CPython doesn't fold
/// (`list`/`dict`/`set`), and the singletons (`None`/`True`/`False`).
fn const_literal_type(e: &Expr) -> Option<&'static str> {
    if crate::stack::compile_overflowed() {
        return None;
    }
    let e = e.unspanned();
    match e {
        Expr::Int(_) | Expr::BigInt(_) => Some("int"),
        Expr::Float(_) => Some("float"),
        Expr::Complex(_) => Some("complex"),
        Expr::Str(_) => Some("str"),
        Expr::Bytes(_) => Some("bytes"),
        Expr::Tuple(items) if items.iter().all(|x| const_literal_type(x).is_some()) => {
            Some("tuple")
        }
        _ => None,
    }
}

/// The type name of a literal *sequence* container (`list`/`tuple`/`str`/
/// `bytes`) whose subscription CPython can type-check at compile time; `None`
/// otherwise (a `dict` allows float keys, a `name`/call has unknown type).
fn literal_container_type(e: &Expr) -> Option<&'static str> {
    let e = e.unspanned();
    match e {
        Expr::List(_) => Some("list"),
        Expr::Tuple(_) => Some("tuple"),
        Expr::Str(_) => Some("str"),
        Expr::Bytes(_) => Some("bytes"),
        _ => None,
    }
}

/// The type name of an expression whose value CPython knows at COMPILE time —
/// a literal, or a display written out in the source — else `None`.
///
/// Both "perhaps you missed a comma?" `SyntaxWarning`s are keyed on this, and
/// that is the whole reason they can exist: CPython can only say `None()` is a
/// mistake because the operand's type is spelled out where the call is written.
/// A name, a call, or an f-string carrying interpolations has no compile-time
/// type and never warns, however obviously wrong it looks.
///
/// The names are the ones `type(x).__name__` gives, which is what the warning
/// text prints — note `NoneType` and `ellipsis`, neither of which is spelled
/// the way its literal is.
fn compile_time_type(e: &Expr) -> Option<&'static str> {
    let e = e.unspanned();
    match e {
        Expr::None => Some("NoneType"),
        Expr::True | Expr::False => Some("bool"),
        Expr::Ellipsis => Some("ellipsis"),
        Expr::Int(_) | Expr::BigInt(_) => Some("int"),
        Expr::Float(_) => Some("float"),
        Expr::Complex(_) => Some("complex"),
        Expr::Str(_) => Some("str"),
        Expr::Bytes(_) => Some("bytes"),
        // An f-string with no interpolations is a plain `str` constant to
        // CPython's folder, and warns like one; with interpolations it is built
        // at run time and its type is not known here.
        Expr::FString(parts) => parts
            .iter()
            .all(|p| matches!(p, FStrPart::Lit(_)))
            .then_some("str"),
        Expr::List(_) => Some("list"),
        Expr::Tuple(_) => Some("tuple"),
        Expr::Set(_) => Some("set"),
        Expr::Dict(_) => Some("dict"),
        _ => None,
    }
}

/// The type name of a compile-time index that cannot subscript a SEQUENCE, else
/// `None`.
///
/// `int` and `bool` are the two that can — `[1, 2][True]` is `2`, not a mistake
/// — and a slice is not an index at all, so `[1, 2][2:3]` must stay silent.
fn bad_index_type(e: &Expr) -> Option<&'static str> {
    if matches!(e.unspanned(), Expr::Slice { .. }) {
        return None;
    }
    compile_time_type(e).filter(|t| *t != "int" && *t != "bool")
}

/// A top-level statement of a class body that is a simple (bare-name)
/// annotation, so the body needs an `__annotations__` dict.
/// Whether a class body annotates any bare name, at ANY depth within the body's
/// own scope.
///
/// The seeding of `__annotations__` is driven by this, so a miss is a NameError
/// at class-definition time, not a subtle wrong answer. Only top-level statements
/// used to be scanned, which meant a perfectly ordinary
///
/// ```python
/// class C:
///     if sys.version_info >= (3, 12):
///         x: int
/// ```
///
/// blew up — and that shape is all over the stdlib (`annotationlib`, `_colorize`,
/// `dataclasses`), so `traceback`, `logging`, `unittest` and `inspect` were all
/// unreachable because of it.
///
/// Recursion stops at a nested `def`/`class`: those open their own scope and
/// their annotations belong to it, not to this class.
fn is_ann_assign(s: &Stmt) -> bool {
    if crate::stack::compile_overflowed() {
        return false;
    }
    match &s.kind {
        StmtKind::AnnAssign { target, .. } => matches!(target.unspanned(), Expr::Name(_)),
        StmtKind::If { body, orelse, .. } => {
            body.iter().any(is_ann_assign) || orelse.iter().any(is_ann_assign)
        }
        StmtKind::For { body, orelse, .. } | StmtKind::While { body, orelse, .. } => {
            body.iter().any(is_ann_assign) || orelse.iter().any(is_ann_assign)
        }
        StmtKind::With { body, .. } => body.iter().any(is_ann_assign),
        StmtKind::Match { cases, .. } => cases.iter().any(|c| c.body.iter().any(is_ann_assign)),
        StmtKind::Try {
            body,
            handlers,
            orelse,
            finalbody,
        } => {
            body.iter().any(is_ann_assign)
                || orelse.iter().any(is_ann_assign)
                || finalbody.iter().any(is_ann_assign)
                || handlers.iter().any(|h| h.body.iter().any(is_ann_assign))
        }
        _ => false,
    }
}

fn param_names(params: &Params) -> Vec<String> {
    let mut v = params.names.clone();
    if let Some(s) = &params.star {
        if !s.is_empty() {
            v.push(s.clone());
        }
    }
    v.extend(params.kwonly.iter().cloned());
    if let Some(k) = &params.kwargs {
        v.push(k.clone());
    }
    v
}

/// The local-name set of a function/comprehension scope: every name *bound* in
/// the body (assignments, `for`/`with`/`except`/`match` targets, nested
/// `def`/`class` names, imports, and walrus `:=` targets that leak out of a
/// comprehension per PEP 572) MINUS the names the scope declares `global`/
/// `nonlocal`. Reading one before it is bound is an `UnboundLocalError`. The walk
/// stays at this scope level — it does not descend into a nested `def`/`class`/
/// lambda body, each of which owns its own locals. Sorted for a stable bytecode
/// cache key.
/// Whether this function body can hold ANY of its locals in frame slots.
///
/// A slot is a `Vec<Value>` index in the VM running this chunk, so a name may
/// only be slotted when every access to it happens in THAT chunk, in THIS
/// activation. These constructs break one or the other and disqualify the whole
/// function:
///
/// * a nested `def`/`lambda`/class body, or a comprehension (which lowers to a
///   hidden function) — a closure resolves names through the environment chain,
///   which cannot see a slot;
/// * `try`/`with`, and a loop whose `break`/`continue` needs the signal form —
///   all of these compile their body to a SEPARATE chunk that runs on its own VM,
///   with its own slots;
/// * `global`/`nonlocal`, `del name`, `import *`, and `locals()`/`vars()`/
///   `eval()`/`exec()` — each reaches a local by name at runtime;
/// * a generator or `async def`, whose body is parked on a coroutine stack.
///
/// Anything not disqualified keeps exactly the behavior it had; this only ever
/// removes a hash lookup.
/// Whether this function body can hold any of its locals in frame slots.
///
/// A slot is a `Vec<Value>` index in the VM running this chunk, so a name may
/// only be slotted when every access to it happens in THAT chunk, in THIS
/// activation. Three families of construct break one or the other:
///
/// * a nested `def`/`lambda`/class body or a comprehension (which lowers to a
///   hidden function) — a closure resolves names through the environment chain,
///   which cannot see a slot;
/// * `try`/`with`, and a loop whose `break`/`continue` needs the signal form —
///   each compiles its body to a SEPARATE chunk that runs on its own VM with its
///   own slots;
/// * `global`/`nonlocal`, `del`, and any mention of `locals`/`vars`/`eval`/
///   `exec`/`dir` — each reaches a local by name at runtime.
///
/// Generators and `async def` are excluded by the caller (their bodies park on a
/// coroutine stack). A disqualified function compiles exactly as it did before,
/// so this analysis can only ever remove work.
fn fn_slots_allowed(body: &[Stmt]) -> bool {
    if body_has_yield(body) {
        return false;
    }
    let mut refs: HashSet<String> = HashSet::new();
    for s in body {
        collect_names_stmt(s, &mut refs);
    }
    if refs
        .iter()
        .any(|n| matches!(n.as_str(), "locals" | "vars" | "eval" | "exec" | "dir"))
    {
        return false;
    }
    body.iter().all(stmt_slot_safe)
}

fn stmt_slot_safe(s: &Stmt) -> bool {
    if crate::stack::compile_overflowed() {
        return false;
    }
    let exprs_ok = |es: &[&Expr]| es.iter().all(|e| expr_slot_safe(e));
    match &s.kind {
        StmtKind::FuncDef { .. }
        | StmtKind::ClassDef { .. }
        | StmtKind::Try { .. }
        | StmtKind::With { .. }
        | StmtKind::Global(_)
        | StmtKind::Nonlocal(_)
        | StmtKind::Delete(_) => false,
        // The signal form of a loop compiles its body to a sub-chunk.
        StmtKind::For {
            target,
            iter,
            body,
            orelse,
            is_async,
        } => {
            !*is_async
                && !loop_needs_signal(body)
                && exprs_ok(&[target, iter])
                && body.iter().all(stmt_slot_safe)
                && orelse.iter().all(stmt_slot_safe)
        }
        StmtKind::While { test, body, orelse } => {
            !loop_needs_signal(body)
                && expr_slot_safe(test)
                && body.iter().all(stmt_slot_safe)
                && orelse.iter().all(stmt_slot_safe)
        }
        StmtKind::If { test, body, orelse } => {
            expr_slot_safe(test)
                && body.iter().all(stmt_slot_safe)
                && orelse.iter().all(stmt_slot_safe)
        }
        StmtKind::Expr(e) | StmtKind::Return(Some(e)) => expr_slot_safe(e),
        StmtKind::Assign { targets, value } => {
            targets.iter().all(expr_slot_safe) && expr_slot_safe(value)
        }
        StmtKind::AugAssign { target, value, .. } => {
            expr_slot_safe(target) && expr_slot_safe(value)
        }
        StmtKind::AnnAssign { target, value, .. } => {
            expr_slot_safe(target) && value.as_ref().map_or(true, expr_slot_safe)
        }
        StmtKind::Assert { test, msg } => {
            expr_slot_safe(test) && msg.as_ref().map_or(true, expr_slot_safe)
        }
        StmtKind::Raise { exc, cause } => {
            exc.as_ref().map_or(true, expr_slot_safe) && cause.as_ref().map_or(true, expr_slot_safe)
        }
        StmtKind::Return(None) | StmtKind::Pass | StmtKind::Break | StmtKind::Continue => true,
        // Anything not enumerated (imports, `match`, …) keeps the old path.
        _ => false,
    }
}

/// Whether an expression opens a nested scope (a lambda or a comprehension) or
/// suspends the frame.
fn expr_slot_safe(e: &Expr) -> bool {
    if crate::stack::compile_overflowed() {
        return false;
    }
    let all = |es: &[Expr]| es.iter().all(expr_slot_safe);
    match e.unspanned() {
        Expr::Lambda { .. }
        | Expr::ListComp(..)
        | Expr::SetComp(..)
        | Expr::DictComp(..)
        | Expr::GenExp(..)
        | Expr::Yield(_)
        | Expr::YieldFrom(_)
        | Expr::Await(_) => false,
        Expr::List(xs) | Expr::Tuple(xs) | Expr::Set(xs) | Expr::BoolOp(_, xs) => all(xs),
        Expr::Dict(pairs) => pairs
            .iter()
            .all(|(k, v)| k.as_ref().map_or(true, expr_slot_safe) && expr_slot_safe(v)),
        Expr::Starred(x) | Expr::UnaryOp(_, x) | Expr::Attribute(x, _) => expr_slot_safe(x),
        Expr::BinOp(_, a, b) | Expr::Subscript(a, b) | Expr::NamedExpr(a, b) => {
            expr_slot_safe(a) && expr_slot_safe(b)
        }
        Expr::Compare(a, rest) => expr_slot_safe(a) && rest.iter().all(|(_, x)| expr_slot_safe(x)),
        Expr::IfExp { test, body, orelse } => {
            expr_slot_safe(test) && expr_slot_safe(body) && expr_slot_safe(orelse)
        }
        Expr::Call {
            func,
            args,
            keywords,
        } => expr_slot_safe(func) && all(args) && keywords.iter().all(|k| expr_slot_safe(&k.value)),
        Expr::Slice { lo, hi, step } => {
            lo.as_ref().map_or(true, |x| expr_slot_safe(x))
                && hi.as_ref().map_or(true, |x| expr_slot_safe(x))
                && step.as_ref().map_or(true, |x| expr_slot_safe(x))
        }
        Expr::FString(parts) | Expr::TString(parts) => parts.iter().all(|p| match p {
            FStrPart::Lit(_) => true,
            FStrPart::Expr { expr, spec, .. } => {
                expr_slot_safe(expr)
                    && spec.iter().all(|s| match s {
                        FStrPart::Lit(_) => true,
                        FStrPart::Expr { expr, .. } => expr_slot_safe(expr),
                    })
            }
        }),
        _ => true,
    }
}

/// The locals whose every read is dominated by an assignment, so a bare
/// `GetSlot` needs no `CHECK_BOUND`.
///
/// Deliberately narrow: getting this wrong turns an `UnboundLocalError` into a
/// silent `None`. A name qualifies only when a TOP-LEVEL `x = ...` — not one
/// nested in an `if` or a loop, which may never run — precedes every mention of
/// it in source order.
fn provably_bound_locals(body: &[Stmt]) -> HashSet<String> {
    let mut bound: HashSet<String> = HashSet::new();
    let mut seen: HashSet<String> = HashSet::new();
    for s in body {
        if let StmtKind::Assign { targets, value } = &s.kind {
            let mut vrefs = HashSet::new();
            collect_names_expr(value, &mut vrefs);
            for n in vrefs {
                seen.insert(n);
            }
            for t in targets {
                if let Expr::Name(n) = t.unspanned() {
                    if !seen.contains(n) {
                        bound.insert(n.clone());
                    }
                }
            }
        }
        let mut refs = HashSet::new();
        collect_names_stmt(s, &mut refs);
        for n in refs {
            seen.insert(n);
        }
    }
    bound
}

fn scope_locals(body: &[Stmt]) -> Vec<String> {
    let mut bound = HashSet::new();
    let mut gdecl = HashSet::new();
    let mut ndecl = HashSet::new();
    for s in body {
        collect_bound_stmt(s, &mut bound);
        collect_scope_decls_stmt(s, &mut gdecl, &mut ndecl);
    }
    let mut out: Vec<String> = bound
        .into_iter()
        .filter(|n| !gdecl.contains(n) && !ndecl.contains(n))
        .collect();
    out.sort();
    out
}

/// The names a function closes over: referenced anywhere in its body (including
/// nested functions) AND bound in an enclosing function scope, minus its own
/// params/locals and any it declares `global`. This is `co_freevars` /
/// `func.__closure__`. The `∩ enclosing` filter means the collector need not
/// track nested-scope bindings — a nested local is never in an enclosing scope.
fn scope_freevars(params: &Params, body: &[Stmt], enclosing: &[HashSet<String>]) -> Vec<String> {
    let mut bound_here: HashSet<String> = scope_locals(body).into_iter().collect();
    for p in param_names(params) {
        bound_here.insert(p);
    }
    let mut gdecl = HashSet::new();
    let mut ndecl = HashSet::new();
    for s in body {
        collect_scope_decls_stmt(s, &mut gdecl, &mut ndecl);
    }
    let enclosing_all: HashSet<String> = enclosing.iter().flatten().cloned().collect();
    let mut refs: HashSet<String> = HashSet::new();
    for s in body {
        collect_names_stmt(s, &mut refs);
    }
    // A `nonlocal` declaration makes a name free even if the body never uses it.
    for n in &ndecl {
        refs.insert(n.clone());
    }
    let mut fv: Vec<String> = refs
        .into_iter()
        .filter(|n| enclosing_all.contains(n) && !bound_here.contains(n) && !gdecl.contains(n))
        .collect();
    fv.sort();
    fv
}

/// The names a type-parameter list's bounds and defaults read.
fn collect_names_type_params(params: &[TypeParam], out: &mut HashSet<String>) {
    for e in params.iter().flat_map(TypeParam::exprs) {
        collect_names_expr(e, out);
    }
}

/// Collect every `Name` referenced in `e`, descending into all sub-expressions
/// and nested scopes. Over-collection (nested-scope locals) is harmless: callers
/// filter by an enclosing-scope set those names can't be in.
fn collect_names_expr(e: &Expr, out: &mut HashSet<String>) {
    if crate::stack::compile_overflowed() {
        return;
    }
    match e.unspanned() {
        Expr::Name(n) => {
            out.insert(n.clone());
        }
        Expr::List(xs) | Expr::Tuple(xs) | Expr::Set(xs) | Expr::BoolOp(_, xs) => {
            for x in xs {
                collect_names_expr(x, out);
            }
        }
        Expr::Dict(pairs) => {
            for (k, v) in pairs {
                if let Some(k) = k {
                    collect_names_expr(k, out);
                }
                collect_names_expr(v, out);
            }
        }
        Expr::Starred(x)
        | Expr::UnaryOp(_, x)
        | Expr::YieldFrom(x)
        | Expr::Await(x)
        | Expr::Attribute(x, _) => collect_names_expr(x, out),
        Expr::Yield(Some(x)) => collect_names_expr(x, out),
        Expr::Yield(None) => {}
        Expr::BinOp(_, a, b) | Expr::Subscript(a, b) | Expr::NamedExpr(a, b) => {
            collect_names_expr(a, out);
            collect_names_expr(b, out);
        }
        Expr::Compare(a, rest) => {
            collect_names_expr(a, out);
            for (_, x) in rest {
                collect_names_expr(x, out);
            }
        }
        Expr::IfExp { test, body, orelse } => {
            collect_names_expr(test, out);
            collect_names_expr(body, out);
            collect_names_expr(orelse, out);
        }
        Expr::Call {
            func,
            args,
            keywords,
        } => {
            collect_names_expr(func, out);
            for a in args {
                collect_names_expr(a, out);
            }
            for kw in keywords {
                collect_names_expr(&kw.value, out);
            }
        }
        Expr::Slice { lo, hi, step } => {
            for o in [lo, hi, step].into_iter().flatten() {
                collect_names_expr(o, out);
            }
        }
        Expr::Lambda { params, body } => {
            for d in &params.defaults {
                collect_names_expr(d, out);
            }
            for d in params.kwonly_defaults.iter().flatten() {
                collect_names_expr(d, out);
            }
            collect_names_expr(body, out);
        }
        Expr::ListComp(elt, comps) | Expr::SetComp(elt, comps) | Expr::GenExp(elt, comps) => {
            collect_names_expr(elt, out);
            collect_names_comps(comps, out);
        }
        Expr::DictComp(k, v, comps) => {
            collect_names_expr(k, out);
            collect_names_expr(v, out);
            collect_names_comps(comps, out);
        }
        Expr::FString(parts) | Expr::TString(parts) => collect_names_fstr(parts, out),
        _ => {} // literals carry no names
    }
}

fn collect_names_comps(comps: &[Comprehension], out: &mut HashSet<String>) {
    for c in comps {
        collect_names_expr(&c.target, out);
        collect_names_expr(&c.iter, out);
        for cond in &c.ifs {
            collect_names_expr(cond, out);
        }
    }
}

fn collect_names_fstr(parts: &[FStrPart], out: &mut HashSet<String>) {
    for p in parts {
        if let FStrPart::Expr { expr, spec, .. } = p {
            collect_names_expr(expr, out);
            collect_names_fstr(spec, out);
        }
    }
}

// ── PEP 654: `except*` restrictions ──────────────────────────────────────────

/// The compile-time rule a `try` with `except*` clauses must satisfy: no
/// `break`/`continue`/`return` may jump out of an `except*` body (the group
/// has to be reconstructed after every handler has run). Raised by CPython's
/// compiler at the statement. The parser has already refused a clause with no
/// type and a `try` mixing `except` with `except*`.
fn check_except_star(handlers: &[ExceptHandler]) -> Result<(), String> {
    for h in handlers.iter().filter(|h| h.star) {
        if let Some(stmt) = escape_in(&h.body) {
            return Err(compiler_error(
                "'break', 'continue' and 'return' cannot appear in an except* block",
                stmt.span,
            ));
        }
    }
    Ok(())
}

/// A `SyntaxError` CPython's compiler raises (`_PyCompile_Error`): `args`
/// carry a position tuple with no text. `pos` is the statement's character
/// extent; the compile entry turns it into byte columns
/// (`parser::with_byte_columns`). The bare message when there is none.
fn compiler_error(msg: &str, pos: Option<(u32, u32, u32, u32)>) -> String {
    let msg = format!("SyntaxError: {msg}");
    let Some((l, c, el, ec)) = pos else {
        return msg;
    };
    format!(
        "{}{}nosrc=1{}",
        crate::parser::at_pos(&msg, l, c as i64, el, ec as i64),
        crate::parser::SYNTAX_FIELD,
        crate::parser::CHAR_COLUMNS
    )
}

/// `codegen_validate_keywords`: a keyword named twice in one call or class
/// header is a compiler `SyntaxError` at the later of the first such pair.
fn validate_keywords(keywords: &[Keyword]) -> Result<(), String> {
    for (i, key) in keywords.iter().enumerate() {
        let Some(name) = &key.name else {
            continue;
        };
        if let Some(other) = keywords[i + 1..]
            .iter()
            .find(|o| o.name.as_ref() == Some(name))
        {
            return Err(compiler_error(
                &format!("keyword argument repeated: {name}"),
                other.span,
            ));
        }
    }
    Ok(())
}

/// The first `break`/`continue`/`return` in `body` that would leave it. A
/// loop written INSIDE the handler owns its own `break`/`continue`, and a
/// nested `def` owns its own `return`, so neither is an escape.
fn escape_in(body: &[Stmt]) -> Option<&Stmt> {
    body.iter().find_map(|s| match &s.kind {
        StmtKind::Break | StmtKind::Continue | StmtKind::Return(_) => Some(s),
        // A loop consumes `break`/`continue`; only a `return` inside it escapes.
        StmtKind::While { body, orelse, .. } | StmtKind::For { body, orelse, .. } => {
            return_in(body).or_else(|| return_in(orelse))
        }
        _ => nested_suites(s).into_iter().find_map(escape_in),
    })
}

/// The first `return` in `body` outside any nested `def`/`class`.
fn return_in(body: &[Stmt]) -> Option<&Stmt> {
    body.iter().find_map(|s| match &s.kind {
        StmtKind::Return(_) => Some(s),
        StmtKind::While { body, orelse, .. } | StmtKind::For { body, orelse, .. } => {
            return_in(body).or_else(|| return_in(orelse))
        }
        _ => nested_suites(s).into_iter().find_map(return_in),
    })
}

/// The suites of a compound statement that run in its own scope, in source
/// order (a loop's are handled by the callers; a `def`/`class` has none).
fn nested_suites(s: &Stmt) -> Vec<&[Stmt]> {
    match &s.kind {
        StmtKind::If { body, orelse, .. } => vec![body, orelse],
        StmtKind::With { body, .. } => vec![body],
        StmtKind::Try {
            body,
            handlers,
            orelse,
            finalbody,
        } => std::iter::once(&body[..])
            .chain(handlers.iter().map(|h| &h.body[..]))
            .chain([&orelse[..], &finalbody[..]])
            .collect(),
        StmtKind::Match { cases, .. } => cases.iter().map(|c| &c.body[..]).collect(),
        _ => Vec::new(),
    }
}

// ── PEP 572: `:=` restrictions inside a comprehension ────────────────────────

/// Every direct sub-expression of `e`, nested scopes included. A structural walk
/// the `:=` comprehension checks need and `collect_names_expr` (which keeps only
/// names) can't give them.
pub(crate) fn expr_children(e: &Expr) -> Vec<&Expr> {
    let mut out: Vec<&Expr> = Vec::new();
    match e.unspanned() {
        Expr::List(xs) | Expr::Tuple(xs) | Expr::Set(xs) | Expr::BoolOp(_, xs) => {
            out.extend(xs.iter())
        }
        Expr::Dict(pairs) => {
            for (k, v) in pairs {
                out.extend(k.iter());
                out.push(v);
            }
        }
        Expr::Starred(x)
        | Expr::UnaryOp(_, x)
        | Expr::YieldFrom(x)
        | Expr::Await(x)
        | Expr::Attribute(x, _)
        | Expr::Yield(Some(x)) => out.push(x),
        Expr::BinOp(_, a, b) | Expr::Subscript(a, b) | Expr::NamedExpr(a, b) => {
            out.push(a);
            out.push(b);
        }
        Expr::Compare(a, rest) => {
            out.push(a);
            out.extend(rest.iter().map(|(_, x)| x));
        }
        Expr::IfExp { test, body, orelse } => out.extend([&**test, &**body, &**orelse]),
        Expr::Call {
            func,
            args,
            keywords,
        } => {
            out.push(func);
            out.extend(args.iter());
            out.extend(keywords.iter().map(|k| &k.value));
        }
        Expr::Slice { lo, hi, step } => {
            out.extend([lo, hi, step].into_iter().flatten().map(|b| &**b))
        }
        Expr::Lambda { params, body } => {
            out.extend(params.defaults.iter());
            out.extend(params.kwonly_defaults.iter().flatten());
            out.push(body);
        }
        Expr::ListComp(elt, comps) | Expr::SetComp(elt, comps) | Expr::GenExp(elt, comps) => {
            out.push(elt);
            push_comp_children(comps, &mut out);
        }
        Expr::DictComp(k, v, comps) => {
            out.push(k);
            out.push(v);
            push_comp_children(comps, &mut out);
        }
        Expr::FString(parts) | Expr::TString(parts) => push_fstr_children(parts, &mut out),
        _ => {} // literals and bare names have no sub-expressions
    }
    out
}

fn push_comp_children<'a>(comps: &'a [Comprehension], out: &mut Vec<&'a Expr>) {
    for c in comps {
        out.push(&c.target);
        out.push(&c.iter);
        out.extend(c.ifs.iter());
    }
}

fn push_fstr_children<'a>(parts: &'a [FStrPart], out: &mut Vec<&'a Expr>) {
    for p in parts {
        if let FStrPart::Expr { expr, spec, .. } = p {
            out.push(expr);
            push_fstr_children(spec, out);
        }
    }
}

/// How the hidden function of a comprehension or generator expression runs.
#[derive(Clone, Copy)]
enum CompRun {
    /// Called for its result (a list, set, dict, or a generator).
    Sync,
    /// An asynchronous comprehension: a coroutine the enclosing scope awaits.
    Awaited,
    /// An asynchronous generator expression: an async generator, not awaited.
    AsyncGen,
}

/// Whether a generator expression is asynchronous, as CPython's symbol table
/// decides (`ste_coroutine`): an `async for` clause, or an `await` in its own
/// scope — its element, conditions and every iterable but the first, which
/// runs in the enclosing scope — including one that makes a comprehension
/// nested there asynchronous. A nested `lambda` or generator expression is a
/// scope of its own.
fn genexp_is_async(elt: &Expr, comps: &[Comprehension]) -> bool {
    comps.iter().any(|c| c.is_async)
        || awaits_in_scope(elt)
        || comps
            .iter()
            .enumerate()
            .any(|(i, c)| (i > 0 && awaits_in_scope(&c.iter)) || c.ifs.iter().any(awaits_in_scope))
}

/// Whether evaluating `e` awaits in the scope it is written in.
fn awaits_in_scope(e: &Expr) -> bool {
    if crate::stack::compile_overflowed() {
        return false;
    }
    match e.unspanned() {
        Expr::Await(_) => true,
        Expr::Lambda { params, .. } => params
            .defaults
            .iter()
            .chain(params.kwonly_defaults.iter().flatten())
            .any(awaits_in_scope),
        // Only its first iterable is evaluated here.
        Expr::GenExp(_, comps) => awaits_in_scope(&comps[0].iter),
        Expr::ListComp(_, comps) | Expr::SetComp(_, comps) | Expr::DictComp(_, _, comps)
            if comps.iter().any(|c| c.is_async) =>
        {
            true
        }
        _ => expr_children(e).into_iter().any(awaits_in_scope),
    }
}

/// The first `:=` in `e` (its spanned node), `lambda` bodies and nested
/// comprehensions included — the reach of CPython's "iterable expression" ban.
fn find_walrus(e: &Expr) -> Option<&Expr> {
    if crate::stack::compile_overflowed() {
        return None;
    }
    if matches!(e.unspanned(), Expr::NamedExpr(..)) {
        return Some(e);
    }
    expr_children(e).into_iter().find_map(find_walrus)
}

/// A symbol-table `SyntaxError` at the node whose span is `sp`, or the bare
/// message when the node has none.
fn node_error(msg: &str, sp: Span) -> String {
    if !sp.is_some() {
        return msg.to_string();
    }
    crate::symtable::symtable_error(msg, (sp.line, sp.start + 1, sp.end_line, sp.end + 1))
}

/// PEP 572's comprehension restrictions, compile-time `SyntaxError`s CPython's
/// symbol table raises (`args == (msg,)`, positioned at the node), visited in
/// the symbol table's order: the first iterable, then each clause's target,
/// its iterable after the first, its conditions, and the element(s) last.
///
/// * `:=` may not appear anywhere in a `for … in <iterable>` expression
///   (`[x for x in range((i := 3))]`) — not even inside a `lambda` written
///   there — positioned at the assignment expression;
/// * `:=` may not rebind an iteration variable of the comprehension it sits in,
///   nor of any comprehension that one is nested in
///   (`[(i := 1) for i in range(3)]`, `[[(i := 1) for j in r] for i in s]`),
///   positioned at its target;
/// * a later clause may not iterate over a name an earlier condition bound
///   with `:=` (`[j for i in x if (j := 1) for j in y]`), positioned at the
///   clause's target;
/// * outside a rebinding, `:=` in a comprehension whose nearest enclosing
///   non-comprehension scope is a class body (`in_class`) is refused.
///
/// `elts` are the comprehension's value expressions (two for a dict
/// comprehension); `outer` carries the iteration variables of the enclosing
/// comprehensions.
fn check_comprehension_walrus(
    elts: &[&Expr],
    comps: &[Comprehension],
    outer: &[String],
    in_class: bool,
) -> Result<(), String> {
    let mut bound = outer.to_vec();
    // The names this comprehension's own `:=`s have bound so far.
    let mut assigned: Vec<String> = Vec::new();
    for (i, c) in comps.iter().enumerate() {
        if i == 0 {
            check_iterable_walrus(&c.iter)?;
        }
        let mut targets = Vec::new();
        collect_target_spans(&c.target, &mut targets);
        for (name, sp) in targets {
            if assigned.contains(&name) {
                return Err(node_error(
                    &format!(
                        "SyntaxError: comprehension inner loop cannot rebind \
                         assignment expression target '{name}'"
                    ),
                    sp,
                ));
            }
            bound.push(name);
        }
        if i > 0 {
            check_iterable_walrus(&c.iter)?;
        }
        for cond in &c.ifs {
            check_walrus_rebind(cond, &bound, in_class, &mut assigned)?;
        }
    }
    for e in elts {
        check_walrus_rebind(e, &bound, in_class, &mut assigned)?;
    }
    Ok(())
}

/// A comprehension's iterable may hold no `:=` at all.
fn check_iterable_walrus(iter: &Expr) -> Result<(), String> {
    match find_walrus(iter) {
        Some(walrus) => Err(node_error(
            "SyntaxError: assignment expression cannot be used in a \
             comprehension iterable expression",
            walrus.span(),
        )),
        None => Ok(()),
    }
}

/// The names an assignment target binds, each with its span.
fn collect_target_spans(t: &Expr, out: &mut Vec<(String, Span)>) {
    if crate::stack::compile_overflowed() {
        return;
    }
    match t.unspanned() {
        Expr::Name(n) => out.push((n.clone(), t.span())),
        Expr::Tuple(xs) | Expr::List(xs) => {
            for x in xs {
                collect_target_spans(x, out);
            }
        }
        Expr::Starred(x) => collect_target_spans(x, out),
        _ => {}
    }
}

/// Walk `e` for the `:=`s of the comprehension it belongs to: one onto a name
/// in `bound` is a rebinding, any other in a class body's comprehension is
/// refused, and each target is recorded in `assigned`. A `lambda` opens a new
/// scope (`[(lambda: (i := 1))() for i in range(3)]` is legal), so only its
/// defaults are visited; a nested comprehension re-enters
/// [`check_comprehension_walrus`] with `bound` carried in as its outer set.
fn check_walrus_rebind(
    e: &Expr,
    bound: &[String],
    in_class: bool,
    assigned: &mut Vec<String>,
) -> Result<(), String> {
    crate::stack::enter_compile()?;
    match e.unspanned() {
        Expr::Lambda { params, .. } => {
            for d in params
                .defaults
                .iter()
                .chain(params.kwonly_defaults.iter().flatten())
            {
                check_walrus_rebind(d, bound, in_class, assigned)?;
            }
            return Ok(());
        }
        Expr::ListComp(elt, comps) | Expr::SetComp(elt, comps) | Expr::GenExp(elt, comps) => {
            return check_comprehension_walrus(&[elt], comps, bound, in_class)
        }
        Expr::DictComp(k, v, comps) => {
            return check_comprehension_walrus(&[k, v], comps, bound, in_class)
        }
        Expr::NamedExpr(target, _) => {
            if let Expr::Name(n) = target.unspanned() {
                if bound.iter().any(|b| b == n) {
                    return Err(node_error(
                        &format!(
                            "SyntaxError: assignment expression cannot rebind \
                             comprehension iteration variable '{n}'"
                        ),
                        target.span(),
                    ));
                }
                if in_class {
                    return Err(node_error(
                        "SyntaxError: assignment expression within a comprehension \
                         cannot be used in a class body",
                        target.span(),
                    ));
                }
                assigned.push(n.clone());
            }
        }
        _ => {}
    }
    for c in expr_children(e) {
        check_walrus_rebind(c, bound, in_class, assigned)?;
    }
    Ok(())
}

/// Collect every `Name` referenced in one statement, recursing through suites AND
/// into nested `def`/`class` bodies (their free references may resolve outward).
fn collect_names_stmt(s: &Stmt, out: &mut HashSet<String>) {
    if crate::stack::compile_overflowed() {
        return;
    }
    match &s.kind {
        StmtKind::Expr(e) => collect_names_expr(e, out),
        // The value runs in a nested scope that may read enclosing names.
        StmtKind::TypeAlias { params, value, .. } => {
            collect_names_expr(value, out);
            collect_names_type_params(params, out);
        }
        StmtKind::BindTypeParams { params, .. } => collect_names_type_params(params, out),
        StmtKind::Assign { targets, value } => {
            for t in targets {
                collect_names_expr(t, out);
            }
            collect_names_expr(value, out);
        }
        StmtKind::AugAssign { target, value, .. } => {
            collect_names_expr(target, out);
            collect_names_expr(value, out);
        }
        StmtKind::AnnAssign { target, value, .. } => {
            collect_names_expr(target, out);
            if let Some(v) = value {
                collect_names_expr(v, out);
            }
        }
        StmtKind::If { test, body, orelse } | StmtKind::While { test, body, orelse } => {
            collect_names_expr(test, out);
            for st in body.iter().chain(orelse) {
                collect_names_stmt(st, out);
            }
        }
        StmtKind::For {
            target,
            iter,
            body,
            orelse,
            ..
        } => {
            collect_names_expr(target, out);
            collect_names_expr(iter, out);
            for st in body.iter().chain(orelse) {
                collect_names_stmt(st, out);
            }
        }
        StmtKind::With { items, body, .. } => {
            for it in items {
                collect_names_expr(&it.context, out);
                if let Some(a) = &it.vars {
                    collect_names_expr(a, out);
                }
            }
            for st in body {
                collect_names_stmt(st, out);
            }
        }
        StmtKind::FuncDef {
            type_params,
            params,
            body,
            decorators,
            ..
        } => {
            collect_names_type_params(type_params, out);
            for d in &params.defaults {
                collect_names_expr(d, out);
            }
            for d in params.kwonly_defaults.iter().flatten() {
                collect_names_expr(d, out);
            }
            for dec in decorators {
                collect_names_expr(dec, out);
            }
            for st in body {
                collect_names_stmt(st, out);
            }
        }
        StmtKind::ClassDef {
            type_params,
            bases,
            keywords,
            body,
            decorators,
            ..
        } => {
            collect_names_type_params(type_params, out);
            for b in bases {
                collect_names_expr(b, out);
            }
            for kw in keywords {
                collect_names_expr(&kw.value, out);
            }
            for dec in decorators {
                collect_names_expr(dec, out);
            }
            for st in body {
                collect_names_stmt(st, out);
            }
        }
        StmtKind::Return(Some(e)) => collect_names_expr(e, out),
        StmtKind::Delete(es) => {
            for e in es {
                collect_names_expr(e, out);
            }
        }
        StmtKind::Raise { exc, cause } => {
            if let Some(e) = exc {
                collect_names_expr(e, out);
            }
            if let Some(c) = cause {
                collect_names_expr(c, out);
            }
        }
        StmtKind::Try {
            body,
            handlers,
            orelse,
            finalbody,
        } => {
            for st in body {
                collect_names_stmt(st, out);
            }
            for h in handlers {
                if let Some(t) = &h.typ {
                    collect_names_expr(t, out);
                }
                for st in &h.body {
                    collect_names_stmt(st, out);
                }
            }
            for st in orelse.iter().chain(finalbody) {
                collect_names_stmt(st, out);
            }
        }
        StmtKind::Assert { test, msg } => {
            collect_names_expr(test, out);
            if let Some(m) = msg {
                collect_names_expr(m, out);
            }
        }
        StmtKind::Match { subject, cases } => {
            collect_names_expr(subject, out);
            for case in cases {
                if let Some(g) = &case.guard {
                    collect_names_expr(g, out);
                }
                for st in &case.body {
                    collect_names_stmt(st, out);
                }
            }
        }
        _ => {} // Pass/Break/Continue/Import/Global/Nonlocal/Return(None) bind no free refs
    }
}

/// Add every simple-name binding target in `e` (a `Name`, or the names nested in
/// tuple/list/starred unpacking). Attribute/subscript targets bind no local name.
fn bind_target(e: &Expr, out: &mut HashSet<String>) {
    if crate::stack::compile_overflowed() {
        return;
    }
    let e = e.unspanned();
    match e {
        Expr::Name(n) => {
            out.insert(n.clone());
        }
        Expr::Tuple(items) | Expr::List(items) => {
            for it in items {
                bind_target(it, out);
            }
        }
        Expr::Starred(x) => bind_target(x, out),
        _ => {}
    }
}

/// Add every name bound by one statement to `out`, recursing through
/// control-flow suites at this scope level but NOT into nested `def`/`class`
/// bodies. See [`scope_locals`].
fn collect_bound_stmt(s: &Stmt, out: &mut HashSet<String>) {
    if crate::stack::compile_overflowed() {
        return;
    }
    match &s.kind {
        StmtKind::Assign { targets, value } => {
            for t in targets {
                bind_target(t, out);
            }
            collect_leaked_walrus(value, out);
        }
        StmtKind::AugAssign { target, value, .. } => {
            bind_target(target, out);
            collect_leaked_walrus(value, out);
        }
        StmtKind::AnnAssign { target, value, .. } => {
            // A bare-name annotation (`x: int`) makes `x` local even with no value.
            bind_target(target, out);
            if let Some(v) = value {
                collect_leaked_walrus(v, out);
            }
        }
        StmtKind::For {
            target,
            iter,
            body,
            orelse,
            ..
        } => {
            bind_target(target, out);
            collect_leaked_walrus(iter, out);
            for s in body.iter().chain(orelse) {
                collect_bound_stmt(s, out);
            }
        }
        StmtKind::While { test, body, orelse } => {
            collect_leaked_walrus(test, out);
            for s in body.iter().chain(orelse) {
                collect_bound_stmt(s, out);
            }
        }
        StmtKind::If { test, body, orelse } => {
            collect_leaked_walrus(test, out);
            for s in body.iter().chain(orelse) {
                collect_bound_stmt(s, out);
            }
        }
        StmtKind::With { items, body, .. } => {
            for it in items {
                collect_leaked_walrus(&it.context, out);
                if let Some(v) = &it.vars {
                    bind_target(v, out);
                }
            }
            for s in body {
                collect_bound_stmt(s, out);
            }
        }
        StmtKind::Try {
            body,
            handlers,
            orelse,
            finalbody,
        } => {
            for s in body.iter().chain(orelse).chain(finalbody) {
                collect_bound_stmt(s, out);
            }
            for h in handlers {
                if let Some(n) = &h.name {
                    out.insert(n.clone());
                }
                for s in &h.body {
                    collect_bound_stmt(s, out);
                }
            }
        }
        StmtKind::FuncDef { name, .. }
        | StmtKind::ClassDef { name, .. }
        | StmtKind::TypeAlias { name, .. } => {
            out.insert(name.clone());
        }
        StmtKind::BindTypeParams { params, for_class } => {
            out.extend(params.iter().map(|p| p.name.clone()));
            out.insert(TYPE_PARAMS.into());
            if *for_class {
                out.insert(GENERIC_BASE.into());
            }
        }
        StmtKind::Import(aliases) => {
            for a in aliases {
                // `import a.b.c` binds `a`; `import a.b as x` binds `x`.
                let n = a
                    .asname
                    .clone()
                    .unwrap_or_else(|| a.name.split('.').next().unwrap_or(&a.name).to_string());
                out.insert(n);
            }
        }
        StmtKind::ImportFrom { names, .. } => {
            for a in names {
                out.insert(a.asname.clone().unwrap_or_else(|| a.name.clone()));
            }
        }
        StmtKind::Match { subject, cases } => {
            collect_leaked_walrus(subject, out);
            for c in cases {
                let mut names = Vec::new();
                // Name collection only — `compile_match` does the real
                // validation, so allow anything here and ignore the result.
                let _ = validate_pattern(&c.pattern, &mut names, true);
                for n in names {
                    out.insert(n);
                }
                if let Some(g) = &c.guard {
                    collect_leaked_walrus(g, out);
                }
                for s in &c.body {
                    collect_bound_stmt(s, out);
                }
            }
        }
        StmtKind::Expr(e) | StmtKind::Return(Some(e)) => collect_leaked_walrus(e, out),
        StmtKind::Delete(targets) => {
            // `del x` references a name that must already be local (CPython treats
            // it as a binding for scope purposes).
            for t in targets {
                bind_target(t, out);
            }
        }
        _ => {}
    }
}

/// Collect the names a suite declares `global` / `nonlocal` at this scope level
/// (recursing control flow, not nested `def`/`class` bodies).
fn collect_scope_decls_stmt(s: &Stmt, g: &mut HashSet<String>, nl: &mut HashSet<String>) {
    if crate::stack::compile_overflowed() {
        return;
    }
    match &s.kind {
        StmtKind::Global(names) => {
            for n in names {
                g.insert(n.clone());
            }
        }
        StmtKind::Nonlocal(names) => {
            for n in names {
                nl.insert(n.clone());
            }
        }
        StmtKind::If { body, orelse, .. }
        | StmtKind::While { body, orelse, .. }
        | StmtKind::For { body, orelse, .. } => {
            for s in body.iter().chain(orelse) {
                collect_scope_decls_stmt(s, g, nl);
            }
        }
        StmtKind::With { body, .. } => {
            for s in body {
                collect_scope_decls_stmt(s, g, nl);
            }
        }
        StmtKind::Try {
            body,
            handlers,
            orelse,
            finalbody,
        } => {
            for s in body.iter().chain(orelse).chain(finalbody) {
                collect_scope_decls_stmt(s, g, nl);
            }
            for h in handlers {
                for s in &h.body {
                    collect_scope_decls_stmt(s, g, nl);
                }
            }
        }
        StmtKind::Match { cases, .. } => {
            for c in cases {
                for s in &c.body {
                    collect_scope_decls_stmt(s, g, nl);
                }
            }
        }
        _ => {}
    }
}

/// Like [`collect_walrus_targets`] but descends INTO nested comprehensions —
/// whose walrus (`:=`) targets leak to the enclosing function scope (PEP 572) —
/// while still stopping at a nested `def`/lambda, which owns its walrus targets.
fn collect_leaked_walrus(e: &Expr, out: &mut HashSet<String>) {
    if crate::stack::compile_overflowed() {
        return;
    }
    let e = e.unspanned();
    match e {
        Expr::NamedExpr(target, value) => {
            if let Expr::Name(n) = target.unspanned() {
                out.insert(n.clone());
            }
            collect_leaked_walrus(value, out);
        }
        Expr::BoolOp(_, items) | Expr::List(items) | Expr::Tuple(items) | Expr::Set(items) => {
            for it in items {
                collect_leaked_walrus(it, out);
            }
        }
        Expr::Dict(pairs) => {
            for (k, v) in pairs {
                if let Some(k) = k {
                    collect_leaked_walrus(k, out);
                }
                collect_leaked_walrus(v, out);
            }
        }
        Expr::UnaryOp(_, x)
        | Expr::Starred(x)
        | Expr::Await(x)
        | Expr::YieldFrom(x)
        | Expr::Yield(Some(x)) => collect_leaked_walrus(x, out),
        Expr::BinOp(_, a, b) => {
            collect_leaked_walrus(a, out);
            collect_leaked_walrus(b, out);
        }
        Expr::Compare(a, links) => {
            collect_leaked_walrus(a, out);
            for (_, rhs) in links {
                collect_leaked_walrus(rhs, out);
            }
        }
        Expr::IfExp { test, body, orelse } => {
            collect_leaked_walrus(test, out);
            collect_leaked_walrus(body, out);
            collect_leaked_walrus(orelse, out);
        }
        Expr::Call {
            func,
            args,
            keywords,
        } => {
            collect_leaked_walrus(func, out);
            for a in args {
                collect_leaked_walrus(a, out);
            }
            for kw in keywords {
                collect_leaked_walrus(&kw.value, out);
            }
        }
        Expr::Attribute(x, _) => collect_leaked_walrus(x, out),
        Expr::Subscript(a, b) => {
            collect_leaked_walrus(a, out);
            collect_leaked_walrus(b, out);
        }
        Expr::Slice { lo, hi, step } => {
            for p in [lo, hi, step].into_iter().flatten() {
                collect_leaked_walrus(p, out);
            }
        }
        Expr::ListComp(elt, comps) | Expr::SetComp(elt, comps) | Expr::GenExp(elt, comps) => {
            collect_leaked_walrus(elt, out);
            for c in comps {
                collect_leaked_walrus(&c.iter, out);
                for cond in &c.ifs {
                    collect_leaked_walrus(cond, out);
                }
            }
        }
        Expr::DictComp(k, v, comps) => {
            collect_leaked_walrus(k, out);
            collect_leaked_walrus(v, out);
            for c in comps {
                collect_leaked_walrus(&c.iter, out);
                for cond in &c.ifs {
                    collect_leaked_walrus(cond, out);
                }
            }
        }
        // A lambda owns its own walrus targets — do not descend.
        Expr::Lambda { .. } => {}
        _ => {}
    }
}

/// Collect the names assigned by a walrus (`:=`) anywhere in `e`, without
/// descending into a nested scope (lambda / comprehension / genexpr), whose
/// walrus targets belong to that inner scope.
fn collect_walrus_targets(e: &Expr, out: &mut Vec<String>) {
    if crate::stack::compile_overflowed() {
        return;
    }
    let e = e.unspanned();
    match e {
        Expr::NamedExpr(target, value) => {
            if let Expr::Name(n) = target.unspanned() {
                if !out.contains(n) {
                    out.push(n.clone());
                }
            }
            collect_walrus_targets(value, out);
        }
        Expr::BoolOp(_, items) | Expr::List(items) | Expr::Tuple(items) | Expr::Set(items) => {
            for it in items {
                collect_walrus_targets(it, out);
            }
        }
        Expr::Dict(pairs) => {
            for (k, v) in pairs {
                if let Some(k) = k {
                    collect_walrus_targets(k, out);
                }
                collect_walrus_targets(v, out);
            }
        }
        Expr::UnaryOp(_, x) | Expr::Starred(x) | Expr::Await(x) | Expr::YieldFrom(x) => {
            collect_walrus_targets(x, out)
        }
        Expr::Yield(Some(x)) => collect_walrus_targets(x, out),
        Expr::BinOp(_, a, b) => {
            collect_walrus_targets(a, out);
            collect_walrus_targets(b, out);
        }
        Expr::Compare(a, links) => {
            collect_walrus_targets(a, out);
            for (_, rhs) in links {
                collect_walrus_targets(rhs, out);
            }
        }
        Expr::IfExp { test, body, orelse } => {
            collect_walrus_targets(test, out);
            collect_walrus_targets(body, out);
            collect_walrus_targets(orelse, out);
        }
        Expr::Call {
            func,
            args,
            keywords,
        } => {
            collect_walrus_targets(func, out);
            for a in args {
                collect_walrus_targets(a, out);
            }
            for kw in keywords {
                collect_walrus_targets(&kw.value, out);
            }
        }
        Expr::Attribute(x, _) => collect_walrus_targets(x, out),
        Expr::Subscript(a, b) => {
            collect_walrus_targets(a, out);
            collect_walrus_targets(b, out);
        }
        Expr::Slice { lo, hi, step } => {
            for p in [lo, hi, step].into_iter().flatten() {
                collect_walrus_targets(p, out);
            }
        }
        // Nested scopes own their own walrus targets — do not descend.
        Expr::Lambda { .. }
        | Expr::ListComp(..)
        | Expr::SetComp(..)
        | Expr::DictComp(..)
        | Expr::GenExp(..) => {}
        _ => {}
    }
}

#[derive(Clone, Copy)]
enum CompKind {
    List,
    Set,
    Dict,
}

/// Whether a suite contains a `yield` at the current function level (does not
/// descend into nested defs/lambdas).
fn body_has_yield(body: &[Stmt]) -> bool {
    body.iter().any(stmt_has_yield)
}

/// Collect a class's `__static_attributes__` from `stmts`: every `self.<name>`
/// stored inside a function the class defines (CPython's
/// `codegen_add_static_attribute_to_class`, which keys on the literal name
/// `self` and files the attribute under the nearest enclosing class). `in_func`
/// is false while still in the class scope itself -- its own statements, the
/// list/set/dict comprehensions inlined there, and what a `def` or `lambda`
/// evaluates there (decorators, defaults) -- and true inside any function,
/// lambda or generator expression. A nested `class` body files its own.
fn static_attrs_stmts(stmts: &[Stmt], in_func: bool, out: &mut Vec<String>) {
    let exprs = |es: &[Expr], out: &mut Vec<String>| {
        es.iter().for_each(|e| static_attrs_expr(e, in_func, out))
    };
    for s in stmts {
        match &s.kind {
            StmtKind::Expr(e) | StmtKind::Return(Some(e)) => static_attrs_expr(e, in_func, out),
            StmtKind::Assign { targets, value } => {
                targets
                    .iter()
                    .for_each(|t| static_attrs_target(t, in_func, out));
                static_attrs_expr(value, in_func, out);
            }
            StmtKind::AugAssign { value, .. } => static_attrs_expr(value, in_func, out),
            StmtKind::AnnAssign {
                target,
                value: Some(value),
                ..
            } => {
                static_attrs_target(target, in_func, out);
                static_attrs_expr(value, in_func, out);
            }
            StmtKind::If { test, body, orelse } | StmtKind::While { test, body, orelse } => {
                static_attrs_expr(test, in_func, out);
                static_attrs_stmts(body, in_func, out);
                static_attrs_stmts(orelse, in_func, out);
            }
            StmtKind::For {
                target,
                iter,
                body,
                orelse,
                ..
            } => {
                static_attrs_target(target, in_func, out);
                static_attrs_expr(iter, in_func, out);
                static_attrs_stmts(body, in_func, out);
                static_attrs_stmts(orelse, in_func, out);
            }
            StmtKind::With { items, body, .. } => {
                for it in items {
                    static_attrs_expr(&it.context, in_func, out);
                    if let Some(v) = &it.vars {
                        static_attrs_target(v, in_func, out);
                    }
                }
                static_attrs_stmts(body, in_func, out);
            }
            StmtKind::FuncDef {
                params,
                body,
                decorators,
                ..
            } => {
                exprs(decorators, out);
                exprs(&params.defaults, out);
                params
                    .kwonly_defaults
                    .iter()
                    .flatten()
                    .for_each(|e| static_attrs_expr(e, in_func, out));
                static_attrs_stmts(body, true, out);
            }
            StmtKind::ClassDef {
                bases,
                keywords,
                decorators,
                ..
            } => {
                exprs(decorators, out);
                exprs(bases, out);
                keywords
                    .iter()
                    .for_each(|k| static_attrs_expr(&k.value, in_func, out));
            }
            StmtKind::Raise { exc, cause } => {
                exc.iter()
                    .chain(cause.iter())
                    .for_each(|e| static_attrs_expr(e, in_func, out));
            }
            StmtKind::Assert { test, msg } => {
                static_attrs_expr(test, in_func, out);
                msg.iter().for_each(|e| static_attrs_expr(e, in_func, out));
            }
            StmtKind::Try {
                body,
                handlers,
                orelse,
                finalbody,
            } => {
                static_attrs_stmts(body, in_func, out);
                for h in handlers {
                    h.typ
                        .iter()
                        .for_each(|e| static_attrs_expr(e, in_func, out));
                    static_attrs_stmts(&h.body, in_func, out);
                }
                static_attrs_stmts(orelse, in_func, out);
                static_attrs_stmts(finalbody, in_func, out);
            }
            StmtKind::Match { subject, cases } => {
                static_attrs_expr(subject, in_func, out);
                for c in cases {
                    c.guard
                        .iter()
                        .for_each(|e| static_attrs_expr(e, in_func, out));
                    static_attrs_stmts(&c.body, in_func, out);
                }
            }
            _ => {}
        }
    }
}

/// A store target: `self.<name>` counts inside a function; a tuple, list or
/// starred target is each of its parts; the operands of a subscript or of
/// any other attribute store are evaluated, not stored.
fn static_attrs_target(t: &Expr, in_func: bool, out: &mut Vec<String>) {
    match t.unspanned() {
        Expr::Attribute(v, name) => {
            if in_func && matches!(v.unspanned(), Expr::Name(n) if n == "self") {
                out.push(name.clone());
            }
            static_attrs_expr(v, in_func, out);
        }
        Expr::Tuple(xs) | Expr::List(xs) => {
            xs.iter().for_each(|x| static_attrs_target(x, in_func, out))
        }
        Expr::Starred(x) => static_attrs_target(x, in_func, out),
        Expr::Subscript(v, s) => {
            static_attrs_expr(v, in_func, out);
            static_attrs_expr(s, in_func, out);
        }
        _ => {}
    }
}

/// An expression: only comprehension targets store, and a lambda body or a
/// generator expression past its first iterable is a function scope.
fn static_attrs_expr(e: &Expr, in_func: bool, out: &mut Vec<String>) {
    let mut walk = |x: &Expr| static_attrs_expr(x, in_func, out);
    match e.unspanned() {
        Expr::List(xs) | Expr::Tuple(xs) | Expr::Set(xs) | Expr::BoolOp(_, xs) => {
            xs.iter().for_each(walk)
        }
        Expr::Dict(kvs) => {
            for (k, v) in kvs {
                if let Some(k) = k {
                    walk(k);
                }
                walk(v);
            }
        }
        Expr::FString(parts) | Expr::TString(parts) => static_attrs_fstr(parts, in_func, out),
        Expr::Starred(x)
        | Expr::UnaryOp(_, x)
        | Expr::Await(x)
        | Expr::YieldFrom(x)
        | Expr::Yield(Some(x)) => walk(x),
        Expr::BinOp(_, a, b) | Expr::Subscript(a, b) | Expr::NamedExpr(a, b) => {
            walk(a);
            walk(b);
        }
        Expr::Compare(a, links) => {
            walk(a);
            links.iter().for_each(|(_, x)| walk(x));
        }
        Expr::IfExp { test, body, orelse } => {
            walk(test);
            walk(body);
            walk(orelse);
        }
        Expr::Call {
            func,
            args,
            keywords,
        } => {
            walk(func);
            args.iter().for_each(&mut walk);
            keywords.iter().for_each(|k| walk(&k.value));
        }
        Expr::Attribute(v, _) => walk(v),
        Expr::Slice { lo, hi, step } => lo
            .iter()
            .chain(hi.iter())
            .chain(step.iter())
            .for_each(|x| walk(x)),
        Expr::Lambda { params, body } => {
            params.defaults.iter().for_each(&mut walk);
            params.kwonly_defaults.iter().flatten().for_each(&mut walk);
            static_attrs_expr(body, true, out);
        }
        Expr::ListComp(elt, gens) | Expr::SetComp(elt, gens) => {
            static_attrs_comp(&[elt], gens, in_func, in_func, out)
        }
        Expr::DictComp(k, v, gens) => static_attrs_comp(&[k, v], gens, in_func, in_func, out),
        Expr::GenExp(elt, gens) => static_attrs_comp(&[elt], gens, in_func, true, out),
        _ => {}
    }
}

/// A comprehension whose first iterable is evaluated in the enclosing scope
/// (`outer`) and the rest in `inner` -- the same scope for an inlined
/// list/set/dict comprehension, a function scope for a generator expression.
fn static_attrs_comp(
    elts: &[&Expr],
    gens: &[Comprehension],
    outer: bool,
    inner: bool,
    out: &mut Vec<String>,
) {
    for (i, g) in gens.iter().enumerate() {
        static_attrs_expr(&g.iter, if i == 0 { outer } else { inner }, out);
        static_attrs_target(&g.target, inner, out);
        g.ifs.iter().for_each(|x| static_attrs_expr(x, inner, out));
    }
    elts.iter().for_each(|x| static_attrs_expr(x, inner, out));
}

fn static_attrs_fstr(parts: &[FStrPart], in_func: bool, out: &mut Vec<String>) {
    for p in parts {
        if let FStrPart::Expr { expr, spec, .. } = p {
            static_attrs_expr(expr, in_func, out);
            static_attrs_fstr(spec, in_func, out);
        }
    }
}

/// The docstring of a function/class/module body: its first statement when that
/// is a bare string-literal expression, else `None` (CPython's `__doc__` rule).
pub(crate) fn docstring(body: &[Stmt]) -> Option<String> {
    match body.first().map(|s| &s.kind) {
        Some(StmtKind::Expr(e)) => match e.unspanned() {
            Expr::Str(s) => Some(s.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// Whether `s` makes its enclosing function a generator: a `yield` /
/// `yield from` ANYWHERE in the function's own scope, as CPython's symbol table
/// decides it — inside a call argument (`print((yield))`), an operand
/// (`(yield) + 1`), a condition, an iterable, a `with` item. A nested
/// `def`/`class` body is its own scope; only what the enclosing scope evaluates
/// for it (decorators, defaults, bases) counts.
fn stmt_has_yield(s: &Stmt) -> bool {
    if crate::stack::compile_overflowed() {
        return false;
    }
    let any = |es: &[Expr]| es.iter().any(expr_has_yield);
    let opt = |e: &Option<Expr>| e.as_ref().is_some_and(expr_has_yield);
    match &s.kind {
        StmtKind::Expr(e) => expr_has_yield(e),
        // A type alias's value is its own (lazily evaluated) scope.
        StmtKind::TypeAlias { .. } | StmtKind::BindTypeParams { .. } => false,
        StmtKind::Return(e) => opt(e),
        StmtKind::Assign { targets, value } => any(targets) || expr_has_yield(value),
        StmtKind::AugAssign { target, value, .. } => {
            expr_has_yield(target) || expr_has_yield(value)
        }
        StmtKind::AnnAssign { target, value, .. } => expr_has_yield(target) || opt(value),
        StmtKind::If { test, body, orelse } | StmtKind::While { test, body, orelse } => {
            expr_has_yield(test) || body_has_yield(body) || body_has_yield(orelse)
        }
        StmtKind::For {
            target,
            iter,
            body,
            orelse,
            ..
        } => {
            expr_has_yield(target)
                || expr_has_yield(iter)
                || body_has_yield(body)
                || body_has_yield(orelse)
        }
        StmtKind::With { items, body, .. } => {
            items
                .iter()
                .any(|it| expr_has_yield(&it.context) || opt(&it.vars))
                || body_has_yield(body)
        }
        StmtKind::FuncDef {
            params, decorators, ..
        } => any(decorators) || any(&params.defaults) || params.kwonly_defaults.iter().any(opt),
        StmtKind::ClassDef {
            bases,
            keywords,
            decorators,
            ..
        } => any(bases) || any(decorators) || keywords.iter().any(|k| expr_has_yield(&k.value)),
        StmtKind::Delete(targets) => any(targets),
        StmtKind::Raise { exc, cause } => opt(exc) || opt(cause),
        StmtKind::Try {
            body,
            handlers,
            orelse,
            finalbody,
        } => {
            body_has_yield(body)
                || body_has_yield(orelse)
                || body_has_yield(finalbody)
                || handlers
                    .iter()
                    .any(|h| opt(&h.typ) || body_has_yield(&h.body))
        }
        StmtKind::Assert { test, msg } => expr_has_yield(test) || opt(msg),
        StmtKind::Match { subject, cases } => {
            expr_has_yield(subject)
                || cases
                    .iter()
                    .any(|c| opt(&c.guard) || body_has_yield(&c.body))
        }
        StmtKind::Pass
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Import(_)
        | StmtKind::ImportFrom { .. }
        | StmtKind::Global(_)
        | StmtKind::Nonlocal(_) => false,
    }
}

/// Whether `e` contains a `yield` in the CURRENT scope. A lambda is its own
/// scope (its defaults are not, but `expr_children` lists those with the body,
/// and a `yield` in a lambda body is itself the lambda's), so only the defaults
/// are searched; a comprehension's `yield` is a `SyntaxError` the symbol table
/// raises, so descending into one finds only the outermost iterable's.
fn expr_has_yield(e: &Expr) -> bool {
    if crate::stack::compile_overflowed() {
        return false;
    }
    match e.unspanned() {
        Expr::Yield(_) | Expr::YieldFrom(_) => true,
        Expr::Lambda { params, .. } => {
            params.defaults.iter().any(expr_has_yield)
                || params.kwonly_defaults.iter().flatten().any(expr_has_yield)
        }
        _ => expr_children(e).into_iter().any(expr_has_yield),
    }
}

/// Collect the `(line, keyword)` of every `return`/`break`/`continue` that would
/// jump out of a `finally` block (CPython's `SyntaxWarning`). Descends through
/// `if`/`with`/`match` and a nested `try`'s body/handlers/`else` — but NOT into a
/// nested `try`'s own `finally` (that `try` reports it) nor into `for`/`while`/
/// `def`/`class` (which capture their own control flow, so it never escapes).
fn collect_finally_escapes(stmts: &[Stmt], out: &mut Vec<(u32, String)>) {
    for s in stmts {
        match &s.kind {
            StmtKind::Return(_) => out.push((s.line, "'return' in a 'finally' block".to_string())),
            StmtKind::Break => out.push((s.line, "'break' in a 'finally' block".to_string())),
            StmtKind::Continue => out.push((s.line, "'continue' in a 'finally' block".to_string())),
            StmtKind::If { body, orelse, .. } => {
                collect_finally_escapes(body, out);
                collect_finally_escapes(orelse, out);
            }
            StmtKind::With { body, .. } => collect_finally_escapes(body, out),
            StmtKind::Match { cases, .. } => {
                for c in cases {
                    collect_finally_escapes(&c.body, out);
                }
            }
            StmtKind::Try {
                body,
                handlers,
                orelse,
                ..
            } => {
                collect_finally_escapes(body, out);
                collect_finally_escapes(orelse, out);
                for h in handlers {
                    collect_finally_escapes(&h.body, out);
                }
            }
            _ => {}
        }
    }
}

/// Whether a loop body has a `break`/`continue` (belonging to THIS loop) that
/// sits inside a `try` or `with` block. Such a jump must cross the sub-chunk
/// boundary those constructs introduce (a `finally`/`__exit__` has to run first),
/// The fusevm native ops for the Python binary operators whose native codegen is
/// overflow-safe under `int_overflow_deopt` — `+`, `-`, `*` only. Division,
/// modulo, power, bitwise, etc. are not lowered to native slot arithmetic.
fn native_arith_op(op: BinOp) -> Option<Op> {
    match op {
        BinOp::Add => Some(Op::Add),
        BinOp::Sub => Some(Op::Sub),
        BinOp::Mul => Some(Op::Mul),
        _ => None,
    }
}

/// Which names a native-loop analysis may assume hold integers.
///
/// Inside a loop body the answer is `All`: `emit_loop_core` guards every value it
/// seeds a slot with (`ops::IS_INT`) and jumps to the generic copy of the loop if
/// one is not an integer, so the body is only ever reached with integer slots.
/// Expressions evaluated before those guards run — the range bounds — get `Only`,
/// listing the loop variables already bound (none, for the outermost bounds).
#[derive(Clone, Copy)]
enum IntNames<'a> {
    All,
    Only(&'a [String]),
}

impl IntNames<'_> {
    fn contains(&self, name: &str) -> bool {
        match self {
            IntNames::All => true,
            IntNames::Only(names) => names.iter().any(|n| n == name),
        }
    }
}

/// A native-loop body value expression: only int literals, names, unary `+`/`-`,
/// `+`/`-`/`*` binops, and `%` by an integer literal over a provably-integer
/// dividend (`provably_int`) are allowed (each name read is appended to `reads`).
/// Anything else — a call, comparison, subscript, attribute, float, `/`, `//`,
/// `**`, etc. — returns `false`, disqualifying the whole loop.
///
/// `int_names` says which names are known to hold an integer here: `All` inside a
/// loop body, where `emit_loop_core` type-guards every namespace value it seeds a
/// slot with, and `Only` for expressions evaluated BEFORE those guards run (the
/// range bounds), where a namespace read could still hold anything.
fn native_safe_value(e: &Expr, reads: &mut Vec<String>, int_names: IntNames) -> bool {
    if crate::stack::compile_overflowed() {
        return false;
    }
    match e.unspanned() {
        Expr::Int(_) => true,
        Expr::Name(n) => {
            if !reads.iter().any(|r| r == n) {
                reads.push(n.clone());
            }
            true
        }
        Expr::UnaryOp(UnOp::Neg | UnOp::Pos, inner) => native_safe_value(inner, reads, int_names),
        // `%` by an integer literal. A dividend shaped `a*b` or `a*b + c` lowers
        // to the FUSED ops, which floor by themselves and route a non-integer
        // operand back through the numeric hook — so those need no proof that
        // the dividend is an int. Every other dividend takes `Op::Mod` plus the
        // sign correction, which compares the remainder against 0 and therefore
        // does (see `provably_int`).
        Expr::BinOp(BinOp::Mod, l, r) => {
            native_mod_divisor(r).is_some()
                && (fused_mod_dividend(l) || provably_int(l, int_names))
                && native_safe_value(l, reads, int_names)
        }
        Expr::BinOp(op, l, r) => {
            native_arith_op(*op).is_some()
                && native_safe_value(l, reads, int_names)
                && native_safe_value(r, reads, int_names)
        }
        _ => false,
    }
}

/// Whether `e` is guaranteed to evaluate to a Python `int` (fixnum or bignum):
/// an integer literal, a name bound by an enclosing native counted loop, or
/// `+`/`-`/`*`/`%`/unary-sign over those. A bare namespace name is NOT provably
/// an int (it could be a `str`, whose `%` is formatting, or a float, or an
/// instance with `__mod__`) — `emit_native_mod`'s remainder correction compares
/// the result against `0`, which only types the numeric hook orders can survive.
fn provably_int(e: &Expr, int_names: IntNames) -> bool {
    if crate::stack::compile_overflowed() {
        return false;
    }
    match e.unspanned() {
        Expr::Int(_) => true,
        Expr::Name(n) => int_names.contains(n),
        Expr::UnaryOp(UnOp::Neg | UnOp::Pos, inner) => provably_int(inner, int_names),
        Expr::BinOp(BinOp::Mod, l, r) => {
            native_mod_divisor(r).is_some() && provably_int(l, int_names)
        }
        Expr::BinOp(op, l, r) => {
            native_arith_op(*op).is_some()
                && provably_int(l, int_names)
                && provably_int(r, int_names)
        }
        _ => false,
    }
}

/// What `try_compile_native_range_for` emitted, when it emitted anything.
///
/// A native loop that seeds slots from the namespace guards their types once, in
/// its preamble (`emit_loop_core`). Because a guard can fail, the caller emits a
/// GENERIC copy of the same loop right after the native one — loop versioning —
/// and patches the jumps here: `guard_jumps` land at the start of that copy, and
/// `skip_generic` jumps over it when the native version ran. A loop that seeds
/// nothing from the namespace (every name is a loop variable) needs no guards,
/// no copy, and leaves `skip_generic` `None`.
struct NativeForPlan {
    guard_jumps: Vec<usize>,
    skip_generic: Option<usize>,
}

/// The two operands of `e` when it is a product, for the `(a*b + c) % k` fusion.
fn mul_operands(e: &Expr) -> Option<(&Expr, &Expr)> {
    match e.unspanned() {
        Expr::BinOp(BinOp::Mul, l, r) => Some((l, r)),
        _ => None,
    }
}

/// Whether `e` is a dividend `emit_native_mod` lowers to a FUSED op — `a * b`,
/// `a * b + c`, or `c + a * b`. Must stay in lockstep with that function's
/// match: analysis uses this to decide the dividend needs no integer proof, and
/// that is only sound if emission really does pick a self-flooring fused op.
fn fused_mod_dividend(e: &Expr) -> bool {
    match e.unspanned() {
        Expr::BinOp(BinOp::Mul, _, _) => true,
        Expr::BinOp(BinOp::Add, l, r) => mul_operands(l).is_some() || mul_operands(r).is_some(),
        _ => false,
    }
}

/// The divisor of a natively-lowerable `%`: a literal integer with `|k| >= 2`.
/// `0` is excluded because `Op::Mod` yields `0` where Python raises
/// `ZeroDivisionError`, and `±1` because the result is always `0` anyway and
/// `srem(i64::MIN, -1)` traps in the JIT. See `emit_native_mod`.
fn native_mod_divisor(e: &Expr) -> Option<i64> {
    match literal_int(e) {
        Some(k) if k.abs() >= 2 => Some(k),
        _ => None,
    }
}

/// A literal integer expression (`5` or `-5`), if `e` is one.
fn literal_int(e: &Expr) -> Option<i64> {
    match e.unspanned() {
        Expr::Int(n) => Some(*n),
        Expr::UnaryOp(UnOp::Neg, inner) => match inner.unspanned() {
            Expr::Int(n) => Some(-*n),
            _ => None,
        },
        _ => None,
    }
}

/// If `iter` is `range(a)` / `range(a, b)` / `range(a, b, step)` with `range`
/// named directly, return `(start?, stop, step)`. The step must be a nonzero
/// integer literal (any sign) so the loop's direction is known at compile time;
/// a non-literal step (or a non-`range` call) yields `None` and the loop falls
/// back to the general iterator form.
fn native_range_call(iter: &Expr) -> Option<(Option<&Expr>, &Expr, i64)> {
    let (func, args) = match iter.unspanned() {
        Expr::Call {
            func,
            args,
            keywords,
        } if keywords.is_empty() => (func, args),
        _ => return None,
    };
    match func.unspanned() {
        Expr::Name(n) if n == "range" => {}
        _ => return None,
    }
    match args.len() {
        1 => Some((None, &args[0], 1)),
        2 => Some((Some(&args[0]), &args[1], 1)),
        3 => match literal_int(&args[2]) {
            Some(step) if step != 0 => Some((Some(&args[0]), &args[1], step)),
            _ => None,
        },
        _ => None,
    }
}

fn push_unique(v: &mut Vec<String>, name: &str) {
    if !v.iter().any(|x| x == name) {
        v.push(name.to_string());
    }
}

/// The fusevm comparison op for a Python comparator, for the arithmetic
/// comparisons whose native codegen matches Python integer semantics. `is`/`in`
/// and their negations are not lowered.
fn native_cmp_op(op: CmpOp) -> Option<Op> {
    match op {
        CmpOp::Eq => Some(Op::NumEq),
        CmpOp::Ne => Some(Op::NumNe),
        CmpOp::Lt => Some(Op::NumLt),
        CmpOp::Le => Some(Op::NumLe),
        CmpOp::Gt => Some(Op::NumGt),
        CmpOp::Ge => Some(Op::NumGe),
        _ => None,
    }
}

/// A native-safe loop/branch condition: a single (non-chained) arithmetic
/// comparison of native-safe integer operands, or a native-safe integer
/// expression used for truthiness. Collects the names it reads.
fn native_safe_cond(test: &Expr, reads: &mut Vec<String>, int_names: IntNames) -> bool {
    match test.unspanned() {
        Expr::Compare(lhs, rest) if rest.len() == 1 && native_cmp_op(rest[0].0).is_some() => {
            native_safe_value(lhs, reads, int_names)
                && native_safe_value(&rest[0].1, reads, int_names)
        }
        other => native_safe_value(other, reads, int_names),
    }
}

/// Recursively validate a native for-range nest and collect its `loop_vars`
/// (names bound by a loop), `reads` (names read in bounds/values), and `writes`
/// (names assigned, incl. loop vars). Every statement must be `pass`, a single
/// slot-safe integer `Name = value`, a `+=`/`-=`/`*=` on a `Name`, or a nested
/// `for <name> in range(...)` whose body is itself native-safe — none of which
/// may rebind an enclosing loop variable, and no `break`/`continue`/`else`.
/// Returns `false` on anything else (the whole loop then falls back).
fn analyze_native_tree(
    body: &[Stmt],
    loop_vars: &mut Vec<String>,
    reads: &mut Vec<String>,
    writes: &mut Vec<String>,
    int_names: IntNames,
) -> bool {
    analyze_native_tree_at(body, false, loop_vars, reads, writes, int_names)
}

/// `conditional` is true inside an `if`/`while` body: a `for` there is rejected
/// because its loop variable's slot might never be initialized on a path where
/// the enclosing loop still runs, which would make its namespace write-back leak
/// `Undef`. (A `while` binds no variable, so it may appear conditionally.)
fn analyze_native_tree_at(
    body: &[Stmt],
    conditional: bool,
    loop_vars: &mut Vec<String>,
    reads: &mut Vec<String>,
    writes: &mut Vec<String>,
    int_names: IntNames,
) -> bool {
    for s in body {
        match &s.kind {
            StmtKind::Pass => {}
            StmtKind::Assign { targets, value } => {
                if targets.len() != 1 {
                    return false;
                }
                let name = match targets[0].unspanned() {
                    Expr::Name(n) => n,
                    _ => return false,
                };
                if loop_vars.iter().any(|v| v == name) {
                    return false; // must not rebind a loop variable
                }
                if !native_safe_value(value, reads, int_names) {
                    return false;
                }
                push_unique(writes, name);
            }
            StmtKind::AugAssign { target, op, value } => {
                let name = match target.unspanned() {
                    Expr::Name(n) => n,
                    _ => return false,
                };
                if loop_vars.iter().any(|v| v == name) || native_arith_op(*op).is_none() {
                    return false;
                }
                push_unique(reads, name); // `x op= v` reads x
                if !native_safe_value(value, reads, int_names) {
                    return false;
                }
                push_unique(writes, name);
            }
            StmtKind::If {
                test,
                body: tb,
                orelse,
            } => {
                if !native_safe_cond(test, reads, int_names) {
                    return false;
                }
                if !analyze_native_tree_at(tb, true, loop_vars, reads, writes, int_names)
                    || !analyze_native_tree_at(orelse, true, loop_vars, reads, writes, int_names)
                {
                    return false;
                }
            }
            StmtKind::While {
                test,
                body: wb,
                orelse,
            } => {
                if !orelse.is_empty() || loop_needs_signal(wb) {
                    return false;
                }
                if !native_safe_cond(test, reads, int_names) {
                    return false;
                }
                // A `while` re-tests its condition, so its body is conditional.
                if !analyze_native_tree_at(wb, true, loop_vars, reads, writes, int_names) {
                    return false;
                }
            }
            StmtKind::For {
                target,
                iter,
                body: inner,
                orelse,
                is_async,
            } => {
                if conditional || *is_async || !orelse.is_empty() || loop_needs_signal(inner) {
                    return false; // no conditional/async/for-else/break-continue for
                }
                let tname = match target.unspanned() {
                    Expr::Name(n) => n.clone(),
                    _ => return false,
                };
                let (start, stop, _step) = match native_range_call(iter) {
                    Some(b) => b,
                    None => return false,
                };
                if let Some(e) = start {
                    if !native_safe_value(e, reads, int_names) {
                        return false;
                    }
                }
                if !native_safe_value(stop, reads, int_names) {
                    return false;
                }
                push_unique(loop_vars, &tname);
                push_unique(writes, &tname);
                if !analyze_native_tree_at(inner, false, loop_vars, reads, writes, int_names) {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

/// Collect names read in an expression that are not yet in `defined` — those
/// need their pre-loop namespace value loaded into a slot.
fn reads_needing_load(e: &Expr, defined: &[String], loads: &mut Vec<String>) {
    if crate::stack::compile_overflowed() {
        return;
    }
    match e.unspanned() {
        Expr::Name(n) => {
            if !defined.iter().any(|d| d == n) {
                push_unique(loads, n);
            }
        }
        Expr::UnaryOp(_, inner) => reads_needing_load(inner, defined, loads),
        Expr::BinOp(_, l, r) => {
            reads_needing_load(l, defined, loads);
            reads_needing_load(r, defined, loads);
        }
        Expr::Compare(lhs, rest) => {
            reads_needing_load(lhs, defined, loads);
            for (_, r) in rest {
                reads_needing_load(r, defined, loads);
            }
        }
        _ => {} // int literal (validated native-safe upstream)
    }
}

/// Definite-assignment walk over a native loop body. Appends to `loads` every
/// name READ before it is definitely WRITTEN (so its slot must be seeded from the
/// namespace), and grows `defined` with the names UNCONDITIONALLY assigned by the
/// end of `body`. Writes inside `if`/`while`/`for` bodies are conditional and do
/// NOT escape into `defined` (each is analyzed against a clone), so a slot that a
/// conditional path leaves untouched keeps its seeded value.
fn collect_ns_loads(body: &[Stmt], defined: &mut Vec<String>, loads: &mut Vec<String>) {
    for s in body {
        match &s.kind {
            StmtKind::Pass => {}
            StmtKind::Assign { targets, value } => {
                reads_needing_load(value, defined, loads);
                if let Expr::Name(n) = targets[0].unspanned() {
                    push_unique(defined, n);
                }
            }
            StmtKind::AugAssign { target, value, .. } => {
                if let Expr::Name(n) = target.unspanned() {
                    if !defined.iter().any(|d| d == n) {
                        push_unique(loads, n); // read-modify-write reads first
                    }
                    reads_needing_load(value, defined, loads);
                    push_unique(defined, n);
                }
            }
            StmtKind::If {
                test,
                body: tb,
                orelse,
            } => {
                reads_needing_load(test, defined, loads);
                let mut d1 = defined.clone();
                collect_ns_loads(tb, &mut d1, loads);
                let mut d2 = defined.clone();
                collect_ns_loads(orelse, &mut d2, loads);
            }
            StmtKind::While { test, body: wb, .. } => {
                reads_needing_load(test, defined, loads);
                let mut d = defined.clone();
                collect_ns_loads(wb, &mut d, loads);
            }
            StmtKind::For {
                target,
                iter,
                body: inner,
                ..
            } => {
                if let Some((start, stop, _step)) = native_range_call(iter) {
                    if let Some(e) = start {
                        reads_needing_load(e, defined, loads);
                    }
                    reads_needing_load(stop, defined, loads);
                }
                // The loop var is initialized by the loop; its body is per-iteration
                // (conditional), so writes there don't escape into `defined`.
                let mut d = defined.clone();
                if let Expr::Name(n) = target.unspanned() {
                    push_unique(&mut d, n);
                }
                collect_ns_loads(inner, &mut d, loads);
            }
            _ => {}
        }
    }
}

/// Soundness gate for write-backs: every written name must have a valid slot when
/// its value is stored back — i.e. it is loaded (`loads`), a loop variable
/// (always initialized), or `guard_gated` (a for-range whose write-backs sit
/// behind the empty-range guard, so an unconditionally-`defined` name is also
/// safe). A conditionally-assigned write-first name fails and the loop falls back.
fn native_writebacks_valid(
    writes: &[String],
    loads: &[String],
    defined: &[String],
    loop_vars: &[String],
    guard_gated: bool,
) -> bool {
    writes.iter().all(|w| {
        loads.iter().any(|x| x == w)
            || loop_vars.iter().any(|v| v == w)
            || (guard_gated && defined.iter().any(|d| d == w))
    })
}

/// so it can't be a plain in-chunk jump — the loop uses the `LOOP_BODY`
/// signal path instead. The walk descends through `if`/`try`/`with`/`match`
/// (which share this loop) but NOT into nested `for`/`while`/`def`/`class`
/// (which own their own `break`/`continue`).
/// Whether a function body runs entirely in its own chunk, so it can run as a
/// fusevm frame on its caller's VM: no `try` or `with`, which lower to
/// sub-chunks that leave through control signals (as does a loop whose
/// `break`/`continue` crosses one). A nested `def` or `class` body is a chunk
/// of its own and does not count.
fn stays_in_chunk(body: &[Stmt]) -> bool {
    body.iter().all(|s| match &s.kind {
        StmtKind::Try { .. } | StmtKind::With { .. } => false,
        StmtKind::If { body, orelse, .. }
        | StmtKind::While { body, orelse, .. }
        | StmtKind::For { body, orelse, .. } => stays_in_chunk(body) && stays_in_chunk(orelse),
        StmtKind::Match { cases, .. } => cases.iter().all(|c| stays_in_chunk(&c.body)),
        StmtKind::Expr(_)
        | StmtKind::Assign { .. }
        | StmtKind::AugAssign { .. }
        | StmtKind::AnnAssign { .. }
        | StmtKind::FuncDef { .. }
        | StmtKind::ClassDef { .. }
        | StmtKind::Return(_)
        | StmtKind::Delete(_)
        | StmtKind::Pass
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Import(_)
        | StmtKind::ImportFrom { .. }
        | StmtKind::Global(_)
        | StmtKind::Nonlocal(_)
        | StmtKind::Raise { .. }
        | StmtKind::Assert { .. }
        | StmtKind::TypeAlias { .. }
        | StmtKind::BindTypeParams { .. } => true,
    })
}

fn loop_needs_signal(body: &[Stmt]) -> bool {
    fn scan(stmts: &[Stmt], in_boundary: bool) -> bool {
        stmts.iter().any(|s| match &s.kind {
            StmtKind::Break | StmtKind::Continue => in_boundary,
            StmtKind::If { body, orelse, .. } => {
                scan(body, in_boundary) || scan(orelse, in_boundary)
            }
            StmtKind::Match { cases, .. } => cases.iter().any(|c| scan(&c.body, in_boundary)),
            StmtKind::With { body, .. } => scan(body, true),
            // A nested loop owns the `break`/`continue` in its BODY — but not the
            // ones in its `else`, which runs after that loop is finished and so
            // belong to THIS loop. Missing them left such a jump recorded against
            // this loop while it was emitted inside the nested construct's
            // sub-chunk, and patching that index into the outer chunk panicked
            // the compiler ("index out of bounds" / "patch_jump on non-jump op").
            // `inspect._getmembers` — hence `import inspect`, `dataclasses`, and
            // everything downstream — is exactly this shape.
            StmtKind::For { orelse, .. } | StmtKind::While { orelse, .. } => {
                scan(orelse, in_boundary)
            }
            StmtKind::Try {
                body,
                handlers,
                orelse,
                finalbody,
            } => {
                scan(body, true)
                    || scan(orelse, true)
                    || scan(finalbody, true)
                    || handlers.iter().any(|h| scan(&h.body, true))
            }
            _ => false,
        })
    }
    scan(body, false)
}

// ── constant set displays ────────────────────────────────────────────────────

/// What CPython's optimizer folds a display element to. Only an integer's VALUE
/// is kept: it feeds the size guards on `*`, `**` and `<<`.
enum Folded {
    Int(num_bigint::BigInt),
    Float,
    Other,
}

/// `MAX_INT_SIZE` in CPython's constant folder: an integer result wider than
/// this many bits is left to run time.
const FOLD_MAX_INT_BITS: u64 = 128;

/// The constant CPython 3.14 folds `e` to, or `None` when it stays an
/// expression evaluated at run time.
///
/// Literals, `__debug__`, unary operators on constants, tuples of constants, a
/// conditional whose test is a constant, and binary arithmetic on constants
/// within the folder's limits: `safe_multiply`/`safe_power`/`safe_lshift` refuse
/// an integer result past `MAX_INT_SIZE` bits, and an operation that would raise
/// (`1 // 0`, `1 << -1`, `'a' - 1`) is not folded.
fn fold_constant(e: &Expr) -> Option<Folded> {
    if crate::stack::compile_overflowed() {
        return None;
    }
    use num_bigint::BigInt;
    use num_traits::{Signed, ToPrimitive, Zero};
    Some(match e.unspanned() {
        Expr::Int(n) => Folded::Int(BigInt::from(*n)),
        Expr::BigInt(s) => Folded::Int(BigInt::parse_bytes(s.as_bytes(), 10)?),
        Expr::True => Folded::Int(BigInt::from(1)),
        Expr::False => Folded::Int(BigInt::from(0)),
        Expr::Float(_) => Folded::Float,
        Expr::None | Expr::Ellipsis | Expr::Complex(_) | Expr::Str(_) | Expr::Bytes(_) => {
            Folded::Other
        }
        Expr::Name(n) if n == "__debug__" => Folded::Other,
        Expr::Tuple(xs) => {
            for x in xs {
                fold_constant(x)?;
            }
            Folded::Other
        }
        Expr::UnaryOp(op, x) => match (op, fold_constant(x)?) {
            (UnOp::Not, _) => Folded::Other,
            (UnOp::Neg, Folded::Int(n)) => Folded::Int(-n),
            (UnOp::Pos, Folded::Int(n)) => Folded::Int(n),
            (UnOp::Invert, Folded::Int(n)) => Folded::Int(-n - 1),
            (UnOp::Neg | UnOp::Pos, Folded::Float) => Folded::Float,
            _ => return None,
        },
        Expr::IfExp { test, body, orelse } => {
            let truthy = match test.unspanned() {
                Expr::True => true,
                Expr::False | Expr::None => false,
                Expr::Int(n) => *n != 0,
                _ => return None,
            };
            fold_constant(if truthy { body } else { orelse })?
        }
        Expr::BinOp(op, l, r) => {
            let (l, r) = (fold_constant(l)?, fold_constant(r)?);
            match (l, r) {
                (Folded::Int(a), Folded::Int(b)) => {
                    let bits = |n: &BigInt| n.bits();
                    Folded::Int(match op {
                        BinOp::Add => a + b,
                        BinOp::Sub => a - b,
                        BinOp::BitAnd => a & b,
                        BinOp::BitOr => a | b,
                        BinOp::BitXor => a ^ b,
                        BinOp::Mul => {
                            if !a.is_zero()
                                && !b.is_zero()
                                && bits(&a) + bits(&b) > FOLD_MAX_INT_BITS
                            {
                                return None;
                            }
                            a * b
                        }
                        BinOp::FloorDiv | BinOp::Mod if b.is_zero() => return None,
                        BinOp::FloorDiv => num_integer::Integer::div_floor(&a, &b),
                        BinOp::Mod => num_integer::Integer::mod_floor(&a, &b),
                        BinOp::Div if b.is_zero() => return None,
                        BinOp::Div => return Some(Folded::Float),
                        BinOp::Pow if b.is_negative() => {
                            return if a.is_zero() {
                                None
                            } else {
                                Some(Folded::Float)
                            };
                        }
                        BinOp::Pow => {
                            let w = b.to_u64()?;
                            if !a.is_zero() && w > 0 && bits(&a) > FOLD_MAX_INT_BITS / w {
                                return None;
                            }
                            num_traits::pow(a, usize::try_from(w).ok()?)
                        }
                        BinOp::Shl => {
                            let w = b.to_u64()?;
                            if !a.is_zero()
                                && w > 0
                                && (bits(&a) > FOLD_MAX_INT_BITS
                                    || w > FOLD_MAX_INT_BITS - bits(&a))
                            {
                                return None;
                            }
                            a << w
                        }
                        BinOp::Shr => a >> b.to_u64()?,
                        BinOp::MatMul => return None,
                    })
                }
                (Folded::Int(_) | Folded::Float, Folded::Int(_) | Folded::Float) => match op {
                    BinOp::Add
                    | BinOp::Sub
                    | BinOp::Mul
                    | BinOp::Pow
                    | BinOp::Div
                    | BinOp::FloorDiv
                    | BinOp::Mod => Folded::Float,
                    _ => return None,
                },
                _ => return None,
            }
        }
        _ => return None,
    })
}

/// Whether a set display is one CPython builds from a folded constant: no
/// starred element, at least `MIN_CONST_SEQUENCE_SIZE` (3) and at most
/// `STACK_USE_GUIDELINE` (30) elements, every one a constant. Such a display is
/// `BUILD_SET 0; LOAD_CONST frozenset(...); SET_UPDATE`, whose presized merge
/// gives it a different table — and iteration order — than adding the elements
/// one by one would.
fn is_constant_set_display(items: &[Expr]) -> bool {
    (3..=30).contains(&items.len()) && items.iter().all(|e| fold_constant(e).is_some())
}
