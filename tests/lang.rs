//! Headless language tests: run a Python snippet that binds a global, then read
//! that global's `repr` back from the host. No `python3` required, so these run
//! in CI. Each snippet exercises a distinct language feature end to end
//! (lex → parse → lower → fusevm execute), and the expected value is the value
//! CPython produces for the same program.

use pythonrs::{eval_str, host};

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

// Subscripting a type object (`list[int]`, `dict[str, int]`, a user class) is
// generic parameterization -> a `types.GenericAlias`, not indexing. Gated to the
// self-contained build, which routes through the vendored `types`; the ffi build
// routes through CPython's `types` and is not exercised here.
#[cfg(not(feature = "stdlib-ffi"))]
#[test]
fn generic_subscription_builds_a_genericalias() {
    // `list[int]` is a `types.GenericAlias` carrying origin `list` and args `(int,)`.
    assert_eq!(
        g("x = type(list[int]).__name__ == 'GenericAlias'", "x"),
        "True"
    );
    assert_eq!(g("x = list[int].__origin__ is list", "x"), "True");
    assert_eq!(g("x = list[int].__args__ == (int,)", "x"), "True");
    // Multiple args form a tuple, and every type builds the SAME alias type.
    assert_eq!(g("x = dict[str, int].__args__ == (str, int)", "x"), "True");
    assert_eq!(
        g(
            "import types\nx = type(dict[str, int]) is types.GenericAlias",
            "x"
        ),
        "True",
    );
    // A user class parameterizes ONLY through `__class_getitem__`; when it has
    // one, `__origin__` is the class itself.
    assert_eq!(
        g(
            "import types\n\
             class Box:\n\
             \x20   __class_getitem__ = classmethod(types.GenericAlias)\n\
             x = Box[int].__origin__ is Box",
            "x"
        ),
        "True"
    );
    // A plain class does NOT: being a type is not enough, and CPython names the
    // class in the message rather than its metaclass.
    assert_eq!(
        pythonrs::eval_str("class Box: pass\nx = Box[int]").unwrap_err(),
        "TypeError: type 'Box' is not subscriptable"
    );
    assert_eq!(
        pythonrs::eval_str("x = str[int]").unwrap_err(),
        "TypeError: type 'str' is not subscriptable"
    );
    // A metaclass `__getitem__` makes the class subscriptable as an ordinary
    // indexing operation — it outranks any generic-alias reading.
    assert_eq!(
        g(
            "class Meta(type):\n\
             \x20   def __getitem__(cls, item): return ('meta', item)\n\
             class MC(metaclass=Meta): pass\n\
             x = MC[int]",
            "x"
        ),
        "('meta', <class 'int'>)"
    );
    // A builtin FUNCTION is not a type: subscripting it stays a TypeError.
    // Pinned to CPython 3.14.6's message so a rejection for some OTHER reason
    // (a parse failure, a NameError) cannot satisfy this line.
    assert_eq!(
        pythonrs::eval_str("x = len[0]").expect_err("subscripting len must fail"),
        "TypeError: 'builtin_function_or_method' object is not subscriptable"
    );
    // `tuple[int, ...]` prints the ellipsis in its literal spelling.
    assert_eq!(g("x = repr(tuple[int, ...])", "x"), "'tuple[int, ...]'");
}

// `builtins` importable as a module (self-contained build). functools/operator/
// enum/re all `import builtins`; the ffi build uses CPython's own module.
#[cfg(not(feature = "stdlib-ffi"))]
#[test]
fn builtins_module_exposes_functions_types_exceptions() {
    assert_eq!(g("import builtins\nx = builtins.abs(-5)", "x"), "5");
    assert_eq!(
        g("from builtins import len as L\nx = L([1, 2, 3])", "x"),
        "3"
    );
    assert_eq!(
        g("import builtins\nx = builtins.int('42') == 42", "x"),
        "True"
    );
    assert_eq!(
        g(
            "import builtins\nx = builtins.ValueError.__name__ == 'ValueError'",
            "x"
        ),
        "True",
    );
}

// The unmodified CPython types.py runs on pythonrs's native introspection floor
// (no _types shim): its whole `type(_f.__code__)`-onward derivation block
// succeeds. Gated to the self-contained build (the ffi build uses CPython's).
#[cfg(not(feature = "stdlib-ffi"))]
#[test]
fn faithful_types_module_runs_on_native_primitives() {
    assert_eq!(
        g("import types\nx = types.GenericAlias.__name__", "x"),
        "'GenericAlias'"
    );
    // `types.UnionType` is `typing.Union` as of 3.14, so it reports the typing
    // name — NOT the pre-3.14 `UnionType` — and `types.UnionType` must still be
    // the very type `X | Y` builds.
    assert_eq!(
        g("import types\nx = types.UnionType.__name__", "x"),
        "'Union'"
    );
    assert_eq!(
        g("import types\nx = types.UnionType is type(int | str)", "x"),
        "True"
    );
    for ty in [
        "CodeType",
        "CellType",
        "MappingProxyType",
        "SimpleNamespace",
        "TracebackType",
        "FrameType",
        "WrapperDescriptorType",
        "GetSetDescriptorType",
    ] {
        assert_eq!(
            g(&format!("import types\nx = hasattr(types, {ty:?})"), "x"),
            "True",
            "types.{ty} should be derivable",
        );
    }
    // The rest of the module (PEP 3115 helpers) is intact too.
    assert_eq!(
        g("import types\nx = hasattr(types, 'new_class')", "x"),
        "True"
    );
}

#[test]
fn closure_cells_and_freevars() {
    // A closure exposes its free variables as cells (co_freevars + __closure__).
    let src = "def outer():\n    x = 10\n    y = 20\n    def inner():\n        return x + y\n    \
               return inner\nf = outer()";
    assert_eq!(
        g(&format!("{src}\nz = f.__code__.co_freevars"), "z"),
        "('x', 'y')"
    );
    assert_eq!(g(&format!("{src}\nz = len(f.__closure__)"), "z"), "2");
    assert_eq!(
        g(
            &format!("{src}\nz = sorted(c.cell_contents for c in f.__closure__)"),
            "z"
        ),
        "[10, 20]",
    );
    assert_eq!(
        g(&format!("{src}\nz = type(f.__closure__[0]).__name__"), "z"),
        "'cell'"
    );
    // A `nonlocal` declaration alone makes a name free (even unreferenced).
    let cf =
        "def factory():\n    a = 1\n    def f():\n        nonlocal a\n    return f.__closure__[0]";
    assert_eq!(
        g(&format!("{cf}\nz = type(factory()).__name__"), "z"),
        "'cell'"
    );
    // A non-closure function has __closure__ None.
    assert_eq!(g("def g(): return 1\nz = g.__closure__", "z"), "None");
}

#[test]
fn exception_traceback_and_frame() {
    // A caught exception exposes __traceback__ over the captured frames; each node
    // has a tb_frame. (Faithful types.py derives TracebackType/FrameType here.)
    let src = "try:\n    raise TypeError('boom')\nexcept TypeError as exc:\n    \
               tb = exc.__traceback__\n    x = (type(tb).__name__, type(tb.tb_frame).__name__)";
    assert_eq!(g(src, "x"), "('traceback', 'frame')");
    // A never-propagated exception has no traceback.
    assert_eq!(g("x = TypeError('z').__traceback__", "x"), "None");
}

#[test]
fn introspection_descriptor_types() {
    // The C-level descriptor / mappingproxy types the faithful types.py derives.
    assert_eq!(g("x = type(type.__dict__).__name__", "x"), "'mappingproxy'");
    assert_eq!(
        g("x = type(object.__init__).__name__", "x"),
        "'wrapper_descriptor'"
    );
    assert_eq!(
        g("x = type(object().__str__).__name__", "x"),
        "'method-wrapper'"
    );
    assert_eq!(
        g("x = type(dict.__dict__['fromkeys']).__name__", "x"),
        "'classmethod_descriptor'",
    );
    assert_eq!(
        g("def _f(): pass\nx = type(type(_f).__code__).__name__", "x"),
        "'getset_descriptor'",
    );
    assert_eq!(
        g(
            "def _f(): pass\nx = type(type(_f).__globals__).__name__",
            "x"
        ),
        "'member_descriptor'",
    );
    // A mappingproxy indexes through to its wrapped dict.
    assert_eq!(
        g("x = type(dict.__dict__['fromkeys']).__name__", "x"),
        "'classmethod_descriptor'",
    );
}

/// `dir()` of a builtin type is CPython's full listing — every slot wrapper,
/// classmethod, data attribute and the inherited `object` surface, not just the
/// method table. The expected names are CPython 3.14's `dir(T)`, so a name
/// pythonrs drops (or invents) shows up as the symmetric difference.
#[test]
fn builtin_type_dir_is_cpythons_full_listing() {
    let cases: &[(&str, &str)] = &[
        (
            "int",
            "__abs__ __add__ __and__ __bool__ __ceil__ __class__ __delattr__ __dir__ \
             __divmod__ __doc__ __eq__ __float__ __floor__ __floordiv__ __format__ __ge__ \
             __getattribute__ __getnewargs__ __getstate__ __gt__ __hash__ __index__ __init__ \
             __init_subclass__ __int__ __invert__ __le__ __lshift__ __lt__ __mod__ __mul__ \
             __ne__ __neg__ __new__ __or__ __pos__ __pow__ __radd__ __rand__ __rdivmod__ \
             __reduce__ __reduce_ex__ __repr__ __rfloordiv__ __rlshift__ __rmod__ __rmul__ \
             __ror__ __round__ __rpow__ __rrshift__ __rshift__ __rsub__ __rtruediv__ __rxor__ \
             __setattr__ __sizeof__ __str__ __sub__ __subclasshook__ __truediv__ __trunc__ \
             __xor__ as_integer_ratio bit_count bit_length conjugate denominator from_bytes \
             imag is_integer numerator real to_bytes",
        ),
        (
            "str",
            "__add__ __class__ __contains__ __delattr__ __dir__ __doc__ __eq__ __format__ \
             __ge__ __getattribute__ __getitem__ __getnewargs__ __getstate__ __gt__ __hash__ \
             __init__ __init_subclass__ __iter__ __le__ __len__ __lt__ __mod__ __mul__ __ne__ \
             __new__ __reduce__ __reduce_ex__ __repr__ __rmod__ __rmul__ __setattr__ \
             __sizeof__ __str__ __subclasshook__ capitalize casefold center count encode \
             endswith expandtabs find format format_map index isalnum isalpha isascii \
             isdecimal isdigit isidentifier islower isnumeric isprintable isspace istitle \
             isupper join ljust lower lstrip maketrans partition removeprefix removesuffix \
             replace rfind rindex rjust rpartition rsplit rstrip split splitlines startswith \
             strip swapcase title translate upper zfill",
        ),
        (
            "list",
            "__add__ __class__ __class_getitem__ __contains__ __delattr__ __delitem__ __dir__ \
             __doc__ __eq__ __format__ __ge__ __getattribute__ __getitem__ __getstate__ \
             __gt__ __hash__ __iadd__ __imul__ __init__ __init_subclass__ __iter__ __le__ \
             __len__ __lt__ __mul__ __ne__ __new__ __reduce__ __reduce_ex__ __repr__ \
             __reversed__ __rmul__ __setattr__ __setitem__ __sizeof__ __str__ \
             __subclasshook__ append clear copy count extend index insert pop remove reverse \
             sort",
        ),
        (
            "dict",
            "__class__ __class_getitem__ __contains__ __delattr__ __delitem__ __dir__ __doc__ \
             __eq__ __format__ __ge__ __getattribute__ __getitem__ __getstate__ __gt__ \
             __hash__ __init__ __init_subclass__ __ior__ __iter__ __le__ __len__ __lt__ \
             __ne__ __new__ __or__ __reduce__ __reduce_ex__ __repr__ __reversed__ __ror__ \
             __setattr__ __setitem__ __sizeof__ __str__ __subclasshook__ clear copy fromkeys \
             get items keys pop popitem setdefault update values",
        ),
    ];
    for (ty, names) in cases {
        let src = format!("x = sorted(set('{names}'.split()) ^ set(dir({ty})))");
        assert_eq!(g(&src, "x"), "[]", "dir({ty}) differs from CPython's");
    }
    // The size of every other builtin type's listing, read off CPython 3.14.
    let counts = [
        ("float", 60),
        ("bool", 74),
        ("bytes", 78),
        ("bytearray", 91),
        ("tuple", 35),
        ("set", 57),
        ("frozenset", 44),
        ("complex", 44),
    ];
    for (ty, n) in counts {
        assert_eq!(
            g(&format!("x = len(dir({ty}))"), "x"),
            n.to_string(),
            "len(dir({ty}))"
        );
    }
    // A VALUE lists its type's names: `dir(5)` is `dir(int)`.
    assert_eq!(
        g("x = dir(5) == dir(int) and dir('a') == dir(str)", "x"),
        "True"
    );
}

/// `type()` of a C-level descriptor, slot wrapper or container iterator is a
/// real type object: it reprs as a class, its own type is `type`, calling it is
/// CPython's `cannot create` TypeError, and it is not mistaken for an exception
/// class. Every expected value is CPython 3.14's.
#[test]
fn c_level_descriptor_and_iterator_types_are_type_objects() {
    let slotted = "class C:\n    __slots__ = ('x',)\n";
    assert_eq!(
        g(&format!("{slotted}x = repr(type(C.x))"), "x"),
        "\"<class 'member_descriptor'>\""
    );
    assert_eq!(
        g(&format!("{slotted}x = type(type(C.x)) is type"), "x"),
        "True"
    );
    assert_eq!(
        g(&format!("{slotted}x = isinstance(C.x, Exception)"), "x"),
        "False"
    );
    let cases = [
        ("object.__init__", "wrapper_descriptor"),
        ("int.__add__", "wrapper_descriptor"),
        ("str.upper", "method_descriptor"),
        ("list.append", "method_descriptor"),
        ("dict.__dict__['fromkeys']", "classmethod_descriptor"),
        ("type.__dict__['__name__']", "getset_descriptor"),
        ("(1).__add__", "method-wrapper"),
        ("iter([])", "list_iterator"),
        ("iter('a')", "str_ascii_iterator"),
        ("iter(range(3))", "range_iterator"),
        ("iter({})", "dict_keyiterator"),
        ("reversed([])", "list_reverseiterator"),
        ("iter(lambda: 1, 2)", "callable_iterator"),
    ];
    for (expr, tn) in cases {
        let src = format!(
            "t = type({expr})\n\
             try:\n    t()\n    made = 'made'\n\
             except TypeError as e:\n    made = str(e)\n\
             x = (repr(t), type(t) is type, made)"
        );
        assert_eq!(
            g(&src, "x"),
            format!("(\"<class '{tn}'>\", True, \"cannot create '{tn}' instances\")"),
            "type({expr})"
        );
    }
}

/// The repr of a builtin type's methods follows what the method is BOUND to:
/// a classmethod or static method is bound to the type object (`<built-in
/// method fromkeys of type object at 0x…>`, even when reached through an
/// instance), a slot is a `slot wrapper`, a classmethod descriptor is a
/// `method`, and a module function prints its bare name. CPython 3.14.
#[test]
fn builtin_method_and_function_reprs() {
    // A classmethod's `__self__` is the type: the address is `id(dict)`.
    for (expr, meth, owner) in [
        ("dict.fromkeys", "fromkeys", "dict"),
        ("{}.fromkeys", "fromkeys", "dict"),
        ("int.from_bytes", "from_bytes", "int"),
        ("(5).from_bytes", "from_bytes", "int"),
        ("float.fromhex", "fromhex", "float"),
        ("bytes.fromhex", "fromhex", "bytes"),
        ("str.maketrans", "maketrans", "str"),
    ] {
        let src = format!(
            "r = repr({expr})\n\
             head, addr = r[:-1].rsplit(' ', 1)\n\
             x = (head, int(addr, 16) == id({owner}), type({expr}).__name__)"
        );
        assert_eq!(
            g(&src, "x"),
            format!(
                "('<built-in method {meth} of type object at', True, 'builtin_function_or_method')"
            ),
            "repr({expr})"
        );
    }
    assert_eq!(
        g("import itertools\nx = repr(itertools.chain.from_iterable).startswith('<built-in method from_iterable of type object at 0x')", "x"),
        "True"
    );
    assert_eq!(
        g("x = repr(int.__add__)", "x"),
        "\"<slot wrapper '__add__' of 'int' objects>\""
    );
    assert_eq!(
        g("x = repr(str.upper)", "x"),
        "\"<method 'upper' of 'str' objects>\""
    );
    assert_eq!(
        g("x = repr(dict.__dict__['fromkeys'])", "x"),
        "\"<method 'fromkeys' of 'dict' objects>\""
    );
    // A module-level function names only itself.
    assert_eq!(
        g(
            "import math, time\nx = (repr(math.sqrt), repr(time.time), repr(len))",
            "x"
        ),
        "('<built-in function sqrt>', '<built-in function time>', '<built-in function len>')"
    );
}

/// A slice's repr dispatches each bound's own `__repr__`, and CPython's
/// `slice_repr` takes no recursion guard, so a self-containing slice re-prints
/// once with the marker coming from the list in between. CPython 3.14.
#[test]
fn slice_repr_dispatches_bound_reprs() {
    assert_eq!(
        g(
            "class Idx:\n    def __repr__(self): return 'Idx()'\nx = repr(slice(Idx(), Idx()))",
            "x"
        ),
        "'slice(Idx(), Idx(), None)'"
    );
    assert_eq!(
        g("l = []\ns = slice(l)\nl.append(s)\nx = repr(s)", "x"),
        "'slice(None, [slice(None, [...], None)], None)'"
    );
}

/// PEP 649: `f.__annotate__` is the compiler-generated FUNCTION —
/// `def __annotate__(format, /)` qualified under its owner, answering formats
/// 1 and 2 with a fresh annotations dict and raising a bare
/// `NotImplementedError` above `VALUE_WITH_FAKE_GLOBALS`. Its parameter does
/// not shadow an annotation that names `format`. CPython 3.14.
#[test]
fn function_annotate_is_the_compiled_annotate_function() {
    let f = "def f(x: int) -> str: pass\na = f.__annotate__\n";
    assert_eq!(
        g(
            &format!("{f}x = (type(a).__name__, a.__name__, a.__qualname__, a is f.__annotate__)"),
            "x"
        ),
        "('function', '__annotate__', 'f.__annotate__', True)"
    );
    assert_eq!(
        g(&format!("{f}x = (a(1), a(2) == a(1), a(1) is a(1))"), "x"),
        "({'x': <class 'int'>, 'return': <class 'str'>}, True, False)"
    );
    for fmt in [3, 4] {
        assert_eq!(
            g(&format!("{f}try:\n    a({fmt})\n    x = 'returned'\nexcept NotImplementedError as e:\n    x = e.args"), "x"),
            "()",
            "format {fmt}"
        );
    }
    assert_eq!(
        g(
            "class C:\n    def m(self, y: 'C'): pass\nx = C.m.__annotate__.__qualname__",
            "x"
        ),
        "'C.m.__annotate__'"
    );
    assert_eq!(
        g("def outer():\n    def inner(z: int): pass\n    return inner\nx = outer().__annotate__.__qualname__", "x"),
        "'outer.<locals>.inner.__annotate__'"
    );
    assert_eq!(
        g(
            "def h(x: format): pass\nx = h.__annotations__['x'] is format",
            "x"
        ),
        "True"
    );
    assert_eq!(
        g(
            "def u(): pass\nx = (u.__annotate__, (lambda: 0).__annotate__)",
            "x"
        ),
        "(None, None)"
    );
}

/// The annotate function binds its argument as `.format` (above: the
/// annotation `format` is the builtin), yet its code object names that local
/// `format` — CPython 3.14's `codegen_finish_annotations_scope` rewrites
/// `co_localsplusnames[0]` — so the posonly signature reads `(format, /)`.
#[test]
fn annotate_code_names_its_parameter_format() {
    let f = "def f(x: format) -> str: pass\nc = f.__annotate__.__code__\n";
    assert_eq!(
        g(
            &format!("{f}x = (c.co_varnames, c.co_argcount, c.co_posonlyargcount, c.co_nlocals)"),
            "x"
        ),
        "(('format',), 1, 1, 1)"
    );
    assert_eq!(
        g(&format!("{f}x = f.__annotations__['x'] is format"), "x"),
        "True"
    );
}

#[test]
fn simplenamespace_and_sys_implementation() {
    // sys.implementation is a native SimpleNamespace; its type is what the
    // faithful types.py binds as SimpleNamespace.
    assert_eq!(
        g("import sys\nx = type(sys.implementation).__name__", "x"),
        "'SimpleNamespace'",
    );
    assert_eq!(
        g("import sys\nx = sys.implementation.name", "x"),
        "'pythonrs'"
    );
    // Constructible from the type, repr as namespace(...), attributes mutable.
    assert_eq!(
        g(
            "import sys\nSN = type(sys.implementation)\nn = SN(a=1, b=2)\nx = repr(n)",
            "x"
        ),
        "'namespace(a=1, b=2)'",
    );
    assert_eq!(
        g(
            "import sys\nSN = type(sys.implementation)\nn = SN(a=1)\nn.b = 5\nx = n.a + n.b",
            "x"
        ),
        "6",
    );
}

#[test]
fn pep604_union_type() {
    // `X | Y` on types builds a native types.UnionType (used in annotations and
    // isinstance across the faithful stdlib).
    assert_eq!(g("x = int | str", "x"), "int | str");
    // 3.14 merged the PEP 604 type into `typing.Union`: the name is `Union`, the
    // module is `typing`, and messages spell it `'typing.Union' object …`. The
    // pre-3.14 `builtins.UnionType` spelling is gone.
    assert_eq!(
        g(
            "T = type(int | str)\nx = (T.__name__, T.__qualname__, T.__module__)",
            "x"
        ),
        "('Union', 'Union', 'typing')"
    );
    assert_eq!(
        g("x = repr(type(int | str))", "x"),
        "\"<class 'typing.Union'>\""
    );
    assert_eq!(
        eval_str("x = (int | str)()").unwrap_err(),
        "TypeError: 'typing.Union' object is not callable"
    );
    assert_eq!(g("x = int | None", "x"), "int | None");
    assert_eq!(
        g("x = (int | str | float).__args__", "x"),
        "(<class 'int'>, <class 'str'>, <class 'float'>)",
    );
    assert_eq!(g("x = isinstance(5, int | str)", "x"), "True");
    assert_eq!(g("x = isinstance(1.5, int | str)", "x"), "False");
    assert_eq!(g("x = isinstance(None, int | None)", "x"), "True");
    // Duplicate members dedupe; a lone member collapses to the type itself.
    assert_eq!(g("x = int | int is int", "x"), "True");
}

#[test]
fn function_code_object_co_attributes() {
    // Native code object: argcounts, varnames, flags derived from the FuncDef,
    // matching CPython exactly (needed by inspect/functools/dataclasses/types).
    let sig = "def f(a, b, /, c, *args, d, **kw):\n    x = 1\n    return x\n";
    assert_eq!(g(&format!("{sig}y = f.__code__.co_name"), "y"), "'f'");
    assert_eq!(g(&format!("{sig}y = f.__code__.co_argcount"), "y"), "3");
    assert_eq!(
        g(&format!("{sig}y = f.__code__.co_posonlyargcount"), "y"),
        "2"
    );
    assert_eq!(
        g(&format!("{sig}y = f.__code__.co_kwonlyargcount"), "y"),
        "1"
    );
    assert_eq!(
        g(&format!("{sig}y = f.__code__.co_varnames"), "y"),
        "('a', 'b', 'c', 'd', 'args', 'kw', 'x')",
    );
    assert_eq!(
        g("def f(): pass\ny = type(f.__code__).__name__", "y"),
        "'code'"
    );
    // co_flags: OPTIMIZED|NEWLOCALS = 0x3 for a plain function. CO_NOFREE (0x40)
    // is NOT part of it — `dis.COMPILER_FLAG_NAMES` still names the bit, but
    // 3.14's compiler never sets it, so a non-closure reports 3, not 67.
    assert_eq!(g("def f(): pass\ny = f.__code__.co_flags", "y"), "3");
    // …and a closure reports 19, not 3: what actually distinguishes a nested
    // function is CO_NESTED (0x10), which is set for BOTH the closure and the
    // free-variable-less function beside it.
    assert_eq!(
        g(
            "def o():\n    z = 1\n    def cl(): return z\n    def nf(): pass\n\
             \x20   return cl, nf\ncl, nf = o()\ny = (cl.__code__.co_flags, nf.__code__.co_flags)",
            "y"
        ),
        "(19, 19)"
    );
    // CO_METHOD (0x8000000), new in 3.14, marks a function defined directly in a
    // class body — including a lambda, and including one nested in a function
    // (which is then NESTED|METHOD).
    assert_eq!(
        g(
            "class C:\n    def m(self): pass\n    lam = lambda self: 0\n\
             y = (C.m.__code__.co_flags, C.lam.__code__.co_flags)",
            "y"
        ),
        "(134217731, 134217731)"
    );
    assert_eq!(
        g(
            "def o():\n    class D:\n        def m(self): pass\n    return D\n\
             y = o().m.__code__.co_flags",
            "y"
        ),
        "134217747"
    );
    // CO_HAS_DOCSTRING (0x4000000) is set when the body opens with a string.
    assert_eq!(
        g("def d():\n    'doc'\ny = d.__code__.co_flags", "y"),
        "67108867"
    );
    assert_eq!(
        g(
            "def g():\n    yield 1\ny = g.__code__.co_flags & 0x20 != 0",
            "y"
        ),
        "True"
    );
    assert_eq!(
        g(
            "async def c(): pass\ny = c.__code__.co_flags & 0x80 != 0",
            "y"
        ),
        "True"
    );
}

#[test]
fn function_docstring_is_dunder_doc() {
    // The body's first bare string literal is `__doc__`; absent one, `__doc__` is
    // None (present as an attribute, never an AttributeError).
    assert_eq!(
        g("def f():\n    'the doc'\n    return 1\nx = f.__doc__", "x"),
        "'the doc'"
    );
    assert_eq!(g("def g():\n    return 2\nx = g.__doc__", "x"), "None");
    // A non-string first statement is not a docstring.
    assert_eq!(g("def h():\n    42\nx = h.__doc__", "x"), "None");
}

#[test]
fn delattr_on_class_and_namespace() {
    // delattr removes a class attribute (only instances worked before) and a
    // SimpleNamespace attribute.
    assert_eq!(
        g(
            "class C: pass\nC.x = 5\ndelattr(C, 'x')\nx = hasattr(C, 'x')",
            "x"
        ),
        "False"
    );
    assert_eq!(
        g(
            "import sys\nSN = type(sys.implementation)\nn = SN(a=1)\ndel n.a\nx = hasattr(n, 'a')",
            "x"
        ),
        "False",
    );
}

#[test]
fn metaclass_super_new_is_static() {
    // super().__new__ inside a metaclass __new__ passes the class explicitly (no
    // extra bound receiver -> right arg count), and zero-arg super() there resolves
    // against that first argument. This is what let _collections_abc's ABCMeta run.
    let src = "class Meta(type):\n    def __new__(mcls, name, bases, ns):\n        \
               cls = super().__new__(mcls, name, bases, ns)\n        cls.tag = 'made'\n        \
               return cls\nclass C(metaclass=Meta): pass\nx = C.tag";
    assert_eq!(g(src, "x"), "'made'");
}

#[test]
fn isinstance_of_type_for_type_objects() {
    // Every type object is an instance of `type` -- incl. the coroutine/generator/
    // iterator types the stdlib registers with ABCs; functions and unbound
    // methods are not.
    assert_eq!(
        g("def _c(): pass\nx = isinstance(type(_c), type)", "x"),
        "True"
    );
    assert_eq!(g("x = isinstance(type(iter([])), type)", "x"), "True");
    assert_eq!(g("x = isinstance(int, type)", "x"), "True");
    assert_eq!(g("class C: pass\nx = isinstance(C, type)", "x"), "True");
    assert_eq!(g("x = isinstance(len, type)", "x"), "False");
    assert_eq!(g("x = isinstance(str.upper, type)", "x"), "False");
    assert_eq!(g("x = isinstance(5, type)", "x"), "False");
}

/// `property.__name__` — the attribute the property was bound to. Added in
/// CPython 3.13, so it cannot live in tests/data/parity_probes.py: that corpus
/// is compared against any reference from 3.9 on and a 3.12 `python3` has no
/// such attribute at all. Pinned here, where the answer is asserted directly.
#[test]
fn property_name_is_the_attribute_it_was_bound_to() {
    // The decorated form takes the decorated function's name…
    assert_eq!(
        g(
            "class C:\n    @property\n    def x(self): return 1\nx = C.x.__name__",
            "x"
        ),
        "'x'"
    );
    // …and the constructed form takes the class attribute it is assigned to,
    // not the name of the getter passed in.
    assert_eq!(
        g(
            "def get_v(self): return 'bare'\nclass C:\n    y = property(get_v)\nx = C.y.__name__",
            "x"
        ),
        "'y'"
    );
}

/// A `slice` is hashable and richly comparable — CPython 3.12 made slices
/// hashable, so a slice is a legal dict key and set member, and two slices with
/// equal bounds are equal.
///
/// Not in tests/data/parity_probes.py: that corpus is compared against any
/// reference from CPython 3.9 on, and on 3.9-3.11 every construction below is a
/// `TypeError`. The answers are pinned here instead.
///
/// The hash numbers are CPython 3.14.7's own, read from
/// `/opt/homebrew/bin/python3` under `PYTHONHASHSEED=0`.
#[test]
fn a_slice_is_hashable_and_compares_by_its_bounds() {
    // Equality is the bounds tuple's, and an omitted bound IS `None`.
    assert_eq!(g("x = slice(1, 2) == slice(1, 2)", "x"), "True");
    assert_eq!(g("x = slice(1, 2) == slice(1, 2, None)", "x"), "True");
    assert_eq!(g("x = slice(1, 2) == slice(1, 3)", "x"), "False");
    // Ordering too, element by element.
    assert_eq!(g("x = slice(1, 2) < slice(1, 3)", "x"), "True");
    assert_eq!(g("x = slice(2, 2) > slice(1, 3)", "x"), "True");
    // Equal-but-distinct slices find each other in a sequence.
    assert_eq!(g("x = slice(1, 2) in [slice(1, 2)]", "x"), "True");

    // A slice hashes like its bounds run through the tuple accumulator WITHOUT
    // the length-mangling step, so it is never the tuple's own hash.
    assert_eq!(g("x = hash(slice(1, 2, 3))", "x"), "-2340833382717974474");
    assert_eq!(g("x = hash(slice(1, 2))", "x"), "-2178470213028018262");
    assert_eq!(
        g("x = hash(slice(1, 2, 3)) == hash((1, 2, 3))", "x"),
        "False"
    );

    // As a dict key: the literal, the STATEMENT store (which used to be taken
    // for a slice assignment and raise before the key ever reached the dict),
    // the read back, and the delete.
    assert_eq!(g("x = {slice(1, 2): 'v'}[slice(1, 2)]", "x"), "'v'");
    assert_eq!(
        g("d = {}\nd[slice(1, 2)] = 'v'\nx = d[slice(1, 2)]", "x"),
        "'v'"
    );
    assert_eq!(
        g("d = {slice(1, 2): 'v'}\ndel d[slice(1, 2)]\nx = d", "x"),
        "{}"
    );
    // A slice and the tuple of its bounds are NOT the same key.
    assert_eq!(
        g("x = len({slice(1, 2, 3): 'a', (1, 2, 3): 'b'})", "x"),
        "2"
    );
    // As a set member, equal slices collapse.
    assert_eq!(
        g("x = len({slice(1, 2), slice(1, 2), slice(1, 3)})", "x"),
        "2"
    );
    // An unhashable BOUND still makes the slice unhashable.
    assert!(pythonrs::eval_str("x = {slice([], 1): 1}").is_err());

    // Sequences keep splicing: the receiver, not the index, decides.
    assert_eq!(g("L = [1, 2, 3, 4]\nL[1:3] = [7]\nx = L", "x"), "[1, 7, 4]");
    assert_eq!(g("L = [1, 2, 3]\ndel L[0:2]\nx = L", "x"), "[3]");
    assert_eq!(g("x = [1, 2, 3, 4][slice(1, 3)]", "x"), "[2, 3]");
}

/// `range` and a read-only `memoryview` are hashable (`range_hash`,
/// `memory_hash`); both raised `TypeError: unhashable type: 'object'`.
///
/// A range hashes as the tuple `(len, start, step)` with `None` for what does
/// not decide the sequence, so equal ranges key equal, yet a range is never the
/// same key as that tuple. A memoryview hashes and compares as the bytes it
/// shows, so it shares `bytes`' key; a writable one refuses. Every expectation
/// is python3.14's (range hashes are seed-independent: a tuple of ints).
#[test]
fn range_and_readonly_memoryview_are_hashable() {
    assert_eq!(g("x = hash(range(1, 10, 2))", "x"), "-8580228179051518038");
    assert_eq!(g("x = hash(range(5, 5))", "x"), "2676694398852732306");
    assert_eq!(
        g("x = hash(range(2**70, 2**71, 3))", "x"),
        "-5630244664538985369"
    );
    assert_eq!(
        g(
            "x = {range(0): 'a', range(3, 3): 'b', range(1, 2, 5): 'c', \
             range(1, 3, 9): 'd', (5, 1, 2): 't', range(1, 10, 2): 'r'}",
            "x"
        ),
        "{range(0, 0): 'b', range(1, 2, 5): 'd', (5, 1, 2): 't', range(1, 10, 2): 'r'}"
    );
    assert_eq!(
        g(
            "x = (hash(memoryview(b'ab')) == hash(b'ab'), len({b'ab', memoryview(b'ab')}), \
             hash(memoryview(b'abcd')[1:3]) == hash(b'bc'), {memoryview(b'x'): 1}[b'x'])",
            "x"
        ),
        "(True, 1, True, 1)"
    );
    assert_eq!(
        g(
            "try:\n    hash(memoryview(bytearray(b'a')))\nexcept ValueError as e:\n    x = str(e)",
            "x"
        ),
        "'cannot hash writable memoryview object'"
    );
    assert_eq!(
        g(
            "m = memoryview(b'a')\nm.release()\ntry:\n    hash(m)\nexcept ValueError as e:\n    x = str(e)",
            "x"
        ),
        "'operation forbidden on released memoryview object'"
    );
}

/// `memory_hash` caches its number on the view (`self->hash`) and consults the
/// cache before the released check, so a view hashed while live keeps
/// hashing — and keeps working as a dict key — after `release()`. pythonrs
/// recomputed every time and raised `operation forbidden on released
/// memoryview object` for it. Expectations are python3.14's.
#[test]
fn memoryview_hash_survives_release_once_computed() {
    assert_eq!(
        g(
            "m = memoryview(b'abc')\nh = hash(m)\nm.release()\n\
             s = memoryview(b'abcd')[1:3]\nhs = hash(s)\ns.release()\n\
             x = (hash(m) == h == hash(b'abc'), {m: 1}[m], hash(s) == hs == hash(b'bc'))",
            "x"
        ),
        "(True, 1, True)"
    );
}

#[test]
fn function_attributes() {
    // Functions carry a writable attribute dict (abc's __isabstractmethod__,
    // functools.wraps, decorators).
    assert_eq!(
        g(
            "def f(): pass\nf.__isabstractmethod__ = True\nx = f.__isabstractmethod__",
            "x"
        ),
        "True",
    );
    // …but a function that was never marked has no such attribute at all: the
    // slot belongs to `staticmethod`/`classmethod`/`property`, not to
    // `function`. `abc` reads it with a `getattr(…, False)` default precisely
    // because of this, so answering False here would hide the real shape.
    assert_eq!(
        eval_str("def g(): pass\nx = g.__isabstractmethod__").unwrap_err(),
        "AttributeError: 'function' object has no attribute '__isabstractmethod__'"
    );
    assert_eq!(
        g(
            "def g(): pass\nx = staticmethod(g).__isabstractmethod__",
            "x"
        ),
        "False"
    );
    assert_eq!(
        g(
            "def g(): pass\nx = classmethod(g).__isabstractmethod__",
            "x"
        ),
        "False"
    );
    assert_eq!(
        g("def g(): pass\nx = property(g).__isabstractmethod__", "x"),
        "False"
    );
    assert_eq!(g("def f(): pass\nf.tag = 42\nx = f.tag", "x"), "42");
    assert_eq!(
        g("def f(): pass\nf.a = 1\nf.b = 2\nx = f.__dict__", "x"),
        "{'a': 1, 'b': 2}"
    );
}

#[test]
fn string_module_and_string_formatter() {
    // Native _string (formatter_parser/formatter_field_name_split) lets the
    // string package + string.Formatter run.
    assert_eq!(g("import string\nx = string.digits", "x"), "'0123456789'");
    assert_eq!(
        g(
            "import string\nx = string.Formatter().format('{0} {name}', 'hi', name='world')",
            "x"
        ),
        "'hi world'",
    );
    assert_eq!(
        g(
            "import _string\nx = list(_string.formatter_parser('a{0}b'))",
            "x"
        ),
        "[('a', '0', '', None), ('b', None, None, None)]",
    );
    assert_eq!(
        g(
            "import _string\nx = _string.formatter_field_name_split('0.name[1]')[0]",
            "x"
        ),
        "0",
    );
}

#[test]
fn nested_fstrings_pep701() {
    // PEP 701: an f-string may nest same-quote f-strings inside its fields.
    assert_eq!(
        g("d = 'dec'\nx = f'{f' {d}' if d else ''} tail'", "x"),
        "' dec tail'"
    );
    assert_eq!(g("x = f'{f'{f'{1 + 1}'}'}'", "x"), "'2'");
    assert_eq!(g("w = 5\nx = f'{f'{w}'.rjust(3)}|'", "x"), "'  5|'");
    // Regular f-strings (conversions, format specs) are unaffected.
    assert_eq!(
        g("n = 'x'\nx = f'{n} = {1 + 2:03d} {n!r}'", "x"),
        "\"x = 003 'x'\""
    );
}

#[test]
fn object_dunder_methods() {
    // Universal object dunders are reachable as bound methods (the stdlib uses
    // e.g. cache.__len__ directly).
    assert_eq!(g("x = {'a': 1}.__len__()", "x"), "1");
    assert_eq!(g("x = [1, 2, 3].__getitem__(1)", "x"), "2");
    assert_eq!(g("x = 'abcd'.__len__()", "x"), "4");
    assert_eq!(g("x = (1, 2, 3).__contains__(2)", "x"), "True");
    // functools.lru_cache uses cache.__len__ internally.
    assert_eq!(
        g(
            "import functools\n@functools.cache\ndef f(n): return n * n\nx = f(6) + f(6)",
            "x"
        ),
        "72",
    );
}

// The os module imports and works on the self-contained build (native posix +
// the circular-import / sys.modules / __new__ fixes it needs). Gated to no-ffi.
#[cfg(not(feature = "stdlib-ffi"))]
#[test]
fn os_module_self_contained() {
    assert_eq!(g("import os\nx = type(os.getcwd()).__name__", "x"), "'str'");
    assert_eq!(g("import os\nx = os.sep", "x"), "'/'");
    assert_eq!(
        g("import os\nx = os.path.join('a', 'b', 'c')", "x"),
        "'a/b/c'"
    );
    assert_eq!(
        g("import os\nx = os.path.basename('/x/y.txt')", "x"),
        "'y.txt'"
    );
    assert_eq!(g("import os\nx = os.getpid() > 0", "x"), "True");
    assert_eq!(g("import os\nx = 'PATH' in os.environ", "x"), "True");
    // `st_size >= 0` is true for any non-negative number, including a stub that
    // always answers 0 — it could not distinguish a real stat from no stat at
    // all. Size a file this test WRITES, so the exact byte count is known.
    assert_eq!(
        g(
            "import os\n\
             p = os.path.join(os.environ.get('TMPDIR', '/tmp'), 'pyrs-stat-%d.bin' % os.getpid())\n\
             f = open(p, 'wb')\n\
             f.write(b'0123456789')\n\
             f.close()\n\
             st = os.stat(p)\n\
             x = (st.st_size, st[6], os.path.getsize(p), os.stat('.').st_size > 0)\n\
             os.remove(p)",
            "x"
        ),
        "(10, 10, 10, True)"
    );
    assert_eq!(g("import contextlib\nx = 1", "x"), "1");
}

// The faithful CPython `enum` stdlib runs self-contained on pythonrs's own VM:
// the metaclass machinery (`__prepare__`, `__set_name__`/`_proto_member`,
// `__init_subclass__`, metaclass `__iter__`, `_simple_enum`) all resolve
// natively. Output is bit-faithful to CPython 3.14.
#[cfg(not(feature = "stdlib-ffi"))]
#[test]
fn enum_module_self_contained() {
    // Plain Enum: repr, member iteration, value lookup.
    let e = "import enum\nclass C(enum.Enum):\n    RED = 1\n    GREEN = 2\n";
    assert_eq!(g(&format!("{e}x = repr(C.RED)"), "x"), "'<C.RED: 1>'");
    assert_eq!(
        g(&format!("{e}x = [m.name for m in C]"), "x"),
        "['RED', 'GREEN']"
    );
    assert_eq!(g(&format!("{e}x = C(2).name"), "x"), "'GREEN'");
    // IntEnum: `str` is the int value (3.11+ ReprEnum behavior), arithmetic works.
    let n = "import enum\nclass N(enum.IntEnum):\n    ONE = 1\n    TWO = 2\n";
    assert_eq!(g(&format!("{n}x = str(N.ONE)"), "x"), "'1'");
    assert_eq!(g(&format!("{n}x = N.TWO + 1"), "x"), "3");
    // IntFlag: bitwise combine, composite repr, membership.
    let p = "import enum\nclass P(enum.IntFlag):\n    R = 4\n    W = 2\n    X = 1\n";
    assert_eq!(g(&format!("{p}x = (P.R | P.W).value"), "x"), "6");
    assert_eq!(g(&format!("{p}x = repr(P.R | P.W)"), "x"), "'<P.R|W: 6>'");
    assert_eq!(g(&format!("{p}x = P.R in (P.R | P.W)"), "x"), "True");
    // StrEnum: members are strings.
    let s = "import enum\nclass S(enum.StrEnum):\n    A = 'aa'\n";
    assert_eq!(g(&format!("{s}x = S.A == 'aa'"), "x"), "True");
}

// A function is a non-data descriptor: `f.__get__(obj, cls)` binds it as a
// method (`hasattr(f, '__get__')` is True, `__set__`/`__delete__` are not) — enum
// relies on this to tell members from methods.
#[cfg(not(feature = "stdlib-ffi"))]
#[test]
fn function_is_descriptor() {
    assert_eq!(
        g("def f(self): return 1\nx = hasattr(f, '__get__')", "x"),
        "True"
    );
    assert_eq!(
        g("def f(self): return 1\nx = hasattr(f, '__set__')", "x"),
        "False"
    );
    let bind = "def f(self): return self + 1\nclass C: pass\nc = C()\nx = f.__get__(5, int)()";
    assert_eq!(g(bind, "x"), "6");
}

// `obj.__class__(args)` — a data attribute invoked as a call — constructs an
// instance of the object's class (compiled as a method call; `__class__`
// resolves to the class, then constructs). Used by enum's `Flag.__or__`.
#[test]
fn class_attr_call_constructs() {
    let src = "class I(int):\n    def dup(self):\n        return self.__class__(int(self) * 2)\nx = int(I(4).dup())";
    assert_eq!(g(src, "x"), "8");
}

// Native `math` combinatorics/accumulation functions, bignum-exact and matching
// CPython 3.14. Common in third-party packages (more-itertools, packaging).
#[test]
fn math_comb_perm_fsum_prod() {
    assert_eq!(g("import math\nx = math.comb(5, 2)", "x"), "10");
    assert_eq!(g("import math\nx = math.comb(3, 5)", "x"), "0"); // k > n
    assert_eq!(
        g("import math\nx = math.comb(50, 25)", "x"),
        "126410606437752"
    );
    assert_eq!(g("import math\nx = math.perm(5, 2)", "x"), "20");
    assert_eq!(g("import math\nx = math.perm(4)", "x"), "24"); // perm(n) == n!
    assert_eq!(g("import math\nx = math.prod([1, 2, 3, 4])", "x"), "24");
    assert_eq!(g("import math\nx = math.prod([])", "x"), "1");
    assert_eq!(
        g("import math\nx = round(math.fsum([0.1] * 10), 10)", "x"),
        "1.0"
    );
}

// `atexit` registers cleanup callbacks that run LIFO at shutdown. `register`
// returns the callback (usable as a decorator); `_run_exitfuncs` runs and drains
// them; `unregister` removes by identity. (At-shutdown firing is exercised by the
// `-c`/file entry point, not the `eval_str` test path.)
#[cfg(not(feature = "stdlib-ffi"))]
#[test]
fn atexit_callbacks() {
    let src = "\
import atexit
log = []
atexit.register(lambda: log.append('a'))
b = atexit.register(lambda: log.append('b'))
atexit.unregister(b)
atexit.register(lambda: log.append('c'))
n = atexit._ncallbacks()
atexit._run_exitfuncs()
x = (n, log, atexit._ncallbacks())";
    // 2 registered (b removed), run LIFO (c before a), drained to 0.
    assert_eq!(g(src, "x"), "(2, ['c', 'a'], 0)");
}

// A user class exposes `__module__` (its defining module) and, with no
// annotations, `__annotations__ == {}` (not an AttributeError) — CPython
// semantics that typing.py's `_get_protocol_attrs` depends on. `Generic[T]`
// builds a generic alias.
#[cfg(not(feature = "stdlib-ffi"))]
#[test]
fn class_dunders_and_generic_subscript() {
    assert_eq!(g("class C: pass\nx = C.__annotations__", "x"), "{}");
    assert_eq!(g("class C: pass\nx = C.__module__", "x"), "'__main__'");
    assert_eq!(
        g(
            "import collections\nx = collections.Counter.__module__",
            "x"
        ),
        "'collections'"
    );
    let gen =
        "from _typing import Generic, TypeVar\nT = TypeVar('T')\nx = type(Generic[T]).__name__";
    assert_eq!(g(gen, "x"), "'GenericAlias'");
}

// The FULL vendored `collections` runs (via a native `_collections` arm exposing
// the container accelerators as type objects), so ChainMap/Counter/OrderedDict/
// namedtuple/UserList/UserDict all come from the faithful pure-Python source and
// match CPython 3.14.
#[cfg(not(feature = "stdlib-ffi"))]
#[test]
fn collections_full_vendored() {
    assert_eq!(
        g(
            "import collections\nx = collections.Counter('aabbbc').most_common(2)",
            "x"
        ),
        "[('b', 3), ('a', 2)]"
    );
    assert_eq!(
        g(
            "import collections\nx = dict(collections.ChainMap({'a': 1}, {'a': 2, 'b': 3}))",
            "x"
        ),
        "{'a': 1, 'b': 3}",
    );
    let nt =
        "import collections\nP = collections.namedtuple('P', ['x', 'y'])\nx = P(1, 2)._asdict()";
    assert_eq!(g(nt, "x"), "{'x': 1, 'y': 2}");
    assert_eq!(
        g(
            "import collections\nx = list(collections.UserList([1, 2]) + [3])",
            "x"
        ),
        "[1, 2, 3]"
    );
}

// `eval`/`exec` with an explicit globals namespace runs in a scope where a
// function/lambda it defines captures that namespace (namedtuple's eval'd
// `__new__` reads `_tuple_new` from the namespace when later called).
#[test]
fn eval_globals_captured_by_defined_fn() {
    let src = "ns = {'_mul': lambda a: a * 3}\nf = eval('lambda n: _mul(n)', ns)\nx = f(7)";
    assert_eq!(g(src, "x"), "21");
}

// A builtin-subclass instance delegates to its native payload when a base method
// is BOUND to a name (`g = d.get`) and when the instance is passed to
// `zip`/`map`/`dict` (payload iteration / the keys() mapping protocol).
#[test]
fn builtin_subclass_delegation() {
    // Bound base method resolves through the payload.
    let bind = "class D(dict):\n    pass\nd = D(); d['a'] = 1\ng = d.get\nx = (g('a'), g('z', 9))";
    assert_eq!(g(bind, "x"), "(1, 9)");
    // A tuple subclass passed to zip iterates its payload.
    let z = "class T(tuple):\n    pass\nt = tuple.__new__(T, (1, 2))\nx = dict(zip(['a', 'b'], t))";
    assert_eq!(g(z, "x"), "{'a': 1, 'b': 2}");
    // dict() over a user mapping uses keys()+__getitem__.
    let m = "class M:\n    def keys(self):\n        return ['x']\n    def __getitem__(self, k):\n        return k.upper()\nx = dict(M())";
    assert_eq!(g(m, "x"), "{'x': 'X'}");
}

// `import a.b` binds the TOP package `a` (not the leaf), and importing a dotted
// name pulls its parent packages first — so `import os.path` gives the `os`
// module with `os.path` reachable, and `import collections.abc` works via the
// alias its parent registers.
#[cfg(not(feature = "stdlib-ffi"))]
#[test]
fn dotted_import_binds_top_package() {
    assert_eq!(
        g("import os.path\nx = os.path.join('a', 'b')", "x"),
        "'a/b'"
    );
    assert_eq!(g("import os.path\nx = type(os).__name__", "x"), "'module'");
    assert_eq!(
        g(
            "import collections.abc\nx = collections.abc.Mapping.__name__",
            "x"
        ),
        "'Mapping'",
    );
}

// `super().__setattr__(name, value)` (and `__delattr__`) bottom out at object's
// implementations — the plain instance-dict ops. typing's `_GenericAlias`
// relies on this.
#[test]
fn super_setattr_reaches_object() {
    let src = "\
class Guard:
    def __setattr__(self, k, v):
        super().__setattr__(k, v.upper() if isinstance(v, str) else v)
g = Guard()
g.name = 'abc'
g.n = 5
x = (g.name, g.n)";
    assert_eq!(g(src, "x"), "('ABC', 5)");
}

// A builtin type object reports `builtins` as its `__module__` and its name as
// `__qualname__` (typing's deprecated-alias machinery reads both).
#[test]
fn builtin_type_module_qualname() {
    assert_eq!(g("x = list.__module__", "x"), "'builtins'");
    assert_eq!(g("x = dict.__qualname__", "x"), "'dict'");
}

// A `TypeVar`/`ParamSpec`/`TypeVarTuple` from the native `_typing` core exposes
// the dunder attributes typing.py reads, and is hashable (usable in sets/dicts).
#[cfg(not(feature = "stdlib-ffi"))]
#[test]
fn typing_type_var_core() {
    let src = "import _typing\nT = _typing.TypeVar('T', bound=int)\n\
               x = (T.__name__, T.__bound__.__name__, T.__covariant__, type(T).__name__)";
    assert_eq!(g(src, "x"), "('T', 'int', False, 'TypeVar')");
    assert_eq!(
        g(
            "import _typing\nT = _typing.TypeVar('T')\nx = len({T, T, _typing.TypeVar('T')})",
            "x"
        ),
        "2",
    );
}

// Forward references in annotations do not abort a definition: a function or
// class-body annotation that names something not yet bound is compiled as a
// thunk. A function's runs on the first `__annotations__` read (PEP 649), which
// raises the NameError as CPython 3.14 does; a class body's forward-ref entry is
// still dropped (see BUGS.md). Common in third-party packages (tomli,
// dataclass-heavy code).
#[test]
fn forward_reference_annotations_tolerated() {
    // Resolvable function annotations stay real objects.
    assert_eq!(
        g(
            "def f(a: int) -> str:\n    return ''\nx = f.__annotations__",
            "x"
        ),
        "{'a': <class 'int'>, 'return': <class 'str'>}",
    );
    // A forward-ref function annotation defines fine and raises on the read.
    assert_eq!(g("def g(x) -> NotYet:\n    return x\nx = g(1)", "x"), "1");
    assert_eq!(
        eval_str("def g(x) -> NotYet:\n    return x\ny = g.__annotations__").unwrap_err(),
        "NameError: name 'NotYet' is not defined"
    );
    // Class body: resolvable kept, forward-ref dropped.
    let cls = "class C:\n    a: int\n    b: Later\n    c: str = 'z'\nx = sorted(C.__annotations__)";
    assert_eq!(g(cls, "x"), "['a', 'c']");
}

// `types.MappingProxyType(d)` (i.e. `type(type.__dict__)`, the `mappingproxy`
// type) wraps a dict in a read-only view.
#[cfg(not(feature = "stdlib-ffi"))]
#[test]
fn mappingproxy_constructor() {
    let src = "from types import MappingProxyType\nm = MappingProxyType({'a': 1, 'b': 2})\nx = (m['a'], m.get('b'), sorted(m.keys()))";
    assert_eq!(g(src, "x"), "(1, 2, ['a', 'b'])");
}

// Native `re` (regex-crate backed) matches CPython for the common surface.
#[cfg(not(feature = "stdlib-ffi"))]
#[test]
fn re_module_core() {
    assert_eq!(
        g(
            "import re\nx = re.match(r'(\\d+)-(\\d+)', '12-34').groups()",
            "x"
        ),
        "('12', '34')"
    );
    assert_eq!(
        g("import re\nx = re.findall(r'\\d+', 'a1b22c333')", "x"),
        "['1', '22', '333']"
    );
    assert_eq!(
        g("import re\nx = re.sub(r'\\d', '#', 'a1b2')", "x"),
        "'a#b#'"
    );
    assert_eq!(
        g("import re\nx = re.sub(r'(\\w)(\\d)', r'\\2\\1', 'a1')", "x"),
        "'1a'"
    );
    assert_eq!(
        g(
            "import re\nm = re.search(r'(?P<y>\\d+)', 'x=42')\nx = m.group('y')",
            "x"
        ),
        "'42'"
    );
    assert_eq!(
        g("import re\nx = re.split(r'\\s+', 'a b  c')", "x"),
        "['a', 'b', 'c']"
    );
}

// PEP 695 type parameters (`class C[T]`, `def f[T]`) parse and run: the params
// bind to `object` so eagerly-evaluated annotations (`-> T`) resolve, and the
// runtime is unaffected. CPython 3.14's typing.py uses this syntax throughout.
#[test]
fn pep695_type_params() {
    assert_eq!(
        g("def ident[T](x: T) -> T:\n    return x\nx = ident(5)", "x"),
        "5"
    );
    let m = "class Stack[T]:\n    def push[U](self, v: U) -> U:\n        return v\nx = Stack().push(99)";
    assert_eq!(g(m, "x"), "99");
    // Multiple params, bound/default syntax parse and are discarded.
    assert_eq!(
        g("class Pair[A, B]:\n    pass\nx = Pair.__name__", "x"),
        "'Pair'"
    );
    assert_eq!(
        g("def f[T: int, U = str](x):\n    return x\nx = f(7)", "x"),
        "7"
    );
}

// A relative import (`from . import _compiler` in re's `__init__`) resolves
// against the module's `__package__`: it reaches the real submodule `re._compiler`
// (which then needs the native `_sre` C-accelerator). Before relative-import
// support the leading dot was dropped and the name collapsed to `''`.
#[cfg(not(feature = "stdlib-ffi"))]
#[test]
fn relative_import_resolves_package() {
    // `email/__init__.py` uses relative imports (`from . import ...`); importing
    // it exercises relative-import resolution against `__package__`. The program
    // running to completion (`g` would panic on an import error) is the check.
    assert_eq!(g("import email\nx = 'ok'", "x"), "'ok'");
}

// `collections.abc` is the pure-Python `_collections_abc` module (CPython aliases
// it via `sys.modules['collections.abc'] = _collections_abc`); pythonrs serves
// `collections` from a native arm, so the alias is wired in the importer.
#[cfg(not(feature = "stdlib-ffi"))]
#[test]
fn collections_abc_alias() {
    let src = "from collections.abc import Mapping, Sequence, Iterable\n\
               x = (issubclass(dict, Mapping), issubclass(list, Sequence), isinstance((), Iterable))";
    assert_eq!(g(src, "x"), "(True, True, True)");
}

// A module whose body fails mid-import is NOT left cached as a broken shell: a
// retry re-runs the body and re-raises (CPython removes it from sys.modules),
// rather than silently resolving to a half-built module that masks the failure.
// Uses `sqlite3`, whose `_sqlite3` accelerator this runtime does not provide.
#[cfg(not(feature = "stdlib-ffi"))]
#[test]
fn failed_import_is_not_cached() {
    let src = "\
res = []
for _ in range(2):
    try:
        import sqlite3
        res.append('cached')
    except ModuleNotFoundError:
        res.append('raised')
x = res";
    assert_eq!(g(src, "x"), "['raised', 'raised']");
}

// A bound method called through a stored reference (`f = obj.m; f()`) — not just
// `obj.m()` — resolves zero-arg super() (owner comes from FuncVal, tagged at
// class registration).
#[test]
fn stored_bound_method_resolves_super() {
    let src =
        "class B:\n    def g(self):\n        return 'b'\nclass C(B):\n    def g(self):\n        \
               return super().g() + 'c'\nf = C().g\nx = f()";
    assert_eq!(g(src, "x"), "'bc'");
}

// Native MT19937 random -> bit-identical to CPython (same seeding). no-ffi only.
#[cfg(not(feature = "stdlib-ffi"))]
#[test]
fn random_matches_cpython() {
    assert_eq!(
        g(
            "import random\nrandom.seed(42)\nx = [random.randint(1, 100) for _ in range(5)]",
            "x"
        ),
        "[82, 15, 4, 95, 36]",
    );
    assert_eq!(
        g(
            "import random\nrandom.seed(42)\nx = random.getrandbits(64)",
            "x"
        ),
        "2053695854357871005"
    );
    assert_eq!(
        g(
            "import random\nrandom.seed(42)\nx = random.sample(range(100), 3)",
            "x"
        ),
        "[81, 14, 3]",
    );
}

#[test]
fn thread_locks() {
    // Native _thread locks: RLock is reentrant, plain lock tracks state. (Single
    // user thread, so acquire always succeeds.)
    assert_eq!(
        g(
            "import _thread\nlk = _thread.RLock()\nwith lk:\n    x = 42",
            "x"
        ),
        "42"
    );
    assert_eq!(
        g(
            "import _thread\nl = _thread.allocate_lock()\nl.acquire()\nx = l.locked()",
            "x"
        ),
        "True",
    );
    assert_eq!(g("import _thread\nx = _thread.get_ident()", "x"), "1");
    // functools imports on top of _thread.
    assert_eq!(
        g(
            "import functools\nx = functools.reduce(lambda a, b: a + b, [1, 2, 3, 4])",
            "x"
        ),
        "10"
    );
}

#[test]
fn itertools_module() {
    // Lazy iterators (incl. over infinite sources via islice) and combinatorics.
    assert_eq!(
        g(
            "import itertools as it\nx = list(it.islice(it.count(10, 2), 4))",
            "x"
        ),
        "[10, 12, 14, 16]"
    );
    assert_eq!(
        g(
            "import itertools as it\nx = list(it.islice(it.cycle('AB'), 5))",
            "x"
        ),
        "['A', 'B', 'A', 'B', 'A']"
    );
    assert_eq!(
        g(
            "import itertools as it\nx = list(it.accumulate([1, 2, 3, 4]))",
            "x"
        ),
        "[1, 3, 6, 10]"
    );
    assert_eq!(
        g(
            "import itertools as it\nx = list(it.chain([1, 2], [3]))",
            "x"
        ),
        "[1, 2, 3]"
    );
    assert_eq!(
        g(
            "import itertools as it\nx = list(it.pairwise([1, 2, 3]))",
            "x"
        ),
        "[(1, 2), (2, 3)]"
    );
    assert_eq!(
        g(
            "import itertools as it\nx = list(it.combinations([1, 2, 3], 2))",
            "x"
        ),
        "[(1, 2), (1, 3), (2, 3)]",
    );
    assert_eq!(
        g(
            "import itertools as it\nx = list(it.product([1, 2], [3, 4]))",
            "x"
        ),
        "[(1, 3), (1, 4), (2, 3), (2, 4)]",
    );
    assert_eq!(
        g(
            "import itertools as it\nx = [(k, list(gp)) for k, gp in it.groupby([1, 1, 2, 3, 3])]",
            "x"
        ),
        "[(1, [1, 1]), (2, [2]), (3, [3, 3])]",
    );
}

#[test]
fn errno_module() {
    // Native errno constants (from libc). Low POSIX numbers are stable across
    // Linux/macOS, so assert those.
    assert_eq!(
        g(
            "import errno\nx = (errno.ENOENT, errno.EEXIST, errno.EINVAL)",
            "x"
        ),
        "(2, 17, 22)"
    );
    assert_eq!(
        g("import errno\nx = errno.errorcode[errno.ENOENT]", "x"),
        "'ENOENT'"
    );
}

#[test]
fn bignum_range() {
    // A range whose bounds exceed i64 works fully (list/index/contains/len/bool/
    // repr/iter), matching CPython.
    assert_eq!(
        g("x = list(range(10**20, 10**20 + 4))", "x"),
        "[100000000000000000000, 100000000000000000001, \
          100000000000000000002, 100000000000000000003]",
    );
    assert_eq!(
        g("x = range(10**20, 10**20 + 5)[2]", "x"),
        "100000000000000000002"
    );
    assert_eq!(
        g("x = range(10**20, 10**20 + 5)[-1]", "x"),
        "100000000000000000004"
    );
    assert_eq!(
        g("x = 10**20 + 3 in range(10**20, 10**20 + 5)", "x"),
        "True"
    );
    assert_eq!(g("x = len(range(10**20, 10**20 + 7))", "x"), "7");
    assert_eq!(g("x = bool(range(5, 5))", "x"), "False");
    assert_eq!(
        g("x = range(10**30)", "x"),
        "range(0, 1000000000000000000000000000000)"
    );
    // The type-extraction case from _collections_abc: range(1<<1000) is iterable
    // — and CPython gives a bignum range its OWN iterator type, distinct from
    // the i64 one, so the name is what tells the two cursors apart.
    assert_eq!(
        g("x = type(iter(range(1 << 1000))).__name__", "x"),
        "'longrange_iterator'"
    );
    assert_eq!(
        g("x = type(iter(range(5))).__name__", "x"),
        "'range_iterator'"
    );
}

/// Every builtin container has its own iterator type in CPython, and the name is
/// observable through `type(it).__name__`. pythonrs walks most of them with one
/// snapshot cursor, so without a tag they would all answer `iterator` — the name
/// CPython reserves for the `__getitem__` sequence iterator alone. Each expected
/// value is CPython 3.14.6's for the same expression.
#[test]
fn builtin_iterator_type_names() {
    let names = "d = {1: 2}\nx = [type(it).__name__ for it in (\n\
        \x20 iter([1]), iter((1,)), iter('a'), iter('é'), iter(b'a'),\n\
        \x20 iter(bytearray(b'a')), iter({1}), iter(frozenset({1})),\n\
        \x20 iter(d), iter(d.keys()), iter(d.values()), iter(d.items()),\n\
        \x20 iter(memoryview(b'a')),\n\
        )]";
    assert_eq!(
        g(names, "x"),
        "['list_iterator', 'tuple_iterator', 'str_ascii_iterator', 'str_iterator', \
         'bytes_iterator', 'bytearray_iterator', 'set_iterator', 'set_iterator', \
         'dict_keyiterator', 'dict_keyiterator', 'dict_valueiterator', \
         'dict_itemiterator', 'memory_iterator']"
    );
    // `reversed` splits the same way: `list` and the three dict views have their
    // own reverse types, `range` reuses its forward one, everything else is the
    // generic `reversed` object.
    let rev = "d = {1: 2}\nx = [type(it).__name__ for it in (\n\
        \x20 reversed([1]), reversed((1,)), reversed('ab'), reversed(range(3)),\n\
        \x20 reversed(d), reversed(d.keys()), reversed(d.values()), reversed(d.items()),\n\
        )]";
    assert_eq!(
        g(rev, "x"),
        "['list_reverseiterator', 'reversed', 'reversed', 'range_iterator', \
         'dict_reversekeyiterator', 'dict_reversekeyiterator', \
         'dict_reversevalueiterator', 'dict_reverseitemiterator']"
    );
    // `iterator` is not a catch-all: it is what the old-style `__getitem__`
    // sequence protocol produces, and nothing else reaches it.
    assert_eq!(
        g(
            "class S:\n    def __getitem__(self, i): raise IndexError\n\
             x = type(iter(S())).__name__",
            "x"
        ),
        "'iterator'"
    );
    // Iterating an iterator hands back the SAME object, so the name survives.
    assert_eq!(
        g(
            "it = iter([1])\nx = (iter(it) is it, type(iter(it)).__name__)",
            "x"
        ),
        "(True, 'list_iterator')"
    );
}

/// `iter()`/`next()` on a user-defined iterator. CPython hands back whatever
/// `__iter__` returned — unchanged and unconsumed — so an object whose
/// `__iter__` returns `self` keeps its identity and stays lazy. Draining it into
/// a snapshot instead would hang on any unbounded iterator.
#[test]
fn user_iterator_protocol_is_lazy_and_identity_preserving() {
    let count = "class Count:\n\
        \x20   def __init__(self): self.i = 0\n\
        \x20   def __iter__(self): return self\n\
        \x20   def __next__(self):\n\
        \x20       self.i += 1\n\
        \x20       return self.i\n\
        c = Count()\nit = iter(c)\n";
    assert_eq!(
        g(&format!("{count}x = (it is c, type(it).__name__)"), "x"),
        "(True, 'Count')"
    );
    // Unbounded: three steps must return, which they cannot if `iter` drained it.
    assert_eq!(
        g(&format!("{count}x = [next(it), next(it), next(it)]"), "x"),
        "[1, 2, 3]"
    );
    // `__iter__` returning a generator stays a generator.
    assert_eq!(
        g(
            "class G:\n\
             \x20   def __iter__(self):\n\
             \x20       yield 1\n\
             \x20       yield 2\n\
             it = iter(G())\nx = (type(it).__name__, next(it))",
            "x"
        ),
        "('generator', 1)"
    );
    // A `__next__` that raises `StopIteration` exhausts rather than propagating.
    assert_eq!(
        g(
            "class Two:\n\
             \x20   def __init__(self): self.n = 0\n\
             \x20   def __iter__(self): return self\n\
             \x20   def __next__(self):\n\
             \x20       self.n += 1\n\
             \x20       if self.n > 2: raise StopIteration\n\
             \x20       return self.n\n\
             x = list(Two())",
            "x"
        ),
        "[1, 2]"
    );
    // `__iter__` must return an iterator, and `next()` needs one — CPython's two
    // distinct messages.
    assert_eq!(
        eval_str("class B:\n    def __iter__(self): return 5\nx = iter(B())").unwrap_err(),
        "TypeError: B.__iter__() must return an iterator, not int"
    );
    assert_eq!(
        eval_str("class N: pass\nx = next(N())").unwrap_err(),
        "TypeError: 'N' object is not an iterator"
    );
    // `__next__` alone does not make an object iterable.
    assert_eq!(
        eval_str("class J:\n    def __next__(self): return 1\nx = iter(J())").unwrap_err(),
        "TypeError: 'J' object is not iterable"
    );
}

#[test]
fn arithmetic_and_precedence() {
    assert_eq!(g("x = 2 + 3 * 4 - 1", "x"), "13");
    assert_eq!(g("x = 7 // 2", "x"), "3");
    assert_eq!(g("x = 7 / 2", "x"), "3.5");
    assert_eq!(g("x = 2 ** 10", "x"), "1024");
    assert_eq!(g("x = 17 % 5", "x"), "2");
    assert_eq!(g("x = -3 + 2 * 4", "x"), "5");
}

// Gaps found by differential probing against CPython 3.14 — each of these
// produced a wrong answer or an AttributeError before the fix.
#[test]
fn parity_gaps_found_by_differential_probing() {
    // `abs(-2**63)`: `i64::MIN.abs()` overflows, and the wrapped result is the
    // NEGATIVE input — a silent wrong answer. Python's ints are unbounded.
    assert_eq!(g("x = abs(-2**63)", "x"), "9223372036854775808");
    assert_eq!(g("x = (-2**63).__abs__()", "x"), "9223372036854775808");
    assert_eq!(g("x = abs(-2**62)", "x"), "4611686018427387904");

    // Every class has `__doc__` — the body's docstring, or None. Missing it broke
    // `contextlib.contextmanager`, which reads it off its own helper class.
    assert_eq!(g("class K: pass\nx = K.__doc__", "x"), "None");
    assert_eq!(g("class K:\n    'd'\nx = K.__doc__", "x"), "'d'");
    assert_eq!(
        g(
            "import contextlib\n@contextlib.contextmanager\ndef cm():\n    yield 42\nwith cm() as v:\n    x = v",
            "x"
        ),
        "42"
    );

    // `f.attr(...)` on an attribute stored on a FUNCTION object is
    // getattr-then-call; it used to reach the type-method table instead and
    // raise, while `(f.attr)(...)` worked.
    assert_eq!(
        g(
            "import functools\ndef d(fn):\n    @functools.wraps(fn)\n    def w(*a): return fn(*a)\n    return w\n@d\ndef g0(n): return n * 10\nx = g0.__wrapped__(4)",
            "x"
        ),
        "40"
    );

    // `math.isclose` (PEP 485) and `math.remainder` were absent.
    assert_eq!(
        g("import math\nx = math.isclose(0.1 + 0.2, 0.3)", "x"),
        "True"
    );
    assert_eq!(g("import math\nx = math.isclose(1.0, 1.1)", "x"), "False");
    assert_eq!(
        g("import math\nx = math.isclose(1.0, 1.1, rel_tol=0.2)", "x"),
        "True"
    );
    assert_eq!(
        g(
            "import math\nx = math.isclose(float('nan'), float('nan'))",
            "x"
        ),
        "False"
    );
    assert_eq!(g("import math\nx = math.remainder(7, 3)", "x"), "1.0");
}

// A nested replacement field that ENDS a format spec — `f"{x:{w}}"` — closes two
// braces in a row. The lexer read that `}}` as an escaped brace at any depth, so
// the outer field never closed and the scan ran off the end of the string.
#[test]
fn fstring_nested_field_at_end_of_spec() {
    assert_eq!(g("w = 4\nx = f'{1:{w}}'", "x"), "'   1'");
    assert_eq!(g("w = 4\nx = f'{-1:>{w}}'", "x"), "'  -1'");
    assert_eq!(g("w = 4\nx = f'{1:<{w}}'", "x"), "'1   '");
    assert_eq!(g("w = 4\nx = f'{1:^{w}}'", "x"), "' 1  '");
    // Still-nested but not final, and the escape forms that must not change.
    assert_eq!(g("w = 4\nx = f'{1:0{w}d}'", "x"), "'0001'");
    assert_eq!(g("w = 2\nx = f'{1.5:.{w}f}'", "x"), "'1.50'");
    assert_eq!(g("x = f'{{literal}}'", "x"), "'{literal}'");
    assert_eq!(g("v = 1\nx = f'{{{v}}}'", "x"), "'{1}'");
    assert_eq!(g("v = 1\nx = f'{v}{{}}'", "x"), "'1{}'");
}

// `%` by an integer literal inside a counted loop lowers to native `Mod` plus a
// branchless floor correction (compiler::emit_native_mod) instead of the host
// `BINOP` call. Native `Mod` truncates like C, so every case where Python's
// floored `%` disagrees with truncation has to be pinned — a negative dividend,
// a negative divisor, and both at once. The loops are long enough to be JIT
// -compiled, so these run as native code, not through the interpreter.
#[test]
fn native_modulo_in_loops_matches_floored_semantics() {
    // Positive operands: truncation and flooring agree.
    assert_eq!(
        g("s = 0\nfor i in range(200): s += i % 7\nx = s", "x"),
        "594"
    );
    // Negative dividend, positive divisor: result must be in [0, k).
    assert_eq!(
        g("s = 0\nfor i in range(-200, 0): s += i % 7\nx = s", "x"),
        "606"
    );
    // Negative divisor: result must be in (k, 0].
    assert_eq!(
        g("s = 0\nfor i in range(-200, 200): s += i % -7\nx = s", "x"),
        "-1201"
    );
    // `%` feeding a condition stays exact (the branchless-accumulation path).
    assert_eq!(
        g(
            "c = 0\nfor i in range(-300, 300):\n    if i % 3 == 0:\n        c += 1\nx = c",
            "x"
        ),
        "200"
    );
    // A dividend that leaves i64 mid-loop: the native path must hand off to the
    // bignum hook rather than wrap. 3000000000**3 is well past 2**63.
    assert_eq!(
        g(
            "s = 0\nfor i in range(3000000000, 3000000200): s += (i * i * i) % 1000000007\nx = s",
            "x"
        ),
        "21253743547"
    );
}

// `(a * b) % k` and `(a * b + c) % k` fuse into fusevm's `MulModFloor` /
// `MulAddModFloor`, which take the product in i128. Python reduces the EXACT
// product, so a product that leaves i64 must give the same answer as the bignum
// path it replaces — that is what these pin, along with the floored sign for
// every combination of operand and divisor sign.
#[test]
fn fused_modular_arithmetic_matches_exact_python() {
    // Products well past 2**63 every iteration; the unfused form would wrap.
    assert_eq!(
        g(
            "s = 0\nfor i in range(2000000, 2000200): s += (i * i * i) % 1000000007\nx = s",
            "x"
        ),
        "98924377940"
    );
    // The linear-congruential shape, `(a*b + c) % k`.
    assert_eq!(
        g(
            "s = 0\nfor i in range(1000): s += (i * 6364136223846793005 + 1442695040888963407) % 1000000007\nx = s",
            "x"
        ),
        "501053277580"
    );
    // Written the other way round: `(c + a*b) % k`.
    assert_eq!(
        g(
            "s = 0\nfor i in range(500): s += (99 + i * 31) % 1000\nx = s",
            "x"
        ),
        "247750"
    );
    // Negative dividend and negative divisor: the result is floored, so it takes
    // the divisor's sign — the fused ops must not leave a C-truncated remainder.
    assert_eq!(
        g(
            "s = 0\nfor i in range(-500, 0): s += (i * 7) % 97\nx = s",
            "x"
        ),
        "24089"
    );
    assert_eq!(
        g(
            "s = 0\nfor i in range(-500, 500): s += (i * i * 7 + i) % -97\nx = s",
            "x"
        ),
        "-48056"
    );
    // A float dividend takes the unfused fallback inside the op and must still
    // floor (CPython: `-4.0 % 2 == 0.0`, not `-0.0`).
    assert_eq!(g("y = -4.0\nx = (y * 1) % 2", "x"), "0.0");
    assert_eq!(g("y = 3.5\nx = (y * -3) % 7", "x"), "3.5");
}

// A native loop assumes the values it seeds its slots with are integers, and
// guards that assumption once in its preamble (`ops::IS_INT`). When a guard
// fails, a generic copy of the same loop runs instead — loop versioning. These
// pin the fallback: every case below seeds a native-shaped loop with something
// that is NOT an int, so the generic copy has to produce Python's answer for it.
#[test]
fn native_loop_type_guard_falls_back_to_the_generic_copy() {
    // `str * int` is repetition, not arithmetic.
    assert_eq!(
        g("s = 'a'\nfor i in range(3): s = s * 2\nx = s", "x"),
        "'aaaaaaaa'"
    );
    // `str % int` is formatting — the case the guard exists for, since the
    // native path's remainder handling would compare the result against 0.
    assert_eq!(
        g("t = 'x=%d'\nfor i in range(1): t = t % 7\nx = t", "x"),
        "'x=7'"
    );
    assert_eq!(
        g("f = 1.5\nfor i in range(4): f = f * 2\nx = f", "x"),
        "24.0"
    );
    assert_eq!(
        g("l = [1]\nfor i in range(3): l = l * 2\nx = len(l)", "x"),
        "8"
    );
    // A `bool` seed is excluded deliberately: it is an int to Python, but the
    // loop would write an `int` back, changing `repr` for an untouched name.
    assert_eq!(g("b = True\nfor i in range(3): b = b + i\nx = b", "x"), "4");
    // The loop variable's last-value binding survives the fallback.
    assert_eq!(
        g("u = 'q'\nfor i in range(5): u = u + 'z'\nx = (i, u)", "x"),
        "(4, 'qzzzzz')"
    );
    // An integer-seeded loop after a guard-failing one still takes the fast path.
    assert_eq!(
        g(
            "s = 'a'\nfor i in range(2): s = s * 2\nn = 0\nfor i in range(100): n += i % 7\nx = n",
            "x"
        ),
        "295"
    );
    // `while` loops are versioned the same way.
    assert_eq!(
        g(
            "s = 'ab'\nc = 0\nwhile c < 3:\n    s = s * 2\n    c += 1\nx = (s, c)",
            "x"
        ),
        "('abababababababab', 3)"
    );
    assert_eq!(
        g(
            "f = 1.0\nd = 0\nwhile d < 4:\n    f = f * 3\n    d += 1\nx = f",
            "x"
        ),
        "81.0"
    );
}

// Container operations must be O(1), not O(n). Four separate paths used to clone
// the whole receiver on every operation — a subscript read, a method call, a
// dict/set key lookup, and an iterator step — which made appending to, indexing,
// iterating, or keying a container quadratic. These sizes are chosen so the old
// behavior does not finish: 60k appends took minutes, 60k dict writes likewise,
// and the suite as a whole runs in well under a second when they are O(1).
#[test]
fn container_operations_are_not_quadratic() {
    // append + index-read
    assert_eq!(
        g("a = []\nfor i in range(60000): a.append(i)\nt = 0\nfor i in range(60000): t += a[i]\nx = t", "x"),
        "1799970000"
    );
    // dict insert + lookup, and set add + membership
    assert_eq!(
        g("d = {}\nfor i in range(60000): d[i] = i\nt = 0\nfor i in range(60000): t += d[i]\nx = t", "x"),
        "1799970000"
    );
    assert_eq!(
        g(
            "s = set()\nfor i in range(60000): s.add(i)\nx = (len(s), 59999 in s)",
            "x"
        ),
        "(60000, True)"
    );
    // iteration over a large list (every step used to copy the list)
    assert_eq!(
        g(
            "a = list(range(60000))\nt = 0\nfor v in a: t += v\nx = t",
            "x"
        ),
        "1799970000"
    );
    // comprehension over a large list, and str building through join
    assert_eq!(
        g("a = [i * 2 for i in range(60000)]\nx = len(a) + a[-1]", "x"),
        "179998"
    );
    assert_eq!(
        g(
            "p = []\nfor i in range(20000): p.append('ab')\nx = len(''.join(p))",
            "x"
        ),
        "40000"
    );
}

#[test]
fn bignum_promotion() {
    assert_eq!(g("x = 2 ** 64", "x"), "18446744073709551616");
    assert_eq!(
        g("f = 1\nfor i in range(1, 26): f = f * i\nx = f", "x"),
        "15511210043330985984000000"
    );
}

#[test]
fn strings_and_fstrings() {
    assert_eq!(g("x = 'a' + 'b' * 3", "x"), "'abbb'");
    assert_eq!(g("x = 'Hello'.upper()", "x"), "'HELLO'");
    assert_eq!(g("x = ' hi '.strip()", "x"), "'hi'");
    assert_eq!(g("n = 42\nx = f'n={n} sq={n*n}'", "x"), "'n=42 sq=1764'");
    assert_eq!(g("x = f'{3.14159:.2f}'", "x"), "'3.14'");
    assert_eq!(g("x = ','.join(['a', 'b', 'c'])", "x"), "'a,b,c'");
    assert_eq!(g("x = 'a,b,c'.split(',')", "x"), "['a', 'b', 'c']");
}

/// str positional-arg cluster: split/rsplit maxsplit, find/rfind/index/rindex
/// and count honoring start/end, startswith/endswith honoring start/end and
/// tuple prefixes. Char-index space, faithful to CPython 3.14.
#[test]
fn str_split_maxsplit() {
    // sep + maxsplit
    assert_eq!(g("x = 'a,b,c'.split(',', 1)", "x"), "['a', 'b,c']");
    assert_eq!(g("x = 'a,b,c'.split(',', 0)", "x"), "['a,b,c']");
    assert_eq!(g("x = 'a,b,c'.split(',', 5)", "x"), "['a', 'b', 'c']");
    assert_eq!(g("x = 'a,b,,c'.split(',')", "x"), "['a', 'b', '', 'c']");
    // whitespace split (sep is None) honors maxsplit; tail keeps inner/trailing ws
    assert_eq!(g("x = '  a  b  c  '.split()", "x"), "['a', 'b', 'c']");
    assert_eq!(g("x = 'a b c d'.split(None, 2)", "x"), "['a', 'b', 'c d']");
}

#[test]
fn str_rsplit_maxsplit() {
    // splits from the right and honors maxsplit
    assert_eq!(g("x = 'a b c'.rsplit(' ', 1)", "x"), "['a b', 'c']");
    assert_eq!(g("x = 'a,b,c,d'.rsplit(',', 2)", "x"), "['a,b', 'c', 'd']");
    assert_eq!(g("x = 'a,b,c'.rsplit(',')", "x"), "['a', 'b', 'c']");
    // whitespace rsplit with maxsplit
    assert_eq!(g("x = 'a b c d'.rsplit(None, 1)", "x"), "['a b c', 'd']");
    // prog-name idiom from the argv drop-in
    assert_eq!(g("x = '/a/b/prog.py'.rsplit('/', 1)[-1]", "x"), "'prog.py'");
}

#[test]
fn str_find_rfind_start_end() {
    assert_eq!(g("x = 'abcabc'.find('a', 1)", "x"), "3");
    assert_eq!(g("x = 'abcabc'.rfind('a')", "x"), "3");
    assert_eq!(g("x = 'abcabc'.find('a', 1, 2)", "x"), "-1");
    assert_eq!(g("x = 'abcabc'.find('c', -2)", "x"), "5");
    assert_eq!(g("x = 'abcabc'.rfind('a', 0, 2)", "x"), "0");
    // unicode: char index (2), not byte index (3, since é is 2 bytes)
    assert_eq!(g("x = 'héllo'.find('l')", "x"), "2");
}

// `s[i]` and `len(s)` share a per-string character index (`host::StrIndex`).
// Alternating between an ASCII and a non-ASCII string of the same length, and
// indexing strings freshly built inside a loop, must never read one string's
// offsets for another.
#[test]
fn str_subscript_and_len_across_strings() {
    let src = "\
a = 'abcd'
u = 'é€😀z'
x = []
for i in range(-4, 4):
    x.append(a[i] + u[i])
x.append((len(a), len(u)))
for n in range(1, 4):
    s = 'é' * n + 'q'
    x.append(s[n] + s[-1] + str(len(s)))
try:
    u[4]
except IndexError as e:
    x.append(str(e))
";
    assert_eq!(
        g(src, "x"),
        "['aé', 'b€', 'c😀', 'dz', 'aé', 'b€', 'c😀', 'dz', (4, 4), 'qq2', 'qq3', 'qq4', 'string index out of range']"
    );
}

#[test]
fn str_index_rindex_start_end() {
    assert_eq!(g("x = 'abcabc'.index('b', 2)", "x"), "4");
    assert_eq!(g("x = 'abcabc'.rindex('b')", "x"), "4");
    // ValueError when not present in the given range
    assert_eq!(
        g(
            "try:\n    'abcabc'.index('b', 5)\n    x = 'no error'\nexcept ValueError as e:\n    x = type(e).__name__",
            "x"
        ),
        "'ValueError'"
    );
}

#[test]
fn str_count_start_end() {
    assert_eq!(g("x = 'abcabc'.count('a', 1)", "x"), "1");
    assert_eq!(g("x = 'abcabc'.count('a')", "x"), "2");
    assert_eq!(g("x = 'aaa'.count('a', 1, 2)", "x"), "1");
    // empty needle counts gaps within the range
    assert_eq!(g("x = 'abc'.count('')", "x"), "4");
    assert_eq!(g("x = 'abc'.count('', 1)", "x"), "3");
}

#[test]
fn str_startswith_endswith_start_end() {
    assert_eq!(g("x = 'hello'.startswith('l', 2)", "x"), "True");
    assert_eq!(g("x = 'hello'.endswith('ll', 0, 4)", "x"), "True");
    assert_eq!(g("x = 'hello'.startswith('l', 2, 3)", "x"), "True");
    assert_eq!(g("x = 'hello'.startswith('he')", "x"), "True");
    assert_eq!(g("x = 'hello'.endswith('lo')", "x"), "True");
    // tuple of prefixes still works
    assert_eq!(g("x = 'hello'.startswith(('x', 'he'))", "x"), "True");
    assert_eq!(g("x = 'hello'.endswith(('x', 'lo'))", "x"), "True");
    assert_eq!(g("x = 'hello'.startswith(('x', 'y'))", "x"), "False");
}

#[test]
fn percent_format_dispatches_instance_str_repr() {
    // `%s`/`%r`/`%a` must call the user instance's __str__/__repr__ (resolved
    // outside the host borrow), matching CPython byte-for-byte.
    let cls = "class C:\n    def __str__(s): return 'S'\n    def __repr__(s): return 'R'\n";
    assert_eq!(g(&format!("{cls}x = '%s' % C()"), "x"), "'S'");
    assert_eq!(g(&format!("{cls}x = '%r' % C()"), "x"), "'R'");
    assert_eq!(g(&format!("{cls}x = '%a' % C()"), "x"), "'R'");
    // mixed tuple: instance + plain value
    assert_eq!(g(&format!("{cls}x = '%s=%d' % (C(), 5)"), "x"), "'S=5'");
    assert_eq!(
        g(&format!("{cls}x = '%s %r %a' % (C(), C(), C())"), "x"),
        "'S R R'"
    );
    // container holding instances (recurses through repr dispatch)
    assert_eq!(
        g(&format!("{cls}x = '%s' % ([C(), C()],)"), "x"),
        "'[R, R]'"
    );
    assert_eq!(g(&format!("{cls}x = '%r' % ((C(),),)"), "x"), "'(R,)'");
    // mapping form
    assert_eq!(g(&format!("{cls}x = '%(k)r' % {{'k': C()}}"), "x"), "'R'");
    // width/precision still apply after dispatch
    assert_eq!(g(&format!("{cls}x = '[%5s]' % C()"), "x"), "'[    S]'");
    assert_eq!(g(&format!("{cls}x = '%.1s' % C()"), "x"), "'S'");
    // `%=` (desugars to `t = t % v`) goes through the same path
    assert_eq!(g(&format!("{cls}x = '%s'\nx %= C()"), "x"), "'S'");
    // `%a` ascii-escapes a non-ASCII dispatched repr
    assert_eq!(
        g(
            "class U:\n    def __repr__(s): return 'é'\nx = '%a' % U()",
            "x"
        ),
        "'\\\\xe9'"
    );
    // plain values unaffected (no regression)
    assert_eq!(g("x = '%s and %r' % ('a', 'b')", "x"), "\"a and 'b'\"");
}

#[test]
fn fstring_nested_format_specs() {
    // A format spec may itself contain replacement fields, evaluated at runtime
    // and spliced into the spec before formatting (CPython semantics).
    assert_eq!(g("x = f'{3.14159:{5}.{2}f}'", "x"), "' 3.14'");
    assert_eq!(
        g("w = 8\nn = 2\nx = f'{3.14159:{w}.{n}f}'", "x"),
        "'    3.14'"
    );
    assert_eq!(g("w = 8\nx = f'{42:>{w}}'", "x"), "'      42'");
    assert_eq!(g("w = 8\nx = f'{42:0{w}d}'", "x"), "'00000042'");
    assert_eq!(g("x = f'{\"x\":{\"*\"}>{6}}'", "x"), "'*****x'");
    assert_eq!(
        g("w = 10\nx = f'{\"mid\":{\"=\"}^{w}}'", "x"),
        "'===mid===='"
    );
    assert_eq!(g("w = 8\nx = f'{255:#{w}x}'", "x"), "'    0xff'");
    // nested field with its own conversion
    assert_eq!(g("w = 5\nx = f'{3.14:>{w}}'", "x"), "' 3.14'");
    // non-nested spec still works (no regression)
    assert_eq!(g("x = f'{3.14159:.2f}'", "x"), "'3.14'");
    assert_eq!(g("x = f'{42:05d}'", "x"), "'00042'");
}

#[test]
fn lists_dicts_sets_tuples() {
    assert_eq!(g("x = [1, 2, 3] + [4]", "x"), "[1, 2, 3, 4]");
    assert_eq!(g("a = [1, 2]\na.append(3)\nx = a", "x"), "[1, 2, 3]");
    assert_eq!(g("x = {'a': 1, 'b': 2}", "x"), "{'a': 1, 'b': 2}");
    assert_eq!(
        g("d = {'a': 1}\nd['b'] = 2\nx = d", "x"),
        "{'a': 1, 'b': 2}"
    );
    assert_eq!(g("x = sorted({3, 1, 2, 1})", "x"), "[1, 2, 3]");
    assert_eq!(g("x = (1, 2, 3)[1]", "x"), "2");
}

#[test]
fn slicing() {
    assert_eq!(g("x = list(range(10))[2:8:2]", "x"), "[2, 4, 6]");
    assert_eq!(g("x = [1, 2, 3, 4, 5][::-1]", "x"), "[5, 4, 3, 2, 1]");
    assert_eq!(g("x = 'python'[1:4]", "x"), "'yth'");
    assert_eq!(g("x = [1, 2, 3, 4][-2:]", "x"), "[3, 4]");
}

#[test]
fn comprehensions() {
    assert_eq!(g("x = [i * i for i in range(5)]", "x"), "[0, 1, 4, 9, 16]");
    assert_eq!(
        g("x = [i for i in range(10) if i % 2 == 0]", "x"),
        "[0, 2, 4, 6, 8]"
    );
    assert_eq!(
        g("x = {i: i * i for i in range(3)}", "x"),
        "{0: 0, 1: 1, 2: 4}"
    );
    assert_eq!(
        g("x = [y for row in [[1, 2], [3, 4]] for y in row]", "x"),
        "[1, 2, 3, 4]"
    );
}

#[test]
fn functions_defaults_varargs() {
    assert_eq!(g("def f(a, b=10):\n    return a + b\nx = f(5)", "x"), "15");
    assert_eq!(
        g(
            "def f(*args):\n    return sum(args)\nx = f(1, 2, 3, 4)",
            "x"
        ),
        "10"
    );
    assert_eq!(
        g("def f(a, **kw):\n    return kw['k']\nx = f(1, k=99)", "x"),
        "99"
    );
}

#[test]
fn closures() {
    assert_eq!(
        g(
            "def make(n):\n    def add(x):\n        return x + n\n    return add\nx = make(10)(5)",
            "x"
        ),
        "15"
    );
}

#[test]
fn classes_and_inheritance() {
    let src = "\
class A:
    def __init__(self, v):
        self.v = v
    def go(self):
        return self.v * 2
class B(A):
    def go(self):
        return self.v * 3
x = B(7).go()";
    assert_eq!(g(src, "x"), "21");
    assert_eq!(g("class A:\n    pass\nx = isinstance(A(), A)", "x"), "True");
}

#[test]
fn exceptions() {
    let src = "\
try:
    z = 1 / 0
    y = 'no'
except ZeroDivisionError:
    y = 'caught'
finally:
    w = 'done'
x = y + '/' + w";
    assert_eq!(g(src, "x"), "'caught/done'");
    assert_eq!(
        g(
            "try:\n    raise ValueError('boom')\nexcept ValueError as e:\n    x = str(e)",
            "x"
        ),
        "'boom'"
    );
}

#[test]
fn builtins_and_hof() {
    assert_eq!(
        g("x = list(map(lambda n: n * 2, [1, 2, 3]))", "x"),
        "[2, 4, 6]"
    );
    assert_eq!(
        g("x = list(filter(lambda n: n > 2, [1, 2, 3, 4]))", "x"),
        "[3, 4]"
    );
    assert_eq!(g("x = sorted([3, 1, 2], reverse=True)", "x"), "[3, 2, 1]");
    assert_eq!(g("x = max([1, 5, 3], key=lambda n: -n)", "x"), "1");
    assert_eq!(g("x = sum(range(101))", "x"), "5050");
    assert_eq!(
        g("x = list(enumerate(['a', 'b']))", "x"),
        "[(0, 'a'), (1, 'b')]"
    );
}

#[test]
fn control_flow() {
    assert_eq!(
        g(
            "x = 0\nfor i in range(5):\n    if i == 3:\n        break\n    x += i",
            "x"
        ),
        "3"
    );
    assert_eq!(
        g(
            "x = []\nfor i in range(5):\n    if i % 2:\n        continue\n    x.append(i)",
            "x"
        ),
        "[0, 2, 4]"
    );
    assert_eq!(g("x = 'yes' if 5 > 3 else 'no'", "x"), "'yes'");
}

#[test]
fn cache_roundtrip_is_transparent() {
    // Running the same source twice must produce the same value (2nd run served
    // from the rkyv cache).
    let src = "x = sum([i * i for i in range(10)])";
    assert_eq!(g(src, "x"), "285");
    assert_eq!(g(src, "x"), "285");
}

#[test]
fn operator_dunders() {
    // Arithmetic / comparison operator overloading via dunders on a user class.
    let src = "
class V:
    def __init__(self, x): self.x = x
    def __add__(self, o): return V(self.x + o.x)
    def __sub__(self, o): return V(self.x - o.x)
    def __mul__(self, k): return V(self.x * k)
    def __mod__(self, o): return V(self.x % o.x)
    def __eq__(self, o): return self.x == o.x
    def __lt__(self, o): return self.x < o.x
a = (V(2) + V(3)).x
b = (V(10) - V(4)).x
c = (V(5) * 4).x
d = (V(17) % V(5)).x
e = V(1) == V(1)
f = V(1) == V(2)
g_ = V(1) < V(2)
xs = [v.x for v in sorted([V(3), V(1), V(2)])]
";
    assert_eq!(g(src, "a"), "5");
    assert_eq!(g(src, "b"), "6");
    assert_eq!(g(src, "c"), "20");
    assert_eq!(g(src, "d"), "2");
    assert_eq!(g(src, "e"), "True");
    assert_eq!(g(src, "f"), "False");
    assert_eq!(g(src, "g_"), "True");
    assert_eq!(g(src, "xs"), "[1, 2, 3]");
}

#[test]
fn dunder_repr_in_containers() {
    // `str`/`repr` of a container must dispatch each element's `__repr__`.
    let src = "
class P:
    def __init__(self, n): self.n = n
    def __repr__(self): return f'P({self.n})'
lst = str([P(1), P(2)])
tup = str((P(3),))
dct = str({'k': P(4)})
";
    assert_eq!(g(src, "lst"), "'[P(1), P(2)]'");
    assert_eq!(g(src, "tup"), "'(P(3),)'");
    assert_eq!(g(src, "dct"), "\"{'k': P(4)}\"");
}

// ── generators / yield ────────────────────────────────────────────────────────

#[test]
fn generators_basic() {
    let src = "
def count(n):
    i = 0
    while i < n:
        yield i
        i += 1
whole = list(count(5))
first_two = [0, 0]
g2 = count(2)
first_two[0] = next(g2)
first_two[1] = next(g2)
total = sum(count(10))
loop = []
for v in count(3):
    loop.append(v)
";
    assert_eq!(g(src, "whole"), "[0, 1, 2, 3, 4]");
    assert_eq!(g(src, "first_two"), "[0, 1]");
    assert_eq!(g(src, "total"), "45");
    assert_eq!(g(src, "loop"), "[0, 1, 2]");
}

#[test]
fn generator_loop_break_continue_across_try() {
    // A generator whose loop `continue`/`break` crosses a `try`/`finally`
    // boundary. Both the signal-driven loop lowering (needed so a `finally` runs
    // before the loop exit) and `yield` inside that lowered body must work at
    // once. Regression: the compiler took the native jump-patch path for any
    // loop containing `yield`, but a `continue` inside an `except` compiles into
    // the try handler's own chunk, so patching its jump into the main chunk
    // panicked (`patch_jump on non-jump op`) — this is exactly the shape in the
    // vendored stdlib `os._walk`.
    let src = "
def gen(items):
    i = 0
    while i < len(items):
        x = items[i]
        i += 1
        try:
            if x < 0:
                raise ValueError
            yield 100 // x
        except (ValueError, ZeroDivisionError):
            continue
out = list(gen([2, 0, 5, -1, 4]))

def stop_at(n):
    i = 0
    while True:
        try:
            if i >= n:
                break
            yield i * i
        finally:
            i += 1
squares = list(stop_at(4))
";
    assert_eq!(g(src, "out"), "[50, 20, 25]");
    assert_eq!(g(src, "squares"), "[0, 1, 4, 9]");
}

#[test]
fn generators_yield_expression_and_from() {
    // A `yield` expression receives the value passed to the caller's resume; a
    // plain iteration sends None (falsy), so the echo accumulates the yields.
    let src = "
def squares(xs):
    for x in xs:
        yield x * x
def chained():
    yield from range(3)
    yield from [7, 8]
sq = list(squares(range(4)))
ch = list(chained())
# lazy generator expression: type is generator, evaluated on demand
gx = (i * i for i in range(5))
tname = type(gx).__name__
vals = list(gx)
filtered = list(n for n in range(6) if n % 2 == 0)
";
    assert_eq!(g(src, "sq"), "[0, 1, 4, 9]");
    assert_eq!(g(src, "ch"), "[0, 1, 2, 7, 8]");
    assert_eq!(g(src, "tname"), "'generator'");
    assert_eq!(g(src, "vals"), "[0, 1, 4, 9, 16]");
    assert_eq!(g(src, "filtered"), "[0, 2, 4]");
}

#[test]
fn generator_is_lazy() {
    // A generator expression must NOT evaluate its body eagerly: only the two
    // elements actually consumed by `next` are produced (an eager list would
    // divide by zero on the 0 element).
    let src = "
seen = []
def tap(x):
    seen.append(x)
    return x
gen = (tap(i) for i in range(100))
one = next(gen)
two = next(gen)
consumed = list(seen)
";
    assert_eq!(g(src, "one"), "0");
    assert_eq!(g(src, "two"), "1");
    assert_eq!(g(src, "consumed"), "[0, 1]");
}

// ── call-site * / ** unpacking ────────────────────────────────────────────────

#[test]
fn call_arg_unpacking() {
    let src = "
def f(a, b, c):
    return (a, b, c)
lst = [10, 20, 30]
r1 = f(*lst)
r2 = f(*[1], *[2, 3])
r3 = f(1, *[2], 3)
def h(a, b, c, x=0, y=0):
    return (a, b, c, x, y)
r4 = h(*[1, 2], 3, **{'x': 9}, y=8)
def var(*args, **kwargs):
    return (args, sorted(kwargs.items()))
r5 = var(*[1, 2], 3, **{'k': 4}, z=5)
";
    assert_eq!(g(src, "r1"), "(10, 20, 30)");
    assert_eq!(g(src, "r2"), "(1, 2, 3)");
    assert_eq!(g(src, "r3"), "(1, 2, 3)");
    assert_eq!(g(src, "r4"), "(1, 2, 3, 9, 8)");
    assert_eq!(g(src, "r5"), "((1, 2, 3), [('k', 4), ('z', 5)])");
}

// ── literal spreads ──────────────────────────────────────────────────────────

#[test]
fn literal_spreads() {
    assert_eq!(g("x = [*[1, 2], 3, *[4, 5]]", "x"), "[1, 2, 3, 4, 5]");
    assert_eq!(g("x = (*[1, 2], 3)", "x"), "(1, 2, 3)");
    assert_eq!(g("x = sorted({*[1, 2], *[2, 3, 4]})", "x"), "[1, 2, 3, 4]");
    // ** dict spread with later keys overriding earlier ones, insertion order.
    assert_eq!(
        g("x = {**{'a': 1}, 'b': 2, **{'c': 3, 'a': 10}}", "x"),
        "{'a': 10, 'b': 2, 'c': 3}"
    );
    // None is a legal dict key and must not be confused with a ** spread slot.
    assert_eq!(g("x = {**{'a': 1}, None: 2}", "x"), "{'a': 1, None: 2}");
}

// ── match / case ──────────────────────────────────────────────────────────────

#[test]
fn match_literal_capture_wildcard_or_guard() {
    let src = "
def d(v):
    match v:
        case 0:
            return 'zero'
        case 1 | 2 | 3:
            return 'small'
        case int() if v > 100:
            return 'big'
        case str() as s:
            return 'str:' + s
        case _:
            return 'other'
a = d(0)
b = d(2)
c = d(200)
e = d('hi')
f = d(3.5)
";
    assert_eq!(g(src, "a"), "'zero'");
    assert_eq!(g(src, "b"), "'small'");
    assert_eq!(g(src, "c"), "'big'");
    assert_eq!(g(src, "e"), "'str:hi'");
    assert_eq!(g(src, "f"), "'other'");
}

#[test]
fn match_sequence_and_mapping() {
    let src = "
def d(v):
    match v:
        case [a, b]:
            return ('pair', a, b)
        case [a, *rest]:
            return ('head', a, rest)
        case {'name': n, 'age': age}:
            return ('person', n, age)
        case _:
            return ('other',)
p = d([10, 20])
h = d([1, 2, 3, 4])
m = d({'name': 'Al', 'age': 30})
rest_bind = None
match {'k': 1, 'a': 2, 'b': 3}:
    case {'k': v, **others}:
        rest_bind = (v, sorted(others.items()))
";
    assert_eq!(g(src, "p"), "('pair', 10, 20)");
    assert_eq!(g(src, "h"), "('head', 1, [2, 3, 4])");
    assert_eq!(g(src, "m"), "('person', 'Al', 30)");
    assert_eq!(g(src, "rest_bind"), "(1, [('a', 2), ('b', 3)])");
}

#[test]
fn match_class_patterns() {
    let src = "
class Point:
    __match_args__ = ('x', 'y')
    def __init__(self, x, y):
        self.x = x
        self.y = y
def loc(p):
    match p:
        case Point(0, 0):
            return 'origin'
        case Point(x=0, y=y):
            return ('y-axis', y)
        case Point(x, y):
            return ('point', x, y)
        case _:
            return '?'
a = loc(Point(0, 0))
b = loc(Point(0, 5))
c = loc(Point(3, 4))
";
    assert_eq!(g(src, "a"), "'origin'");
    assert_eq!(g(src, "b"), "('y-axis', 5)");
    assert_eq!(g(src, "c"), "('point', 3, 4)");
}

// ── nonlocal ──────────────────────────────────────────────────────────────────

#[test]
fn nonlocal_rebinds_enclosing_function_scope() {
    // `nonlocal` writes to the nearest enclosing FUNCTION scope, distinct from
    // `global` (which would touch module scope).
    let src = "
def counter():
    n = 0
    def inc():
        nonlocal n
        n += 1
        return n
    return inc
c = counter()
calls = [c(), c(), c()]
outer_x = 'g'
def outer():
    x = 'outer'
    def inner():
        nonlocal x
        x = 'changed'
    inner()
    return x
changed = outer()
still_global = outer_x
";
    assert_eq!(g(src, "calls"), "[1, 2, 3]");
    assert_eq!(g(src, "changed"), "'changed'");
    // The module-level name of the same spelling must be untouched.
    assert_eq!(g(src, "still_global"), "'g'");
}

#[test]
fn nonlocal_skips_to_deep_enclosing_scope() {
    let src = "
def deep():
    a = 1
    def mid():
        def inner():
            nonlocal a
            a = 99
        inner()
    mid()
    return a
x = deep()
";
    assert_eq!(g(src, "x"), "99");
}

// ── comprehension own-scope ───────────────────────────────────────────────────

#[test]
fn comprehension_loop_var_does_not_leak() {
    // Python 3 gives comprehensions their own scope: the loop variable must not
    // leak, but enclosing variables are still readable.
    assert_eq!(
        g("i = 'before'\nsq = [i * i for i in range(4)]\nx = i", "x"),
        "'before'"
    );
    assert_eq!(
        g("k = 'keep'\nd = {v: v for v in range(2)}\nx = k", "x"),
        "'keep'"
    );
    // Enclosing var is read inside the comprehension.
    assert_eq!(
        g("y = 100\nx = [n + y for n in range(3)]", "x"),
        "[100, 101, 102]"
    );
    // Nested comprehension loop vars also stay contained.
    assert_eq!(
        g(
            "j = 'j'\nx = [a * b for a in range(2) for b in range(3)]\nleaked = j",
            "leaked"
        ),
        "'j'"
    );
}

// ── Python floor division / modulo semantics ─────────────────────────────────

#[test]
fn floor_division_signs() {
    // `//` floors toward negative infinity for every sign combination.
    assert_eq!(g("x = -7 // 2", "x"), "-4");
    assert_eq!(g("x = 7 // -2", "x"), "-4");
    assert_eq!(g("x = -7 // -2", "x"), "3");
    assert_eq!(g("x = 7 // 2", "x"), "3");
    // A large operand exercises the BigInt floor path.
    assert_eq!(g("x = (-7 * 10**30) // (3 * 10**20)", "x"), "-23333333334");
}

#[test]
fn modulo_takes_divisor_sign() {
    // `%` result carries the sign of the divisor.
    assert_eq!(g("x = -7 % 100", "x"), "93");
    assert_eq!(g("x = -7 % -100", "x"), "-7");
    assert_eq!(g("x = 7 % -100", "x"), "-93");
    assert_eq!(g("x = 0 % -5", "x"), "0");
    // Float modulo also floors.
    assert_eq!(g("x = -7.0 % 3.0", "x"), "2.0");
    // BigInt modulo path.
    assert_eq!(g("x = (-7 * 10**25) % 100", "x"), "0");
    assert_eq!(g("x = (-(10**25) - 7) % 100", "x"), "93");
}

#[test]
fn pow_three_arg_modular() {
    assert_eq!(g("x = pow(2, 10, 1000)", "x"), "24");
    assert_eq!(g("x = pow(3, 4, 5)", "x"), "1");
    // Large exponent must not overflow (modular square-and-multiply).
    assert_eq!(g("x = pow(2, 1000, 10**9 + 7)", "x"), "688423210");
    // Negative base normalizes to the modulus sign.
    assert_eq!(g("x = pow(-3, 3, 7)", "x"), "1");
    // Negative modulus yields a non-positive result.
    assert_eq!(g("x = pow(2, 3, -5)", "x"), "-2");
}

// ── printf-style `str % args` ────────────────────────────────────────────────

#[test]
fn percent_format_numeric() {
    assert_eq!(g("x = '%.2f' % 3.14159", "x"), "'3.14'");
    assert_eq!(g("x = '%5d' % 42", "x"), "'   42'");
    assert_eq!(g("x = '%-5d|' % 42", "x"), "'42   |'");
    assert_eq!(g("x = '%05d' % 42", "x"), "'00042'");
    assert_eq!(g("x = '%+d' % 7", "x"), "'+7'");
    assert_eq!(g("x = '% d' % 7", "x"), "' 7'");
    assert_eq!(g("x = '%x' % 255", "x"), "'ff'");
    assert_eq!(g("x = '%#x' % 255", "x"), "'0xff'");
    assert_eq!(g("x = '%o' % 8", "x"), "'10'");
    assert_eq!(g("x = '%e' % 12345.678", "x"), "'1.234568e+04'");
    assert_eq!(g("x = '%.2e' % 12345.678", "x"), "'1.23e+04'");
    assert_eq!(g("x = '%g' % 0.0001", "x"), "'0.0001'");
    assert_eq!(g("x = '%g' % 0.00001", "x"), "'1e-05'");
    assert_eq!(g("x = '%g' % 1000000", "x"), "'1e+06'");
}

#[test]
fn percent_format_strings_and_star() {
    assert_eq!(g("x = '%s=%s' % ('k', 3)", "x"), "'k=3'");
    assert_eq!(g("x = '%r' % 'hi'", "x"), "\"'hi'\"");
    assert_eq!(g("x = '%.3s' % 'abcdef'", "x"), "'abc'");
    // `*` pulls width / precision from the argument tuple.
    assert_eq!(g("x = '%*d' % (5, 42)", "x"), "'   42'");
    assert_eq!(g("x = '%.*f' % (2, 3.14159)", "x"), "'3.14'");
    // Mapping form.
    assert_eq!(
        g("x = '%(name)s is %(age)d' % {'name': 'x', 'age': 5}", "x"),
        "'x is 5'"
    );
    assert_eq!(g("x = '%c%c' % (72, 105)", "x"), "'Hi'");
    assert_eq!(g("x = '100%%' % ()", "x"), "'100%'");
}

#[test]
fn bignum_bitwise_shift_and_conversions() {
    // Shifts route through the BigInt path (no i64 wraparound / no panic).
    assert_eq!(g("x = 1 << 64", "x"), "18446744073709551616");
    assert_eq!(g("x = 1 << 100", "x"), "1267650600228229401496703205376");
    assert_eq!(g("x = -5 >> 1", "x"), "-3");
    // Bitwise ops on values beyond i64.
    assert_eq!(g("x = (10 ** 30) & 7", "x"), "0");
    assert_eq!(g("x = ~(10 ** 20)", "x"), "-100000000000000000001");
    // Exact integer comparison beyond f64 precision.
    assert_eq!(g("x = 10 ** 20 < 10 ** 20 + 1", "x"), "True");
    // int(float) and radix conversions are bignum-safe.
    assert_eq!(g("x = int(1e20)", "x"), "100000000000000000000");
    assert_eq!(g("x = hex(10 ** 20)", "x"), "'0x56bc75e2d63100000'");
    assert_eq!(g("x = abs(-(10 ** 20))", "x"), "100000000000000000000");
    // Base parsing with a prefix, and underscores.
    assert_eq!(g("x = int('0x1F', 16)", "x"), "31");
    assert_eq!(g("x = int('1_000')", "x"), "1000");
    // `bool` bit-ops stay `bool`.
    assert_eq!(g("x = True & False", "x"), "False");
    assert_eq!(g("x = True | False", "x"), "True");
}

#[test]
fn negative_shift_is_catchable_valueerror() {
    // `1 >> -1` must raise a catchable ValueError, never abort the process.
    assert_eq!(
        g(
            "try:\n    1 >> -1\n    x = 'no error'\nexcept ValueError as e:\n    x = str(e)",
            "x"
        ),
        "'negative shift count'"
    );
}

#[test]
fn custom_getitem_slice_and_slice_repr() {
    // A user `__getitem__` receiving a slice must not stack-overflow, and the
    // returned slice object reprs like CPython.
    assert_eq!(
        g(
            "class C:\n    def __getitem__(self, k):\n        return k\nx = C()[1:5:2]",
            "x"
        ),
        "slice(1, 5, 2)"
    );
    assert_eq!(
        g(
            "class C:\n    def __getitem__(self, k):\n        return k\nx = C()[::-1]",
            "x"
        ),
        "slice(None, None, -1)"
    );
}

#[test]
fn static_and_class_methods() {
    let src = "
class C:
    tag = 'cls'
    @staticmethod
    def f(x):
        return x * 2
    @classmethod
    def g(cls, x):
        return cls.tag + str(x)
    @classmethod
    def make(cls):
        return cls()
class D(C):
    tag = 'D'
via_cls = C.f(5)
via_inst = C().f(3)
cm_cls = C.g(5)
cm_inst = C().g(7)
cm_inherit = D.g(9)
unbound = (lambda h: h(10))(C.f)
alt_ctor = type(C.make()).__name__
";
    assert_eq!(g(src, "via_cls"), "10");
    assert_eq!(g(src, "via_inst"), "6");
    assert_eq!(g(src, "cm_cls"), "'cls5'");
    assert_eq!(g(src, "cm_inst"), "'cls7'");
    // classmethod binds the *derived* class, so D.g sees D.tag.
    assert_eq!(g(src, "cm_inherit"), "'D9'");
    assert_eq!(g(src, "unbound"), "20");
    assert_eq!(g(src, "alt_ctor"), "'C'");
}

#[test]
fn type_returns_a_real_class() {
    // type(x) compares/repr's as a class, not an internal builtin-function object.
    assert_eq!(g("x = type(5) == int", "x"), "True");
    assert_eq!(g("x = type('a') == str", "x"), "True");
    assert_eq!(g("x = type([]) == list", "x"), "True");
    assert_eq!(g("x = type(5) is int", "x"), "True");
    assert_eq!(g("x = type(5) is str", "x"), "False");
    assert_eq!(g("x = isinstance(int, type)", "x"), "True");
    assert_eq!(g("x = str(int)", "x"), "\"<class 'int'>\"");
    // A user class: type(instance) equals and is-identical to the class object.
    let src =
        "class B:\n    pass\nb = B()\neq = type(b) == B\nis_ = type(b) is B\nnm = type(b).__name__";
    assert_eq!(g(src, "eq"), "True");
    assert_eq!(g(src, "is_"), "True");
    assert_eq!(g(src, "nm"), "'B'");
}

#[test]
fn super_cooperative_inheritance() {
    // super().__init__ + method extension through a single chain.
    let src = "
class A:
    def __init__(self, x):
        self.x = x
    def greet(self):
        return 'A' + str(self.x)
class B(A):
    def __init__(self, x, y):
        super().__init__(x)
        self.y = y
    def greet(self):
        return super().greet() + 'B' + str(self.y)
b = B(1, 2)
coords = (b.x, b.y)
msg = b.greet()
";
    assert_eq!(g(src, "coords"), "(1, 2)");
    assert_eq!(g(src, "msg"), "'A1B2'");
}

#[test]
fn super_diamond_c3_mro() {
    // Cooperative super() across a diamond must visit each base once, in C3 order.
    let src = "
class A:
    def m(self):
        return ['A']
class B(A):
    def m(self):
        return ['B'] + super().m()
class C(A):
    def m(self):
        return ['C'] + super().m()
class D(B, C):
    def m(self):
        return ['D'] + super().m()
x = D().m()
";
    assert_eq!(g(src, "x"), "['D', 'B', 'C', 'A']");
}

#[test]
fn numeric_keys_unify_in_dict_and_set() {
    // 1, 1.0, True hash and compare equal, so they collapse to one key.
    assert_eq!(g("x = 1.0 in {1}", "x"), "True");
    assert_eq!(g("x = True in {1}", "x"), "True");
    assert_eq!(g("x = len({1, 1.0, True})", "x"), "1");
    // The set keeps the FIRST-inserted element object (1, an int).
    assert_eq!(g("x = sorted({1, 1.0, True})", "x"), "[1]");
    assert_eq!(g("x = {1, 1.0, True}", "x"), "{1}");
    // Dict keeps the first key object, updates the value.
    assert_eq!(g("x = {1: 'a', 1.0: 'b', True: 'c'}", "x"), "{1: 'c'}");
    assert_eq!(
        g("d = {}\nd[1] = 'a'\nd[1.0] = 'b'\nx = d", "x"),
        "{1: 'b'}"
    );
    // Bignum-valued float unifies with the bignum int key.
    assert_eq!(g("x = len({10 ** 20, float(10 ** 20)})", "x"), "1");
    // Merge / update follow the same rule.
    assert_eq!(g("x = {**{1: 'a'}, **{1.0: 'b'}}", "x"), "{1: 'b'}");
    assert_eq!(
        g("d = {1.0: 'a'}\nd.update({1: 'b'})\nx = d", "x"),
        "{1.0: 'b'}"
    );
    // float() accepts bignums and underscore-grouped literals.
    assert_eq!(g("x = float('1_000.5')", "x"), "1000.5");
}

#[test]
fn round_bankers_and_negative_ndigits() {
    // Round-half-to-even (banker's), returning an int with no ndigits.
    assert_eq!(g("x = round(2.5)", "x"), "2");
    assert_eq!(g("x = round(0.5)", "x"), "0");
    assert_eq!(g("x = round(1.5)", "x"), "2");
    assert_eq!(g("x = round(-2.5)", "x"), "-2");
    // Representation-correct: 2.675 is really 2.6749…, so it rounds down.
    assert_eq!(g("x = round(2.675, 2)", "x"), "2.67");
    assert_eq!(g("x = round(1.5 / 10.0, 1)", "x"), "0.1");
    // ndigits present -> float, even for a whole result.
    assert_eq!(g("x = round(2.5, 0)", "x"), "2.0");
    // Negative ndigits round ints/floats to powers of ten (half-to-even).
    assert_eq!(g("x = round(12345, -2)", "x"), "12300");
    assert_eq!(g("x = round(1250, -2)", "x"), "1200");
    assert_eq!(g("x = round(1350, -2)", "x"), "1400");
    assert_eq!(g("x = round(123.456, -1)", "x"), "120.0");
}

#[test]
fn format_negative_and_bignum_radix() {
    // Negative ints format as sign + magnitude, not two's complement.
    assert_eq!(g("x = '{:b}'.format(-7)", "x"), "'-111'");
    assert_eq!(g("x = '{:x}'.format(-255)", "x"), "'-ff'");
    assert_eq!(g("x = '{:#x}'.format(-255)", "x"), "'-0xff'");
    assert_eq!(g("x = '{:08b}'.format(-7)", "x"), "'-0000111'");
    // Bignum-safe radix + decimal formatting.
    assert_eq!(g("x = '{:x}'.format(10 ** 20)", "x"), "'56bc75e2d63100000'");
    assert_eq!(
        g("x = '{:d}'.format(10 ** 20)", "x"),
        "'100000000000000000000'"
    );
    // The `format()` builtin path (regression: had a double-borrow panic).
    assert_eq!(g("x = format(255, 'x')", "x"), "'ff'");
    assert_eq!(g("x = format(-7, 'b')", "x"), "'-111'");
}

#[test]
fn slice_negative_step_clamping() {
    // Start beyond len with a negative step clamps to the last index.
    assert_eq!(g("x = [1, 2, 3, 4, 5][5:-2:-2]", "x"), "[5]");
    assert_eq!(g("x = (10, 20, 30, 40)[5::-2]", "x"), "(40, 20)");
    assert_eq!(g("x = (10, 20, 30, 40)[5:-2:-2]", "x"), "(40,)");
    assert_eq!(g("x = [0, 1, 2, 3, 4, 5, 6][10:2:-2]", "x"), "[6, 4]");
    assert_eq!(g("x = [1, 2, 3, 4, 5][-1:-4:-1]", "x"), "[5, 4, 3]");
}

#[test]
fn range_membership_is_constant_time() {
    // O(1) membership must not iterate a huge range.
    assert_eq!(g("x = 999999999999 in range(1000000000000)", "x"), "True");
    assert_eq!(g("x = 4 in range(0, 10, 2)", "x"), "True");
    assert_eq!(g("x = 5 in range(0, 10, 2)", "x"), "False");
    assert_eq!(g("x = 4 in range(10, 0, -2)", "x"), "True");
    // Integral float equals its int value; a fractional float never matches.
    assert_eq!(g("x = 2.0 in range(5)", "x"), "True");
    assert_eq!(g("x = 2.5 in range(5)", "x"), "False");
}

#[test]
fn property_descriptor() {
    // Read-only property.
    assert_eq!(
        g(
            "class C:\n    @property\n    def x(self): return 42\nx = C().x",
            "x"
        ),
        "42"
    );
    // getter + setter round-trip.
    assert_eq!(
        g(
            "class C:\n    @property\n    def v(self): return self._v\n    @v.setter\n    def v(self, n): self._v = n * 2\nc = C()\nc.v = 5\nx = c.v",
            "x"
        ),
        "10"
    );
    // property() functional form with fget/fset.
    assert_eq!(
        g(
            "class C:\n    def _g(self): return self._n + 1\n    def _s(self, n): self._n = n\n    n = property(_g, _s)\nc = C()\nc.n = 10\nx = c.n",
            "x"
        ),
        "11"
    );
}

#[test]
fn user_data_descriptor() {
    // A data descriptor (__get__/__set__) overrides the instance dict.
    assert_eq!(
        g(
            "class D:\n    def __get__(self, o, t=None): return o._raw * 3\n    def __set__(self, o, val): o._raw = val\nclass C:\n    d = D()\nc = C()\nc.d = 4\nx = c.d",
            "x"
        ),
        "12"
    );
}

#[test]
fn set_name_hook() {
    assert_eq!(
        g(
            "seen = []\nclass D:\n    def __set_name__(self, owner, name): seen.append((owner.__name__, name))\nclass C:\n    a = D()\n    b = D()\nx = seen",
            "x"
        ),
        "[('C', 'a'), ('C', 'b')]"
    );
}

#[test]
fn call_dunder() {
    assert_eq!(
        g(
            "class C:\n    def __call__(self, x): return x + 1\nc = C()\nx = c(41)",
            "x"
        ),
        "42"
    );
    assert_eq!(
        g(
            "class C:\n    def __call__(self): return 0\nx = callable(C())",
            "x"
        ),
        "True"
    );
    assert_eq!(g("class C:\n    pass\nx = callable(C())", "x"), "False");
}

#[test]
fn getattr_fallback() {
    assert_eq!(
        g(
            "class C:\n    def __getattr__(self, n): return 'dyn:' + n\nx = C().missing",
            "x"
        ),
        "'dyn:missing'"
    );
}

#[test]
fn format_dunder() {
    // f-string honors __format__ with the spec.
    assert_eq!(
        g(
            "class C:\n    def __format__(self, s): return 'F[' + s + ']'\nx = f'{C():>3}'",
            "x"
        ),
        "'F[>3]'"
    );
    // str.format honors __format__ and !r conversion.
    assert_eq!(
        g("class C:\n    def __format__(self, s): return 'z'\n    def __repr__(self): return 'R'\nx = '{}-{!r}'.format(C(), C())", "x"),
        "'z-R'"
    );
    // format() builtin.
    assert_eq!(
        g(
            "class C:\n    def __format__(self, s): return 'q' + s\nx = format(C(), 'w')",
            "x"
        ),
        "'qw'"
    );
}

#[test]
fn ne_derived_and_not_implemented() {
    // __ne__ is derived from __eq__ when not defined.
    assert_eq!(
        g("class C:\n    def __init__(s, v): s.v = v\n    def __eq__(s, o): return s.v == o.v\nx = (C(1) == C(1), C(1) != C(2), C(1) != C(1))", "x"),
        "(True, True, False)"
    );
    // Returning NotImplemented falls back to identity (== against a foreign type).
    assert_eq!(
        g("class A:\n    def __eq__(s, o):\n        if isinstance(o, A): return True\n        return NotImplemented\nx = (A() == A(), A() == 5, 5 == A())", "x"),
        "(True, False, False)"
    );
}

#[test]
fn unary_dunders() {
    // Unwrap to scalars so the test doesn't depend on __repr__ dispatch in the
    // read-back harness (repr_of is &self and can't call a method).
    assert_eq!(
        g("class V:\n    def __init__(s, x): s.x = x\n    def __neg__(s): return V(-s.x)\n    def __abs__(s): return V(abs(s.x))\n    def __invert__(s): return V(~s.x)\n    def __pos__(s): return V(+s.x)\nx = ((-V(5)).x, abs(V(-3)).x, (~V(4)).x, (+V(7)).x)", "x"),
        "(-5, 3, -5, 7)"
    );
}

#[test]
fn iteration_protocol() {
    // __getitem__ sequence-protocol iteration.
    assert_eq!(
        g("class S:\n    def __init__(s): s.d = [10, 20, 30]\n    def __getitem__(s, i):\n        if i >= len(s.d): raise IndexError\n        return s.d[i]\nx = [list(S()), 20 in S(), 99 in S()]", "x"),
        "[[10, 20, 30], True, False]"
    );
    // __contains__ overrides iteration.
    assert_eq!(
        g(
            "class C:\n    def __contains__(s, x): return x == 42\nx = (42 in C(), 1 in C())",
            "x"
        ),
        "(True, False)"
    );
    // __reversed__.
    assert_eq!(
        g(
            "class C:\n    def __reversed__(s): return iter([3, 2, 1])\nx = list(reversed(C()))",
            "x"
        ),
        "[3, 2, 1]"
    );
}

#[test]
fn new_dunder() {
    // __new__ creates the instance and __init__ receives the same args.
    assert_eq!(
        g("class C:\n    def __new__(cls, x): return object.__new__(cls)\n    def __init__(self, x): self.x = x * 2\nx = C(7).x", "x"),
        "14"
    );
    // __new__ returning a foreign object skips __init__.
    assert_eq!(
        g("class C:\n    def __new__(cls): return 99\n    def __init__(self): self.bad = True\nx = C()", "x"),
        "99"
    );
}

#[test]
fn bool_len_dunder_dispatch() {
    // bool()/any/all honor __bool__ then __len__ on instances.
    assert_eq!(
        g("class C:\n    def __init__(s, n): s.n = n\n    def __len__(s): return s.n\nx = (bool(C(0)), bool(C(3)), any([C(0), C(2)]), all([C(1), C(0)]))", "x"),
        "(False, True, True, False)"
    );
    assert_eq!(
        g(
            "class B:\n    def __bool__(s): return False\nx = bool(B())",
            "x"
        ),
        "False"
    );
}

#[test]
fn bare_reraise_in_handler() {
    // A bare `raise` in an except handler re-raises the active exception, caught
    // by an outer handler.
    assert_eq!(
        g(
            "def f():\n    try:\n        raise ValueError('boom')\n    except ValueError:\n        raise\nx = 'unset'\ntry:\n    f()\nexcept ValueError as e:\n    x = str(e)",
            "x"
        ),
        "'boom'"
    );
}

#[test]
fn instance_and_class_introspection() {
    // Instance __class__ / __dict__ and vars().
    assert_eq!(
        g("class C:\n    def __init__(s): s.a = 1; s.b = 2\nc = C()\nx = (c.__class__.__name__, c.__dict__, vars(c))", "x"),
        "('C', {'a': 1, 'b': 2}, {'a': 1, 'b': 2})"
    );
    // Class __bases__ / __mro__ names.
    assert_eq!(
        g("class A: pass\nclass B(A): pass\nx = ([b.__name__ for b in B.__bases__], [c.__name__ for c in B.__mro__])", "x"),
        "(['A'], ['B', 'A', 'object'])"
    );
    // User class repr carries the __main__ module qualifier (builtins don't).
    assert_eq!(
        g("class Widget: pass\nx = repr(Widget)", "x"),
        "\"<class '__main__.Widget'>\""
    );
}

#[test]
fn generator_send_throw_close() {
    // .send() feeds a value into the yield expression.
    assert_eq!(
        g("def acc():\n    t = 0\n    while True:\n        x = yield t\n        t += x\na = acc()\nnext(a)\ny1 = a.send(5)\ny2 = a.send(10)\nx = (y1, y2)", "x"),
        "(5, 15)"
    );
    // .throw() raises at the suspended yield; a handler can resume.
    assert_eq!(
        g("def g():\n    try:\n        yield 1\n    except ValueError:\n        yield 99\ngen = g()\nnext(gen)\nx = gen.throw(ValueError())", "x"),
        "99"
    );
    // .close() runs finally and stops the generator.
    assert_eq!(
        g("log = []\ndef g():\n    try:\n        yield 1\n    finally:\n        log.append('closed')\ngen = g()\nnext(gen)\ngen.close()\nx = log", "x"),
        "['closed']"
    );
}

#[test]
fn generator_return_value() {
    // StopIteration carries the generator's return value.
    assert_eq!(
        g("def g():\n    yield 1\n    return 42\ngen = g()\nnext(gen)\nval = None\ntry:\n    next(gen)\nexcept StopIteration as e:\n    val = e.value\nx = val", "x"),
        "42"
    );
    // `yield from` evaluates to the delegated generator's return value.
    assert_eq!(
        g("def sub():\n    yield 1\n    yield 2\n    return 99\ndef main():\n    r = yield from sub()\n    yield r\nx = list(main())", "x"),
        "[1, 2, 99]"
    );
}

#[test]
fn keyword_only_defaults() {
    // A keyword-only param with a default may be omitted.
    assert_eq!(
        g(
            "def f(a, *, c, d=4): return a + c + d\nx = (f(1, c=3), f(1, c=3, d=10))",
            "x"
        ),
        "(8, 14)"
    );
    // All-optional keyword-only.
    assert_eq!(g("def f(a, *, c=10): return a + c\nx = f(1)", "x"), "11");
    // Lambda keyword-only default.
    assert_eq!(
        g("h = lambda a, *, b=2: a * b\nx = (h(5), h(5, b=3))", "x"),
        "(10, 15)"
    );
    // Mixed positional + keyword-only defaults.
    assert_eq!(
        g(
            "def f(a=1, b=2, *, c=3, d=4): return (a, b, c, d)\nx = (f(), f(10, c=30))",
            "x"
        ),
        "((1, 2, 3, 4), (10, 2, 30, 4))"
    );
}

#[test]
fn zero_to_negative_power_raises() {
    // `0 ** <negative>` is a ZeroDivisionError, not `inf`.
    assert_eq!(
        g(
            "x = 'unset'\ntry:\n    0 ** -1\nexcept ZeroDivisionError:\n    x = 'zde'",
            "x"
        ),
        "'zde'"
    );
    // Non-zero base still works.
    assert_eq!(g("x = 2 ** -1", "x"), "0.5");
}

#[test]
fn slots_enforcement() {
    // A fully-slotted instance rejects undeclared attributes.
    assert_eq!(
        g("class P:\n    __slots__ = ('x', 'y')\n    def __init__(s): s.x = 1; s.y = 2\np = P()\nres = 'unset'\ntry:\n    p.z = 3\nexcept AttributeError:\n    res = 'blocked'\nx = (p.x, p.y, res)", "x"),
        "(1, 2, 'blocked')"
    );
    // A non-slotted base restores the instance __dict__ (slots don't restrict).
    assert_eq!(
        g("class B: pass\nclass D(B):\n    __slots__ = ('a',)\nd = D()\nd.a = 1\nd.b = 2\nx = (d.a, d.b)", "x"),
        "(1, 2)"
    );
}

/// A `__slots__` entry installs a `member_descriptor` in the declaring class:
/// `C.x` reads it (through subclasses too, until a class binds the name),
/// it drives the slot by hand through `__get__`/`__set__`/`__delete__`, it
/// applies only to instances of its class, `C.__dict__` and `dir()` carry it,
/// a slotted `__doc__` with no docstring is one, and dict-valued `__slots__`
/// declares its keys. Expected values are CPython 3.14.7's.
#[test]
fn slots_install_member_descriptors() {
    let src = r#"class C:
    __slots__ = ('x', '__y', '__dict__')
class D(C):
    __slots__ = ['z']
class E(D):
    x = 5
class S:
    __slots__ = ('__doc__',)
class U:
    __slots__ = {'k': 'doc'}
m = C.x
d = D()
m.__set__(d, 3)
got = m.__get__(d, C)
m.__delete__(d)
try:
    d.x
except AttributeError as e:
    gone = str(e)
try:
    m.__get__(5)
except TypeError as e:
    bad = str(e)
u = U()
u.k = 7
x = [repr(C.x), repr(D.z), E.x, repr(C._C__y), m.__name__, m.__qualname__, m.__objclass__ is C, got, gone, bad, m.__get__(None, C) is m, C.x is D.x, C.__dict__['x'] is m, 'z' in dir(D), repr(S.__doc__), repr(U.k), u.k]
"#;
    assert_eq!(
        g(src, "x"),
        r#"["<member 'x' of 'C' objects>", "<member 'z' of 'D' objects>", 5, "<member '_C__y' of 'C' objects>", 'x', 'C.x', True, 3, "'D' object has no attribute 'x'", "descriptor 'x' for 'C' objects doesn't apply to a 'int' object", True, True, True, True, "<member '__doc__' of 'S' objects>", "<member 'k' of 'U' objects>", 7]"#
    );
}

#[test]
fn complex_arithmetic() {
    assert_eq!(g("x = (1+2j) + (3+4j)", "x"), "(4+6j)");
    assert_eq!(g("x = (1+2j) * (3+4j)", "x"), "(-5+10j)");
    assert_eq!(g("x = (1+2j) - (3+4j)", "x"), "(-2-2j)");
    assert_eq!(g("x = complex(1, 2)", "x"), "(1+2j)");
    assert_eq!(g("x = complex('1+2j')", "x"), "(1+2j)");
    assert_eq!(g("x = complex('-2j')", "x"), "-2j");
    assert_eq!(g("x = abs(3+4j)", "x"), "5.0");
    assert_eq!(g("x = (2+3j).conjugate()", "x"), "(2-3j)");
    assert_eq!(g("x = ((2+3j).real, (2+3j).imag)", "x"), "(2.0, 3.0)");
    assert_eq!(g("x = (2+3j) ** 2", "x"), "(-5+12j)");
    assert_eq!(g("x = 2j ** 2", "x"), "(-4+0j)");
    // A negative real base to a fractional power yields a complex root.
    assert_eq!(
        g("x = (-8) ** (1/3)", "x"),
        "(1.0000000000000002+1.7320508075688772j)"
    );
    assert_eq!(g("x = (1+2j) == (1+2j)", "x"), "True");
    assert_eq!(g("x = bool(0j)", "x"), "False");
    // A zero-imaginary complex keys the same slot as the equal real number.
    assert_eq!(g("x = complex(1, 0) in {1}", "x"), "True");
}

#[test]
fn exception_chaining() {
    // `raise X from Y` sets __cause__ (and __suppress_context__).
    assert_eq!(
        g(
            "try:\n    try:\n        raise ValueError('inner')\n    except ValueError as e:\n        raise TypeError('outer') from e\nexcept TypeError as t:\n    x = type(t.__cause__).__name__",
            "x"
        ),
        "'ValueError'"
    );
    assert_eq!(
        g(
            "try:\n    try:\n        raise ValueError('inner')\n    except ValueError as e:\n        raise TypeError('outer') from e\nexcept TypeError as t:\n    x = t.__suppress_context__",
            "x"
        ),
        "True"
    );
    // Implicit __context__ during handling; no explicit cause.
    assert_eq!(
        g(
            "try:\n    try:\n        raise ValueError('v')\n    except ValueError:\n        raise TypeError('t')\nexcept TypeError as t:\n    x = (type(t.__context__).__name__, t.__cause__)",
            "x"
        ),
        "('ValueError', None)"
    );
    // User exception class carries a chain via the side table.
    assert_eq!(
        g(
            "class E(Exception): pass\ntry:\n    raise E('x') from ValueError('c')\nexcept E as e:\n    x = type(e.__cause__).__name__",
            "x"
        ),
        "'ValueError'"
    );
}

#[test]
fn lazy_iterators() {
    // zip/map/filter/enumerate are lazy iterator objects, not eager lists.
    assert_eq!(g("x = type(zip([1],[2])).__name__", "x"), "'zip'");
    assert_eq!(g("x = type(map(str,[1])).__name__", "x"), "'map'");
    assert_eq!(g("x = type(filter(None,[1])).__name__", "x"), "'filter'");
    assert_eq!(g("x = type(enumerate([1])).__name__", "x"), "'enumerate'");
    // next() drives them; they exhaust once.
    assert_eq!(
        g(
            "z = zip([1,2],[3,4])\nx = (next(z), list(z), next(z, 'end'))",
            "x"
        ),
        "((1, 3), [(2, 4)], 'end')"
    );
    assert_eq!(g("x = list(map(lambda a: a*2, [1,2,3]))", "x"), "[2, 4, 6]");
    assert_eq!(
        g("x = list(filter(lambda a: a % 2, range(10)))", "x"),
        "[1, 3, 5, 7, 9]"
    );
    assert_eq!(
        g("x = list(enumerate('ab', start=5))", "x"),
        "[(5, 'a'), (6, 'b')]"
    );
    // reversed is a one-shot iterator, not a list.
    assert_eq!(
        g("r = reversed([1,2,3])\nx = (next(r), list(r))", "x"),
        "(3, [2, 1])"
    );
    // Infinite source never materializes (would hang if eager).
    assert_eq!(
        g(
            "def c():\n    i=0\n    while True:\n        yield i\n        i+=1\nx = list(zip(c(), ['a','b','c']))",
            "x"
        ),
        "[(0, 'a'), (1, 'b'), (2, 'c')]"
    );
}

#[test]
fn frozenset_type() {
    assert_eq!(g("x = frozenset([1,2,2])", "x"), "frozenset({1, 2})");
    assert_eq!(g("x = frozenset()", "x"), "frozenset()");
    assert_eq!(g("x = type(frozenset()).__name__", "x"), "'frozenset'");
    // Hashable: usable as a dict key and a set member.
    assert_eq!(
        g("d = {frozenset([1,2]): 'a'}\nx = d[frozenset([2,1])]", "x"),
        "'a'"
    );
    assert_eq!(
        g(
            "x = len({frozenset([1,2]), frozenset([2,1]), frozenset([3])})",
            "x"
        ),
        "2"
    );
    // Set algebra: result type follows the left operand.
    assert_eq!(
        g("x = type(frozenset([1,2]) | {3}).__name__", "x"),
        "'frozenset'"
    );
    assert_eq!(g("x = type({1,2} | frozenset([3])).__name__", "x"), "'set'");
    assert_eq!(
        g("x = frozenset([1,2,3]) & frozenset([2,3,4])", "x"),
        "frozenset({2, 3})"
    );
    // isinstance: frozenset is not a set and vice versa.
    assert_eq!(
        g("x = (isinstance(frozenset(), frozenset), isinstance(frozenset(), set), isinstance({1}, frozenset))", "x"),
        "(True, False, False)"
    );
    // set == frozenset by membership.
    assert_eq!(g("x = frozenset([1,2]) == {1,2}", "x"), "True");
}

#[test]
fn set_ops_and_comparisons() {
    // Subset partial-order operators.
    assert_eq!(
        g("x = ({1,2} <= {1,2,3}, {1,2} < {1,2})", "x"),
        "(True, False)"
    );
    assert_eq!(
        g("x = ({1,2} < {3,4}, {1,2} > {3,4})", "x"),
        "(False, False)"
    );
    assert_eq!(g("x = {1,2,3} > {1,2}", "x"), "True");
    // isdisjoint and the *_update mutators (accept any iterable).
    assert_eq!(g("x = {1,2}.isdisjoint([3,4])", "x"), "True");
    assert_eq!(g("x = {1,2}.isdisjoint([2,3])", "x"), "False");
    assert_eq!(
        g("s = {1,2,3}\ns.intersection_update([2,3,4])\nx = s", "x"),
        "{2, 3}"
    );
    assert_eq!(
        g("s = {1,2,3}\ns.difference_update([2])\nx = s", "x"),
        "{1, 3}"
    );
    assert_eq!(
        g(
            "s = {1,2,3}\ns.symmetric_difference_update([3,4])\nx = s",
            "x"
        ),
        "{1, 2, 4}"
    );
    assert_eq!(g("x = {1,2,3}.issubset([1,2,3,4])", "x"), "True");
}

#[test]
fn dict_views_and_merge() {
    // Views are live view objects, not list snapshots.
    assert_eq!(
        g("d = {1:2,3:4}\nx = type(d.keys()).__name__", "x"),
        "'dict_keys'"
    );
    assert_eq!(g("d = {1:2,3:4}\nx = d.keys()", "x"), "dict_keys([1, 3])");
    assert_eq!(
        g("d = {1:2,3:4}\nx = d.items()", "x"),
        "dict_items([(1, 2), (3, 4)])"
    );
    // Live update: a view reflects later mutation.
    assert_eq!(
        g("d = {1:2}\nk = d.keys()\nd[3] = 4\nx = sorted(k)", "x"),
        "[1, 3]"
    );
    // View set-ops return a set.
    assert_eq!(g("d = {1:2}\nx = d.keys() | {3}", "x"), "{1, 3}");
    assert_eq!(g("d = {1:2,3:4}\nx = d.items() & {(1,2)}", "x"), "{(1, 2)}");
    // fromkeys, dict merge, update variants.
    assert_eq!(
        g("x = dict.fromkeys([1,2,3])", "x"),
        "{1: None, 2: None, 3: None}"
    );
    assert_eq!(g("x = dict.fromkeys([1,2], 0)", "x"), "{1: 0, 2: 0}");
    assert_eq!(g("x = {1:2} | {3:4}", "x"), "{1: 2, 3: 4}");
    assert_eq!(g("d = {1:2}\nd |= {3:4}\nx = d", "x"), "{1: 2, 3: 4}");
    assert_eq!(
        g("d = {}\nd.update(a=1, b=2)\nx = d", "x"),
        "{'a': 1, 'b': 2}"
    );
    assert_eq!(
        g("d = {}\nd.update([(1,2),(3,4)])\nx = d", "x"),
        "{1: 2, 3: 4}"
    );
}

#[test]
fn range_methods_and_equality() {
    assert_eq!(g("x = range(10)[2:8:2]", "x"), "range(2, 8, 2)");
    assert_eq!(g("x = list(range(10)[2:8:2])", "x"), "[2, 4, 6]");
    assert_eq!(g("x = range(10)[::-1]", "x"), "range(9, -1, -1)");
    assert_eq!(g("x = range(10).index(4)", "x"), "4");
    assert_eq!(g("x = range(0,20,2).index(6)", "x"), "3");
    assert_eq!(
        g("x = (range(10).count(4), range(10).count(99))", "x"),
        "(1, 0)"
    );
    assert_eq!(g("x = range(10) == range(0, 10)", "x"), "True");
    assert_eq!(g("x = range(0) == range(5, 5)", "x"), "True");
    assert_eq!(g("x = range(0,10,2) == range(0,11,2)", "x"), "False");
    assert_eq!(g("x = range(0,10,2) == range(0,9,2)", "x"), "True");
}

#[test]
fn slice_assignment_and_del() {
    assert_eq!(g("x = [1,2,3,4,5]\nx[1:3] = [9]\n", "x"), "[1, 9, 4, 5]");
    assert_eq!(
        g("x = [1,2,3,4,5]\nx[1:1] = [8,9]\n", "x"),
        "[1, 8, 9, 2, 3, 4, 5]"
    );
    assert_eq!(
        g("x = [1,2,3,4,5,6]\nx[::2] = [7,8,9]\n", "x"),
        "[7, 2, 8, 4, 9, 6]"
    );
    assert_eq!(g("x = [1,2,3]\nx[:] = [9,9,9,9]\n", "x"), "[9, 9, 9, 9]");
    assert_eq!(g("x = [1,2,3,4,5]\nx[1:4] = []\n", "x"), "[1, 5]");
    assert_eq!(g("x = [1,2,3,4,5]\ndel x[1:3]\n", "x"), "[1, 4, 5]");
    assert_eq!(g("x = [1,2,3,4,5,6]\ndel x[::2]\n", "x"), "[2, 4, 6]");
    // A generator RHS is materialized without a borrow panic.
    assert_eq!(
        g("x = [1,2,3]\nx[1:2] = (i for i in [7,8])\n", "x"),
        "[1, 7, 8, 3]"
    );
}

#[test]
fn str_methods_tier5() {
    assert_eq!(g("x = 'a.b.c'.partition('.')", "x"), "('a', '.', 'b.c')");
    assert_eq!(g("x = 'a.b.c'.rpartition('.')", "x"), "('a.b', '.', 'c')");
    assert_eq!(g("x = 'x'.partition('.')", "x"), "('x', '', '')");
    assert_eq!(g("x = 'abcb'.rindex('b')", "x"), "3");
    assert_eq!(
        g("x = ('123'.isnumeric(), 'abc'.isnumeric())", "x"),
        "(True, False)"
    );
    assert_eq!(
        g("x = ('1'.isdecimal(), '\u{00bd}'.isdecimal())", "x"),
        "(True, False)"
    );
    assert_eq!(
        g("x = ('Hello World'.istitle(), 'hello'.istitle())", "x"),
        "(True, False)"
    );
    assert_eq!(
        g("x = ('abc'.isidentifier(), '1a'.isidentifier())", "x"),
        "(True, False)"
    );
    assert_eq!(g("x = 'a\\tbc'.expandtabs(4)", "x"), "'a   bc'");
    assert_eq!(g("x = 'abc'.translate({97:98})", "x"), "'bbc'");
    assert_eq!(
        g("x = 'hello'.translate(str.maketrans('lo','LO'))", "x"),
        "'heLLO'"
    );
    assert_eq!(g("x = str.maketrans('ab','xy')", "x"), "{97: 120, 98: 121}");
    assert_eq!(g("x = '{a:.2f}'.format_map({'a':3.14159})", "x"), "'3.14'");
}

#[test]
fn repr_escaping_and_ascii_and_octal() {
    // repr escapes C0 controls; ascii escapes non-ASCII. `g` reprs the string
    // global, so these are the double-repr forms python3 also produces.
    assert_eq!(g(r#"x = repr("a\x00b\x1f")"#, "x"), r#""'a\\x00b\\x1f'""#);
    assert_eq!(g("x = ascii('caf\u{00e9}')", "x"), r#""'caf\\xe9'""#);
    // Octal string escape.
    assert_eq!(g(r#"x = "\101\102\103""#, "x"), "'ABC'");
    // Printable Unicode is kept verbatim in repr.
    assert_eq!(g("x = repr('\u{00e9}')", "x"), "\"'\u{00e9}'\"");
}

#[test]
fn three_arg_type_and_posonly() {
    // Dynamic class creation via 3-arg type().
    assert_eq!(
        g("C = type('C', (), {'x': 5})\nx = (C.x, C.__name__)", "x"),
        "(5, 'C')"
    );
    assert_eq!(
        g(
            "C = type('C', (), {'m': lambda self: 42})\nx = C().m()",
            "x"
        ),
        "42"
    );
    assert_eq!(
        g(
            "class B:\n    def f(self): return 7\nD = type('D', (B,), {})\nx = D().f()",
            "x"
        ),
        "7"
    );
    // Positional-only enforcement.
    assert_eq!(
        g("def f(a, b, /, c): return a+b+c\nx = f(1, 2, c=3)", "x"),
        "6"
    );
    assert_eq!(
        g("def f(a, /, **kw): return (a, kw)\nx = f(1, a=2)", "x"),
        "(1, {'a': 2})"
    );
    assert_eq!(
        g(
            "def f(a, b, /): return a+b\ntry:\n    f(a=1, b=2)\nexcept TypeError:\n    x = 'rejected'",
            "x"
        ),
        "'rejected'"
    );
}

#[test]
fn named_unicode_escapes() {
    // \N{NAME} resolves to the codepoint, in normal strings and f-strings.
    // Expected values match CPython 3.14 byte for byte.
    assert_eq!(g("x = '\\N{LATIN SMALL LETTER E WITH ACUTE}'", "x"), "'é'");
    assert_eq!(
        g("x = '\\N{GREEK SMALL LETTER ALPHA}\\N{BULLET}'", "x"),
        "'α•'"
    );
    assert_eq!(g("x = len('\\N{ROCKET}')", "x"), "1");
    assert_eq!(g("x = ord('\\N{SNOWMAN}')", "x"), "9731");
    // Case-insensitive name matching (CPython accepts lowercase).
    assert_eq!(g("x = '\\N{bullet}'", "x"), "'•'");
    // f-string: the escape's braces are not a replacement field.
    assert_eq!(g("x = f'a\\N{BULLET}b {1+1}'", "x"), "'a•b 2'");
    assert_eq!(g("x = f'\\N{ROCKET}{7}'", "x"), "'🚀7'");
    // An escaped backslash means \N is literal, not an escape.
    assert_eq!(g("x = '\\\\N{BULLET}'", "x"), "'\\\\N{BULLET}'");
}

#[test]
fn named_unicode_escape_errors() {
    // Unknown name (CPython's exact unicodeescape error, byte-identical payload).
    let e = eval_str("x = '\\N{NOT A REAL NAME}'").unwrap_err();
    assert!(
        e.contains(
            "(unicode error) 'unicodeescape' codec can't decode bytes in position 0-18: unknown Unicode character name"
        ),
        "got: {e}"
    );
    // Position offset accounts for a leading char.
    let e = eval_str("x = 'x\\N{BOGUS NAME HERE}'").unwrap_err();
    assert!(
        e.contains("position 1-19: unknown Unicode character name"),
        "got: {e}"
    );
    // Empty braces -> malformed.
    let e = eval_str("x = '\\N{}'").unwrap_err();
    assert!(
        e.contains("position 0-2: malformed \\N character escape"),
        "got: {e}"
    );
    // Missing brace -> malformed.
    let e = eval_str("x = '\\Nfoo'").unwrap_err();
    assert!(
        e.contains("position 0-1: malformed \\N character escape"),
        "got: {e}"
    );
    // Unterminated brace -> malformed, spans to end of literal.
    let e = eval_str("x = '\\N{FOO'").unwrap_err();
    assert!(
        e.contains("position 0-5: malformed \\N character escape"),
        "got: {e}"
    );
    // CPython matches case-insensitively but NOT loosely: stray whitespace or
    // underscore-for-space must fail.
    //
    // A bare `is_err()` here passed on ANY failure, including one whose message
    // CPython never produced — and pythonrs emitted this diagnostic with no
    // exception name at all (`(unicode error) …` where CPython prints
    // `SyntaxError: (unicode error) …`), which `is_err()` could not see. Every
    // expectation below is byte-checked against `python3 -c` on 3.14.6.
    for (src, want) in [
        (
            "x = '\\N{ SPACE}'",
            "SyntaxError: (unicode error) 'unicodeescape' codec can't decode bytes \
             in position 0-9: unknown Unicode character name",
        ),
        (
            "x = '\\N{GREEK_SMALL_LETTER_ALPHA}'",
            "SyntaxError: (unicode error) 'unicodeescape' codec can't decode bytes \
             in position 0-27: unknown Unicode character name",
        ),
        // f-string unknown name also errors.
        (
            "x = f'\\N{NOPE}'",
            "SyntaxError: (unicode error) 'unicodeescape' codec can't decode bytes \
             in position 0-7: unknown Unicode character name",
        ),
    ] {
        assert_eq!(
            eval_str(src).expect_err("must be rejected"),
            want,
            "for {src}"
        );
    }
}

/// `\x`/`\u`/`\U` take a FIXED number of hex digits. Too few is a `SyntaxError`,
/// not a shorter escape — pythonrs read whatever digits were present and silently
/// produced a different string (`'\x2'` became `'\x02'`, `'\xzz'` became `'zz'`).
/// Bytes literals reject the same defect with `PyBytes_DecodeEscape`'s different
/// wording, and do not treat `\u`/`\U`/`\N` as escapes at all.
///
/// Every expectation is byte-checked against `python3 -c 'print(repr(<lit>))'`
/// on CPython 3.14.6.
#[test]
fn fixed_width_hex_escapes_reject_a_short_digit_run() {
    const UNI: &str = "SyntaxError: (unicode error) 'unicodeescape' codec can't decode bytes";
    for (src, want) in [
        (
            "x = '\\x2'",
            format!("{UNI} in position 0-2: truncated \\xXX escape"),
        ),
        (
            "x = '\\x'",
            format!("{UNI} in position 0-1: truncated \\xXX escape"),
        ),
        // A non-hex character ends the digit run where it stands.
        (
            "x = '\\xzz'",
            format!("{UNI} in position 0-1: truncated \\xXX escape"),
        ),
        (
            "x = '\\u12'",
            format!("{UNI} in position 0-3: truncated \\uXXXX escape"),
        ),
        (
            "x = '\\uzzzz'",
            format!("{UNI} in position 0-1: truncated \\uXXXX escape"),
        ),
        (
            "x = '\\U0001'",
            format!("{UNI} in position 0-5: truncated \\UXXXXXXXX escape"),
        ),
        // Past U+10FFFF: the digits are all there, the code point is not legal.
        (
            "x = '\\U00110000'",
            format!("{UNI} in position 0-9: illegal Unicode character"),
        ),
        (
            "x = '\\UFFFFFFFF'",
            format!("{UNI} in position 0-9: illegal Unicode character"),
        ),
        (
            "x = b'\\x2'",
            "SyntaxError: (value error) invalid \\x escape at position 0".to_string(),
        ),
        (
            "x = b'\\xzz'",
            "SyntaxError: (value error) invalid \\x escape at position 0".to_string(),
        ),
    ] {
        assert_eq!(
            eval_str(src).expect_err("must be rejected"),
            want,
            "for {src}"
        );
    }
    // …and the well-formed forms still decode, pinned by VALUE so a fix that
    // rejected everything would fail here.
    assert_eq!(g("x = '\\xff'", "x"), "'\u{ff}'");
    assert_eq!(g("x = '\\u00e9'", "x"), "'\u{e9}'");
    assert_eq!(g("x = repr('\\U0001F600')", "x"), "\"'\u{1f600}'\"");
    assert_eq!(g("x = b'\\xff'", "x"), "b'\\xff'");
    assert_eq!(g("x = b'a\\x2b'", "x"), "b'a+'");
    assert_eq!(g("x = r'\\x2'", "x"), "'\\\\x2'");
    // In a bytes literal `\u`/`\U`/`\N` are two literal characters, not escapes:
    // pythonrs decoded them and turned six bytes into one.
    assert_eq!(g("x = b'\\u1234'", "x"), "b'\\\\u1234'");
    assert_eq!(g("x = b'\\N{BULLET}'", "x"), "b'\\\\N{BULLET}'");
    assert_eq!(g("x = b'\\U0001F600'", "x"), "b'\\\\U0001F600'");
}

#[test]
fn decode_escapes_named_unicode_unit() {
    use pythonrs::lexer::decode_escapes;
    assert_eq!(decode_escapes("\\N{BULLET}", false).unwrap(), "•");
    assert_eq!(
        decode_escapes("\\N{LATIN SMALL LETTER E WITH ACUTE}", false).unwrap(),
        "é"
    );
    // Raw strings keep the escape literal.
    assert_eq!(decode_escapes("\\N{BULLET}", true).unwrap(), "\\N{BULLET}");
    // Pinned to the message, not merely to "errored": a bare `is_err()` cannot
    // tell a correct rejection from a rejection for the wrong reason.
    assert_eq!(
        decode_escapes("\\N{ SPACE}", false).expect_err("loose name must be rejected"),
        "SyntaxError: (unicode error) 'unicodeescape' codec can't decode bytes \
         in position 0-9: unknown Unicode character name"
    );
}

#[test]
fn set_repr_cpython_hash_order() {
    // A set/frozenset of machine ints iterates and reprs in CPython's
    // open-addressing table order, not insertion order. `set(iterable)` builds
    // incrementally, exactly as pythonrs does, so these match byte-for-byte.
    assert_eq!(g("x = set([3, 1, 2])", "x"), "{1, 2, 3}");
    assert_eq!(g("x = set([10, 5, 1, 2, 3])", "x"), "{1, 2, 3, 5, 10}");
    assert_eq!(g("x = set([-1, -5, 3])", "x"), "{3, -5, -1}");
    assert_eq!(g("x = set([100, 1, 50])", "x"), "{1, 50, 100}");
    assert_eq!(g("x = frozenset([3, 1, 2])", "x"), "frozenset({1, 2, 3})");
    // Colliding ints beyond the initial table (drives a resize + linear probing).
    assert_eq!(g("x = set([9, 1, 17, 25, 33])", "x"), "{33, 1, 9, 17, 25}");
    // Iteration follows the same order.
    assert_eq!(
        g("x = list(set([10, 5, 1, 2, 3]))", "x"),
        "[1, 2, 3, 5, 10]"
    );
    // `1`, `1.0`, `True` unify to one element (int key), repr uses the first.
    assert_eq!(g("x = set([2.0, 1])", "x"), "{1, 2.0}");
}

#[test]
fn metaclasses() {
    // `class A(metaclass=M)` runs `M.__new__`/`M.__init__`; `type(A) is M`.
    let base = "class M(type):\n    def __new__(mcls, name, bases, ns):\n        ns['injected'] = 99\n        return super().__new__(mcls, name, bases, ns)\n    def __init__(cls, name, bases, ns):\n        cls.tag = name.lower()\n        super().__init__(name, bases, ns)\nclass A(metaclass=M):\n    pass\n";
    assert_eq!(
        g(&format!("{base}x = (A.injected, A.tag, type(A) is M)"), "x"),
        "(99, 'a', True)"
    );
    // A subclass inherits the metaclass (no explicit `metaclass=`).
    assert_eq!(
        g(
            &format!("{base}class B(A): pass\nx = (type(B) is M, B.injected)"),
            "x"
        ),
        "(True, 99)"
    );
    // A metaclass method is callable on the class, bound to the class.
    assert_eq!(
        g("class M(type):\n    def kind(cls): return cls.__name__ + '!'\nclass A(metaclass=M): pass\nx = A.kind()", "x"),
        "'A!'"
    );
    // Metaclass `__call__` controls instantiation (singleton pattern).
    let singleton = "class S(type):\n    _i = {}\n    def __call__(cls, *a):\n        if cls not in cls._i:\n            cls._i[cls] = super().__call__(*a)\n        return cls._i[cls]\nclass DB(metaclass=S):\n    def __init__(self): self.v = 7\n";
    assert_eq!(
        g(
            &format!("{singleton}a = DB()\nb = DB()\nx = (a is b, a.v)"),
            "x"
        ),
        "(True, 7)"
    );
    // 3-arg `type(name, bases, ns)` builds an ordinary class (`type` metaclass).
    assert_eq!(
        g(
            "D = type('D', (), {'v': 5})\nx = (D.v, type(D) is type)",
            "x"
        ),
        "(5, True)"
    );
    // A class object is usable as a dict key (identity by name).
    assert_eq!(g("x = {int: 'i', str: 's'}[int]", "x"), "'i'");
}

#[test]
fn instance_hash_dict_set_keys() {
    // A class with `__hash__` + `__eq__` gives value-equal instances one dict/set
    // slot; lookups with an equal-but-distinct instance find the entry.
    const C: &str = "class C:\n    def __init__(s, v): s.v = v\n    def __hash__(s): return s.v\n    def __eq__(s, o): return isinstance(o, C) and s.v == o.v\n";
    assert_eq!(
        g(
            &format!("{C}d = {{C(1): 'a', C(2): 'b'}}\nx = d[C(1)]"),
            "x"
        ),
        "'a'"
    );
    // Value-equal keys collapse; a re-store updates in place.
    assert_eq!(
        g(
            &format!("{C}d = {{C(1): 'a'}}\nd[C(1)] = 'z'\nx = (len(d), d[C(1)])"),
            "x"
        ),
        "(1, 'z')"
    );
    // Set membership + dedup of equal instances.
    assert_eq!(
        g(
            &format!("{C}s = {{C(1), C(2), C(1)}}\nx = (len(s), C(1) in s, C(9) in s)"),
            "x"
        ),
        "(2, True, False)"
    );
    // `hash()` returns the `__hash__` result verbatim.
    assert_eq!(g(&format!("{C}x = hash(C(42))"), "x"), "42");
    // A bare class (no `__hash__`/`__eq__`) is hashable by identity.
    assert_eq!(
        g(
            "class B: pass\nb = B()\nd = {b: 1}\nx = (d[b], B() in d)",
            "x"
        ),
        "(1, False)"
    );
    // `__eq__` without `__hash__` (and `__hash__ = None`) makes it unhashable.
    for body in ["def __eq__(s, o): return True", "__hash__ = None"] {
        let src = format!("class U:\n    {body}\ntry:\n    _ = {{U()}}\n    x = 'hashable'\nexcept TypeError:\n    x = 'unhashable'");
        assert_eq!(g(&src, "x"), "'unhashable'");
    }
}

#[test]
fn set_algebra_between_independent_user_hashed_sets() {
    // Two sets built separately hold DIFFERENT objects for the same value, and a
    // user-`__hash__` key carries the heap id it collapsed onto — so the algebra
    // has to re-key one operand against the other instead of comparing the stored
    // keys. Every expectation below is the value CPython 3.14 prints.
    const C: &str = "class P:\n    def __init__(s, v): s.v = v\n    def __hash__(s): return hash(s.v)\n    def __eq__(s, o): return isinstance(o, P) and s.v == o.v\na = {P(1), P(2)}\nb = {P(2), P(3)}\nv = lambda s: sorted(e.v for e in s)\n";
    assert_eq!(g(&format!("{C}x = v(a & b)"), "x"), "[2]");
    assert_eq!(g(&format!("{C}x = v(a | b)"), "x"), "[1, 2, 3]");
    assert_eq!(g(&format!("{C}x = v(a - b)"), "x"), "[1]");
    assert_eq!(g(&format!("{C}x = v(a ^ b)"), "x"), "[1, 3]");
    // The method spellings take the same path as the operators.
    assert_eq!(g(&format!("{C}x = v(a.intersection(b))"), "x"), "[2]");
    assert_eq!(g(&format!("{C}x = v(a.difference(b))"), "x"), "[1]");
    assert_eq!(
        g(&format!("{C}x = v(a.symmetric_difference(b))"), "x"),
        "[1, 3]"
    );
    // The subset orders, `==`, and `isdisjoint` compare keys the same way.
    assert_eq!(g(&format!("{C}x = {{P(1)}} == {{P(1)}}"), "x"), "True");
    assert_eq!(
        g(&format!("{C}x = ({{P(1)}} <= a, a >= {{P(1)}})"), "x"),
        "(True, True)"
    );
    assert_eq!(
        g(&format!("{C}x = ({{P(1)}} < a, a < a)"), "x"),
        "(True, False)"
    );
    assert_eq!(
        g(&format!("{C}x = (a.issubset(a), a.isdisjoint(b))"), "x"),
        "(True, False)"
    );
    // A dict keyed the same way compares by value too.
    assert_eq!(
        g(&format!("{C}x = {{P(1): 'a'}} == {{P(1): 'a'}}"), "x"),
        "True"
    );
    // In-place forms mutate the receiver without duplicating the shared element.
    assert_eq!(
        g(&format!("{C}s = {{P(1), P(2)}}\ns &= b\nx = v(s)"), "x"),
        "[2]"
    );
    assert_eq!(
        g(&format!("{C}s = {{P(1), P(2)}}\ns -= b\nx = v(s)"), "x"),
        "[1]"
    );
    assert_eq!(
        g(&format!("{C}s = {{P(1)}}\ns |= b\nx = v(s)"), "x"),
        "[1, 2, 3]"
    );
    assert_eq!(
        g(&format!("{C}s = {{P(1), P(2)}}\ns ^= b\nx = v(s)"), "x"),
        "[1, 3]"
    );
    // `update` / `symmetric_difference_update` raised `unhashable type: 'P'`
    // before, because they hashed the element inside the host borrow.
    assert_eq!(
        g(
            &format!("{C}s = {{P(1)}}\ns.update({{P(1), P(4)}})\nx = v(s)"),
            "x"
        ),
        "[1, 4]"
    );
    assert_eq!(
        g(
            &format!(
                "{C}s = {{P(1), P(2)}}\ns.symmetric_difference_update({{P(2), P(3)}})\nx = v(s)"
            ),
            "x"
        ),
        "[1, 3]"
    );
    assert_eq!(
        g(
            &format!("{C}s = {{P(1), P(2)}}\ns.intersection_update({{P(2)}})\nx = v(s)"),
            "x"
        ),
        "[2]"
    );
    assert_eq!(
        g(
            &format!("{C}s = {{P(1), P(2)}}\ns.difference_update({{P(2)}})\nx = v(s)"),
            "x"
        ),
        "[1]"
    );
    // A default (identity-hashed) instance must NOT collapse: two `B()`s are
    // distinct members, so the alignment pass cannot over-merge.
    assert_eq!(
        g(
            "class B: pass\nb1, b2 = B(), B()\nx = (len({b1, b2} & {b1}), len({b1} & {b2}))",
            "x"
        ),
        "(1, 0)"
    );
}

#[test]
fn dict_update_rekeys_value_equal_keys_onto_the_existing_slot() {
    // `dict.update` copied the SOURCE's keys verbatim, and a value key carries
    // the heap id it collapsed onto in its own dict — so a value-equal key added
    // a SECOND slot, giving a dict with two `P(2)` entries, which CPython cannot
    // produce. The pair-iterable form hashed under the host borrow instead and
    // raised `unhashable type: 'P'`. Values are what CPython 3.14 prints.
    const C: &str = "class P:\n    def __init__(s, v): s.v = v\n    def __hash__(s): return hash(s.v)\n    def __eq__(s, o): return isinstance(o, P) and s.v == o.v\nd = lambda m: sorted((k.v, v) for k, v in m.items())\n";
    // Mapping form: the later value wins in the FIRST key's slot.
    assert_eq!(
        g(
            &format!(
                "{C}m = {{P(1): 'a', P(2): 'b'}}\nm.update({{P(2): 'B', P(3): 'C'}})\nx = d(m)"
            ),
            "x"
        ),
        "[(1, 'a'), (2, 'B'), (3, 'C')]"
    );
    // Pair-iterable form, which used to be a TypeError outright.
    assert_eq!(
        g(
            &format!("{C}m = {{P(1): 'a'}}\nm.update([(P(1), 'z'), (P(2), 'q')])\nx = d(m)"),
            "x"
        ),
        "[(1, 'z'), (2, 'q')]"
    );
    // `|=` routes through the same update, and `|` through the operator path.
    assert_eq!(
        g(
            &format!("{C}m = {{P(1): 'a'}}\nm |= {{P(1): 'z'}}\nx = (d(m), len(m))"),
            "x"
        ),
        "([(1, 'z')], 1)"
    );
    // Two value-equal keys WITHIN one update collapse, as in a dict literal.
    assert_eq!(
        g(
            &format!("{C}m = {{}}\nm.update([(P(1), 'a'), (P(1), 'b')])\nx = (d(m), len(m))"),
            "x"
        ),
        "([(1, 'b')], 1)"
    );
    // An identity-hashed instance must still NOT collapse.
    assert_eq!(
        g(
            "class B: pass\nb1, b2 = B(), B()\nm = {b1: 1}\nm.update({b2: 2})\nx = len(m)",
            "x"
        ),
        "2"
    );
}

#[test]
fn user_hash_without_user_eq_falls_back_to_identity() {
    // CPython lets a class define `__hash__` and inherit `object.__eq__`. The
    // key collapse called `__eq__` directly, so any two same-hash keys of such a
    // class raised `AttributeError: 'P' object has no attribute '__eq__'` — the
    // whole dict/set was unusable. Identity equality means they stay distinct.
    const C: &str =
        "class P:\n    def __init__(s, v): s.v = v\n    def __hash__(s): return s.v // 2\n";
    assert_eq!(g(&format!("{C}x = len({{P(5): 1, P(5): 2}})"), "x"), "2");
    assert_eq!(g(&format!("{C}x = len({{P(1), P(1)}})"), "x"), "2");
    assert_eq!(
        g(
            &format!("{C}x = (len({{P(1)}} | {{P(1)}}), len({{P(1)}} & {{P(1)}}))"),
            "x"
        ),
        "(2, 0)"
    );
    // The SAME object still collapses onto its own slot.
    assert_eq!(g(&format!("{C}p = P(1)\nx = len({{p, p}})"), "x"), "1");
    // A builtin-type subclass that adds `__hash__` compares through its payload,
    // so two equal-valued instances DO collapse.
    assert_eq!(
        g(
            "class S(str):\n    def __hash__(s): return 0\nx = len({S('a'), S('a')})",
            "x"
        ),
        "1"
    );
}

#[test]
fn dict_key_and_item_views_are_set_like() {
    // CPython's `dict_keys`/`dict_items` are sets: they take part in the algebra,
    // in `==`, and in the subset order. `==` answered False for every view and
    // the ordering ops raised `'<=' not supported between instances of
    // 'dict_keys' and 'set'`.
    assert_eq!(
        g(
            "d = {1: 0, 2: 0}\nx = (d.keys() == {1, 2}, d.keys() == {1}, {1, 2} == d.keys())",
            "x"
        ),
        "(True, False, True)"
    );
    assert_eq!(
        g("d = {1: 0, 2: 0}\nx = (d.keys() <= {1, 2}, d.keys() < {1, 2, 3}, d.keys() >= {1}, d.keys() > {1})", "x"),
        "(True, True, True, True)"
    );
    assert_eq!(
        g(
            "d = {1: 0, 2: 0}\nx = (d.items() == {(1, 0), (2, 0)}, d.items() <= {(1, 0), (2, 0)})",
            "x"
        ),
        "(True, True)"
    );
    // A `dict_values` view has no set behavior: two views are never equal.
    assert_eq!(g("d = {1: 0}\nx = d.values() == d.values()", "x"), "False");
    // A view is not equal to a list, and a keys view is not an items view.
    assert_eq!(
        g(
            "d = {1: 0}\nx = (d.keys() == [1], d.keys() == d.items())",
            "x"
        ),
        "(False, False)"
    );
    // The same, with value keys: a keys view re-keys like a set, and the old
    // re-hash-under-the-borrow path silently DROPPED every value key, so
    // `d.keys() & s` came back empty.
    const C: &str = "class P:\n    def __init__(s, v): s.v = v\n    def __hash__(s): return hash(s.v)\n    def __eq__(s, o): return isinstance(o, P) and s.v == o.v\nv = lambda s: sorted(e.v for e in s)\nd = {P(1): 0, P(2): 0}\n";
    assert_eq!(g(&format!("{C}x = v(d.keys() & {{P(2)}})"), "x"), "[2]");
    assert_eq!(
        g(&format!("{C}x = v(d.keys() | {{P(3)}})"), "x"),
        "[1, 2, 3]"
    );
    assert_eq!(g(&format!("{C}x = v(d.keys() - {{P(1)}})"), "x"), "[2]");
    assert_eq!(
        g(&format!("{C}x = v(d.keys() ^ {{P(1), P(3)}})"), "x"),
        "[2, 3]"
    );
    assert_eq!(
        g(
            &format!("{C}x = (d.keys() == {{P(1), P(2)}}, d.keys() <= {{P(1)}})"),
            "x"
        ),
        "(True, False)"
    );
}

#[test]
fn set_predicates_answer_for_an_unhashable_free_iterable() {
    // `{1}.issubset([P(1)])` is False in CPython, not a TypeError: the argument's
    // elements are hashed with the receiver's keys as collapse candidates. With
    // no candidate to collapse onto, hashing still has to happen OUTSIDE the host
    // borrow, which the old short-circuit skipped.
    const C: &str = "class P:\n    def __init__(s, v): s.v = v\n    def __hash__(s): return hash(s.v)\n    def __eq__(s, o): return isinstance(o, P) and s.v == o.v\n";
    assert_eq!(
        g(
            &format!("{C}x = ({{1}}.issubset([P(1)]), {{1}}.isdisjoint([P(1)]))"),
            "x"
        ),
        "(False, True)"
    );
    assert_eq!(
        g(
            &format!("{C}x = ({{P(1)}}.issubset([P(1)]), {{P(1)}}.isdisjoint([1]))"),
            "x"
        ),
        "(True, True)"
    );
}

#[test]
fn slots_validation_matches_type_new() {
    // CPython `type_new_slots_impl`: a slot name that is also bound in the class
    // body would be shadowed by the slot descriptor, so class creation rejects it.
    for (src, want) in [
        (
            "class C:\n    __slots__ = ('a',)\n    a = 1",
            "ValueError: 'a' in __slots__ conflicts with class variable",
        ),
        // The single-name string form is the same check.
        (
            "class C:\n    __slots__ = 'a'\n    a = 1",
            "ValueError: 'a' in __slots__ conflicts with class variable",
        ),
        // A method counts as a class variable.
        (
            "class C:\n    __slots__ = ['m']\n    def m(self): pass",
            "ValueError: 'm' in __slots__ conflicts with class variable",
        ),
        // Validity is checked first, for every slot, before any conflict.
        (
            "class C:\n    __slots__ = ('a b',)",
            "TypeError: __slots__ must be identifiers",
        ),
        (
            "class C:\n    __slots__ = (1,)",
            "TypeError: __slots__ items must be strings, not 'int'",
        ),
        (
            "class C:\n    __slots__ = ('__dict__', '__dict__')",
            "TypeError: __dict__ slot disallowed: we already got one",
        ),
    ] {
        assert_eq!(pythonrs::eval_str(src).unwrap_err(), want, "for {src:?}");
    }
    // Accepted: a slot with no namespace binding, an empty `__slots__` next to a
    // class variable, a lone `__dict__`, and `__qualname__` (class creation
    // inserts that one itself, so it is exempt from the conflict check).
    for src in [
        "class C:\n    __slots__ = ('a',)\n    def m(self): pass",
        "class C:\n    __slots__ = ()\n    a = 1",
        "class C:\n    __slots__ = ('__dict__',)",
        "class C:\n    __slots__ = ('__qualname__',)",
        // `__doc__` too, as long as the body has no docstring: CPython's compiler
        // emits the `__doc__` store ONLY for a real docstring, so there is
        // nothing for the slot descriptor to collide with. `typing._SpecialForm`
        // is exactly this shape (`__slots__ = ('_name', '__doc__', '_getitem')`
        // with no docstring), so a synthesized `__doc__ = None` in the namespace
        // made `import typing` itself fail.
        "class C:\n    __slots__ = ('__doc__',)",
        "class C:\n    __slots__ = ('_name', '__doc__', '_getitem')",
    ] {
        assert!(pythonrs::eval_str(src).is_ok(), "for {src:?}");
    }
    // A docstring IS a class variable, so slotting `__doc__` beside one conflicts.
    assert_eq!(
        pythonrs::eval_str("class C:\n    'doc'\n    __slots__ = ('__doc__',)").unwrap_err(),
        "ValueError: '__doc__' in __slots__ conflicts with class variable"
    );
    // The slot still restricts attributes after passing validation.
    assert_eq!(
        g(
            "class C:\n    __slots__ = ('a',)\nc = C()\nc.a = 1\ntry:\n    c.b = 2\n    x = 'set'\nexcept AttributeError:\n    x = (c.a, 'blocked')",
            "x"
        ),
        "(1, 'blocked')"
    );
}

#[test]
fn walrus_in_comprehension_leaks() {
    // A `:=` target inside a comprehension binds in the enclosing scope (PEP 572),
    // not the hidden comprehension function; the result is unaffected.
    assert_eq!(
        g("r = range(3)\nres = [y for x in r if (y := x)]", "res"),
        "[1, 2]"
    );
    assert_eq!(g("r = range(3)\n_ = [y for x in r if (y := x)]", "y"), "2");
    // Walrus in the element, over a list.
    assert_eq!(g("_ = [(z := i) + z for i in [1, 2, 3]]", "z"), "3");
    // Set and dict comprehensions leak their walrus target too.
    assert_eq!(g("_ = {(k := x) for x in range(4)}", "k"), "3");
    assert_eq!(g("_ = {(m := x): x for x in range(2)}", "m"), "1");
    // Inside a function the target is nonlocal to that function, not global; the
    // function exposes it via its return so we can read it back at module scope.
    assert_eq!(
        g(
            "def f():\n    t = -1\n    out = [t for x in range(3) if (t := x * 2)]\n    return out, t\nres = f()",
            "res"
        ),
        "([2, 4], 4)"
    );
}

#[test]
fn user_exception_str_repr_args() {
    // A user Exception subclass inherits BaseException's args/str/repr: str is
    // the message ('' / str(arg) / repr(tuple)), repr is `Class(arg, …)`.
    assert_eq!(
        g("class E(Exception): pass\ns = str(E('boom'))", "s"),
        "'boom'"
    );
    assert_eq!(g("class E(Exception): pass\ns = str(E())", "s"), "''");
    assert_eq!(
        g("class E(Exception): pass\ns = str(E('a', 'b'))", "s"),
        "\"('a', 'b')\""
    );
    assert_eq!(
        g("class E(Exception): pass\nr = repr(E('a', 'b'))", "r"),
        "\"E('a', 'b')\""
    );
    assert_eq!(g("class E(Exception): pass\nr = repr(E())", "r"), "'E()'");
    assert_eq!(
        g("class E(Exception): pass\na = E('x', 1).args", "a"),
        "('x', 1)"
    );
    assert_eq!(g("class E(Exception): pass\na = E().args", "a"), "()");
    // isinstance across the builtin hierarchy + user subclass chain.
    assert_eq!(
        g(
            "class A(Exception): pass\nclass B(A): pass\nb = isinstance(B('m'), A) and isinstance(B('m'), Exception)",
            "b"
        ),
        "True"
    );
    // A user __init__ that calls super().__init__ overrides args; a custom
    // __str__ still leaves the default repr = `Class(args…)`.
    assert_eq!(
        g(
            "class E(Exception):\n    def __init__(self, k):\n        super().__init__('missing ' + k)\n        self.k = k\ne = E('id')\nres = (str(e), e.args, e.k)",
            "res"
        ),
        "('missing id', ('missing id',), 'id')"
    );
    assert_eq!(
        g(
            "class E(Exception):\n    def __str__(self): return 'custom'\nres = (str(E('z')), repr(E('z')))",
            "res"
        ),
        "('custom', \"E('z')\")"
    );
    // Caught user exception: `e` and `e.args` are usable in the handler.
    assert_eq!(
        g(
            "out = None\nclass E(Exception): pass\ntry:\n    raise E('bang')\nexcept E as e:\n    out = (str(e), e.args)",
            "out"
        ),
        "('bang', ('bang',))"
    );
}

#[test]
fn super_in_property_accessor() {
    // A zero-arg super() inside a property getter resolves self + the defining
    // class, so both super().<method>() and super().<property> work.
    assert_eq!(
        g(
            "class A:\n    def base(self): return 10\nclass B(A):\n    @property\n    def v(self): return super().base() + 1\nx = B().v",
            "x"
        ),
        "11"
    );
    assert_eq!(
        g(
            "class A:\n    @property\n    def v(self): return 10\nclass B(A):\n    @property\n    def v(self): return super().v + 5\nx = B().v",
            "x"
        ),
        "15"
    );
}

#[test]
fn fstring_ascii_conversion() {
    // `!a` ascii-escapes non-ASCII in the repr (previously passed repr through).
    // Built via chr() so the expected value has no backslash-escaping ambiguity:
    // ascii(chr(233)) == "'" + "\\" + "xe9" + "'".
    assert_eq!(
        g("b = f'{chr(233)!a}' == chr(39)+chr(92)+'xe9'+chr(39)", "b"),
        "True"
    );
    assert_eq!(
        g(
            "b = f'{chr(1000)!a}' == chr(39)+chr(92)+'u03e8'+chr(39)",
            "b"
        ),
        "True"
    );
    // The `ascii()` builtin agrees with `!a`.
    assert_eq!(
        g("b = ascii(chr(233)) == chr(39)+chr(92)+'xe9'+chr(39)", "b"),
        "True"
    );
    // `!r` leaves non-ASCII intact: repr(chr(233)) == "'é'".
    assert_eq!(
        g("b = f'{chr(233)!r}' == chr(39)+chr(233)+chr(39)", "b"),
        "True"
    );
}

#[test]
fn str_percent_format_native_authoritative() {
    // `str % obj` is native formatting (str.__mod__), authoritative over any
    // right-operand __rmod__: a %s/%r of an exception instance uses its message.
    assert_eq!(
        g("class E(Exception): pass\ns = '%s' % E('boom')", "s"),
        "'boom'"
    );
    assert_eq!(
        g("class E(Exception): pass\ns = '%r' % E('x', 1)", "s"),
        "\"E('x', 1)\""
    );
    // A right operand with `__rmod__` never intercepts `str %` — str formatting
    // wins, so a mismatched arg count raises rather than calling __rmod__.
    let e = eval_str("class V:\n    def __rmod__(self, o): return 'nope'\nx = 'lit' % V()")
        .unwrap_err();
    assert!(
        e.contains("not all arguments converted"),
        "unexpected error: {e}"
    );
    // Plain-value %-format (tuples, %r) is unaffected.
    assert_eq!(g("s = '%s=%r' % ('k', (1, 2))", "s"), "'k=(1, 2)'");
}

#[test]
fn init_subclass_hook() {
    // PEP 487: the parent's __init_subclass__ fires with the new class and the
    // class-header keywords.
    assert_eq!(
        g(
            "class P:\n    def __init_subclass__(cls, /, tag=None, **kw):\n        cls.tag = tag\nclass C(P, tag='x'): pass\nt = C.tag",
            "t"
        ),
        "'x'"
    );
    // An explicit @classmethod form and no-keyword default both work.
    assert_eq!(
        g(
            "seen = []\nclass P:\n    @classmethod\n    def __init_subclass__(cls, **kw):\n        seen.append(cls.__name__)\nclass C(P): pass\nout = seen",
            "out"
        ),
        "['C']"
    );
    // Extra keywords with only object's default hook is a TypeError.
    let e = eval_str("class P: pass\nclass C(P, tag='x'): pass").unwrap_err();
    assert!(
        e.contains("__init_subclass__() takes no keyword arguments"),
        "unexpected error: {e}"
    );
}

#[test]
fn format_spec_sign_aware_zero_pad() {
    // The `0` flag / `=` align inserts fill AFTER the sign and any radix prefix.
    assert_eq!(g("s = f'{5:+05d}'", "s"), "'+0005'");
    assert_eq!(g("s = f'{-3:05d}'", "s"), "'-0003'");
    assert_eq!(g("s = f'{5: 05d}'", "s"), "' 0005'");
    assert_eq!(g("s = f'{255:#08x}'", "s"), "'0x0000ff'");
    assert_eq!(g("s = f'{-255:#08x}'", "s"), "'-0x000ff'");
    assert_eq!(g("s = f'{3.14:+08.2f}'", "s"), "'+0003.14'");
    assert_eq!(g("s = f'{-42:=8d}'", "s"), "'-     42'");
    // A `+`/space sign flag prefixes a non-negative value.
    assert_eq!(g("s = f'{5: d}'", "s"), "' 5'");
    assert_eq!(g("s = f'{7:>6d}'", "s"), "'     7'");
    // `parse_internal_render_format_spec`'s 0-padding special case keys off
    // whether a FILL was named, not whether an alignment was: `<08d` writes an
    // alignment but no fill, so the `0` still becomes the fill and pads on the
    // right. Naming a fill (`*<08d`) makes the `0` part of the width instead.
    // CPython 3.14.6.
    assert_eq!(g("s = format(1, '<08d')", "s"), "'10000000'");
    assert_eq!(g("s = format(1, '*<08d')", "s"), "'1*******'");
    assert_eq!(g("s = format(1.0, '< 012.2e')", "s"), "' 1.00e+00000'");
    assert_eq!(g("s = format(1, '^08d')", "s"), "'00010000'");
    // Grouping stops at the digits: the `%` suffix and the exponent are
    // remainder, so neither takes a separator.
    assert_eq!(g("s = format(1, '_.0%')", "s"), "'100%'");
    assert_eq!(g("s = format(1234, '_.0%')", "s"), "'123_400%'");
    assert_eq!(g("s = format(1.5, ',.0')", "s"), "'2e+00'");
}

/// `c` produces a character, so the numeric decorations are rejected outright —
/// including a bare `-`, which every other type accepts as the default sign.
/// CPython 3.14.6 messages.
#[test]
fn char_format_rejects_sign_and_alternate_form() {
    for spec in ["+c", "-c", " c"] {
        assert_eq!(
            pythonrs::eval_str(&format!("x = format(65, '{spec}')")).unwrap_err(),
            "ValueError: Sign not allowed with integer format specifier 'c'",
            "spec {spec}"
        );
    }
    assert_eq!(
        pythonrs::eval_str("x = format(65, '#c')").unwrap_err(),
        "ValueError: Alternate form (#) not allowed with integer format specifier 'c'"
    );
    // The precision check runs FIRST, so it wins over both of the above.
    assert_eq!(
        pythonrs::eval_str("x = format(65, '+.1c')").unwrap_err(),
        "ValueError: Precision not allowed in integer format specifier"
    );
    // Everything else about `c` still works.
    assert_eq!(g("x = format(65, '=c')", "x"), "'A'");
    assert_eq!(g("x = format(65, '05c')", "x"), "'0000A'");
}

// ── async / await / asyncio (native fusevm event loop) ───────────────────────

#[test]
fn async_def_returns_coroutine() {
    // Calling an `async def` returns a coroutine object; the body does NOT run.
    assert_eq!(
        g(
            "async def f():\n    return 1\nc = f()\nt = type(c).__name__\nimport asyncio\nasyncio.run(c)",
            "t"
        ),
        "'coroutine'"
    );
}

#[test]
fn asyncio_run_awaits_result() {
    assert_eq!(
        g(
            "import asyncio\nasync def main():\n    await asyncio.sleep(0)\n    return 7\nr = asyncio.run(main())",
            "r"
        ),
        "7"
    );
}

#[test]
fn asyncio_gather_ordered_results() {
    assert_eq!(
        g(
            "import asyncio\nasync def sq(n):\n    await asyncio.sleep(0)\n    return n*n\nasync def main():\n    return await asyncio.gather(sq(1), sq(2), sq(3))\nr = asyncio.run(main())",
            "r"
        ),
        "[1, 4, 9]"
    );
}

#[test]
fn asyncio_create_task_and_future() {
    // A Task sets a Future's result; the main coroutine awaits the Future.
    assert_eq!(
        g(
            "import asyncio\nasync def setter(fut):\n    await asyncio.sleep(0)\n    fut.set_result(99)\nasync def main():\n    fut = asyncio.Future()\n    asyncio.create_task(setter(fut))\n    return await fut\nr = asyncio.run(main())",
            "r"
        ),
        "99"
    );
}

#[test]
fn await_exception_propagates() {
    assert_eq!(
        g(
            "import asyncio\nasync def boom():\n    await asyncio.sleep(0)\n    raise ValueError('nope')\nasync def main():\n    try:\n        await boom()\n    except ValueError as e:\n        return str(e)\nr = asyncio.run(main())",
            "r"
        ),
        "'nope'"
    );
}

#[test]
fn asyncio_sleep_timer_ordering() {
    // Timers fire in virtual-clock order regardless of scheduling order.
    assert_eq!(
        g(
            "import asyncio\nout = []\nasync def t(name, d):\n    await asyncio.sleep(d)\n    out.append(name)\nasync def main():\n    await asyncio.gather(t('slow', 0.2), t('fast', 0.1), t('mid', 0.15))\nasyncio.run(main())",
            "out"
        ),
        "['fast', 'mid', 'slow']"
    );
}

#[test]
fn async_for_custom_aiterator() {
    let src = "import asyncio\n\
class R:\n    def __init__(self, n):\n        self.n = n\n        self.i = 0\n    def __aiter__(self):\n        return self\n    async def __anext__(self):\n        if self.i >= self.n:\n            raise StopAsyncIteration\n        self.i += 1\n        await asyncio.sleep(0)\n        return self.i\n\
out = []\n\
async def main():\n    async for x in R(3):\n        out.append(x)\n\
asyncio.run(main())";
    assert_eq!(g(src, "out"), "[1, 2, 3]");
}

#[test]
fn async_with_context_manager() {
    let src = "import asyncio\n\
log = []\n\
class CM:\n    async def __aenter__(self):\n        log.append('enter')\n        return 5\n    async def __aexit__(self, *a):\n        log.append('exit')\n        return False\n\
async def main():\n    async with CM() as r:\n        log.append(r)\n\
asyncio.run(main())";
    assert_eq!(g(src, "log"), "['enter', 5, 'exit']");
}

#[test]
fn async_comprehension_list() {
    let src = "import asyncio\n\
class R:\n    def __init__(self, n):\n        self.n = n\n        self.i = 0\n    def __aiter__(self):\n        return self\n    async def __anext__(self):\n        if self.i >= self.n:\n            raise StopAsyncIteration\n        self.i += 1\n        await asyncio.sleep(0)\n        return self.i\n\
async def main():\n    return [x * x async for x in R(4)]\n\
r = asyncio.run(main())";
    assert_eq!(g(src, "r"), "[1, 4, 9, 16]");
}

#[test]
fn async_comprehension_filter_and_dict() {
    let src = "import asyncio\n\
class R:\n    def __init__(self, n):\n        self.n = n\n        self.i = 0\n    def __aiter__(self):\n        return self\n    async def __anext__(self):\n        if self.i >= self.n:\n            raise StopAsyncIteration\n        self.i += 1\n        return self.i\n\
async def main():\n    return {x: x * x async for x in R(4) if x % 2 == 0}\n\
r = asyncio.run(main())";
    assert_eq!(g(src, "r"), "{2: 4, 4: 16}");
}

#[test]
fn asyncio_event_wait_set() {
    let src = "import asyncio\n\
async def waiter(ev, out):\n    await ev.wait()\n    out.append('woke')\n\
out = []\n\
async def main():\n    ev = asyncio.Event()\n    t = asyncio.create_task(waiter(ev, out))\n    await asyncio.sleep(0)\n    out.append('set')\n    ev.set()\n    await t\n\
asyncio.run(main())";
    assert_eq!(g(src, "out"), "['set', 'woke']");
}

#[test]
fn asyncio_lock_mutual_exclusion() {
    let src = "import asyncio\n\
out = []\n\
async def worker(lock, n):\n    async with lock:\n        out.append('in ' + str(n))\n        await asyncio.sleep(0)\n        out.append('out ' + str(n))\n\
async def main():\n    lock = asyncio.Lock()\n    await asyncio.gather(worker(lock, 1), worker(lock, 2))\n\
asyncio.run(main())";
    // The lock serializes the critical sections: 1 fully then 2 fully.
    assert_eq!(g(src, "out"), "['in 1', 'out 1', 'in 2', 'out 2']");
}

#[test]
fn asyncio_queue_producer_consumer() {
    let src = "import asyncio\n\
out = []\n\
async def producer(q):\n    for i in range(3):\n        await q.put(i)\n\
async def consumer(q):\n    for _ in range(3):\n        out.append(await q.get())\n\
async def main():\n    q = asyncio.Queue()\n    await asyncio.gather(producer(q), consumer(q))\n\
asyncio.run(main())";
    assert_eq!(g(src, "out"), "[0, 1, 2]");
}

#[test]
fn async_generator_comprehension() {
    let src = "import asyncio\n\
async def ag(n):\n    for i in range(n):\n        await asyncio.sleep(0)\n        yield i * i\n\
async def main():\n    return [x async for x in ag(4)]\n\
r = asyncio.run(main())";
    assert_eq!(g(src, "r"), "[0, 1, 4, 9]");
}

#[test]
fn async_generator_type_and_async_for() {
    let src = "import asyncio\n\
async def ag(n):\n    for i in range(n):\n        await asyncio.sleep(0)\n        yield i * 10\n\
out = []\n\
async def main():\n    async for v in ag(3):\n        out.append(v)\n    return type(ag(1)).__name__\n\
tn = asyncio.run(main())";
    assert_eq!(g(src, "out"), "[0, 10, 20]");
    assert_eq!(g(src, "tn"), "'async_generator'");
}

#[test]
fn task_cancel_caught_inside_coroutine() {
    // Cancelling a suspended Task injects CancelledError at its await point; the
    // coroutine's try/except runs, and returning normally leaves it un-cancelled.
    let src = "import asyncio\n\
out = []\n\
async def worker():\n    try:\n        await asyncio.sleep(10)\n        return 'no'\n    except asyncio.CancelledError:\n        return 'caught'\n\
async def main():\n    t = asyncio.create_task(worker())\n    await asyncio.sleep(0)\n    c = t.cancel()\n    r = await t\n    out.append(c)\n    out.append(r)\n    out.append(t.cancelled())\n\
asyncio.run(main())";
    assert_eq!(g(src, "out"), "[True, 'caught', False]");
}

#[test]
fn task_cancel_propagates_and_marks_cancelled() {
    // A coroutine that does not catch CancelledError becomes a cancelled Task:
    // awaiting it raises, and cancelled() is True.
    let src = "import asyncio\n\
out = []\n\
async def worker():\n    await asyncio.sleep(10)\n    return 'no'\n\
async def main():\n    t = asyncio.create_task(worker())\n    await asyncio.sleep(0)\n    t.cancel()\n    try:\n        await t\n        out.append('no-raise')\n    except asyncio.CancelledError:\n        out.append('raised')\n    out.append(t.cancelled())\n\
asyncio.run(main())";
    assert_eq!(g(src, "out"), "['raised', True]");
}

#[test]
fn async_generator_asend_roundtrip() {
    // `asend(v)` resumes the body, `v` becoming the value of the `yield`
    // expression; exhaustion raises StopAsyncIteration.
    let src = "import asyncio\n\
async def ag():\n    a = yield 1\n    b = yield a + 1\n    yield b + 1\n\
out = []\n\
async def main():\n    g = ag()\n    out.append(await g.asend(None))\n    out.append(await g.asend(10))\n    out.append(await g.asend(20))\n    try:\n        await g.asend(0)\n    except StopAsyncIteration:\n        out.append('stop')\n\
asyncio.run(main())";
    assert_eq!(g(src, "out"), "[1, 11, 21, 'stop']");
}

#[test]
fn async_generator_athrow_caught() {
    // `athrow(exc)` raises at the current `yield`; a body that catches it and
    // yields again returns that next value.
    let src = "import asyncio\n\
out = []\n\
async def ag():\n    try:\n        while True:\n            yield 1\n    except ValueError:\n        yield 2\n\
async def main():\n    g = ag()\n    out.append(await g.asend(None))\n    out.append(await g.athrow(ValueError))\n    await g.aclose()\n\
asyncio.run(main())";
    assert_eq!(g(src, "out"), "[1, 2]");
}

#[test]
fn async_generator_aclose_finishes() {
    // `aclose()` raises GeneratorExit and drives the body to completion; a later
    // `asend` on the closed generator raises StopAsyncIteration.
    let src = "import asyncio\n\
out = []\n\
async def ag():\n    try:\n        yield 1\n        yield 2\n    finally:\n        out.append('cleanup')\n\
async def main():\n    g = ag()\n    out.append(await g.asend(None))\n    await g.aclose()\n    try:\n        await g.asend(None)\n    except StopAsyncIteration:\n        out.append('stop')\n\
asyncio.run(main())";
    assert_eq!(g(src, "out"), "[1, 'cleanup', 'stop']");
}

#[test]
fn asyncio_wait_for_timeout_and_success() {
    // `wait_for` raises TimeoutError past the deadline, and returns the result
    // when the awaitable finishes in time.
    let src = "import asyncio\n\
out = []\n\
async def slow():\n    await asyncio.sleep(10)\n    return 'slow'\n\
async def fast():\n    await asyncio.sleep(0)\n    return 'fast'\n\
async def main():\n    try:\n        await asyncio.wait_for(slow(), timeout=1)\n        out.append('no')\n    except asyncio.TimeoutError:\n        out.append('timeout')\n    out.append(await asyncio.wait_for(fast(), timeout=5))\n\
asyncio.run(main())";
    assert_eq!(g(src, "out"), "['timeout', 'fast']");
}

#[test]
fn asyncio_bounded_queue_backpressure() {
    // A bounded Queue blocks `put` while full; the consumer drains it in order.
    let src = "import asyncio\n\
out = []\n\
async def main():\n    q = asyncio.Queue(maxsize=2)\n    async def prod():\n        for i in range(5):\n            await q.put(i)\n        await q.put(-1)\n    async def cons():\n        while True:\n            v = await q.get()\n            if v == -1:\n                break\n            out.append(v)\n            await asyncio.sleep(0)\n    await asyncio.gather(prod(), cons())\n\
asyncio.run(main())";
    assert_eq!(g(src, "out"), "[0, 1, 2, 3, 4]");
}

#[test]
fn asyncio_wait_first_completed() {
    // `wait(return_when=FIRST_COMPLETED)` settles as soon as one task finishes,
    // leaving the slower one pending.
    let src = "import asyncio\n\
out = []\n\
async def f(v, d):\n    await asyncio.sleep(d)\n    return v\n\
async def main():\n    t1 = asyncio.create_task(f(1, 3))\n    t2 = asyncio.create_task(f(2, 1))\n    done, pending = await asyncio.wait([t1, t2], return_when=asyncio.FIRST_COMPLETED)\n    out.append(len(done))\n    out.append(len(pending))\n    await asyncio.wait([t1, t2])\n\
asyncio.run(main())";
    assert_eq!(g(src, "out"), "[1, 1]");
}

/// `str.splitlines`: the full CPython line-boundary set (`\n \r \r\n \v \f \x1c
/// \x1d \x1e \x85    `), `\r\n` as one break, no trailing empty line,
/// and `keepends` retaining the boundary characters.
#[test]
fn str_splitlines_boundaries_and_keepends() {
    assert_eq!(g("x = 'a\\nb\\r\\nc'.splitlines()", "x"), "['a', 'b', 'c']");
    assert_eq!(
        g("x = 'a\\nb\\n'.splitlines(True)", "x"),
        "['a\\n', 'b\\n']"
    );
    assert_eq!(
        g("x = 'a\\rb\\r\\nc\\n'.splitlines(True)", "x"),
        "['a\\r', 'b\\r\\n', 'c\\n']"
    );
    // Vertical tab, form feed, and the C1/Unicode separators are all breaks.
    assert_eq!(
        g(
            "x = 'a\\x0bb\\x0cc\\x1cd\\x1ee\\x85f\\u2028g'.splitlines()",
            "x"
        ),
        "['a', 'b', 'c', 'd', 'e', 'f', 'g']"
    );
    // No trailing empty element for a terminal boundary; interior blank stays.
    assert_eq!(g("x = 'a\\n\\nb'.splitlines()", "x"), "['a', '', 'b']");
    assert_eq!(g("x = ''.splitlines()", "x"), "[]");
}

/// `str.casefold`: full Unicode folding, not just simple lowercasing — the
/// multi-character folds (`ß`->`ss`, titlecase digraphs) that `str.lower` misses.
#[test]
fn str_casefold_full_folding() {
    assert_eq!(g("x = 'Straße'.casefold()", "x"), "'strasse'");
    assert_eq!(g("x = 'ǅ'.casefold()", "x"), "'ǆ'"); // U+01C5 -> U+01C6
    assert_eq!(g("x = 'ﬀ'.casefold()", "x"), "'ff'"); // U+FB00 LATIN SMALL LIGATURE FF
                                                      // Ordinary text folds identically to lowercasing.
    assert_eq!(g("x = 'HELLO World'.casefold()", "x"), "'hello world'");
    // `lower` must NOT gain the full folds (ß stays ß).
    assert_eq!(g("x = 'Straße'.lower()", "x"), "'straße'");
}

/// A float formatted with a precision but NO presentation type (`f"{x:.3}"`,
/// `format(x, '.3')`) uses CPython's "general" format — significant digits with a
/// `g`-style switch to scientific (one exponent sooner than `g`), keeping a
/// trailing `.0` for a whole result — NOT fixed-point (`.3f`).
#[test]
fn float_no_type_precision_format() {
    assert_eq!(g("x = format(3.14159, '.3')", "x"), "'3.14'");
    assert_eq!(g("x = format(2.0, '.3')", "x"), "'2.0'");
    assert_eq!(g("x = format(100.0, '.3')", "x"), "'1e+02'");
    assert_eq!(g("x = format(100.0, '.5')", "x"), "'100.0'");
    assert_eq!(g("x = format(12345.678, '.5')", "x"), "'1.2346e+04'");
    // Rounding carry bumps the exponent across the scientific threshold.
    assert_eq!(g("x = format(9.99, '.2')", "x"), "'1e+01'");
    // Width padding still applies around the general body.
    assert_eq!(g("x = f'{3.14159:{5}.{3}}'", "x"), "' 3.14'");
    // A fixed `.Nf` type is unaffected.
    assert_eq!(g("x = format(3.14159, '.3f')", "x"), "'3.142'");
}

/// The argument-clinic `str` methods accept their arguments by keyword
/// (`"a b c".split(maxsplit=1)`); every other `str` method rejects keywords with
/// CPython's `TypeError`, and an unexpected keyword on an accepting method also
/// raises.
#[test]
fn str_method_keyword_arguments() {
    assert_eq!(g("x = 'a b c d'.split(maxsplit=1)", "x"), "['a', 'b c d']");
    assert_eq!(
        g("x = 'a-b-c'.split(sep='-', maxsplit=1)", "x"),
        "['a', 'b-c']"
    );
    assert_eq!(g("x = 'aaa'.replace('a', 'b', count=2)", "x"), "'bba'");
    assert_eq!(g("x = 'a\\tb'.expandtabs(tabsize=4)", "x"), "'a   b'");
    // A non-accepting method raises "takes no keyword arguments".
    assert_eq!(
        g(
            "try:\n    'x'.center(5, fillchar='*')\nexcept TypeError as e:\n    x = str(e)",
            "x"
        ),
        "'str.center() takes no keyword arguments'"
    );
    // An unexpected keyword on an accepting method raises.
    assert_eq!(
        g(
            "try:\n    'a b'.split(bad=1)\nexcept TypeError as e:\n    x = str(e)",
            "x"
        ),
        "\"split() got an unexpected keyword argument 'bad'\""
    );
}

/// The native `math.gcd`/`floor`/`ceil` are bignum-safe: `gcd` is variadic
/// (CPython 3.9+) and does not truncate an operand beyond `i64` to `0`, and
/// `floor`/`ceil` of a large float produce an exact `int`, not the i64-saturated
/// cast.
#[test]
fn math_bignum_safe() {
    assert_eq!(
        g(
            "import math\nx = math.gcd(123456789012345678901234567890, 987654321)",
            "x"
        ),
        "9"
    );
    assert_eq!(g("import math\nx = math.gcd(2**70, 12)", "x"), "4");
    assert_eq!(g("import math\nx = math.gcd(24, 36, 48)", "x"), "12");
    assert_eq!(g("import math\nx = math.gcd()", "x"), "0");
    assert_eq!(
        g("import math\nx = math.floor(1e20)", "x"),
        "100000000000000000000"
    );
    assert_eq!(
        g("import math\nx = math.ceil(-1e20)", "x"),
        "-100000000000000000000"
    );
    assert_eq!(g("import math\nx = math.floor(3.7)", "x"), "3");
}

/// `str.title`/`capitalize` use the Unicode *titlecase* mapping for the leading
/// letter, not uppercase — the Latin digraph ligatures (`ǳ` → `ǲ`, not `Ǳ`)
/// differ. `str.isdecimal`/`isdigit`/`isnumeric` follow the Unicode
/// Decimal/Digit/Numeric properties (other scripts' decimals, superscripts,
/// circled digits, fractions), not just ASCII.
#[test]
fn unicode_titlecase_and_numeric_predicates() {
    assert_eq!(g("x = '\u{01F3}'.title()", "x"), "'\u{01F2}'");
    assert_eq!(g("x = '\u{01F3}'.upper()", "x"), "'\u{01F1}'");
    assert_eq!(g("x = '\u{01C6}xyz'.capitalize()", "x"), "'\u{01C5}xyz'");
    assert_eq!(g("x = 'hello world'.title()", "x"), "'Hello World'");
    // Decimal: other scripts' Nd digits, not superscripts/fractions.
    assert_eq!(g("x = '\u{0969}'.isdecimal()", "x"), "True"); // Devanagari 3
    assert_eq!(g("x = '\u{FF15}'.isdecimal()", "x"), "True"); // fullwidth 5
    assert_eq!(g("x = '\u{00B2}'.isdecimal()", "x"), "False"); // superscript 2
                                                               // Digit: decimals plus Numeric_Type=Digit (superscripts, circled).
    assert_eq!(g("x = '\u{00B2}'.isdigit()", "x"), "True"); // superscript 2
    assert_eq!(g("x = '\u{2465}'.isdigit()", "x"), "True"); // circled 6
    assert_eq!(g("x = '\u{00BD}'.isdigit()", "x"), "False"); // 1/2 fraction
                                                             // Numeric: also fractions and letter-numbers.
    assert_eq!(g("x = '\u{00BD}'.isnumeric()", "x"), "True"); // 1/2
    assert_eq!(g("x = '\u{2167}'.isnumeric()", "x"), "True"); // Roman VIII
    assert_eq!(g("x = '\u{2167}'.isdigit()", "x"), "False");
}

/// List/tuple membership (`in`), `.index`, `.count`, and `.remove` honor a user
/// `__eq__` (CPython's `PyObject_RichCompareBool` — identity first, then `==`),
/// not native identity. Previously an instance was found only by identity.
#[test]
fn sequence_membership_uses_eq() {
    let cls = "class M:\n    def __init__(s, v): s.v = v\n    def __eq__(s, o): return isinstance(o, M) and s.v == o.v\n    def __hash__(s): return hash(s.v)\n";
    assert_eq!(g(&format!("{cls}x = M(1) in [M(1), M(2)]"), "x"), "True");
    assert_eq!(g(&format!("{cls}x = M(3) in [M(1), M(2)]"), "x"), "False");
    assert_eq!(g(&format!("{cls}x = M(1) in (M(1), M(2))"), "x"), "True");
    assert_eq!(g(&format!("{cls}x = [M(1), M(2)].index(M(2))"), "x"), "1");
    assert_eq!(
        g(&format!("{cls}x = [M(1), M(2), M(1)].count(M(1))"), "x"),
        "2"
    );
    assert_eq!(
        g(
            &format!("{cls}l = [M(1), M(2), M(3)]\nl.remove(M(2))\nx = [m.v for m in l]"),
            "x"
        ),
        "[1, 3]"
    );
}

/// `str.swapcase` is Unicode-aware: accented letters swap case (`ï`->`Ï`,
/// `é`->`É`) and a 1->many mapping expands (`ß`->`SS`); an ASCII-only
/// implementation left the accented letters unchanged.
#[test]
fn str_swapcase_unicode() {
    assert_eq!(g("x = 'naïve'.swapcase()", "x"), "'NAÏVE'");
    assert_eq!(g("x = 'É'.swapcase()", "x"), "'é'");
    assert_eq!(g("x = 'café ÑOÑO'.swapcase()", "x"), "'CAFÉ ñoño'");
    assert_eq!(g("x = 'ß'.swapcase()", "x"), "'SS'");
    // ASCII and non-cased characters behave as before.
    assert_eq!(
        g("x = 'Hello, World! 123'.swapcase()", "x"),
        "'hELLO, wORLD! 123'"
    );
}

/// `int.bit_count` / `int.bit_length` for native and bignum ints (ones and bit
/// width of the magnitude).
#[test]
fn int_bit_count_and_length() {
    assert_eq!(g("x = (255).bit_count()", "x"), "8");
    assert_eq!(g("x = (0).bit_count()", "x"), "0");
    assert_eq!(g("x = (-7).bit_count()", "x"), "3"); // magnitude of -7 is 0b111
    assert_eq!(g("x = (2**64 - 1).bit_count()", "x"), "64");
    assert_eq!(g("x = (2**100).bit_count()", "x"), "1");
    assert_eq!(g("x = (2**100).bit_length()", "x"), "101");
    assert_eq!(g("x = (0).bit_length()", "x"), "0");
}

/// `int.to_bytes` / `int.from_bytes`: byteorder, `signed` two's complement, the
/// default length/byteorder, and a bignum round-trip.
#[test]
fn int_to_from_bytes() {
    assert_eq!(g("x = (10).to_bytes(2, 'big')", "x"), "b'\\x00\\n'");
    assert_eq!(g("x = (258).to_bytes(2, 'little')", "x"), "b'\\x02\\x01'");
    assert_eq!(g("x = (5).to_bytes()", "x"), "b'\\x05'"); // defaults: length 1, big
    assert_eq!(g("x = (0).to_bytes(0, 'big')", "x"), "b''");
    assert_eq!(
        g("x = (-1).to_bytes(2, 'big', signed=True)", "x"),
        "b'\\xff\\xff'"
    );
    assert_eq!(g("x = int.from_bytes(b'\\x01\\x02', 'big')", "x"), "258");
    assert_eq!(
        g("x = int.from_bytes(b'\\xff\\xff', 'big', signed=True)", "x"),
        "-1"
    );
    assert_eq!(g("x = int.from_bytes([1, 0], 'big')", "x"), "256");
    // Bignum round-trips through its own byte width.
    assert_eq!(
        g(
            "n = 2**100\nx = int.from_bytes(n.to_bytes(13, 'big'), 'big') == n",
            "x"
        ),
        "True"
    );
}

/// `int.to_bytes` overflow / bad-argument errors match CPython's messages.
#[test]
fn int_to_bytes_errors() {
    let e = |src: &str| eval_str(src).unwrap_err();
    assert!(e("(-1).to_bytes(2, 'big')").contains("can't convert negative int to unsigned"));
    assert!(e("(256).to_bytes(1, 'big')").contains("int too big to convert"));
    assert!(e("(128).to_bytes(1, 'big', signed=True)").contains("int too big to convert"));
    assert!(e("(5).to_bytes(2, 'middle')").contains("byteorder must be either 'little' or 'big'"));
}

/// `float.as_integer_ratio` (exact rational) and `int.as_integer_ratio`.
#[test]
fn as_integer_ratio_exact() {
    assert_eq!(g("x = (0.5).as_integer_ratio()", "x"), "(1, 2)");
    assert_eq!(g("x = (0.0).as_integer_ratio()", "x"), "(0, 1)");
    assert_eq!(g("x = (-2.5).as_integer_ratio()", "x"), "(-5, 2)");
    assert_eq!(g("x = (10).as_integer_ratio()", "x"), "(10, 1)");
    // 0.1 is not exactly a tenth — its true binary ratio surfaces here.
    assert_eq!(
        g("x = (0.1).as_integer_ratio()", "x"),
        "(3602879701896397, 36028797018963968)"
    );
}

/// `float.hex` / `float.fromhex`: exact hex formatting and a bit-exact round trip.
#[test]
fn float_hex_and_fromhex() {
    assert_eq!(g("x = (3.14).hex()", "x"), "'0x1.91eb851eb851fp+1'");
    assert_eq!(g("x = (1.0).hex()", "x"), "'0x1.0000000000000p+0'");
    assert_eq!(g("x = (0.0).hex()", "x"), "'0x0.0p+0'");
    assert_eq!(g("x = (-0.0).hex()", "x"), "'-0x0.0p+0'");
    // Smallest positive subnormal.
    assert_eq!(g("x = (5e-324).hex()", "x"), "'0x0.0000000000001p-1022'");
    assert_eq!(g("x = float.fromhex('0x1.8p+1')", "x"), "3.0");
    assert_eq!(g("x = float.fromhex('  0X1P4  ')", "x"), "16.0"); // no dot, uppercase, ws
    assert_eq!(g("x = float.fromhex('-inf')", "x"), "-inf");
    // Round-trip preserves the exact bits.
    assert_eq!(g("x = float.fromhex((0.1).hex()) == 0.1", "x"), "True");
}

#[test]
fn numeric_dunder_methods_int() {
    // The round-2 gap: numeric dunders are now callable bound methods on int.
    assert_eq!(g("x = (5).__index__()", "x"), "5");
    assert_eq!(g("x = (-3).__abs__()", "x"), "3");
    assert_eq!(g("x = (7).__floordiv__(2)", "x"), "3");
    assert_eq!(g("x = (1).__add__(2)", "x"), "3");
    assert_eq!(g("x = (5).__mul__(3)", "x"), "15");
    assert_eq!(g("x = (5).__mod__(3)", "x"), "2");
    assert_eq!(g("x = (5).__pow__(3)", "x"), "125");
    assert_eq!(g("x = (5).__neg__()", "x"), "-5");
    assert_eq!(g("x = (5).__invert__()", "x"), "-6");
    assert_eq!(g("x = (5).__divmod__(3)", "x"), "(1, 2)");
    assert_eq!(g("x = (5).__and__(3)", "x"), "1");
    assert_eq!(g("x = (5).__lshift__(2)", "x"), "20");
    assert_eq!(g("x = (10).__truediv__(4)", "x"), "2.5");
    assert_eq!(g("x = (5).__int__()", "x"), "5");
    assert_eq!(g("x = (3).__float__()", "x"), "3.0");
    assert_eq!(g("x = (5).__round__(1)", "x"), "5");
    assert_eq!(g("x = (123).__round__(-1)", "x"), "120");
    assert_eq!(g("x = (5).__bool__()", "x"), "True");
    assert_eq!(g("x = (0).__bool__()", "x"), "False");
    // Reflected dunders compute `other OP self`.
    assert_eq!(g("x = (5).__radd__(2)", "x"), "7");
    assert_eq!(g("x = (5).__rsub__(2)", "x"), "-3");
    assert_eq!(g("x = (5).__rfloordiv__(2)", "x"), "0");
    // bool inherits int's dunders and normalizes to int.
    assert_eq!(g("x = True.__index__()", "x"), "1");
    assert_eq!(g("x = True.__add__(1)", "x"), "2");
}

#[test]
fn numeric_dunder_methods_float_and_notimplemented() {
    assert_eq!(g("x = (2.0).__round__()", "x"), "2");
    assert_eq!(g("x = (3.14159).__round__(2)", "x"), "3.14");
    assert_eq!(g("x = (5.0).__floordiv__(2)", "x"), "2.0");
    assert_eq!(g("x = (3.7).__floor__()", "x"), "3");
    assert_eq!(g("x = (3.7).__ceil__()", "x"), "4");
    assert_eq!(g("x = (3.5).__int__()", "x"), "3");
    // int declines a float operand (returns NotImplemented, not TypeError);
    // float accepts an int operand.
    assert_eq!(g("x = (5).__add__(2.0)", "x"), "NotImplemented");
    assert_eq!(g("x = (1).__eq__('x')", "x"), "NotImplemented");
    assert_eq!(g("x = (5).__eq__(5.0)", "x"), "NotImplemented");
    assert_eq!(g("x = (2.0).__lt__(3)", "x"), "True");
    assert_eq!(g("x = (2.0).__lt__('x')", "x"), "NotImplemented");
    assert_eq!(g("x = (1).__eq__(1)", "x"), "True");
    // A dunder that hits a zero divisor raises, mirroring the operator.
    let e = eval_str("x = (5).__mod__(0)").unwrap_err();
    assert!(
        e.contains("ZeroDivisionError: division by zero"),
        "got: {e}"
    );
}

#[test]
fn zero_division_messages_match_314() {
    // CPython 3.14 unified all these to the bare "division by zero".
    for expr in [
        "5 // 0",
        "5 % 0",
        "5.0 // 0.0",
        "5.0 % 0.0",
        "1 / 0",
        "divmod(5, 0)",
    ] {
        let e = eval_str(&format!("x = {expr}")).unwrap_err();
        assert!(
            e.contains("ZeroDivisionError: division by zero"),
            "{expr} -> {e}"
        );
    }
    // Zero to a negative power (int and float base word it identically in 3.14).
    let e = eval_str("x = 0 ** -1").unwrap_err();
    assert!(e.contains("zero to a negative power"), "got: {e}");
    let e = eval_str("x = 0.0 ** -1").unwrap_err();
    assert!(e.contains("zero to a negative power"), "got: {e}");
}

#[test]
fn sequence_index_and_concat_error_messages() {
    // Index-out-of-range names the sequence type (except bytes, which is bare).
    let e = eval_str("x = [][5]").unwrap_err();
    assert!(e.contains("list index out of range"), "got: {e}");
    let e = eval_str("x = (1, 2)[5]").unwrap_err();
    assert!(e.contains("tuple index out of range"), "got: {e}");
    let e = eval_str("x = bytearray(b'ab')[9]").unwrap_err();
    assert!(e.contains("bytearray index out of range"), "got: {e}");
    let e = eval_str("x = b'ab'[9]").unwrap_err();
    assert!(
        e.contains("IndexError: index out of range") && !e.contains("bytes index"),
        "got: {e}"
    );
    // Concatenating a sequence with a wrong-typed operand uses the type-specific
    // concat message, not the generic "unsupported operand type(s)" one.
    let e = eval_str("x = 'a' + 1").unwrap_err();
    assert!(
        e.contains("can only concatenate str (not \"int\") to str"),
        "got: {e}"
    );
    let e = eval_str("x = [1] + (2,)").unwrap_err();
    assert!(
        e.contains("can only concatenate list (not \"tuple\") to list"),
        "got: {e}"
    );
    let e = eval_str("x = (1,) + [2]").unwrap_err();
    assert!(
        e.contains("can only concatenate tuple (not \"list\") to tuple"),
        "got: {e}"
    );
    let e = eval_str("x = b'a' + 1").unwrap_err();
    assert!(e.contains("can't concat int to bytes"), "got: {e}");
    let e = eval_str("x = bytearray(b'a') + 1").unwrap_err();
    assert!(e.contains("can't concat int to bytearray"), "got: {e}");
    // A non-sequence left operand keeps the generic operand message.
    let e = eval_str("x = 5 + 'x'").unwrap_err();
    assert!(
        e.contains("unsupported operand type(s) for +: 'int' and 'str'"),
        "got: {e}"
    );
}

/// Collection literals whose stack-slot count exceeds the `CallBuiltin` u8 argc
/// cap (a 174-key dict literal in a real script raised "too many arguments
/// (>255) for one call"). The compiler now builds them in ≤255-slot chunks via
/// the `EXTEND_*` ops; verify each container type is correct at and around the
/// chunk boundaries (list/tuple/set/str-parts spill at >255, dict pairs at
/// >127). Values checked against CPython.
#[test]
fn large_collection_literals_exceed_u8_argc() {
    // 300-element list (spills once past the 255 mk-chunk).
    let lst = (0..300)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    assert_eq!(
        g(
            &format!("a = [{lst}]\nx = (len(a), sum(a), a[0], a[-1])"),
            "x"
        ),
        "(300, 44850, 0, 299)"
    );

    // 300-element tuple (EXTEND_TUPLE rebuilds each chunk).
    assert_eq!(
        g(&format!("a = ({lst},)\nx = (len(a), sum(a), a[-1])"), "x"),
        "(300, 44850, 299)"
    );

    // 300-key dict literal — 600 stack slots, dict pairs spill past 127.
    let pairs = (0..300)
        .map(|i| format!("{i}: {}", i * i))
        .collect::<Vec<_>>()
        .join(", ");
    assert_eq!(
        g(
            &format!("d = {{{pairs}}}\nx = (len(d), sum(d.values()), d[0], d[299])"),
            "x"
        ),
        "(300, 8955050, 0, 89401)"
    );

    // Set literal with cross-chunk duplicates -> deduped (EXTEND_SET keying).
    let st = (0..300)
        .map(|i| (i % 250).to_string())
        .collect::<Vec<_>>()
        .join(", ");
    assert_eq!(
        g(&format!("s = {{{st}}}\nx = (len(s), sum(s))"), "x"),
        "(250, 31125)"
    );

    // f-string with 300 replacement fields spills EXTEND_STR; `{0}{1}...` are
    // integer-literal fields, so the result is "012...299".
    let fields = (0..300)
        .map(|i| format!("{{{i}}}"))
        .collect::<Vec<_>>()
        .concat();
    let expected: String = (0..300).map(|i| i.to_string()).collect();
    assert_eq!(
        g(&format!("x = f\"{fields}\""), "x"),
        format!("'{expected}'")
    );

    // Boundaries: exactly at, just over, and dict at its 127/128 pair edge.
    for n in [255usize, 256, 127, 128, 254] {
        let seq = (0..n).map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
        let want = (n, n * (n.saturating_sub(1)) / 2);
        assert_eq!(
            g(&format!("a = [{seq}]\nx = (len(a), sum(a))"), "x"),
            format!("({}, {})", want.0, want.1),
            "list n={n}"
        );
        let dp = (0..n)
            .map(|i| format!("{i}: {i}"))
            .collect::<Vec<_>>()
            .join(", ");
        assert_eq!(
            g(&format!("d = {{{dp}}}\nx = (len(d), sum(d.values()))"), "x"),
            format!("({}, {})", want.0, want.1),
            "dict n={n}"
        );
    }
}

/// Attribute access directly on a float literal: `0.1.is_integer()` must lex as
/// `0.1` then `.is_integer` (a second `.` after the decimal point ends the
/// literal), not consume the dot into a malformed float. Regression for a
/// `SyntaxError: bad float` the lexer raised on this CPython-valid form.
#[test]
fn float_literal_attribute_access() {
    assert_eq!(g("x = 0.1.is_integer()", "x"), "False");
    assert_eq!(g("x = 2.0.is_integer()", "x"), "True");
    assert_eq!(g("x = 3.14.hex()", "x"), g("y = (3.14).hex()", "y"));
    // A float from an exponent also ends before a following dot.
    assert_eq!(g("x = 1e3.is_integer()", "x"), "True");
}

/// `type(x)` for values whose type is not a constructor builtin still reprs as
/// `<class '…'>`, not `<built-in function …>`. Regression: `type(None)` and
/// `type(len)` reported as built-in functions.
#[test]
fn type_object_repr() {
    assert_eq!(g("x = type(None)", "x"), "<class 'NoneType'>");
    assert_eq!(
        g("x = type(len)", "x"),
        "<class 'builtin_function_or_method'>"
    );
    assert_eq!(g("x = type(lambda: 0)", "x"), "<class 'function'>");
    assert_eq!(g("x = type(3)", "x"), "<class 'int'>");
    assert_eq!(g("x = type(int)", "x"), "<class 'type'>");
    assert_eq!(
        g("x = type(NotImplemented)", "x"),
        "<class 'NotImplementedType'>"
    );
    // A callable builtin still reprs as a function, not a class.
    assert_eq!(g("x = len", "x"), "<built-in function len>");
}

/// `sum()` uses Neumaier compensated summation for floats (CPython 3.12+), so
/// `sum([0.1]*10)` is exactly `1.0`, not `0.9999999999999999`. Also verifies the
/// exact integer prefix, mixed int/float, complex tail, and the str-start guard.
#[test]
fn sum_neumaier_and_paths() {
    assert_eq!(g("x = sum([0.1]*10)", "x"), "1.0");
    assert_eq!(g("x = sum([1e18, 1, -1e18])", "x"), "1.0");
    assert_eq!(g("x = sum([1, 2, 3])", "x"), "6");
    assert_eq!(g("x = sum([1, 2, 3.5])", "x"), "6.5");
    assert_eq!(g("x = sum([2**70, 1])", "x"), "1180591620717411303425");
    assert_eq!(g("x = sum([1, 2, complex(1, 1)])", "x"), "(4+1j)");
    let e = eval_str("x = sum(['a', 'b'], '')").unwrap_err();
    assert!(
        e.contains("sum() can't sum strings [use ''.join(seq) instead]"),
        "got: {e}"
    );
}

/// Non-finite floats format lowercase (`nan`/`inf`) for `f`/`e`/`g`/`%` and
/// uppercase (`NAN`/`INF`) for `F`/`E`/`G`, and still flow through width/sign/
/// zero-fill. Regression: `{nan:.2f}` rendered Rust's `NaN`.
#[test]
fn nonfinite_float_format() {
    assert_eq!(g("x = f'{float(\"nan\"):.2f}'", "x"), "'nan'");
    assert_eq!(g("x = f'{float(\"inf\"):f}'", "x"), "'inf'");
    assert_eq!(g("x = f'{float(\"-inf\"):.1f}'", "x"), "'-inf'");
    assert_eq!(g("x = f'{float(\"nan\"):.2F}'", "x"), "'NAN'");
    assert_eq!(g("x = f'{float(\"inf\"):E}'", "x"), "'INF'");
    assert_eq!(g("x = f'{float(\"nan\"):+g}'", "x"), "'+nan'");
    assert_eq!(g("x = f'{float(\"inf\"):%}'", "x"), "'inf%'");
    // Non-finite still honors width and zero-fill (CPython `00000inf`).
    assert_eq!(g("x = f'{float(\"inf\"):08.2f}'", "x"), "'00000inf'");
    assert_eq!(g("x = f'{float(\"nan\"):>8}'", "x"), "'     nan'");
    // …but the zero-fill is a plain block: `inf` has no DIGITS, so
    // `calc_number_widths` short-circuits grouping and the separators never
    // appear. CPython 3.14.6: `format(float('inf'), '012,f')` == '000000000inf'.
    assert_eq!(
        g("x = format(float('inf'), '012,f')", "x"),
        "'000000000inf'"
    );
    assert_eq!(
        g("x = format(float('nan'), '012,f')", "x"),
        "'000000000nan'"
    );
    assert_eq!(
        g("x = format(float('-inf'), '012,f')", "x"),
        "'-00000000inf'"
    );
    assert_eq!(
        g("x = format(float('inf'), '012,g')", "x"),
        "'000000000inf'"
    );
    // `#` on a non-finite adds nothing — there is no fraction to point at.
    assert_eq!(g("x = format(float('inf'), '#.0f')", "x"), "'inf'");
}

/// The `n` presentation type: `d` for an int, `g` for a float, and BOTH read
/// their separator, group widths and decimal point from the process locale
/// (`LT_CURRENT_LOCALE` in `Python/formatter_unicode.c`).
///
/// The tests below pin only the locale-independent half. `LC_NUMERIC` is
/// whatever the test runner inherited and the `C` locale groups nothing, so
/// asserting `1.234.567` here would pass or fail by machine; the locale-varying
/// side is measured by the differential sweep against `python3` instead.
/// Values from CPython 3.14.6 under `LC_ALL=C`.
#[test]
fn locale_aware_n_presentation_type() {
    // Float `n` is `g`, NOT `str()`: at the default precision of 6 a
    // seven-digit value goes scientific. This was the whole bug — `n` fell
    // through to the no-type arm and printed the repr.
    assert_eq!(g("x = format(1234567.891, 'n')", "x"), "'1.23457e+06'");
    assert_eq!(g("x = format(123456.7, 'n')", "x"), "'123457'");
    assert_eq!(g("x = format(100.0, 'n')", "x"), "'100'");
    assert_eq!(g("x = format(3.14159265358979, 'n')", "x"), "'3.14159'");
    assert_eq!(g("x = format(1234567.891, '.10n')", "x"), "'1234567.891'");
    // Int `n` is `d`, and a `bool` goes through the int path like every other
    // integer spec (`format(True, 'd')` is already `'1'`).
    assert_eq!(g("x = format(1234567, 'n')", "x"), "'1234567'");
    assert_eq!(g("x = format(True, 'n')", "x"), "'1'");
    assert_eq!(g("x = format(-1234567, 'n')", "x"), "'-1234567'");
    // Width/align/sign all still apply.
    assert_eq!(g("x = format(1234567, '>12n')", "x"), "'     1234567'");
    assert_eq!(g("x = format(1234567, '+n')", "x"), "'+1234567'");
    // `n` brings its own separator from the locale, so asking for a second one
    // is rejected — for BOTH spellings, and a precision is still illegal on an
    // integer.
    assert_eq!(
        pythonrs::eval_str("x = format(1234, ',n')").unwrap_err(),
        "ValueError: Cannot specify ',' with 'n'."
    );
    assert_eq!(
        pythonrs::eval_str("x = format(1234, '_n')").unwrap_err(),
        "ValueError: Cannot specify '_' with 'n'."
    );
    assert_eq!(
        pythonrs::eval_str("x = format(1234, '.2n')").unwrap_err(),
        "ValueError: Precision not allowed in integer format specifier"
    );
    // A float with a precision and `n` is fine — the same spec, judged by the
    // value's type rather than by the spec alone.
    assert_eq!(g("x = format(1.5, '.2n')", "x"), "'1.5'");
}

/// `#` on a FLOAT conversion is `Py_DTSF_ALT`: the decimal point survives even
/// when the precision rounded every fractional digit away, and `g` keeps its
/// trailing zeros. Values from CPython 3.14.6.
#[test]
fn alternate_form_keeps_the_decimal_point() {
    assert_eq!(g("x = format(1.0, '#.0f')", "x"), "'1.'");
    assert_eq!(g("x = format(1.0, '#.0e')", "x"), "'1.e+00'");
    assert_eq!(g("x = format(1.0, '#.0%')", "x"), "'100.%'");
    assert_eq!(g("x = format(1.0, '#.0g')", "x"), "'1.'");
    assert_eq!(g("x = format(255.0, '#.0E')", "x"), "'3.E+02'");
    assert_eq!(g("x = format(2.0, '#.3')", "x"), "'2.00'");
    assert_eq!(g("x = format(2.0, '#.1')", "x"), "'2.e+00'");
    // An INT with a float presentation type takes the same path…
    assert_eq!(g("x = format(1, '#.0f')", "x"), "'1.'");
    // …but `#` on an int-rendered type is either the radix prefix or nothing.
    assert_eq!(g("x = format(255, '#x')", "x"), "'0xff'");
    assert_eq!(g("x = format(1234, '#n')", "x"), "'1234'");
    assert_eq!(g("x = format(1234, '#d')", "x"), "'1234'");
    // `g` at zero must not short-circuit: the sign of `-0.0` and the `#` flag
    // both survive. Regression — `fmt_g` returned a bare `"0"` for any zero.
    assert_eq!(g("x = format(0.0, '#g')", "x"), "'0.00000'");
    assert_eq!(g("x = format(-0.0, 'g')", "x"), "'-0'");
    assert_eq!(g("x = format(-0.0, '#g')", "x"), "'-0.00000'");
    assert_eq!(g("x = format(-0.0, '.3g')", "x"), "'-0'");
    // The printf-style path shares the rule.
    assert_eq!(g("x = '%#.0e' % 1.0", "x"), "'1.e+00'");
    assert_eq!(g("x = '%#.0f' % 1.0", "x"), "'1.'");
}

/// A bignum reaching a FLOAT presentation type converts through `f64` like
/// CPython's `PyNumber_Float`, and raises when the magnitude is past `f64`.
/// Before this, `as_f` returned `None` for a bignum and the `.unwrap_or(0.0)`
/// printed a silent zero. Values from CPython 3.14.6.
#[test]
fn bignum_through_a_float_presentation_type() {
    assert_eq!(
        g("x = format(10**20, 'f')", "x"),
        "'100000000000000000000.000000'"
    );
    assert_eq!(g("x = format(10**20, '.3e')", "x"), "'1.000e+20'");
    assert_eq!(g("x = format(10**20, 'g')", "x"), "'1e+20'");
    assert_eq!(
        g("x = format(-(10**25), '.2f')", "x"),
        "'-10000000000000000905969664.00'"
    );
    assert_eq!(
        pythonrs::eval_str("x = format(10**400, 'f')").unwrap_err(),
        "OverflowError: int too large to convert to float"
    );
    // `%d` of a float is a truncation, and it must stay exact past `i64` and
    // raise on a non-finite rather than saturating.
    assert_eq!(
        g("x = '%d' % 1e30", "x"),
        "'1000000000000000019884624838656'"
    );
    assert_eq!(
        pythonrs::eval_str("x = '%d' % float('inf')").unwrap_err(),
        "OverflowError: cannot convert float infinity to integer"
    );
    assert_eq!(
        pythonrs::eval_str("x = '%d' % float('nan')").unwrap_err(),
        "ValueError: cannot convert float NaN to integer"
    );
    assert_eq!(
        pythonrs::eval_str("x = '%c' % (10**20)").unwrap_err(),
        "OverflowError: format argument: %c argument not in range(0x110000)"
    );
}

/// A builtin exception class is a type object, so `repr(ValueError)` is
/// `<class 'ValueError'>`, not `<built-in function ValueError>`.
#[test]
fn exception_class_repr() {
    assert_eq!(g("x = ValueError", "x"), "<class 'ValueError'>");
    assert_eq!(g("x = KeyError", "x"), "<class 'KeyError'>");
    assert_eq!(g("x = Exception", "x"), "<class 'Exception'>");
    assert_eq!(g("x = type(ValueError)", "x"), "<class 'type'>");
}

/// The `...` (`Ellipsis`) singleton is a distinct truthy object of type
/// `ellipsis`, never `None`: `... is ...`, `... == ...`, `... is not None`,
/// hashable (usable as a dict/set key), and repr/str `Ellipsis`. The bare name
/// `Ellipsis` resolves to the same singleton.
#[test]
fn ellipsis_singleton() {
    assert_eq!(g("x = ...", "x"), "Ellipsis");
    assert_eq!(g("x = type(...).__name__", "x"), "'ellipsis'");
    assert_eq!(g("x = (... is ...)", "x"), "True");
    assert_eq!(g("x = (... == ...)", "x"), "True");
    assert_eq!(g("x = (... is None)", "x"), "False");
    assert_eq!(g("x = (... == None)", "x"), "False");
    assert_eq!(g("x = bool(...)", "x"), "True");
    assert_eq!(g("x = (... is Ellipsis)", "x"), "True");
    // Hashable: works as a dict key and dedupes in a set.
    assert_eq!(g("x = {...: 'e'}[...]", "x"), "'e'");
    assert_eq!(g("x = len({..., ..., None})", "x"), "2");
    // Equality drives `count`.
    assert_eq!(g("x = [..., 1, ...].count(...)", "x"), "2");
}

/// A builtin exception instance exposes `__class__` as its type object, so
/// `e.__class__ is ValueError`, `e.__class__.__name__`, and the `__cause__`/
/// `__context__`/`__suppress_context__` chaining attributes all resolve.
#[test]
fn exception_class_and_chain_attrs() {
    assert_eq!(
        g("x = ValueError('x').__class__.__name__", "x"),
        "'ValueError'"
    );
    assert_eq!(
        g("x = (ValueError('x').__class__ is ValueError)", "x"),
        "True"
    );
    assert_eq!(
        g(
            "try:\n try: int('x')\n except ValueError: raise RuntimeError('a') from None\nexcept RuntimeError as e:\n x = (e.__suppress_context__, e.__cause__, type(e.__context__).__name__)",
            "x"
        ),
        "(True, None, 'ValueError')"
    );
    assert_eq!(
        g(
            "try:\n try: int('x')\n except ValueError: raise RuntimeError('b')\nexcept RuntimeError as e:\n x = e.__suppress_context__",
            "x"
        ),
        "False"
    );
}

/// Unbound builtin methods reached via a type object: `str.lower`, `list.append`,
/// `dict.get`. Callable with an explicit receiver (`str.lower("HI")`), usable as
/// a `key=`/`map` function, and repr as `<method '…' of '…' objects>`. Also the
/// bound-method `__name__`.
#[test]
fn unbound_builtin_methods() {
    assert_eq!(g("x = str.lower('HELLO')", "x"), "'hello'");
    assert_eq!(
        g("x = sorted(['B', 'a', 'C'], key=str.lower)", "x"),
        "['a', 'B', 'C']"
    );
    assert_eq!(g("x = list(map(str.upper, ['a', 'b']))", "x"), "['A', 'B']");
    assert_eq!(g("x = list.count([1, 1, 2], 1)", "x"), "2");
    assert_eq!(g("x = dict.get({'a': 1}, 'a')", "x"), "1");
    assert_eq!(g("x = str.upper", "x"), "<method 'upper' of 'str' objects>");
    // A bad attribute on a type object is still an AttributeError.
    assert!(eval_str("x = str.nonesuch").is_err());
    // Bound builtin method dunders.
    assert_eq!(g("x = [].append.__name__", "x"), "'append'");
    assert_eq!(g("x = [].append.__qualname__", "x"), "'list.append'");
}

/// The `__import__` builtin imports a module by name (native `sys` here, so the
/// test holds without the FFI bridge). An empty `fromlist` with a dotted name
/// returns the top-level package.
#[test]
fn dunder_import_builtin() {
    assert_eq!(g("x = __import__('sys').maxsize > 0", "x"), "True");
    assert_eq!(g("m = __import__('math')\nx = m.floor(3.7)", "x"), "3");
    // Dotted name, empty fromlist -> top package name.
    assert_eq!(
        g(
            "x = __import__('sys').__name__ if hasattr(__import__('sys'), '__name__') else 'sys'",
            "x"
        ),
        "'sys'"
    );
}

/// A class body captures its simple annotations into `__annotations__` (so
/// `@dataclass`/`typing.NamedTuple` and `Cls.__annotations__` see the fields);
/// an annotated assignment still binds the value, and a nested function's local
/// annotation does not leak into the class dict.
#[test]
fn class_body_annotations() {
    assert_eq!(
        g(
            "class C:\n    x: int\n    y: str = 'hi'\nz = C.__annotations__",
            "z"
        ),
        "{'x': <class 'int'>, 'y': <class 'str'>}"
    );
    assert_eq!(g("class C:\n    y: str = 'hi'\nv = C.y", "v"), "'hi'");
    // A forward-reference string annotation is stored verbatim.
    assert_eq!(
        g("class C:\n    a: 'Later'\nz = C.__annotations__['a']", "z"),
        "'Later'"
    );
    // A method-local annotation is not recorded in the class's __annotations__.
    assert_eq!(
        g("class C:\n    x: int\n    def m(self):\n        y: int = 1\n        return y\nz = sorted(C.__annotations__)", "z"),
        "['x']"
    );
}

/// `def` parameter/return annotations build the function's `__annotations__`
/// dict at def time (keys in source order, `"return"` last), matching CPython.
#[test]
fn function_annotations() {
    // Positional, keyword-only, `*args`/`**kwargs`, and return, in source order.
    assert_eq!(
        g(
            "def f(a: int, b: 'str', *args: float, c: bool = True, **kw: bytes) -> list:\n    return a\nz = f.__annotations__",
            "z",
        ),
        "{'a': <class 'int'>, 'b': 'str', 'args': <class 'float'>, 'c': <class 'bool'>, 'kw': <class 'bytes'>, 'return': <class 'list'>}",
    );
    // An unannotated function has an empty (but real, mutable) dict.
    assert_eq!(
        g("def g(x, y):\n    return x\nz = g.__annotations__", "z"),
        "{}"
    );
    // A method's annotations are reachable both unbound (`C.m`) and bound (`c.m`).
    assert_eq!(
        g("class C:\n    def m(self, n: int) -> 'C':\n        return self\nz = C.m.__annotations__", "z"),
        "{'n': <class 'int'>, 'return': 'C'}",
    );
    assert_eq!(
        g("class C:\n    def m(self, n: int) -> 'C':\n        return self\nz = C().m.__annotations__", "z"),
        "{'n': <class 'int'>, 'return': 'C'}",
    );
    // The dict is live: annotations can be introspected and mutated.
    assert_eq!(
        g("def f(x: int) -> str:\n    return ''\nf.__annotations__['x'] = 99\nz = f.__annotations__['x']", "z"),
        "99",
    );
}

/// Native `copy.copy`/`copy.deepcopy` (routing through CPython would deep-copy by
/// value, losing shallow sharing and instance identity). Shallow shares nested
/// refs; deep is independent and preserves shared/cyclic references.
#[test]
fn copy_module_native() {
    // Shallow copy shares the nested list.
    assert_eq!(
        g(
            "import copy\na=[1,[2]]\nb=copy.copy(a)\na[1].append(3)\nx=(b[1], a[1] is b[1])",
            "x"
        ),
        "([2, 3], True)"
    );
    // Deep copy is independent.
    assert_eq!(
        g(
            "import copy\na=[1,[2]]\nb=copy.deepcopy(a)\na[1].append(3)\nx=b[1]",
            "x"
        ),
        "[2]"
    );
    // Deepcopy preserves shared references (one copied object, referenced twice).
    assert_eq!(
        g(
            "import copy\ns=[0]\ny=copy.deepcopy([s, s])\nx=y[0] is y[1]",
            "x"
        ),
        "True"
    );
    // Deepcopy of an instance copies its attributes independently.
    assert_eq!(
        g("import copy\nclass N:\n    def __init__(s,v):\n        s.v=v\nn=N([1])\nm=copy.deepcopy(n)\nn.v.append(2)\nx=m.v", "x"),
        "[1]"
    );
}

#[test]
fn t_strings_build_templates_not_strings() {
    // PEP 750: a `t"..."` literal evaluates to a `string.templatelib.Template`,
    // and its fields are NOT formatted — the consumer decides. `annotationlib`
    // does `_Template = type(t"")`, so `inspect` and `dataclasses` transitively
    // depend on the literal existing at all.
    assert_eq!(
        g("name = 'world'\nt = t'Hello {name}!'\nx = t.strings", "x"),
        "('Hello ', '!')"
    );
    assert_eq!(
        g("name = 'world'\nt = t'Hello {name}!'\nx = t.values", "x"),
        "('world',)"
    );
    // An interpolation keeps the SOURCE text of its expression, its conversion,
    // and its format spec — none of which survive f-string formatting.
    assert_eq!(
        g("n = 3\ni = t'{n + 1!r:>5}'.interpolations[0]\nx = (i.value, i.expression, i.conversion, i.format_spec)", "x"),
        "(4, 'n + 1', 'r', '>5')"
    );
    // The expression is the field's text exactly as written, whitespace around
    // it included; a `=` field's literal keeps the `=` and what surrounds it.
    assert_eq!(
        g("a = b = 1\nx = [(i.expression, t.strings) for t in (t'{ a }', t'{a  +b }', t'{ a = }', t'{ a !r}', t'{a :>3}') for i in t.interpolations]", "x"),
        "[(' a ', ('', '')), ('a  +b ', ('', '')), (' a ', (' a = ', '')), (' a ', ('', '')), ('a ', ('', ''))]"
    );
    // Iteration interleaves literals and interpolations, skipping empty pieces.
    assert_eq!(
        g("x = [type(p).__name__ for p in t'{1}{2}']", "x"),
        "['Interpolation', 'Interpolation']"
    );
    assert_eq!(g("x = t'{1}{2}'.strings", "x"), "('', '', '')");
    // Concatenation joins at the seam and keeps strings == interpolations + 1.
    assert_eq!(
        g("t = t'a{1}' + t'b{2}'\nx = (t.strings, t.values)", "x"),
        "(('a', 'b', ''), (1, 2))"
    );
    // An empty template still has one static piece.
    assert_eq!(g("x = (t''.strings, t''.values)", "x"), "(('',), ())");
    // A t-string is a distinct type from a str.
    assert_eq!(
        g("x = type(t'').__module__ + '.' + type(t'').__name__", "x"),
        "'string.templatelib.Template'"
    );
}

#[test]
fn t_string_and_f_string_literals_cannot_be_concatenated() {
    // Adjacent literals concatenate only within one type. A t-string joins other
    // t-strings and nothing else; bytes join bytes and nothing else. The pieces
    // produce different types, so there is nothing to concatenate and CPython
    // rejects the group rather than silently picking one half.
    //
    // Asserting only `contains("SyntaxError")` here would pass on ANY syntax
    // error, including one raised for an unrelated reason and one carrying a
    // message CPython never produced — this test read that way while the message
    // said "cannot mix t-string and f-string literals", which no CPython emits.
    // Each expectation below is byte-checked against `python3 -c` on 3.14.6.
    const T_MIX: &str = "SyntaxError: cannot mix t-string literals with string or bytes literals";
    const B_MIX: &str = "SyntaxError: cannot mix bytes and nonbytes literals";
    let rejected = [
        ("x = t'a' f'b'", T_MIX),
        ("x = f'a' t'b'", T_MIX),
        ("x = t'a' 'b'", T_MIX),
        ("x = 'a' t'b'", T_MIX),
        // A t-string beside bytes is reported as the t-string error, not the
        // bytes one — CPython checks in that order.
        ("x = t'a' b'b'", T_MIX),
        ("x = 'a' b'b'", B_MIX),
        ("x = b'a' 'b'", B_MIX),
        ("x = f'a' b'b'", B_MIX),
        ("x = b'a' f'b'", B_MIX),
    ];
    for (src, want) in rejected {
        let e = eval_str(src).expect_err("must be rejected");
        assert_eq!(e, want, "for {src}");
    }
    // …and the same-type groups still concatenate. Before the check above
    // existed, `'a' b'b'` produced `b'b'` — the text half was silently dropped —
    // so the accepted cases are pinned by VALUE, not merely by "did not raise".
    assert_eq!(g("x = 'a' 'b'", "x"), "'ab'");
    assert_eq!(g("x = b'a' b'b'", "x"), "b'ab'");
    assert_eq!(g("x = f'a{1}' f'b'", "x"), "'a1b'");
    assert_eq!(g("x = f'a' 'b'", "x"), "'ab'");
    assert_eq!(
        g("x = repr(t'a' t'b')", "x"),
        "\"Template(strings=('ab',), interpolations=())\""
    );
}

#[test]
fn attribute_lookup_through_a_deep_class_chain_is_not_quadratic_work() {
    // `mro_of` is on the path of every attribute read, method dispatch and
    // `isinstance`. It used to re-run the full C3 linearization per call —
    // recursing into each base and allocating a fresh name vector at every level
    // — so one `obj.attr` through a 21-deep chain cost ~45us. Memoized, the same
    // program runs ~47x faster; this test pins the behavior that made it correct
    // to cache: a class registered later must still be visible.
    assert_eq!(
        g(
            "C = type('B0', (), {'v': 1})\n\
             for k in range(20):\n\
             \x20   C = type('B%d' % (k + 1), (C,), {})\n\
             o = C()\n\
             x = sum(o.v for _ in range(50))",
            "x"
        ),
        "50"
    );
    // Registering a new class after a lookup must invalidate the memo: `Sub`
    // resolves `v` through `Base`, and redefining `Base` changes the answer.
    assert_eq!(
        g(
            "class Base:\n\
             \x20   v = 1\n\
             class Sub(Base):\n\
             \x20   pass\n\
             first = Sub().v\n\
             class Other(Sub):\n\
             \x20   v = 2\n\
             x = (first, Other().v, Sub().v)",
            "x"
        ),
        "(1, 2, 1)"
    );
    // Diamond inheritance still linearizes by C3, not by depth-first order.
    assert_eq!(
        g(
            "class A: pass\n\
             class B(A): pass\n\
             class C(A): pass\n\
             class D(B, C): pass\n\
             x = [c.__name__ for c in D.__mro__]",
            "x"
        ),
        "['D', 'B', 'C', 'A', 'object']"
    );
}

#[test]
fn function_locals_live_in_frame_slots_without_changing_semantics() {
    // An eligible function keeps its locals in `Vec<Value>` slots instead of
    // hashing each name against the environment chain. The observable behavior
    // must be identical — including the parts that make slotting hard.
    //
    // A read before any assignment is still `UnboundLocalError`, not `None`:
    // an unassigned slot holds a marker distinct from Python's `None`.
    assert_eq!(
        g(
            "def f():\n\
             \x20   try:\n\
             \x20       print(x)\n\
             \x20   except UnboundLocalError:\n\
             \x20       return 'unbound'\n\
             \x20   x = 1\n\
             x = f()",
            "x"
        ),
        "'unbound'"
    );
    // A local bound only on one branch is still unbound on the other.
    assert_eq!(
        g(
            "def f(c):\n\
             \x20   if c:\n\
             \x20       y = 1\n\
             \x20   try:\n\
             \x20       return y\n\
             \x20   except UnboundLocalError:\n\
             \x20       return 'unbound'\n\
             x = (f(True), f(False))",
            "x"
        ),
        "(1, 'unbound')"
    );
    // A loop target is bound inside the body but not after an empty loop.
    assert_eq!(
        g(
            "def f(items):\n\
             \x20   for i in items:\n\
             \x20       pass\n\
             \x20   try:\n\
             \x20       return i\n\
             \x20   except UnboundLocalError:\n\
             \x20       return 'unbound'\n\
             x = (f([1, 2]), f([]))",
            "x"
        ),
        "(2, 'unbound')"
    );
    // A local that shadows a global does not leak into it.
    assert_eq!(
        g(
            "v = 'global'\ndef f():\n\x20   v = 'local'\n\x20   return v\nx = (f(), v)",
            "x"
        ),
        "('local', 'global')"
    );
    // A closure still sees the enclosing local, so names a nested scope reads
    // must stay name-resolved rather than moving into a slot.
    assert_eq!(
        g(
            "def outer():\n\
             \x20   a = 10\n\
             \x20   def inner():\n\
             \x20       return a + 1\n\
             \x20   a = 20\n\
             \x20   return inner()\n\
             x = outer()",
            "x"
        ),
        "21"
    );
    // Recursion gives each activation its own slots.
    assert_eq!(
        g(
            "def fact(n):\n\
             \x20   if n <= 1:\n\
             \x20       return 1\n\
             \x20   acc = n * fact(n - 1)\n\
             \x20   return acc\n\
             x = fact(10)",
            "x"
        ),
        "3628800"
    );
    // Parameters reach the slots, including defaults, `*args` and `**kwargs`.
    assert_eq!(
        g(
            "def f(a, b=2, *rest, c=3, **kw):\n\
             \x20   total = a + b + c + len(rest) + len(kw)\n\
             \x20   return total\n\
             x = (f(1), f(1, 5, 9, 9, c=0, z=1))",
            "x"
        ),
        "(6, 9)"
    );
    // The same loop with a VARIABLE bound must produce the same answer as a
    // literal one — this is the shape that used to fall off the fast path.
    assert_eq!(
        g(
            "def lit():\n\
             \x20   s = 0\n\
             \x20   for i in range(1000): s += i * 3 - 1\n\
             \x20   return s\n\
             def var(n):\n\
             \x20   s = 0\n\
             \x20   for i in range(n): s += i * 3 - 1\n\
             \x20   return s\n\
             x = (lit(), var(1000), lit() == var(1000))",
            "x"
        ),
        "(1497500, 1497500, True)"
    );
}

#[test]
fn dir_lists_builtin_type_methods_and_scope_names() {
    // `dir(type)` and `dir(value)` both list the methods the type responds to,
    // so a `"append" in dir(list)` capability check works.
    assert_eq!(
        g(
            "x = ('append' in dir(list), 'upper' in dir(str), 'upper' in dir('a'))",
            "x"
        ),
        "(True, True, True)"
    );
    // Bare `dir()` is the names bound in the current scope: module globals at
    // module level, the frame's locals inside a function. The function case is
    // what forced `dir` into the slot-optimization opt-out — with locals in
    // fusevm slots there is no namespace left to enumerate.
    assert_eq!(g("q = 1\nx = 'q' in dir()", "x"), "True");
    assert_eq!(
        g(
            "def f():\n\
             \x20   inner = 1\n\
             \x20   return sorted(dir())\n\
             x = f()",
            "x"
        ),
        "['inner']"
    );
}

#[test]
fn vars_with_no_argument_is_locals() {
    // CPython's `vars()` == `locals()`; it used to return an empty dict.
    assert_eq!(g("q = 1\nx = 'q' in vars()", "x"), "True");
    assert_eq!(
        g(
            "def f():\n\
             \x20   inner = 2\n\
             \x20   return sorted(vars())\n\
             x = f()",
            "x"
        ),
        "['inner']"
    );
}

#[test]
fn str_maketrans_is_reachable_off_an_instance() {
    // `str.maketrans` is a staticmethod, so an instance reaches it too and gets
    // the same table (the receiver string is ignored).
    assert_eq!(
        g(
            "x = 'abc'.maketrans('ab', 'xy') == str.maketrans('ab', 'xy')",
            "x"
        ),
        "True"
    );
    assert_eq!(
        g("x = 'abc'.translate('zzz'.maketrans('ab', 'xy'))", "x"),
        "'xyc'"
    );
}

#[test]
fn break_continue_return_cross_a_try_boundary() {
    // A try body compiles to its own chunk, so `break`/`continue`/`return`
    // inside it have to propagate out to the ENCLOSING loop/frame rather than
    // just ending the chunk. Sibling fusevm frontends have shipped a compiler
    // panic (break to an outer loop) and an infinite loop (return from inside a
    // try inside a loop) on exactly these shapes; each assertion below is the
    // value CPython 3.14 produces.
    assert_eq!(
        g(
            "def f():\n\
             \x20   for i in range(5):\n\
             \x20       try:\n\
             \x20           if i == 2: break\n\
             \x20       finally:\n\
             \x20           pass\n\
             \x20   return i\n\
             x = f()",
            "x"
        ),
        "2"
    );
    // `continue` from inside a try, with a `finally` that must still run.
    assert_eq!(
        g(
            "def f():\n\
             \x20   out = []\n\
             \x20   for i in range(4):\n\
             \x20       try:\n\
             \x20           if i % 2 == 0: continue\n\
             \x20           out.append(i)\n\
             \x20       finally:\n\
             \x20           out.append(-i)\n\
             \x20   return out\n\
             x = f()",
            "x"
        ),
        "[0, 1, -1, -2, 3, -3]"
    );
    // `return` from inside a try inside a loop must end the FRAME, not spin.
    assert_eq!(
        g(
            "def f():\n\
             \x20   i = 0\n\
             \x20   while True:\n\
             \x20       try:\n\
             \x20           i += 1\n\
             \x20           if i > 2: return i\n\
             \x20       except ValueError:\n\
             \x20           pass\n\
             x = f()",
            "x"
        ),
        "3"
    );
    // `break` from an inner try targets the INNER loop only; the outer keeps going.
    assert_eq!(
        g(
            "def f():\n\
             \x20   out = []\n\
             \x20   for i in range(3):\n\
             \x20       for j in range(3):\n\
             \x20           try:\n\
             \x20               if j == 1: break\n\
             \x20               out.append((i, j))\n\
             \x20           except Exception:\n\
             \x20               pass\n\
             \x20   return out\n\
             x = f()",
            "x"
        ),
        "[(0, 0), (1, 0), (2, 0)]"
    );
    // `break` inside an `except` handler, and a generator that breaks out of a try.
    assert_eq!(
        g(
            "def f():\n\
             \x20   for i in range(4):\n\
             \x20       try:\n\
             \x20           raise ValueError(i)\n\
             \x20       except ValueError:\n\
             \x20           if i == 2: break\n\
             \x20   return i\n\
             def gen():\n\
             \x20   for i in range(4):\n\
             \x20       try:\n\
             \x20           if i == 2: break\n\
             \x20           yield i\n\
             \x20       finally:\n\
             \x20           pass\n\
             x = (f(), list(gen()))",
            "x"
        ),
        "(2, [0, 1])"
    );
}

/// PEP 634 forbids a pattern that matches everything anywhere another pattern
/// could still be reached. pythonrs used to accept every one of these and run
/// the dead branches. Ported from CPython's `pattern_context.allow_irrefutable`
/// (compile.c): false for a case that is neither last nor guarded, and for every
/// OR alternative but the last; inherited through `p as n`; reset to true inside
/// a sequence/mapping/class sub-pattern, where the enclosing pattern is what can
/// fail. Messages are CPython's verbatim.
#[test]
fn an_irrefutable_pattern_may_not_shadow_a_later_one() {
    let rejected = [
        // A case that matches everything, above another case.
        ("match 1:\n case _:\n  pass\n case 1:\n  pass", "wildcard"),
        (
            "match 1:\n case y:\n  pass\n case 1:\n  pass",
            "name capture 'y'",
        ),
        // `_ as z` is exactly as irrefutable as `_`.
        (
            "match 1:\n case _ as z:\n  pass\n case 1:\n  pass",
            "wildcard",
        ),
        // An OR alternative that is not the last one.
        ("match 1:\n case _ | 1:\n  pass", "wildcard"),
        ("match 1:\n case 1 | _ | 2:\n  pass", "wildcard"),
        ("match 1:\n case y | [x]:\n  pass", "name capture 'y'"),
        ("match 1:\n case y | y:\n  pass", "name capture 'y'"),
        // Nested: the sub-pattern context allows one, so only the non-last
        // alternative inside the sequence is rejected.
        ("match 1:\n case [x | _]:\n  pass", "name capture 'x'"),
        // The or-pattern is refutable on its own, but a following case removes
        // the position that permitted its trailing capture.
        (
            "match 1:\n case [x] | y:\n  pass\n case _:\n  pass",
            "name capture 'y'",
        ),
        (
            "match 1:\n case (1 | y) as z:\n  pass\n case 1:\n  pass",
            "name capture 'y'",
        ),
    ];
    for (src, needle) in rejected {
        let e = eval_str(src).expect_err(src);
        assert!(
            e.starts_with("SyntaxError:") && e.contains(needle) && e.contains("unreachable"),
            "{src}\n  expected a SyntaxError naming {needle}, got: {e}"
        );
    }
    let accepted = [
        // Last case, so nothing follows it.
        "match 1:\n case 1:\n  pass\n case y:\n  pass",
        "match 1:\n case 1 | _:\n  pass",
        // A guard can still fall through to the next case.
        "match 1:\n case _ if 0:\n  pass\n case 1:\n  pass",
        "match 1:\n case y if 0:\n  pass\n case 1:\n  pass",
        // Refutable containers: the capture inside cannot shadow anything.
        "match 1:\n case [x]:\n  pass\n case 1:\n  pass",
        "match 1:\n case [_]:\n  pass\n case 1:\n  pass",
        "match 1:\n case [*rest]:\n  pass\n case 1:\n  pass",
        "match 1:\n case {}:\n  pass\n case 1:\n  pass",
        "match 1:\n case {'a': y}:\n  pass\n case 1:\n  pass",
        "match 1:\n case {**rest}:\n  pass\n case 1:\n  pass",
        "match 1:\n case 1 as z:\n  pass\n case 1:\n  pass",
    ];
    for src in accepted {
        if let Err(e) = eval_str(src) {
            panic!("{src}\n  must be accepted, got: {e}");
        }
    }
}

/// A tokenizer error must not pre-empt a parse error on an EARLIER line.
///
/// CPython pulls tokens lazily, so `match -3:` with a non-`case` body reports
/// `SyntaxError: invalid syntax` at the body — even though the line AFTER it
/// dedents to a column that matches no open block. pythonrs tokenizes the whole
/// module up front, so the later `IndentationError` used to win. Tokenizing now
/// stops at the bad dedent and parks the message until the parser has consumed
/// everything before it.
#[test]
fn a_bad_dedent_does_not_pre_empt_an_earlier_syntax_error() {
    // The parser rejects line 2 (`print` is not a `case`) before line 3's dedent
    // can matter.
    let e = eval_str("match -3:\n        print('bad')\n    case _:\n")
        .expect_err("a match body that is not a case must be rejected");
    assert!(
        e.starts_with("SyntaxError:") && !e.contains("IndentationError"),
        "expected the line-2 SyntaxError, got: {e}"
    );
    // With the body well-formed, the dedent IS the only problem and must still
    // be reported — the deferral must not swallow it.
    let e = eval_str("match -3:\n        case 1:\n            pass\n    case _:\n        pass\n")
        .expect_err("an unmatched dedent must still be rejected");
    assert!(
        e.starts_with("IndentationError: unindent does not match"),
        "expected the IndentationError, got: {e}"
    );
    // A bad dedent with no match statement anywhere behaves exactly as before.
    let e = eval_str("if 1:\n        x = 1\n    y = 2\n")
        .expect_err("an unmatched dedent must be rejected");
    assert!(
        e.starts_with("IndentationError: unindent does not match"),
        "expected the IndentationError, got: {e}"
    );
}

/// The builtin types `dir()` is expected to enumerate. Kept explicit so a new
/// entry in the dispatch tables has to be added here consciously.
#[cfg(test)]
const DIR_AUDIT_TYPES: &[&str] = &[
    "str",
    "bytes",
    "bytearray",
    "list",
    "dict",
    "set",
    "frozenset",
    "tuple",
    "range",
    "int",
    "float",
    "bool",
    "complex",
    "deque",
    "OrderedDict",
    "defaultdict",
    "Counter",
    "generator",
    "coroutine",
    "async_generator",
    "zip",
    "map",
    "filter",
    "enumerate",
    "iterator",
    "lock",
    "RLock",
    "Event",
    "Lock",
    "Queue",
    "Context",
    "property",
    "memoryview",
    "slice",
    // Exception types: `BaseException`'s two methods, plus PEP 654's group
    // protocol on the two group classes and NOT on any other exception.
    "ValueError",
    "BaseException",
    "ExceptionGroup",
    "BaseExceptionGroup",
];

/// `dir()` must never name something `getattr` cannot produce.
///
/// `dir()` used to read `type_method_names`, which is `None` for every type
/// whose method set is a RULE rather than a table — so `dir(int)` came back
/// EMPTY while `(5).bit_length` and `(5).__add__` dispatched fine. It now reads
/// `type_dir_names`, which reproduces those rules. This asserts the direction
/// that matters: a listed name is a name that dispatches.
#[test]
fn builtin_dir_lists_only_dispatchable_names() {
    let mut checked = 0usize;
    for t in DIR_AUDIT_TYPES {
        let listed = pythonrs::builtins::type_dir_names(t);
        // The regression this test exists for made `type_dir_names` return an
        // EMPTY list for a rule-driven type, which would satisfy the loop below
        // vacuously — the failure mode and the pass condition were the same
        // thing. Every audited type must name at least one attribute.
        assert!(
            !listed.is_empty(),
            "dir({t}) is empty — the rule that produces its names is not being read"
        );
        for n in listed {
            assert!(
                pythonrs::builtins::type_has_method(t, n),
                "dir({t}) lists {n}, which dispatch does not accept"
            );
            checked += 1;
        }
    }
    // A whole-surface floor, so a table that stopped being parsed cannot shrink
    // the audit silently. The measured total is 500+; the floor is deliberately
    // slack so adding or removing a method never fails this line.
    assert!(
        checked > 300,
        "only {checked} (type, name) pairs audited across {} types — the dispatch \
         tables are not being read",
        DIR_AUDIT_TYPES.len()
    );
}

/// And the other direction: dispatch must never accept a name `dir()` hides.
///
/// The candidate universe is every name any type is known to answer to, which
/// makes the check enumerable — a name that dispatch accepts for a type but
/// `type_dir_names` omits is an invisible attribute.
#[test]
fn builtin_dispatch_is_fully_listed_by_dir() {
    let universe: Vec<&'static str> = {
        let mut u: Vec<&'static str> = Vec::new();
        for t in DIR_AUDIT_TYPES {
            u.extend(pythonrs::builtins::type_dir_names(t));
        }
        u.sort_unstable();
        u.dedup();
        u
    };
    assert!(
        universe.len() > 100,
        "the candidate universe collapsed to {} names — the tables are not being read",
        universe.len()
    );
    for t in DIR_AUDIT_TYPES {
        let listed = pythonrs::builtins::type_dir_names(t);
        for n in &universe {
            if pythonrs::builtins::type_has_method(t, n) {
                assert!(
                    listed.contains(n),
                    "{t} dispatches {n}, but dir({t}) does not list it"
                );
            }
        }
    }
}

/// Compile-time syntax checks pythonrs used to skip, letting an invalid program
/// run. Each message is CPython 3.14.6's, byte-checked against `python3 -c`.
#[test]
fn invalid_programs_are_rejected_at_compile_time() {
    let cases = [
        // `return` outside a function ran silently and produced no error.
        ("return 1", "SyntaxError: 'return' outside function"),
        ("return", "SyntaxError: 'return' outside function"),
        (
            "if 1:\n    return 2",
            "SyntaxError: 'return' outside function",
        ),
        // A class body does not inherit the enclosing function's scope.
        (
            "class C:\n    return 1",
            "SyntaxError: 'return' outside function",
        ),
        (
            "def f():\n    class C:\n        return 1",
            "SyntaxError: 'return' outside function",
        ),
        // `yield` raised a runtime TypeError instead, so output could precede it.
        ("yield 1", "SyntaxError: 'yield' outside function"),
        ("x = [(yield 1)]", "SyntaxError: 'yield' outside function"),
        (
            "yield from [1]",
            "SyntaxError: 'yield from' outside function",
        ),
        // A `try` with neither handler nor cleanup parsed and ran its body.
        (
            "try:\n    pass",
            "SyntaxError: expected 'except' or 'finally' block",
        ),
        (
            "try:\n    pass\nelse:\n    pass",
            "SyntaxError: expected 'except' or 'finally' block",
        ),
        // Message wording: CPython names neither the keyword nor the decorator.
        ("continue", "SyntaxError: 'continue' not properly in loop"),
        ("@dec", "SyntaxError: invalid syntax"),
        ("@dec\nx = 1", "SyntaxError: invalid syntax"),
        ("x = else", "SyntaxError: invalid syntax"),
        ("print(pass)", "SyntaxError: invalid syntax"),
        (
            "except ValueError:\n    pass",
            "SyntaxError: invalid syntax",
        ),
        ("finally:\n    pass", "SyntaxError: invalid syntax"),
    ];
    for (src, want) in cases {
        assert_eq!(eval_str(src).expect_err(src), want, "for {src:?}");
    }
    // The legal forms of each construct still compile and run.
    let ok = [
        "def f():\n    return 1\nassert f() == 1",
        "def g():\n    yield 1\n    yield from [2, 3]\nassert list(g()) == [1, 2, 3]",
        "f = lambda a: a + 1\nassert f(1) == 2",
        "try:\n    pass\nexcept ValueError:\n    pass",
        "try:\n    pass\nfinally:\n    pass",
        "for i in [1, 2]:\n    continue",
        "class C:\n    xs = [i for i in range(3)]\nassert C.xs == [0, 1, 2]",
        "assert sum(i for i in range(4)) == 6",
        "def d(fn):\n    return fn\n@d\ndef h():\n    return 3\nassert h() == 3",
    ];
    for src in ok {
        if let Err(e) = eval_str(src) {
            panic!("{src:?} must compile, got: {e}");
        }
    }
}

/// PEP 654 exception groups: the object model and the group protocol
/// (`split`/`subgroup`/`derive`), each value byte-checked against CPython 3.14.6.
#[test]
fn exception_groups_split_and_derive() {
    // `str` counts members; `repr` shows the constructor arguments; `.message`
    // and `.exceptions` read them back (the latter always as a tuple).
    let setup = "eg = ExceptionGroup('g', [ValueError(1), TypeError(2)])\n";
    assert_eq!(
        g(&format!("{setup}x = str(eg)"), "x"),
        "'g (2 sub-exceptions)'"
    );
    assert_eq!(
        g("x = str(ExceptionGroup('one', [ValueError(1)]))", "x"),
        "'one (1 sub-exception)'"
    );
    assert_eq!(
        g(&format!("{setup}x = repr(eg)"), "x"),
        "\"ExceptionGroup('g', [ValueError(1), TypeError(2)])\""
    );
    assert_eq!(g(&format!("{setup}x = eg.message"), "x"), "'g'");
    assert_eq!(
        g(&format!("{setup}x = repr(eg.exceptions)"), "x"),
        "'(ValueError(1), TypeError(2))'"
    );
    // `ExceptionGroup` is BOTH an `Exception` and a `BaseExceptionGroup`; only
    // the second base needed adding, and neither may leak onto a plain
    // exception.
    assert_eq!(
        g(
            &format!("{setup}x = (isinstance(eg, Exception), isinstance(eg, BaseExceptionGroup))"),
            "x"
        ),
        "(True, True)"
    );
    assert_eq!(
        g("x = isinstance(ValueError(1), BaseExceptionGroup)", "x"),
        "False"
    );
    // `split` returns (match, rest); each half keeps the group's message and is
    // `None` when empty.
    assert_eq!(
        g(&format!("{setup}x = repr(eg.split(ValueError))"), "x"),
        "\"(ExceptionGroup('g', [ValueError(1)]), ExceptionGroup('g', [TypeError(2)]))\""
    );
    assert_eq!(
        g(&format!("{setup}x = repr(eg.split(KeyError))"), "x"),
        "\"(None, ExceptionGroup('g', [ValueError(1), TypeError(2)]))\""
    );
    // A nested group is rebuilt with its own nesting on BOTH sides.
    assert_eq!(
        g(
            "eg = ExceptionGroup('out', [ValueError(1), ExceptionGroup('in', [TypeError(2), \
             ValueError(3)])])\nx = repr(eg.split(ValueError))",
            "x"
        ),
        concat!(
            "\"(ExceptionGroup('out', [ValueError(1), ExceptionGroup('in', [ValueError(3)])]), ",
            "ExceptionGroup('out', [ExceptionGroup('in', [TypeError(2)])]))\""
        )
    );
    // `subgroup` is `split` without the remainder, and takes a predicate too.
    assert_eq!(
        g(&format!("{setup}x = repr(eg.subgroup(TypeError))"), "x"),
        "\"ExceptionGroup('g', [TypeError(2)])\""
    );
    assert_eq!(
        g(
            &format!("{setup}x = repr(eg.subgroup(lambda e: isinstance(e, ValueError)))"),
            "x"
        ),
        "\"ExceptionGroup('g', [ValueError(1)])\""
    );
    assert_eq!(g(&format!("{setup}x = eg.subgroup(KeyError)"), "x"), "None");
    // `derive` keeps the message and takes new members.
    assert_eq!(
        g(&format!("{setup}x = repr(eg.derive([KeyError('k')]))"), "x"),
        "\"ExceptionGroup('g', [KeyError('k')])\""
    );
    // `BaseExceptionGroup` narrows to `ExceptionGroup` unless it holds a bare
    // `BaseException`.
    assert_eq!(
        g(
            "x = type(BaseExceptionGroup('b', [ValueError(1)])).__name__",
            "x"
        ),
        "'ExceptionGroup'"
    );
    assert_eq!(
        g(
            "x = type(BaseExceptionGroup('b', [KeyboardInterrupt()])).__name__",
            "x"
        ),
        "'BaseExceptionGroup'"
    );
    // Constructor validation, message for message.
    for (src, want) in [
        (
            "ExceptionGroup('g', [])",
            "ValueError: second argument (exceptions) must be a non-empty sequence",
        ),
        (
            "ExceptionGroup('g', [KeyboardInterrupt()])",
            "TypeError: Cannot nest BaseExceptions in an ExceptionGroup",
        ),
        (
            "ExceptionGroup(1, [ValueError()])",
            "TypeError: BaseExceptionGroup.__new__() argument 1 must be str, not int",
        ),
        (
            "ExceptionGroup('g', ValueError())",
            "TypeError: second argument (exceptions) must be a sequence",
        ),
        (
            "ExceptionGroup('g')",
            "TypeError: BaseExceptionGroup.__new__() takes exactly 2 arguments (1 given)",
        ),
        (
            "ExceptionGroup('g', [ValueError, TypeError()])",
            "ValueError: Item 0 of second argument (exceptions) is not an exception",
        ),
    ] {
        assert_eq!(
            eval_str(&format!("x = {src}")).expect_err(src),
            want,
            "for {src:?}"
        );
    }
}

/// PEP 654 `except*`: which clause claims which part of the group, and what is
/// rebuilt from what the handlers left behind. Every expectation is CPython
/// 3.14.6's, byte-checked against `python3`.
#[test]
fn except_star_matches_and_reraises_the_unhandled_part() {
    // Each clause runs AT MOST ONCE, bound to the subgroup it matched, and the
    // unmatched remainder propagates as a group.
    assert_eq!(
        g(
            "log = []\n\
             try:\n\
             \x20   try:\n\
             \x20       raise ExceptionGroup('g', [ValueError(1), TypeError(2), KeyError(3)])\n\
             \x20   except* ValueError as e:\n\
             \x20       log.append(repr(e))\n\
             \x20   except* TypeError as e:\n\
             \x20       log.append(repr(e))\n\
             except BaseException as outer:\n\
             \x20   log.append('escaped ' + repr(outer))\n\
             x = log",
            "x"
        ),
        "[\"ExceptionGroup('g', [ValueError(1)])\", \"ExceptionGroup('g', [TypeError(2)])\", \
         \"escaped ExceptionGroup('g', [KeyError(3)])\"]"
    );
    // A naked exception that matches is wrapped in a one-element group.
    assert_eq!(
        g(
            "try:\n    raise ValueError('bare')\nexcept* ValueError as e:\n    x = repr(e)",
            "x"
        ),
        "\"ExceptionGroup('', (ValueError('bare'),))\""
    );
    // A handler that raises becomes a SIBLING of the unhandled remainder...
    assert_eq!(
        g(
            "try:\n\
             \x20   try:\n\
             \x20       raise ExceptionGroup('g', [ValueError(1), TypeError(2)])\n\
             \x20   except* ValueError:\n\
             \x20       raise RuntimeError('boom')\n\
             except BaseException as outer:\n\
             \x20   x = repr(outer)",
            "x"
        ),
        "\"ExceptionGroup('', [RuntimeError('boom'), ExceptionGroup('g', [TypeError(2)])])\""
    );
    // ...but a BARE re-raise is merged back into the original group's nesting,
    // which is the whole point of the projection step.
    assert_eq!(
        g(
            "try:\n\
             \x20   try:\n\
             \x20       raise ExceptionGroup('g', [ValueError(1), TypeError(2)])\n\
             \x20   except* ValueError:\n\
             \x20       raise\n\
             except BaseException as outer:\n\
             \x20   x = repr(outer)",
            "x"
        ),
        "\"ExceptionGroup('g', [ValueError(1), TypeError(2)])\""
    );
    // A lone raising handler with nothing left over propagates unwrapped.
    assert_eq!(
        g(
            "try:\n\
             \x20   try:\n\
             \x20       raise ExceptionGroup('g', [ValueError(1)])\n\
             \x20   except* ValueError:\n\
             \x20       raise RuntimeError('boom')\n\
             except BaseException as outer:\n\
             \x20   x = repr(outer)",
            "x"
        ),
        "\"RuntimeError('boom')\""
    );
    // `else`/`finally` still work, and the `as` name is unbound afterwards.
    assert_eq!(
        g(
            "log = []\n\
             try:\n\
             \x20   pass\n\
             except* ValueError:\n\
             \x20   log.append('no')\n\
             else:\n\
             \x20   log.append('else')\n\
             finally:\n\
             \x20   log.append('finally')\n\
             x = log",
            "x"
        ),
        "['else', 'finally']"
    );
    assert_eq!(
        g(
            "try:\n\
             \x20   raise ExceptionGroup('g', [ValueError(1)])\n\
             except* ValueError as e:\n\
             \x20   pass\n\
             try:\n\
             \x20   e\n\
             \x20   x = 'still bound'\n\
             except NameError:\n\
             \x20   x = 'unbound'",
            "x"
        ),
        "'unbound'"
    );
}

/// PEP 654's compile-time rules for `except*`, which pythonrs used to accept.
#[test]
fn except_star_syntax_rules_are_enforced() {
    for (src, want) in [
        (
            "try:\n    pass\nexcept ValueError:\n    pass\nexcept* TypeError:\n    pass",
            "SyntaxError: cannot have both 'except' and 'except*' on the same 'try'",
        ),
        (
            "try:\n    pass\nexcept*:\n    pass",
            "SyntaxError: expected one or more exception types",
        ),
        (
            "def f():\n    try:\n        pass\n    except* ValueError:\n        return 1",
            "SyntaxError: 'break', 'continue' and 'return' cannot appear in an except* block",
        ),
        (
            "for i in [1]:\n    try:\n        pass\n    except* ValueError:\n        continue",
            "SyntaxError: 'break', 'continue' and 'return' cannot appear in an except* block",
        ),
        (
            "for i in [1]:\n    try:\n        pass\n    except* ValueError:\n        break",
            "SyntaxError: 'break', 'continue' and 'return' cannot appear in an except* block",
        ),
    ] {
        assert_eq!(eval_str(src).expect_err(src), want, "for {src:?}");
    }
    // A loop written INSIDE the handler owns its own `break`/`continue`, and a
    // nested `def` owns its own `return` — neither leaves the handler.
    for src in [
        "try:\n    raise ExceptionGroup('g', [ValueError(1)])\nexcept* ValueError:\n    \
         for i in range(2):\n        break",
        "try:\n    raise ExceptionGroup('g', [ValueError(1)])\nexcept* ValueError:\n    \
         def h():\n        return 1\n    assert h() == 1",
    ] {
        if let Err(e) = eval_str(src) {
            panic!("{src:?} must compile and run, got: {e}");
        }
    }
}

/// An annotation scope defined in a class body — a class annotation, a
/// method's `__annotate__`, a `type` alias value — reads the class namespace
/// (CPython's `__classdict__`) before the enclosing scopes, while an ordinary
/// method still does not see it. Lazily evaluated scopes see the namespace as
/// the body left it. Expected values from CPython 3.14.
#[test]
fn annotation_scopes_see_the_class_namespace() {
    assert_eq!(
        g(
            "def outer():\n\
             \x20   T = str\n\
             \x20   W = bytes\n\
             \x20   class G:\n\
             \x20       T = int\n\
             \x20       U = int\n\
             \x20       x: U\n\
             \x20       y: W\n\
             \x20       def m(self, a: T) -> W: pass\n\
             \x20       type A = list[T]\n\
             \x20       T = float\n\
             \x20   return G\n\
             G = outer()\n\
             x = (G.__annotations__, G.m.__annotations__, G.A.__value__)\n\
             class H:\n\
             \x20   def m(self) -> T: pass\n\
             \x20   T = complex\n\
             try:\n\
             \x20   h = H.m.__annotations__\n\
             except NameError as e:\n\
             \x20   h = str(e)\n\
             x = x + (h,)\n\
             def n():\n\
             \x20   return T\n\
             try:\n\
             \x20   n()\n\
             except NameError as e:\n\
             \x20   x = x + (str(e),)",
            "x"
        ),
        "({\x27x\x27: <class \x27int\x27>, \x27y\x27: <class \x27bytes\x27>}, {\x27a\x27: <class \x27float\x27>, \x27return\x27: <class \x27bytes\x27>}, list[float], {\x27return\x27: <class \x27complex\x27>}, \"name \x27T\x27 is not defined\")"
    );
}

/// A `__slots__` member keeps its value in the instance itself, beside the
/// `__dict__`: `vars()` does not list it, the member (a data descriptor) wins
/// over a same-named dict entry, an empty slot raises on read and on `del`
/// (`member_set`'s bare `AttributeError(name)`), `__getstate__` and
/// `__reduce_ex__` carry `(dict_or_None, {slot: value})` in
/// `copyreg._slotnames` order (caching `__slotnames__` on the class), protocol
/// 0/1 refuses the class, and `copy` / `deepcopy` carry the slots across.
/// Expected values from CPython 3.14.
#[test]
fn slot_values_live_beside_the_instance_dict() {
    assert_eq!(
        g(
            "import copy\n\
             class A:  __slots__ = (\"a\", \"b\", \"__p\")\n\
             class C(A):  pass\n\
             c = C(); c.a = 1; c.z = 2; c._A__p = 3\n\
             r = [sorted(vars(c)), c.__dict__ is vars(c)]\n\
             c.__dict__['a'] = 5\n\
             r.append((c.a, sorted(c.__dict__.items())))\n\
             for op in ('get', 'del'):\n\
             \x20   try:\n\
             \x20       c.b if op == 'get' else delattr(c, 'b')\n\
             \x20   except AttributeError as e:\n\
             \x20       r.append(str(e))\n\
             del c.a\n\
             try: c.a\n\
             except AttributeError as e: r.append(str(e))\n\
             c.a = 7\n\
             r.append(c.__getstate__())\n\
             r.append([c.__reduce_ex__(p)[2] for p in (2, 4)])\n\
             try: c.__reduce_ex__(1)\n\
             except TypeError as e: r.append(str(e))\n\
             r.append((C.__dict__.get('__slotnames__'), '__slotnames__' in A.__dict__))\n\
             a = A(); r.append(a.__getstate__()); a.a = [1]\n\
             r.append(a.__getstate__())\n\
             d = copy.copy(c); e = copy.deepcopy(a)\n\
             r.append((d.a, d._A__p, vars(d), e.a, e.a is a.a, hasattr(e, 'b')))\n\
             class S:\n\
             \x20   __slots__ = ('cb',)\n\
             \x20   def __init__(s): s.cb = lambda: 'cb'\n\
             r.append(S().cb())\n\
             A.a.__set__(a, 9); r.append((a.a, A.a.__get__(a)))\n\
             A.a.__delete__(a); r.append(hasattr(a, 'a'))\n\
             class G(A):\n\
             \x20   def __getattr__(s, n): return 'fallback ' + n\n\
             r.append(G().b)\n\
             x = r",
            "x"
        ),
        "[[\x27z\x27], True, (1, [(\x27a\x27, 5), (\x27z\x27, 2)]), \"\x27C\x27 object has no attribute \x27b\x27\", \x27b\x27, \"\x27C\x27 object has no attribute \x27a\x27\", ({\x27z\x27: 2, \x27a\x27: 5}, {\x27a\x27: 7, \x27_A__p\x27: 3}), [({\x27z\x27: 2, \x27a\x27: 5}, {\x27a\x27: 7, \x27_A__p\x27: 3}), ({\x27z\x27: 2, \x27a\x27: 5}, {\x27a\x27: 7, \x27_A__p\x27: 3})], \x27a class that defines __slots__ without defining __getstate__ cannot be pickled\x27, ([\x27a\x27, \x27b\x27, \x27_A__p\x27], False), None, (None, {\x27a\x27: [1]}), (7, 3, {\x27z\x27: 2, \x27a\x27: 5}, [1], False, False), \x27cb\x27, (9, 9), False, \x27fallback b\x27]"
    );
}

/// A method call resolves its ATTRIBUTE callee before its arguments, as
/// CPython's `LOAD_ATTR` method form does: a `__getattr__` or a property runs
/// first, a missing method raises before any argument is evaluated, and an
/// argument that rebinds the attribute does not change what is called. A
/// method call whose arguments are inert keeps the fused lookup, but still
/// calls what a descriptor or a `__getattribute__` override produces rather
/// than the descriptor object. Expected values from CPython 3.14.
#[test]
fn a_call_resolves_an_attribute_callee_before_its_arguments() {
    assert_eq!(
        g(
            "log = []\n\
             def f(*a, **k):\n\
             \x20   log.append('call')\n\
             \x20   return 0\n\
             def arg():\n\
             \x20   log.append('arg')\n\
             \x20   return 1\n\
             class G:\n\
             \x20   def __getattr__(s, n):\n\
             \x20       log.append('callee')\n\
             \x20       return f\n\
             class P:\n\
             \x20   @property\n\
             \x20   def m(s):\n\
             \x20       log.append('callee')\n\
             \x20       return f\n\
             class R:\n\
             \x20   def m(s, *a): return 'original'\n\
             r = R()\n\
             def rebind():\n\
             \x20   r.m = lambda *a: 'rebound'\n\
             \x20   return 1\n\
             G().m(arg())\n\
             G().m(k=arg())\n\
             G().m(*[arg()])\n\
             P().m(arg(), **{'k': arg()})\n\
             x = (log, r.m(rebind()))",
            "x"
        ),
        "(['callee', 'arg', 'call', 'callee', 'arg', 'call', 'callee', 'arg', 'call', \
         'callee', 'arg', 'arg', 'call'], 'original')"
    );
    assert_eq!(
        g(
            "import math\n\
             x = []\n\
             for obj in (object(), [], math):\n\
             \x20   try:\n\
             \x20       obj.nope(x.append('arg'))\n\
             \x20   except AttributeError as e:\n\
             \x20       x.append(str(e))",
            "x"
        ),
        "[\"'object' object has no attribute 'nope'\", \"'list' object has no attribute \
         'nope'\", \"module 'math' has no attribute 'nope'\"]"
    );
    assert_eq!(
        g(
            "log = []\n\
             class D:\n\
             \x20   def __get__(s, o, t=None): return lambda: 'desc'\n\
             class H:\n\
             \x20   m = D()\n\
             class A:\n\
             \x20   def __getattribute__(s, n):\n\
             \x20       log.append('ga ' + n)\n\
             \x20       return object.__getattribute__(s, n)\n\
             \x20   def m(s): return 'm'\n\
             class P:\n\
             \x20   @property\n\
             \x20   def m(s): return lambda: 'prop'\n\
             x = (H().m(), A().m(), P().m(), log)",
            "x"
        ),
        "('desc', 'm', 'prop', ['ga m'])"
    );
}

/// A call evaluates its CALLEE before its arguments (CPython's order). The
/// bare-name form used to push the name and let the `CALL` op resolve it after
/// the arguments were on the stack, so `aa(bb)` blamed `bb`.
#[test]
fn a_call_resolves_a_bare_name_callee_before_its_arguments() {
    assert_eq!(
        eval_str("aa(bb)").expect_err("aa(bb)"),
        "NameError: name 'aa' is not defined"
    );
    assert_eq!(
        eval_str("aa(bb, cc)").expect_err("aa(bb, cc)"),
        "NameError: name 'aa' is not defined"
    );
    assert_eq!(
        eval_str("aa(k=bb)").expect_err("aa(k=bb)"),
        "NameError: name 'aa' is not defined"
    );
    // An argument that raises no longer masks the undefined callee.
    assert_eq!(
        eval_str("def boom():\n    raise ValueError('arg')\naa(boom())").expect_err("aa(boom())"),
        "NameError: name 'aa' is not defined"
    );
    // The callee is resolved once, before the arguments run.
    assert_eq!(
        g(
            "log = []\n\
             def f(*a):\n\
             \x20   log.append('call')\n\
             \x20   return 0\n\
             def arg():\n\
             \x20   log.append('arg')\n\
             \x20   return 1\n\
             f(arg())\n\
             x = log",
            "x"
        ),
        "['arg', 'call']"
    );
    // The builtin type objects are interned, so a builtin is one object as in
    // CPython (`id(len) == id(len)`), not a fresh allocation per read.
    assert_eq!(
        g("a = len\nb = len\nx = (a is b, id(a) == id(b))", "x"),
        "(True, True)"
    );
}

// A user-`__hash__` object NESTED inside a `tuple`/`frozenset` key. The key is
// hashed element-wise, so the element is a key in its own right — but only the
// TOP-LEVEL object was ever prepared outside the host borrow, so the borrowed
// `to_key` hit the nested one with no resolved key and raised
// `TypeError: unhashable type: 'P'`. CPython answers every line below.
#[test]
fn value_keyed_objects_nested_inside_tuple_and_frozenset_keys() {
    let p = "\
class P:\n\
\x20   def __init__(self, v): self.v = v\n\
\x20   def __hash__(self): return hash(self.v)\n\
\x20   def __eq__(self, o): return isinstance(o, P) and self.v == o.v\n";
    // A tuple key: built, looked up, re-assigned, and membership-tested — each
    // through an independently constructed but value-equal key.
    assert_eq!(
        g(
            &format!(
                "{p}d = {{(P(1),): 'a', (P(2), P(3)): 'b'}}\n\
                 d[(P(1),)] = 'c'\n\
                 x = [d[(P(1),)], d[(P(2), P(3))], len(d), (P(1),) in d, (P(9),) in d]"
            ),
            "x"
        ),
        "['c', 'b', 2, True, False]"
    );
    // Two equal elements in ONE key must collapse onto each other, or two
    // independently built equal keys take different heap ids and never match.
    assert_eq!(
        g(
            &format!(
                "{p}x = [{{(P(1), P(1)): 7}}[(P(1), P(1))], len({{(P(1), P(1)), (P(1), P(1))}})]"
            ),
            "x"
        ),
        "[7, 1]"
    );
    // Deeper nesting, and a tuple key alongside the bare instance: the nested
    // element collapses onto the top-level key's object WITHOUT the two keys
    // merging into one slot.
    assert_eq!(
        g(
            &format!("{p}d = {{((P(1),),): 1, P(1): 2}}\nx = [len(d), d[((P(1),),)], d[P(1)]]"),
            "x"
        ),
        "[2, 1, 2]"
    );
    // A `frozenset` key's element keys are computed when the frozenset is BUILT,
    // so they have to be recomputed against the destination container.
    assert_eq!(
        g(
            &format!(
                "{p}d = {{frozenset([P(1), P(2)]): 'f'}}\n\
                 d[frozenset([P(2), P(1)])] = 'g'\n\
                 x = [len(d), d[frozenset([P(1), P(2)])], {{frozenset([P(1)])}} == {{frozenset([P(1)])}}]"
            ),
            "x"
        ),
        "[1, 'g', True]"
    );
    // `hash()` of a container holding a value-keyed element: CPython derives it
    // from `__hash__()` alone, so the heap id the key carries for slot
    // discrimination must not reach it.
    assert_eq!(
        g(
            &format!(
                "{p}x = [hash((P(1),)) == hash((P(1),)), \
                 hash(((P(1),),)) == hash(((P(1),),)), \
                 hash(frozenset([P(1)])) == hash(frozenset([P(1)]))]"
            ),
            "x"
        ),
        "[True, True, True]"
    );
    // The set algebra over tuple elements: `align_operand` has to recognise a
    // tuple key as value-keyed before it will re-key the right operand.
    assert_eq!(
        g(
            &format!(
                "{p}A = {{(P(1),), (P(2),)}}\nB = {{(P(2),), (P(3),)}}\n\
                 x = [sorted(e[0].v for e in A & B), sorted(e[0].v for e in A | B), \
                 A == {{(P(1),), (P(2),)}}]"
            ),
            "x"
        ),
        "[[2], [1, 2, 3], True]"
    );
}

// A `list`/`tuple`/`deque`/`dict` compares element-wise INSIDE the host borrow,
// where a user `__eq__` cannot run — so `P(1) == P(1)` was True while
// `(P(1),) == (P(1),)` and `[P(1)] == [P(1)]` were False. Same shape in
// `tuple.index`/`tuple.count`, which used the borrowed comparison while their
// `list` counterparts already used the rich one.
#[test]
fn container_equality_runs_the_elements_user_eq() {
    let p = "\
from collections import deque\n\
class P:\n\
\x20   def __init__(self, v): self.v = v\n\
\x20   def __hash__(self): return hash(self.v)\n\
\x20   def __eq__(self, o): return isinstance(o, P) and self.v == o.v\n";
    assert_eq!(
        g(
            &format!(
                "{p}x = [(P(1),) == (P(1),), [P(1)] == [P(1)], [[P(1)]] == [[P(1)]], \
                 [(P(1),)] == [(P(1),)], deque([P(1)]) == deque([P(1)]), \
                 {{1: P(1)}} == {{1: P(1)}}, {{P(1): P(2)}} == {{P(1): P(2)}}]"
            ),
            "x"
        ),
        "[True, True, True, True, True, True, True]"
    );
    // The negative side: unequal elements, a length mismatch, and the
    // list-vs-tuple kind mismatch CPython never calls equal.
    assert_eq!(
        g(
            &format!(
                "{p}x = [[P(1)] == [P(2)], [P(1)] == [P(1), P(2)], [P(1)] == (P(1),), \
                 [P(1)] != [P(2)]]"
            ),
            "x"
        ),
        "[False, False, False, True]"
    );
    // `tuple.index`/`tuple.count` against the `list` forms that already worked.
    assert_eq!(
        g(
            &format!(
                "{p}t = (P(1), P(2), P(1))\n\
                 x = [t.index(P(2)), t.count(P(1)), P(2) in t, list(t).index(P(2))]"
            ),
            "x"
        ),
        "[1, 2, True, 1]"
    );
}

// Operator slots are dispatched natively rather than through per-type descriptor
// objects, so only `int`/`float`/`bool` (which carry an explicit dunder table)
// answered one as a BOUND METHOD. Every other builtin raised
// `AttributeError: 'dict' object has no attribute '__ior__'` while the `d |= …`
// syntax worked. `dir()` must list exactly what dispatch accepts, so the same
// table drives both (asserted by `builtin_dispatch_is_fully_listed_by_dir`).
#[test]
fn builtin_operator_dunders_are_callable_as_bound_methods() {
    // dict: the merge operators, with `__ior__` mutating in place and returning
    // the SAME object (CPython returns self) and taking any `update` argument.
    assert_eq!(
        g(
            "d = {'a': 1}\n\
             r = d.__ior__({'b': 2})\n\
             x = [r is d, d, {'a': 1}.__or__({'b': 2}), {'a': 1}.__ror__({'b': 2})]",
            "x"
        ),
        "[True, {'a': 1, 'b': 2}, {'a': 1, 'b': 2}, {'b': 2, 'a': 1}]"
    );
    // set: all four operators, forward, reflected and in-place.
    assert_eq!(
        g(
            "s = {1, 2}\n\
             r = s.__ior__({3})\n\
             x = [r is s, sorted(s), sorted({1, 2}.__and__({2, 3})), \
             sorted({1, 2}.__sub__({2})), sorted({1, 2}.__xor__({2, 3}))]",
            "x"
        ),
        "[True, [1, 2, 3], [2], [1], [1, 3]]"
    );
    // frozenset has no in-place halves; its `__ror__` keeps the LEFT operand's
    // type, so `{1}.__ror__(frozenset({2}))` is a frozenset.
    assert_eq!(
        g(
            "x = [sorted(frozenset({1}).__or__({2})), type({1}.__ror__(frozenset({2}))).__name__]",
            "x"
        ),
        "[[1, 2], 'frozenset']"
    );
    // Sequences and text: concatenation, repetition (both directions), and `%`.
    assert_eq!(
        g(
            "l = [1]\n\
             r = l.__iadd__((2,))\n\
             x = [r is l, l, [1].__add__([2]), (1,).__add__((2,)), 'a'.__mul__(3), \
             'a'.__rmul__(2), '%d' .__mod__(7), b'a'.__add__(b'b')]",
            "x"
        ),
        "[True, [1, 2], [1, 2], (1, 2), 'aaa', 'aa', '7', b'ab']"
    );
    // An operand of the wrong kind answers NotImplemented for the set/dict and
    // complex operators (CPython returns it rather than raising, which is what
    // lets `{1} | [2]` report `unsupported operand type(s)`).
    assert_eq!(
        g(
            "x = [{1: 2}.__or__([1]), {1}.__or__([2]), {1}.__sub__([1]), (1j).__add__('a')]",
            "x"
        ),
        "[NotImplemented, NotImplemented, NotImplemented, NotImplemented]"
    );
    // The type a builtin does NOT expose stays an AttributeError that names the
    // type, as CPython's does.
    assert_eq!(
        g(
            "try:\n\
             \x20   (1).__iadd__(2)\n\
             except AttributeError as e:\n\
             \x20   x = str(e)",
            "x"
        ),
        "\"'int' object has no attribute '__iadd__'\""
    );
}

// `x %= args` shared a fallback with `x = x % args` that carried the `str %`
// branch but NOT the `bytes`/`bytearray` one (PEP 461), so `b'%d' % 1` formatted
// while `x %= 1` on the same receiver raised `unsupported operand type(s)`.
#[test]
fn bytes_percent_works_in_place_too() {
    assert_eq!(
        g(
            "x = b'%d-%s'\n\
             x %= (1, b'z')\n\
             y = bytearray(b'%d')\n\
             y %= 5\n\
             x = [x, y, b'%d'.__mod__(3)]",
            "x"
        ),
        "[b'1-z', bytearray(b'5'), b'3']"
    );
}

// PEP 617 (CPython 3.10+) accepts a parenthesized with-item list. The frontend
// rejected it outright (`SyntaxError: expected ')' but found Name("as")`), which
// is a hard stop on any modern script that wraps a long `with` header. The
// parenthesized alternative also has to WIN over the tuple reading, so
// `with (a, b):` is two context managers.
#[test]
fn parenthesized_with_items_parse_as_separate_managers() {
    assert_eq!(
        g(
            "log = []\n\
             class C:\n\
             \x20   def __init__(self, n): self.n = n\n\
             \x20   def __enter__(self):\n\
             \x20       log.append(('in', self.n))\n\
             \x20       return self.n\n\
             \x20   def __exit__(self, *a):\n\
             \x20       log.append(('out', self.n))\n\
             \x20       return False\n\
             with (C(1) as a, C(2) as b):\n\
             \x20   log.append(('body', a, b))\n\
             x = log",
            "x"
        ),
        "[('in', 1), ('in', 2), ('body', 1, 2), ('out', 2), ('out', 1)]"
    );
    // A trailing comma is allowed, and an item with no `as` still runs.
    assert_eq!(
        g(
            "n = 0\n\
             class C:\n\
             \x20   def __enter__(self):\n\
             \x20       global n\n\
             \x20       n += 1\n\
             \x20   def __exit__(self, *a): return False\n\
             with (C(), C(),):\n\
             \x20   pass\n\
             x = n",
            "x"
        ),
        "2"
    );
    // `with (expr) as v:` is still ONE item whose context is the parenthesized
    // expression — the group does not close right before the `:`, so the
    // item-list reading must not fire.
    assert_eq!(
        g(
            "class C:\n\
             \x20   def __enter__(self): return 7\n\
             \x20   def __exit__(self, *a): return False\n\
             with (C()) as v:\n\
             \x20   x = v",
            "x"
        ),
        "7"
    );
}

// `divmod` was computed as `(a // b, a % b)`, so a class defining `__divmod__`
// (and nothing else) raised `unsupported operand type(s) for //`. CPython
// dispatches it as a binary operator in its own right.
#[test]
fn divmod_dispatches_the_divmod_dunders() {
    assert_eq!(
        g(
            "class V:\n\
             \x20   def __divmod__(self, o): return ('dm', o)\n\
             \x20   def __rdivmod__(self, o): return ('rdm', o)\n\
             x = [divmod(V(), 3), divmod(3, V())]",
            "x"
        ),
        "[('dm', 3), ('rdm', 3)]"
    );
    // `__divmod__` wins over `__floordiv__`/`__mod__` when both are defined.
    assert_eq!(
        g(
            "class M:\n\
             \x20   def __floordiv__(self, o): return 'fd'\n\
             \x20   def __mod__(self, o): return 'md'\n\
             \x20   def __divmod__(self, o): return 'DM'\n\
             x = divmod(M(), 1)",
            "x"
        ),
        "'DM'"
    );
    // Neither dunder: CPython names the builtin in the message.
    assert_eq!(
        g(
            "class V: pass\n\
             try:\n\
             \x20   divmod(V(), 3)\n\
             except TypeError as e:\n\
             \x20   x = str(e)",
            "x"
        ),
        "\"unsupported operand type(s) for divmod(): 'V' and 'int'\""
    );
    // The native path is untouched.
    assert_eq!(
        g("x = [divmod(-7, 2), divmod(7, -2)]", "x"),
        "[(-4, 1), (-4, -1)]"
    );
}

// `dir(obj)` listed the class/instance dict and ignored a user `__dir__`.
// CPython calls `type(obj).__dir__(obj)` and only sorts what comes back — no
// dedup, and the sort's own errors surface.
#[test]
fn dir_dispatches_the_dir_hook() {
    assert_eq!(
        g(
            "class C:\n\
             \x20   def __dir__(self): return ['z', 'a', 'a']\n\
             x = dir(C())",
            "x"
        ),
        "['a', 'a', 'z']"
    );
    // Any iterable is accepted and becomes a sorted list.
    assert_eq!(
        g(
            "class D:\n\
             \x20   def __dir__(self): return ('q', 'b')\n\
             x = dir(D())",
            "x"
        ),
        "['b', 'q']"
    );
    // The hook belongs to instances: `dir(TheClass)` still lists the class.
    assert_eq!(
        g(
            "class C:\n\
             \x20   def __dir__(self): return ['z']\n\
             x = '__dir__' in dir(C)",
            "x"
        ),
        "True"
    );
}

// `obj.__class__ = C` stored a shadowing entry in the instance dict and left
// `type(obj)` alone — a silently wrong retype. CPython's setter swaps the type
// when the layouts match and raises otherwise.
#[test]
fn class_assignment_retypes_the_instance() {
    assert_eq!(
        g(
            "class A:\n\
             \x20   def hi(self): return 'A'\n\
             class B:\n\
             \x20   def hi(self): return 'B'\n\
             a = A()\n\
             a.v = 3\n\
             a.__class__ = B\n\
             x = [type(a).__name__, a.__class__ is B, isinstance(a, B), isinstance(a, A), a.hi(), a.v]",
            "x"
        ),
        "['B', True, True, False, 'B', 3]"
    );
    // Two classes adding the same slots share a layout; different slot names do
    // not, and a `__dict__`-carrying class never matches a fully slotted one.
    assert_eq!(
        g(
            "class S1:\n\
             \x20   __slots__ = ('x',)\n\
             class S2:\n\
             \x20   __slots__ = ('x',)\n\
             s = S1()\n\
             s.__class__ = S2\n\
             x = type(s).__name__",
            "x"
        ),
        "'S2'"
    );
    assert_eq!(
        g(
            "class S1:\n\
             \x20   __slots__ = ('x',)\n\
             class S3:\n\
             \x20   __slots__ = ('y',)\n\
             try:\n\
             \x20   S1().__class__ = S3\n\
             except TypeError as e:\n\
             \x20   x = str(e)",
            "x"
        ),
        "\"__class__ assignment: 'S3' object layout differs from 'S1'\""
    );
    // A non-class value, a static builtin type, and deletion each have their own
    // CPython message — and the value check runs before the mutability check.
    assert_eq!(
        g(
            "class A: pass\n\
             out = []\n\
             for f in (lambda o: setattr(o, '__class__', 5),\n\
             \x20         lambda o: setattr(o, '__class__', int),\n\
             \x20         lambda o: delattr(o, '__class__')):\n\
             \x20   try:\n\
             \x20       f(A())\n\
             \x20   except TypeError as e:\n\
             \x20       out.append(str(e))\n\
             x = out",
            "x"
        ),
        "[\"__class__ must be set to a class, not 'int' object\", \
         '__class__ assignment only supported for mutable types or ModuleType subclasses', \
         \"can't delete __class__ attribute\"]"
    );
}

// A value that is not a context manager was entered anyway: the `with` desugar
// called `ctx.__enter__()` directly, so an object carrying only `__enter__` ran
// it AND the whole body before failing on the way out with an `AttributeError`.
// CPython looks up `__exit__` first and refuses to enter, with a `TypeError`.
#[test]
fn with_checks_the_context_manager_protocol_before_entering() {
    assert_eq!(
        g(
            "log = []\n\
             class E:\n\
             \x20   def __enter__(self):\n\
             \x20       log.append('entered')\n\
             \x20       return 1\n\
             try:\n\
             \x20   with E():\n\
             \x20       log.append('body')\n\
             except TypeError as e:\n\
             \x20   log.append(str(e))\n\
             x = log",
            "x"
        ),
        "[\"'E' object does not support the context manager protocol \
         (missed __exit__ method)\"]"
    );
    // With `__exit__` present and `__enter__` missing, the other half is named.
    assert_eq!(
        g(
            "class X:\n\
             \x20   def __exit__(self, *a): return False\n\
             try:\n\
             \x20   with X(): pass\n\
             except TypeError as e:\n\
             \x20   x = str(e)",
            "x"
        ),
        "\"'X' object does not support the context manager protocol \
         (missed __enter__ method)\""
    );
    // A plain value reports against `__exit__`, the half CPython checks first.
    assert_eq!(
        g(
            "try:\n\
             \x20   with 1: pass\n\
             except TypeError as e:\n\
             \x20   x = str(e)",
            "x"
        ),
        "\"'int' object does not support the context manager protocol \
         (missed __exit__ method)\""
    );
    // The check belongs to the `with` statement: calling the dunder by hand
    // still raises the ordinary AttributeError CPython raises for it.
    assert_eq!(
        g(
            "try:\n\
             \x20   (1).__enter__()\n\
             except AttributeError as e:\n\
             \x20   x = str(e).split('.')[0]",
            "x"
        ),
        "\"'int' object has no attribute '__enter__'\""
    );
    // A working manager is untouched, and its `__exit__` still runs LIFO.
    assert_eq!(
        g(
            "log = []\n\
             class C:\n\
             \x20   def __init__(self, n): self.n = n\n\
             \x20   def __enter__(self): return self.n\n\
             \x20   def __exit__(self, *a):\n\
             \x20       log.append(self.n)\n\
             \x20       return False\n\
             with C(1) as a, C(2) as b:\n\
             \x20   log.append((a, b))\n\
             x = log",
            "x"
        ),
        "[(1, 2), 2, 1]"
    );
}

// The protocol check reaches every receiver, not just user instances and the
// core containers: builtins, functions, class objects, modules, iterators and
// the natively shadowed stdlib types all raise CPython's `TypeError` (named by
// the `%T` fully qualified type name), a class object is asked about its
// METACLASS, an `__exit__` stored on the instance does not count, and an object
// with only the async protocol gets CPython 3.14's `async with` hint. Expected
// list produced by python3.14 for the same program.
#[test]
fn with_protocol_check_covers_native_and_shadowed_receivers() {
    let missed = |t: &str| {
        format!("\"'{t}' object does not support the context manager protocol (missed __exit__ method)\"")
    };
    let expected = format!(
        "[{}, {}, {}, {}, {}, {}, \"'A' object does not support the context manager protocol \
         (missed __exit__ method) but it supports the asynchronous context manager protocol. \
         Did you mean to use 'async with'?\", {}, {}, ('K', 's', b'm')]",
        missed("builtin_function_or_method"),
        missed("function"),
        missed("type"),
        missed("module"),
        missed("slice"),
        missed("collections.OrderedDict"),
        missed("Q"),
        missed("list_iterator"),
    );
    assert_eq!(
        g(
            "import io, sys, collections\n\
             class A:\n\
             \x20   async def __aenter__(self): pass\n\
             \x20   async def __aexit__(self, *a): pass\n\
             class M(type):\n\
             \x20   def __enter__(cls): return cls.__name__\n\
             \x20   def __exit__(cls, *a): return False\n\
             class K(metaclass=M): pass\n\
             class P:\n\
             \x20   def __enter__(self): return self\n\
             \x20   def __exit__(self, *a): return False\n\
             class Q: pass\n\
             q = Q()\n\
             q.__enter__ = lambda: 1\n\
             q.__exit__ = lambda *a: False\n\
             out = []\n\
             for v in (len, lambda: 0, P, sys, slice(1), collections.OrderedDict(), A(), q, iter([])):\n\
             \x20   try:\n\
             \x20       with v: pass\n\
             \x20       out.append('ok')\n\
             \x20   except TypeError as e:\n\
             \x20       out.append(str(e))\n\
             with K as name, io.StringIO('s') as s, memoryview(b'm') as m:\n\
             \x20   out.append((name, s.read(), m.tobytes()))\n\
             x = out",
            "x"
        ),
        expected
    );
}

// `frozenset` is immutable, so it must not advertise the mutating half of the
// `set` method table. Sharing one table made `hasattr(frozenset(), "add")`
// answer `True` while the call raised `AttributeError`, so duck-typed code
// (`if hasattr(s, "add"): s.add(x)`) chose the mutable branch and then died.
// Expected values are CPython 3.14's.
#[test]
fn frozenset_advertises_only_its_immutable_methods() {
    // Every mutator `set` has and `frozenset` does not.
    for m in [
        "add",
        "remove",
        "discard",
        "pop",
        "clear",
        "update",
        "intersection_update",
        "difference_update",
        "symmetric_difference_update",
    ] {
        assert_eq!(
            g(&format!("x = hasattr(frozenset(), {m:?})"), "x"),
            "False",
            "frozenset must not advertise the set mutator {m:?}"
        );
        assert_eq!(
            g(&format!("x = {m:?} in dir(frozenset())"), "x"),
            "False",
            "dir(frozenset()) must not list the set mutator {m:?}"
        );
        // `set` keeps every one of them.
        assert_eq!(
            g(&format!("x = hasattr(set(), {m:?})"), "x"),
            "True",
            "set must still advertise {m:?}"
        );
    }
    // The query half survives on both.
    assert_eq!(
        g(
            "x = sorted(n for n in dir(frozenset()) if not n.startswith('_'))",
            "x"
        ),
        "['copy', 'difference', 'intersection', 'isdisjoint', \
         'issubset', 'issuperset', 'symmetric_difference', 'union']"
    );
    // What it advertises, it can actually do — the property the whole table
    // exists to promise.
    assert_eq!(
        g("x = frozenset([1, 2]).union([3])", "x"),
        "frozenset({1, 2, 3})"
    );
}

// A name-dispatched method called with too few arguments must raise TypeError,
// never abort the process. These six indexed `args[0]`/`args[1]` unchecked; the
// resulting Rust panic exits 1 — the same status a normal uncaught Python
// exception uses — so it was invisible to exit-status checks and uncatchable by
// `except BaseException`. Messages are CPython 3.14's verbatim.
#[test]
fn missing_required_argument_raises_typeerror_instead_of_aborting() {
    let cases = [
        (
            "''.join()",
            "str.join() takes exactly one argument (0 given)",
        ),
        (
            "''.zfill()",
            "str.zfill() takes exactly one argument (0 given)",
        ),
        (
            "str.maketrans()",
            "maketrans expected at least 1 argument, got 0",
        ),
        ("''.center()", "center expected at least 1 argument, got 0"),
        ("''.ljust()", "ljust expected at least 1 argument, got 0"),
        ("''.rjust()", "rjust expected at least 1 argument, got 0"),
        ("filter(1)", "filter expected 2 arguments, got 1"),
    ];
    for (expr, want) in cases {
        // The exception must be catchable at all — a panic never reaches here.
        assert_eq!(
            g(
                &format!(
                    "try:\n\x20   {expr}\n\x20   x = 'no error'\nexcept TypeError as e:\n\x20   x = str(e)"
                ),
                "x"
            ),
            // `repr` of a str with no apostrophe in it — as every message here is.
            format!("'{want}'"),
            "{expr} must raise TypeError with CPython's message"
        );
    }
    // The same call one argument later still works, so the arity check did not
    // swallow the happy path.
    assert_eq!(g("x = '-'.join('ab')", "x"), "'a-b'");
    assert_eq!(g("x = '7'.zfill(3)", "x"), "'007'");
    assert_eq!(g("x = 'ab'.center(6, '.')", "x"), "'..ab..'");
    assert_eq!(g("x = list(filter(None, [0, 1, 2]))", "x"), "[1, 2]");
}

// Private-name mangling (CPython `_Py_Mangle`): every `__name` written inside a
// class body compiles as `_Class__name`. Without it a subclass's `__x` aliases
// its base's and the privacy guarantee is gone. Expected values are CPython
// 3.14's for the same program.
#[test]
fn private_names_mangle_against_the_enclosing_class() {
    // The attribute a method stores lands under the mangled key.
    assert_eq!(
        g(
            "class C:\n\x20   def __init__(self): self.__x = 1\nx = C().__dict__",
            "x"
        ),
        "{'_C__x': 1}"
    );
    // A class variable mangles, and the body still reads it back.
    assert_eq!(
        g(
            "class D:\n\x20   __y = 2\n\x20   def get(self): return D.__y\n\
             x = (sorted(n for n in D.__dict__ if 'y' in n), D().get())",
            "x"
        ),
        "(['_D__y'], 2)"
    );
    // The AttributeError names the mangled attribute, as CPython's does.
    assert_eq!(
        g(
            "class F:\n\x20   def m(self): return self.__missing\n\
             try:\n\x20   F().m()\nexcept AttributeError as e:\n\x20   x = str(e)",
            "x"
        ),
        "\"'F' object has no attribute '_F__missing'\""
    );
    // Leading underscores are stripped from the class name...
    assert_eq!(
        g(
            "class _K:\n\x20   def __init__(self): self.__v = 1\nx = sorted(_K().__dict__)",
            "x"
        ),
        "['_K__v']"
    );
    // ...including when the class name is itself dunder-ish.
    assert_eq!(
        g(
            "class __L:\n\x20   def __init__(self): self.__v = 1\nx = sorted(__L().__dict__)",
            "x"
        ),
        "['_L__v']"
    );
    // The INNERMOST enclosing class wins.
    assert_eq!(
        g(
            "class M:\n\x20   class N:\n\x20       def __init__(self): self.__w = 1\n\
             x = sorted(M.N().__dict__)",
            "x"
        ),
        "['_N__w']"
    );
    // `global __g` inside a method declares the MANGLED global: the module
    // never gains a plain `__g`, so code outside the class cannot reach it by
    // the name the class wrote.
    assert_eq!(
        g(
            "class P:\n\x20   def m(self):\n\x20       global __g\n\x20       __g = 42\n\
             \x20       return __g\n\
             r = P().m()\nx = (r, '_P__g' in globals(), _P__g, '__g' in globals())",
            "x"
        ),
        "(42, True, 42, False)"
    );
}

// The exemptions matter as much as the rule: mangling everything that starts
// with two underscores would break every dunder in the language.
#[test]
fn mangling_skips_dunders_single_underscores_and_call_keywords() {
    // `__x__` has two trailing underscores -> untouched. `__y_` has one -> mangled.
    // `_z` has one leading -> untouched.
    assert_eq!(
        g(
            "class J:\n\x20   def __init__(self):\n\x20       self.__x__ = 1\n\
             \x20       self.__y_ = 2\n\x20       self._z = 3\nx = sorted(J().__dict__)",
            "x"
        ),
        "['_J__y_', '__x__', '_z']"
    );
    // A CALL keyword is not an identifier reference, so it does not mangle.
    assert_eq!(
        g(
            "class H:\n\x20   def m(self, **kw): return kw\nx = H().m(__k=1)",
            "x"
        ),
        "{'__k': 1}"
    );
    // `__init__` itself still binds under its own name — the whole object
    // protocol depends on dunders surviving the pass.
    assert_eq!(
        g(
            "class Q:\n\x20   def __init__(self): self.v = 1\n\x20   def __len__(self): return 7\n\
             x = (len(Q()), Q().v)",
            "x"
        ),
        "(7, 1)"
    );
    // Nothing outside a class body mangles.
    assert_eq!(g("__m = 5\nx = __m", "x"), "5");
}

// A slot name is an identifier in the class body, so it mangles for the
// descriptor while `__slots__` keeps the name as written. Getting only one half
// right makes a private slot unusable.
#[test]
fn slot_names_mangle_for_the_descriptor_but_not_in_the_tuple() {
    assert_eq!(
        g(
            "class G:\n\x20   __slots__ = ('__s',)\n\x20   def __init__(self): self.__s = 9\n\
             x = (G().__slots__, G()._G__s)",
            "x"
        ),
        "(('__s',), 9)"
    );
    // And the mangled name is what the conflict check compares, so a `_G__x`
    // class variable beside a `__x` slot is the collision CPython reports.
    assert_eq!(
        g(
            "try:\n\x20   class C:\n\x20       __slots__ = ('__x',)\n\x20       _C__x = 1\n\
             except ValueError as e:\n\x20   x = str(e)",
            "x"
        ),
        "\"'_C__x' in __slots__ conflicts with class variable\""
    );
}

/// Diagnostics whose wording was transcribed from memory or an older CPython.
///
/// Each row was classified by running the same probe under CPython 3.9.25,
/// 3.10.20, 3.11.15, 3.12.13, 3.13.15 and 3.14.6 and asking two questions: does
/// 3.14.6 produce this today, and did ANY of those six ever produce it. A row
/// marked `fabricated` failed the second question — the text was in the
/// implementation source but in no CPython. `stale` matched an older release.
///
/// Expected values are 3.14.6's, captured with `python3 -c`.
#[test]
fn diagnostics_match_the_reference_wording() {
    let cases: &[(&str, &str)] = &[
        // fabricated: "re-raise" is hyphenated in no CPython 3.9-3.14.
        ("raise", "RuntimeError: No active exception to reraise"),
        // fabricated: borrowed factorial's message for a function that reports
        // WHICH parameter was negative.
        (
            "import math\nmath.comb(-1, 2)",
            "ValueError: n must be a non-negative integer",
        ),
        (
            "import math\nmath.comb(2, -1)",
            "ValueError: k must be a non-negative integer",
        ),
        (
            "import math\nmath.perm(-1, 2)",
            "ValueError: n must be a non-negative integer",
        ),
        // …but factorial really does word it that way; do not unify them.
        (
            "import math\nmath.factorial(-1)",
            "ValueError: factorial() not defined for negative values",
        ),
        // fabricated: echoed the offending string, which CPython never does.
        (
            "float.fromhex('zzz')",
            "ValueError: invalid hexadecimal floating-point string",
        ),
        // fabricated: a TypeError for arguments of the right type.
        (
            "'ab'.maketrans('ab', 'c')",
            "ValueError: the first two maketrans arguments must have equal length",
        ),
        // …and bytes.maketrans genuinely words it differently. Verified, not a
        // copy-paste of the line above.
        (
            "bytes.maketrans(b'ab', b'c')",
            "ValueError: maketrans arguments must have same length",
        ),
        // fabricated: the generic operand-type message for a sequence repeat.
        (
            "'a' * 'b'",
            "TypeError: can't multiply sequence by non-int of type 'str'",
        ),
        (
            "[1] * [2]",
            "TypeError: can't multiply sequence by non-int of type 'list'",
        ),
        (
            "'a' * None",
            "TypeError: can't multiply sequence by non-int of type 'NoneType'",
        ),
        // …and a non-sequence still gets the generic one.
        (
            "1 * None",
            "TypeError: unsupported operand type(s) for *: 'int' and 'NoneType'",
        ),
        // 3.15 names an unsupported conversion by the position of its `%`.
        (
            "'%z' % 1",
            "ValueError: unsupported format %z at position 0",
        ),
        (
            "'ab%q' % 1",
            "ValueError: unsupported format %q at position 2",
        ),
        (
            "b'%z' % 1",
            "ValueError: unsupported format %z at position 0",
        ),
        // fabricated: named neither the item index nor the offending type.
        (
            "','.join([1])",
            "TypeError: sequence item 0: expected str instance, int found",
        ),
        (
            "','.join(['a', 2])",
            "TypeError: sequence item 1: expected str instance, int found",
        ),
        // stale (3.9/3.10): 3.11 added the offending type.
        (
            "'abc'['a']",
            "TypeError: string indices must be integers, not 'str'",
        ),
        // stale (3.9/3.10): 3.11 named the method, like list/tuple/deque.
        (
            "range(3).index(9)",
            "ValueError: range.index(x): x not in range",
        ),
        // stale (3.9-3.11): 3.12 added the surplus count…
        (
            "a, b = [1, 2, 3]",
            "ValueError: too many values to unpack (expected 2, got 3)",
        ),
        (
            "a, b = (1, 2, 3)",
            "ValueError: too many values to unpack (expected 2, got 3)",
        ),
        (
            "a, b = {1: 0, 2: 0, 3: 0}",
            "ValueError: too many values to unpack (expected 2, got 3)",
        ),
        // …but ONLY for an exact list/tuple/dict. A str, set, range, generator
        // or list SUBCLASS keeps the bare form, and adding the count everywhere
        // would be its own fabrication.
        (
            "a, b = 'xyz'",
            "ValueError: too many values to unpack (expected 2)",
        ),
        (
            "a, b = {1, 2, 3}",
            "ValueError: too many values to unpack (expected 2)",
        ),
        (
            "a, b = range(3)",
            "ValueError: too many values to unpack (expected 2)",
        ),
        (
            "a, b = iter([1, 2, 3])",
            "ValueError: too many values to unpack (expected 2)",
        ),
        (
            "class L(list): pass\na, b = L([1, 2, 3])",
            "ValueError: too many values to unpack (expected 2)",
        ),
        // fabricated: the star form never reported what it got.
        (
            "a, b, *c = []",
            "ValueError: not enough values to unpack (expected at least 2, got 0)",
        ),
        // the non-star short form always reports it, for every iterable.
        (
            "a, b = 'x'",
            "ValueError: not enough values to unpack (expected 2, got 1)",
        ),
        // fabricated: reported `'type' object`, never naming WHICH type.
        (
            "str.nonesuch",
            "AttributeError: type object 'str' has no attribute 'nonesuch'",
        ),
        (
            "int.nonesuch",
            "AttributeError: type object 'int' has no attribute 'nonesuch'",
        ),
        // …an instance still reports its own type, not `type object`.
        (
            "(1).nonesuch",
            "AttributeError: 'int' object has no attribute 'nonesuch'",
        ),
    ];
    for (src, want) in cases {
        assert_eq!(&eval_str(src).expect_err("must raise"), want, "for {src:?}");
    }
}

/// `KeyError.__str__` reprs its single argument, so a message built by hand with
/// the quotes ALREADY in it gets re-quoted: `str(e)` came out as
/// `"'pop from an empty set'"` and `e.args` held the quoted text. Three sites
/// built the string that way and a fourth omitted the quotes entirely, so its
/// uncaught line was missing them. All four now go through `key_error`, which
/// stores the bare key.
///
/// The traceback line and `str(e)` disagree for a `KeyError` — that is the point
/// of the repr — so both are pinned, against CPython 3.14.6.
#[test]
fn key_error_carries_the_bare_key_as_its_argument() {
    let cases: &[(&str, &str, &str)] = &[
        (
            "set().pop()",
            "('pop from an empty set',)",
            "'pop from an empty set'",
        ),
        (
            "{}.popitem()",
            "('popitem(): dictionary is empty',)",
            "'popitem(): dictionary is empty'",
        ),
        ("'{a}'.format()", "('a',)", "'a'"),
        ("{}['k']", "('k',)", "'k'"),
        // A non-string key is stored, and repr'd, as itself.
        ("{1: 2}[3]", "(3,)", "3"),
    ];
    // `g` returns the value's PYTHON repr, which prefers single quotes and
    // switches to double only when the text itself contains an apostrophe —
    // exactly the case for the `KeyError` args, whose repr is already quoted.
    fn py_quoted(s: &str) -> String {
        if s.contains('\'') && !s.contains('"') {
            format!("\"{s}\"")
        } else {
            format!("'{s}'")
        }
    }
    for (src, want_args, want_str) in cases {
        let prog = format!(
            "try:\n    {src}\nexcept KeyError as e:\n    args = repr(e.args)\n    text = str(e)\n"
        );
        assert_eq!(g(&prog, "args"), py_quoted(want_args), "args for {src}");
        assert_eq!(g(&prog, "text"), py_quoted(want_str), "str for {src}");
    }
}

/// Rust primitives that carry the reference's NAME but not its behaviour.
///
/// Each row is a place where a Rust `f64`/`str`/parse method was wired to a
/// Python builtin of the same name. The Rust method type-checks, returns a
/// plausible value, and is wrong — nothing in the build can see it, and the
/// probe that catches it has to compare against the reference.
///
/// Expected values are CPython 3.14.6's, captured with `python3 -c`.
#[test]
fn rust_lookalikes_do_not_stand_in_for_the_reference_semantics() {
    // `f64::sqrt`/`ln`/`asin`/… answer NaN or an infinity where CPython raises.
    // Every one of these used to return a value.
    let raises: &[(&str, &str)] = &[
        (
            "import math\nmath.sqrt(-1)",
            "ValueError: expected a nonnegative input, got -1.0",
        ),
        (
            "import math\nmath.sqrt(float('-inf'))",
            "ValueError: expected a nonnegative input, got -inf",
        ),
        (
            "import math\nmath.log(0)",
            "ValueError: expected a positive input",
        ),
        (
            "import math\nmath.log(-1)",
            "ValueError: expected a positive input",
        ),
        (
            "import math\nmath.log10(0)",
            "ValueError: expected a positive input",
        ),
        (
            "import math\nmath.log2(0)",
            "ValueError: expected a positive input",
        ),
        // The BASE has the same domain as the value…
        (
            "import math\nmath.log(8, 0)",
            "ValueError: expected a positive input",
        ),
        // …and base 1 divides by ln(1), which CPython reports as the division.
        (
            "import math\nmath.log(8, 1)",
            "ZeroDivisionError: division by zero",
        ),
        (
            "import math\nmath.log1p(-1)",
            "ValueError: expected argument value > -1, got -1.0",
        ),
        (
            "import math\nmath.asin(2)",
            "ValueError: expected a number in range from -1 up to 1, got 2.0",
        ),
        (
            "import math\nmath.acos(2)",
            "ValueError: expected a number in range from -1 up to 1, got 2.0",
        ),
        (
            "import math\nmath.acosh(0)",
            "ValueError: expected argument value not less than 1, got 0.0",
        ),
        (
            "import math\nmath.atanh(1)",
            "ValueError: expected a number between -1 and 1, got 1.0",
        ),
        (
            "import math\nmath.gamma(0)",
            "ValueError: expected a noninteger or positive integer, got 0.0",
        ),
        (
            "import math\nmath.lgamma(-1)",
            "ValueError: expected a noninteger or positive integer, got -1.0",
        ),
        // `math.pow` keeps the flat wording — only the one-argument functions
        // were reworded in 3.14, and copying the new text here would be a
        // fabrication of its own.
        (
            "import math\nmath.pow(0.0, -1)",
            "ValueError: math domain error",
        ),
        (
            "import math\nmath.pow(-1.0, 0.5)",
            "ValueError: math domain error",
        ),
        // A finite argument that overflows to infinity is a RANGE error.
        (
            "import math\nmath.exp(10000)",
            "OverflowError: math range error",
        ),
        (
            "import math\nmath.exp2(10000)",
            "OverflowError: math range error",
        ),
        (
            "import math\nmath.cosh(10000)",
            "OverflowError: math range error",
        ),
        (
            "import math\nmath.gamma(1e300)",
            "OverflowError: math range error",
        ),
        // `BigInt::parse_bytes` PANICS outside radix 2..=36 — this aborted the
        // whole interpreter rather than raising.
        (
            "int('12', 40)",
            "ValueError: int() base must be >= 2 and <= 36, or 0",
        ),
        (
            "int('12', 1)",
            "ValueError: int() base must be >= 2 and <= 36, or 0",
        ),
        // `str::replace('_', "")` deleted underscores CPython rejects.
        (
            "int('_1')",
            "ValueError: invalid literal for int() with base 10: '_1'",
        ),
        (
            "int('1_')",
            "ValueError: invalid literal for int() with base 10: '1_'",
        ),
        (
            "int('1__2')",
            "ValueError: invalid literal for int() with base 10: '1__2'",
        ),
        // Base 0 means "read the prefix"; a leading zero without one is the
        // Python-2 octal spelling and is rejected. The message names the base as
        // PASSED, not the auto-detected one.
        (
            "int('010', 0)",
            "ValueError: invalid literal for int() with base 0: '010'",
        ),
        (
            "int(b'x')",
            "ValueError: invalid literal for int() with base 10: b'x'",
        ),
        // …and a non-DECIMAL numeric (Nl `Ⅰ`, No `²`) is still not a digit, so
        // widening to "any numeric character" would be its own wrong answer.
        (
            "int('\u{2160}', 16)",
            "ValueError: invalid literal for int() with base 16: '\u{2160}'",
        ),
        (
            "int('\u{00b2}')",
            "ValueError: invalid literal for int() with base 10: '\u{00b2}'",
        ),
    ];
    for (src, want) in raises {
        assert_eq!(&eval_str(src).expect_err("must raise"), want, "for {src:?}");
    }

    // Values, not errors. A NaN ARGUMENT propagates through the domain guards
    // rather than tripping them, so adding the guards must not have made these
    // raise.
    let values: &[(&str, &str)] = &[
        ("import math\nx = math.sqrt(float('nan'))", "nan"),
        ("import math\nx = math.asin(float('nan'))", "nan"),
        ("import math\nx = math.log(float('inf'))", "inf"),
        ("import math\nx = math.gamma(float('inf'))", "inf"),
        ("import math\nx = math.exp(float('inf'))", "inf"),
        ("import math\nx = math.exp(-10000)", "0.0"),
        ("import math\nx = math.sqrt(4)", "2.0"),
        ("import math\nx = math.log(8, 2)", "3.0"),
        // IEEE-754 hypot: an infinite coordinate wins over a NaN one. Squaring
        // and summing propagated the NaN instead.
        (
            "import math\nx = math.hypot(float('inf'), float('nan'))",
            "inf",
        ),
        ("import math\nx = math.hypot(3, 4)", "5.0"),
        // `char::is_whitespace` omits U+001C..U+001F, which CPython counts as
        // whitespace for str (but NOT for bytes, which is ASCII-only).
        ("x = '\\x1c\\x1d'.lstrip()", "''"),
        (
            "x = '\\x0b\\x0c\\x1c\\x1d\\x1e\\x85\\xa0 y '.strip()",
            "'y'",
        ),
        ("x = 'a\\x1cb'.split()", "['a', 'b']"),
        ("x = 'a\\x1cb'.rsplit()", "['a', 'b']"),
        ("x = '  a\\x1cb  '.split(None, 1)", "['a', 'b  ']"),
        ("x = b'a\\x1cb'.split()", "[b'a\\x1cb']"),
        // Any Unicode DECIMAL character is a digit to `int()`; `to_digit` sees
        // only ASCII, so these were rejected outright.
        ("x = int('\\u0661\\u0662')", "12"),
        ("x = int('\\u0661\\u0662', 16)", "18"),
        ("x = int('\\u0661\\u0660', 2)", "2"),
        ("x = int(b'12')", "12"),
        ("x = int(bytearray(b'ff'), 16)", "255"),
        ("x = int(memoryview(b'12'))", "12"),
        ("x = int('0x_10', 16)", "16"),
        ("x = int('00', 0)", "0"),
    ];
    for (src, want) in values {
        assert_eq!(&g(src, "x"), want, "for {src:?}");
    }
}

/// Codec diagnostics name the offending character or byte, WHERE it is, and why
/// the codec rejected it. pythonrs emitted only the first fragment —
/// `'ascii' codec can't encode character '\xe9'` and, worse, a bare
/// `'ascii' codec can't decode byte` with no byte at all — neither of which any
/// CPython produces. A run of un-encodable characters is one report naming a
/// span, not one report per character.
///
/// Expected values are CPython 3.14.6's, captured with `python3 -c`.
#[test]
fn codec_errors_name_the_position_and_the_reason() {
    let raises: &[(&str, &str)] = &[
        (
            "'\\u00e9'.encode('ascii')",
            "UnicodeEncodeError: 'ascii' codec can't encode character '\\xe9' in position 0: \
             ordinal not in range(128)",
        ),
        // A RUN is merged into one report naming the span, and switches to the
        // plural "characters".
        (
            "'\\u00e9\\u00e9a'.encode('ascii')",
            "UnicodeEncodeError: 'ascii' codec can't encode characters in position 0-1: \
             ordinal not in range(128)",
        ),
        (
            "'a\\u20ac'.encode('latin-1')",
            "UnicodeEncodeError: 'latin-1' codec can't encode character '\\u20ac' in position 1: \
             ordinal not in range(256)",
        ),
        // Above U+FFFF the escape widens to \\U........
        (
            "'\\U0001F600'.encode('ascii')",
            "UnicodeEncodeError: 'ascii' codec can't encode character '\\U0001f600' in position 0: \
             ordinal not in range(128)",
        ),
        (
            "b'a\\xffb'.decode('ascii')",
            "UnicodeDecodeError: 'ascii' codec can't decode byte 0xff in position 1: \
             ordinal not in range(128)",
        ),
        // utf-8 distinguishes a bad lead byte, a bad continuation, and a
        // truncated sequence — three different reasons.
        (
            "b'\\xff\\xfe'.decode('utf-8')",
            "UnicodeDecodeError: 'utf-8' codec can't decode byte 0xff in position 0: \
             invalid start byte",
        ),
        (
            "b'\\xc3\\x28'.decode('utf-8')",
            "UnicodeDecodeError: 'utf-8' codec can't decode byte 0xc3 in position 0: \
             invalid continuation byte",
        ),
        (
            "b'\\xc3'.decode('utf-8')",
            "UnicodeDecodeError: 'utf-8' codec can't decode byte 0xc3 in position 0: \
             unexpected end of data",
        ),
        (
            "b'\\xe2\\x82'.decode('utf-8')",
            "UnicodeDecodeError: 'utf-8' codec can't decode bytes in position 0-1: \
             unexpected end of data",
        ),
        // An unknown codec fell through to utf-8 and silently succeeded on the
        // DECODE side; encode already raised.
        ("b'abc'.decode('nope')", "LookupError: unknown encoding: nope"),
        ("'abc'.encode('nope')", "LookupError: unknown encoding: nope"),
    ];
    for (src, want) in raises {
        assert_eq!(&eval_str(src).expect_err("must raise"), want, "for {src:?}");
    }

    // The non-strict handlers still work, and each applies PER CHARACTER even
    // though the error is reported per run.
    let values: &[(&str, &str)] = &[
        ("x = '\\u00e9'.encode('ascii', 'ignore')", "b''"),
        ("x = '\\u00e9\\u00e9a'.encode('ascii', 'replace')", "b'??a'"),
        (
            "x = '\\u00e9'.encode('ascii', 'backslashreplace')",
            "b'\\\\xe9'",
        ),
        (
            "x = '\\u00e9'.encode('ascii', 'xmlcharrefreplace')",
            "b'&#233;'",
        ),
        (
            "x = '\\u00e9'.encode('ascii', 'namereplace')",
            "b'\\\\N{LATIN SMALL LETTER E WITH ACUTE}'",
        ),
        ("x = b'\\xff'.decode('ascii', 'replace')", "'�'"),
        ("x = b'\\xff'.decode('ascii', 'ignore')", "''"),
        // A recognized codec still decodes; the LookupError above must not have
        // swallowed the aliases.
        ("x = b'\\xc3\\xa9'.decode()", "'é'"),
        ("x = b'abc'.decode('UTF8')", "'abc'"),
        ("x = b'abc'.decode('cp65001')", "'abc'"),
    ];
    for (src, want) in values {
        assert_eq!(&g(src, "x"), want, "for {src:?}");
    }
}

/// Protocol failures report the PROTOCOL, not the missing dunder.
///
/// `C()[1]` on a class with no `__getitem__` raised
/// `AttributeError: 'C' object has no attribute '__getitem__'` — the
/// implementation's lookup leaking out as the user's error. CPython names what
/// the object cannot do. Same for item assignment, item deletion, and `in`,
/// where the message was the ITERATION error CPython raises for `for _ in c`.
///
/// Expected values are CPython 3.14.6's, captured with `python3 -c`.
#[test]
fn protocol_failures_report_the_protocol() {
    let raises: &[(&str, &str)] = &[
        (
            "class C: pass\nC()[1]",
            "TypeError: 'C' object is not subscriptable",
        ),
        (
            "class C: pass\nC()[1] = 2",
            "TypeError: 'C' object does not support item assignment",
        ),
        (
            "class C: pass\ndel C()[1]",
            "TypeError: 'C' object doesn't support item deletion",
        ),
        (
            "class C: pass\n1 in C()",
            "TypeError: argument of type 'C' is not a container or iterable",
        ),
        (
            "1 in 1",
            "TypeError: argument of type 'int' is not a container or iterable",
        ),
        (
            "1 in None",
            "TypeError: argument of type 'NoneType' is not a container or iterable",
        ),
        // …but `for` over the same object still reports ITERATION, which is a
        // different message in CPython and must not have been unified.
        (
            "class C: pass\nfor _ in C(): pass",
            "TypeError: 'C' object is not iterable",
        ),
        // NaN has no integer counterpart at all, so it is a ValueError; only an
        // infinity is an OverflowError. Both raised OverflowError, so
        // `except ValueError` around `int(x)` missed the NaN case.
        (
            "int(float('nan'))",
            "ValueError: cannot convert float NaN to integer",
        ),
        (
            "int(float('inf'))",
            "OverflowError: cannot convert float infinity to integer",
        ),
        ("super()", "RuntimeError: super(): no arguments"),
        // An out-of-range %c argument is an OverflowError with its own wording;
        // the TypeError is for a wrong TYPE.
        ("b'%c' % 300", "OverflowError: format argument: %c argument not in range(256)"),
        (
            "b'%c' % 'a'",
            "TypeError: format argument: %c requires an integer in range(256) or a single byte, not str",
        ),
        // str.format brace handling: a stray `{` was consumed to end-of-string
        // and reported as a missing argument; a stray `}` was emitted as a
        // literal.
        (
            "'{'.format()",
            "ValueError: Single '{' encountered in format string",
        ),
        (
            "'}'.format()",
            "ValueError: Single '}' encountered in format string",
        ),
        (
            "'a}b'.format()",
            "ValueError: Single '}' encountered in format string",
        ),
        (
            "'{0}'.format()",
            "IndexError: Replacement index 0 out of range for positional args tuple",
        ),
        ("'abc'.index('', 10)", "ValueError: substring not found"),
    ];
    for (src, want) in raises {
        assert_eq!(&eval_str(src).expect_err("must raise"), want, "for {src:?}");
    }

    let values: &[(&str, &str)] = &[
        // A subclass of a builtin container inherits the item protocol from its
        // payload, so the guard above must not have made it unsubscriptable.
        ("class L(list): pass\nx = L([1, 2])[0]", "1"),
        ("class D(dict): pass\nx = D({'a': 1})['a']", "1"),
        (
            "class L(list): pass\nl = L([1, 2])\nl[0] = 9\nx = list(l)",
            "[9, 2]",
        ),
        (
            "class L(list): pass\nl = L([1, 2])\ndel l[0]\nx = list(l)",
            "[2]",
        ),
        (
            "class C:\n    def __getitem__(s, k): return k * 2\nx = C()[3]",
            "6",
        ),
        (
            "class C:\n    def __contains__(s, x): return True\nx = 1 in C()",
            "True",
        ),
        (
            "import collections\nx = collections.defaultdict(int)['z']",
            "0",
        ),
        // A search start past the end of the string finds nothing — not even the
        // empty needle, which used to "match" at the clamped start.
        ("x = 'abc'.find('', 10)", "-1"),
        ("x = 'abc'.rfind('', 10)", "-1"),
        ("x = 'abc'.count('', 10)", "0"),
        ("x = b'abc'.find(b'', 10)", "-1"),
        ("x = 'abc'.startswith('', 10)", "False"),
        ("x = 'abc'.endswith('', 10)", "False"),
        // …and an in-range start still behaves.
        ("x = 'abc'.find('', 3)", "3"),
        ("x = 'abc'.count('', 3)", "1"),
        ("x = 'abc'.find('a', -100)", "0"),
        ("x = 'abc'.startswith('', 3)", "True"),
        ("x = 'abc'.startswith('b', 1)", "True"),
        ("x = '{{}}'.format()", "'{}'"),
        ("x = '{:>{}}'.format('a', 5)", "'    a'"),
    ];
    for (src, want) in values {
        assert_eq!(&g(src, "x"), want, "for {src:?}");
    }
}

/// `except BaseException` must catch what `except Exception` catches.
///
/// A CPython exception crossing the stdlib bridge (`json.JSONDecodeError`,
/// `struct.error`, `binascii.Error`, `decimal.InvalidOperation`) is neither a
/// pythonrs builtin nor a pythonrs class. The `BaseException` arm answered from
/// those two tests alone and said no, while `except Exception` and
/// `except ValueError` consulted the recorded `__mro__` and said yes — so a
/// bare `except BaseException:` around `json.loads` let the exception escape and
/// the program died with a traceback.
///
/// Each case asserts the exception is caught by all three, which is what
/// CPython 3.14.6 does.
#[test]
fn base_exception_catches_a_bridged_stdlib_exception() {
    let cases: &[(&str, &str)] = &[
        ("import json\njson.loads('{')", "JSONDecodeError"),
        ("import struct\nstruct.unpack('i', b'ab')", "error"),
        ("import binascii\nbinascii.unhexlify('zz')", "Error"),
        ("import decimal\ndecimal.Decimal('x')", "InvalidOperation"),
    ];
    for (body, want) in cases {
        for arm in ["BaseException", "Exception"] {
            let head = body.split('\n').next().expect("import line");
            let call = body.split('\n').nth(1).expect("call line");
            let prog =
                format!("{head}\ntry:\n    {call}\n    x = 'NOT RAISED'\nexcept {arm} as e:\n    x = type(e).__name__\n");
            assert_eq!(
                g(&prog, "x"),
                format!("{want:?}").replace('"', "'"),
                "`except {arm}` must catch {want} from {call}"
            );
        }
    }
}

/// String methods that silently accepted a non-`str` argument.
///
/// The shared accessor substituted `""` for anything it could not read as a
/// string, so `'abc'.find(1)` searched for the EMPTY string and answered 0 and
/// `'abc'.strip(1)` stripped whitespace and returned successfully — a wrong
/// VALUE, not a wrong message. Expected values are CPython 3.14.6's.
#[test]
fn string_methods_reject_a_non_str_argument() {
    let raises: &[(&str, &str)] = &[
        ("'abc'.strip(1)", "TypeError: strip arg must be None or str"),
        (
            "'abc'.lstrip(1)",
            "TypeError: lstrip arg must be None or str",
        ),
        (
            "'abc'.rstrip(1)",
            "TypeError: rstrip arg must be None or str",
        ),
        (
            "'abc'.removeprefix(1)",
            "TypeError: removeprefix() argument must be str, not int",
        ),
        (
            "'abc'.removesuffix(1)",
            "TypeError: removesuffix() argument must be str, not int",
        ),
        (
            "'abc'.find(1)",
            "TypeError: find() argument 1 must be str, not int",
        ),
        (
            "'abc'.rfind(1)",
            "TypeError: rfind() argument 1 must be str, not int",
        ),
        (
            "'abc'.index(1)",
            "TypeError: index() argument 1 must be str, not int",
        ),
        (
            "'abc'.count(1)",
            "TypeError: count() argument 1 must be str, not int",
        ),
        (
            "'abc'.replace(1, 'x')",
            "TypeError: replace() argument 1 must be str, not int",
        ),
        (
            "'abc'.startswith(1)",
            "TypeError: startswith first arg must be str or a tuple of str, not int",
        ),
        (
            "'abc'.endswith(1)",
            "TypeError: endswith first arg must be str or a tuple of str, not int",
        ),
        (
            "'abc'.startswith((1,))",
            "TypeError: tuple for startswith must only contain str, not int",
        ),
    ];
    for (src, want) in raises {
        assert_eq!(&eval_str(src).expect_err("must raise"), want, "for {src:?}");
    }
    // The legitimate forms still work, including `None` for the strip family
    // and a tuple for startswith.
    let values: &[(&str, &str)] = &[
        ("x = ' a '.strip()", "'a'"),
        ("x = ' a '.strip(None)", "'a'"),
        ("x = 'aab'.strip('a')", "'b'"),
        ("x = 'abc'.find('b')", "1"),
        ("x = 'abc'.startswith(('x', 'a'))", "True"),
        ("x = 'abc'.removeprefix('a')", "'bc'"),
        ("x = 'abc'.replace('a', 'x')", "'xbc'"),
        // The C-accelerated collections containers are module-qualified in an
        // AttributeError even though `__name__` is not; the pure-Python
        // `Counter` is not, so this is not a blanket prefix.
        (
            "import collections\nx = type(collections.deque()).__name__",
            "'deque'",
        ),
    ];
    for (src, want) in values {
        assert_eq!(&g(src, "x"), want, "for {src:?}");
    }
    assert_eq!(
        eval_str("import collections\ncollections.deque().foo").expect_err("must raise"),
        "AttributeError: 'collections.deque' object has no attribute 'foo'"
    );
    assert_eq!(
        eval_str("import collections\ncollections.Counter().foo").expect_err("must raise"),
        "AttributeError: 'Counter' object has no attribute 'foo'"
    );
}

/// An integer that does not fit `Py_ssize_t`, used where CPython wants an index,
/// a count or a length.
///
/// `PyHost::as_int` answers `None` for a bignum exactly as it does for a string,
/// so every one of these sites reported "not an integer" — or, worse, took the
/// `None` as "argument omitted" and silently produced a different answer.
/// CPython separates the two: `__index__` succeeds and the `Py_ssize_t`
/// conversion is what fails, with a different exception CLASS per site.
///
/// Every expectation is CPython 3.14.6's, captured with
/// `LC_ALL=C TZ=UTC PYTHONHASHSEED=0 python3 -c`.
#[test]
fn a_bignum_index_is_an_overflow_not_a_type_error() {
    // Subscripts (`PySequence_GetItem` → `PyNumber_AsSsize_t(k, PyExc_IndexError)`).
    for src in [
        "[1][10**30]",
        "[1][-10**30]",
        "(1,)[10**30]",
        "\"a\"[10**20]",
        "b\"a\"[10**20]",
        "bytearray(b\"a\")[10**20]",
        "memoryview(b\"ab\")[10**30]",
        "l = [1]\nl[10**30] = 2",
        "l = [1]\ndel l[10**30]",
    ] {
        assert_eq!(
            eval_str(src).expect_err("must raise"),
            "IndexError: cannot fit 'int' into an index-sized integer",
            "for {src:?}"
        );
    }
    // `range` computes in arbitrary precision, so its bignum subscript is an
    // ordinary out-of-range rather than the conversion overflow.
    assert_eq!(
        eval_str("range(10)[10**30]").expect_err("must raise"),
        "IndexError: range object index out of range"
    );

    // Repetition and length (`PyNumber_AsSsize_t(n, PyExc_OverflowError)`).
    for src in [
        "[1] * (10**20)",
        "\"a\" * (10**20)",
        "b\"a\" * (10**20)",
        "(1,) * (10**20)",
        "bytes(10**20)",
        "bytearray(10**20)",
        // The conversion runs before the sign check, so even a negative bignum
        // is the overflow rather than `ValueError: negative count`.
        "bytes(-10**30)",
    ] {
        assert_eq!(
            eval_str(src).expect_err("must raise"),
            "OverflowError: cannot fit 'int' into an index-sized integer",
            "for {src:?}"
        );
    }

    // Argument Clinic `Py_ssize_t` parameters.
    for src in [
        "\"abc\".ljust(10**20)",
        "\"abc\".rjust(10**20)",
        "\"abc\".center(10**20)",
        "\"abc\".zfill(10**20)",
        "\"abc\".split(\"b\", 10**20)",
        "\"abc\".rsplit(\"b\", 10**20)",
        "\"abc\".replace(\"b\", \"x\", 10**20)",
        "(1).to_bytes(10**20, \"big\")",
    ] {
        assert_eq!(
            eval_str(src).expect_err("must raise"),
            "OverflowError: Python int too large to convert to C ssize_t",
            "for {src:?}"
        );
    }
    // A `%` `*` width (`Py_ssize_t`) or precision (C `int`) that does not fit
    // is labelled with its argument and named by what it was for (3.15).
    assert_eq!(
        eval_str("\"%*d\" % (10**20, 1)").expect_err("must raise"),
        "OverflowError: format argument 1: too big for width"
    );
    assert_eq!(
        eval_str("\"%.*f\" % (10**20, 1.5)").expect_err("must raise"),
        "OverflowError: format argument 1: too big for precision"
    );
    // Two sites take a C `int`, and CPython names that width instead.
    for src in [
        "\"a\\tb\".expandtabs(10**20)",
        "import sys\nsys.setrecursionlimit(10**30)",
    ] {
        assert_eq!(
            eval_str(src).expect_err("must raise"),
            "OverflowError: Python int too large to convert to C int",
            "for {src:?}"
        );
    }

    // A range longer than `Py_ssize_t` cannot be materialized. `list(range(
    // 10**25))` looped forever building a vector nothing could hold — no panic,
    // no error, just an unkillable process; CPython asks the range for its
    // length first (`PyObject_LengthHint`) and refuses there.
    for src in [
        "list(range(10**25))",
        "tuple(range(10**25))",
        "len(range(10**25))",
    ] {
        assert_eq!(
            eval_str(src).expect_err("must raise"),
            "OverflowError: Python int too large to convert to C ssize_t",
            "for {src:?}"
        );
    }
    // A bignum range that is SHORT still materializes.
    assert_eq!(g("x = len(range(10**30, 10**30 + 5))", "x"), "5");
    assert_eq!(
        g("x = list(range(10**30, 10**30 + 2))", "x"),
        "[1000000000000000000000000000000, 1000000000000000000000000000001]"
    );

    // `chr` read the bignum as `None` and then as 0, so `chr(10**30)` printed a
    // NUL instead of raising; a non-integer is the `__index__` TypeError.
    assert_eq!(
        eval_str("chr(10**30)").expect_err("must raise"),
        "ValueError: chr() arg not in range(0x110000)"
    );
    assert_eq!(
        eval_str("chr(-10**30)").expect_err("must raise"),
        "ValueError: chr() arg not in range(0x110000)"
    );
    assert_eq!(
        eval_str("chr('a')").expect_err("must raise"),
        "TypeError: 'str' object cannot be interpreted as an integer"
    );
    assert_eq!(g("x = chr(65)", "x"), "'A'");
}

/// A slice bound, unlike a subscript, CLAMPS a bignum.
///
/// `_PyEval_SliceIndex` calls `PyNumber_AsSsize_t(v, NULL)`, and the NULL
/// exception argument means an overflow saturates at `PY_SSIZE_T_MAX`/`MIN`.
/// pythonrs read the bound with `as_int`, whose `None` means "bound omitted", so
/// every one of these silently returned the WHOLE sequence.
#[test]
fn a_bignum_slice_bound_saturates_instead_of_being_ignored() {
    let values = [
        ("x = 'abc'[10**30:]", "''"),
        ("x = 'abc'[:10**30]", "'abc'"),
        ("x = 'abc'[-10**30:]", "'abc'"),
        ("x = 'abc'[:-10**30]", "''"),
        ("x = 'abc'[::10**30]", "'a'"),
        ("x = 'abc'[::-10**30]", "'c'"),
        ("x = [1, 2, 3][10**30:]", "[]"),
        ("x = (1, 2, 3)[::10**30]", "(1,)"),
        ("x = b'abc'[10**30:]", "b''"),
        ("x = range(10)[10**30:]", "range(10, 10)"),
    ];
    for (src, want) in values {
        assert_eq!(&g(src, "x"), want, "for {src:?}");
    }
}

/// A width or precision with more digits than a `Py_ssize_t` holds.
///
/// The spec parser accumulated with a plain `*`/`+` on a `usize`, so
/// `format(1, '1' + '0'*20 + 'd')` — and `'{:{}d}'.format(1, 10**20)`, which
/// splices its argument in as spec text — PANICKED the interpreter with
/// "attempt to multiply with overflow". A panic is not catchable from Python;
/// CPython raises `ValueError` from `get_integer`.
#[test]
fn a_format_spec_with_too_many_digits_raises_instead_of_panicking() {
    for src in [
        "format(1, '1' + '0'*20 + 'd')",
        "format(1, '9'*19 + 'd')",
        "'{:{}d}'.format(1, 10**20)",
        "format(1.0, '.' + '9'*19 + 'f')",
    ] {
        assert_eq!(
            eval_str(src).expect_err("must raise"),
            "ValueError: Too many decimal digits in format string",
            "for {src:?}"
        );
    }
    // A precision that fits `Py_ssize_t` but not a C `int` has its own message.
    assert_eq!(
        eval_str("format(1.0, '.' + '9'*18 + 'f')").expect_err("must raise"),
        "ValueError: precision too big"
    );
    // Leading zeros never overflow: the first `0` is the fill flag and the rest
    // accumulate to a small width.
    assert_eq!(g("x = format(1, '0'*30 + '5')", "x"), "'00001'");
    // A width the allocator refuses is CPython's MemoryError, not an abort.
    assert_eq!(
        eval_str("format(1, '9'*18 + 'd')").expect_err("must raise"),
        "MemoryError"
    );
}

/// A repetition whose result cannot be allocated.
///
/// `Vec::with_capacity` and `str::repeat` ABORT the process on a failed
/// allocation — `'a' * (2**48)` printed `memory allocation of 281474976710656
/// bytes failed` and exited 134, with no Python-level exception to catch.
/// CPython raises `MemoryError`, except on the bytes path, which has its own
/// overflow message.
#[test]
fn an_unallocatable_repetition_raises_memoryerror_instead_of_aborting() {
    for src in [
        "[1] * (2**48)",
        "[1] * (2**62)",
        "'a' * (2**48)",
        "'a' * (2**62)",
        "(1,) * (2**62)",
    ] {
        assert_eq!(
            eval_str(src).expect_err("must raise"),
            "MemoryError",
            "for {src:?}"
        );
    }
    for src in ["b'ab' * (2**62)", "bytearray(b'ab') * (2**62)"] {
        assert_eq!(
            eval_str(src).expect_err("must raise"),
            "OverflowError: repeated bytes are too long",
            "for {src:?}"
        );
    }
    // The ordinary sizes still work.
    assert_eq!(g("x = 'ab' * 3", "x"), "'ababab'");
    assert_eq!(g("x = [1, 2] * 2", "x"), "[1, 2, 1, 2]");
    assert_eq!(g("x = b'x' * 4", "x"), "b'xxxx'");
}

/// Source too deeply nested to parse.
///
/// Five shapes used to abort the interpreter thread outright
/// (`fatal runtime error: stack overflow`, SIGABRT, exit 134) because the
/// parser, the compiler's walk and the AST's own `Drop` all recurse and nothing
/// bounded the depth. CPython answers every one with a catchable exception, so
/// the divergence was not the message but the fact that user code could not
/// intercept it at all.
///
/// The bracket cap is CPython's exact `MAXLEVEL == 200`
/// (`Parser/lexer/state.h`), verified against
/// `python3 -c "compile('('*N+'1'+')'*N, '<s>', 'eval')"`: N=200 compiles, N=201
/// raises `SyntaxError: too many nested parentheses`, and the counter is shared
/// across `(`, `[` and `{`.
///
/// This runs on libtest's own 2 MB worker. It used to need a thread sized like
/// the interpreter's 512 MB one, because the parser recursed on the caller's
/// stack and an unoptimised build spends some 25 KB per bracket; the parser
/// and compiler now move to a stack of their own when the caller's is short.
#[test]
fn deeply_nested_source_raises_instead_of_overflowing_the_stack() {
    for (open, close) in [("(", ")"), ("[", "]"), ("{", "}")] {
        let ok = format!("x = {}1{}", open.repeat(200), close.repeat(200));
        let r = eval_str(&ok);
        // A 200-deep `{` literal is a set of sets, which is unhashable at RUN
        // time — the point here is that it parsed.
        assert!(
            r.is_ok() || r.as_ref().unwrap_err().starts_with("TypeError:"),
            "200 levels of {open} must still parse, got {r:?}"
        );
        let too_deep = format!("x = {}1{}", open.repeat(201), close.repeat(201));
        assert_eq!(
            eval_str(&too_deep).expect_err("must raise"),
            "SyntaxError: too many nested parentheses",
            "for 201 levels of {open}"
        );
    }
    // One counter for all three kinds: 201 opens spread over `([{` trips it.
    assert_eq!(
        eval_str(&format!("x = {}", "([{".repeat(67))).expect_err("must raise"),
        "SyntaxError: too many nested parentheses"
    );
    // And the depths real code uses are untouched.
    assert_eq!(g("x = 1 + 2 * 3 - 4 // 2", "x"), "5");
    assert_eq!(g(&format!("x = 1{}", "+1".repeat(500)), "x"), "501");
}

const TOO_COMPLEX: &str =
    "MemoryError: Parser stack overflowed - Python source too complex to parse";

/// Whether compiling `src` stops in the parser: pegen's `MAXSTACK` (6000 rule
/// levels) reproduced by count.
fn parser_overflows(src: &str) -> bool {
    match pythonrs::compile(src) {
        Ok(_) => false,
        Err(e) if e == TOO_COMPLEX => true,
        Err(e) => panic!("{src:.40?}…: expected success or {TOO_COMPLEX:?}, got {e:?}"),
    }
}

/// pegen counts one level per grammar rule on its C stack and refuses the
/// source when a rule is entered with 6000 already open; the parser here
/// charges the levels its counterpart rules occupy, so every shape gives way at
/// the same nesting. Each pair is the largest count python3.14 accepts and the
/// first it refuses: one level per `-`, `not` and `else`, two per `lambda` and
/// per `**`, and the contexts that move the start — an assignment's value
/// (under `assignment` and its group), a function body (`def` → `block` →
/// `statement`), a call argument at the start of a line (read first as a
/// `t_primary` target's `genexp`), a parenthesis, an empty call, a default.
#[test]
fn parser_levels_give_way_where_pegens_do() {
    let neg = |n: usize| "-".repeat(n);
    /// Builds the source nested `n` deep.
    type Source = Box<dyn Fn(usize) -> String>;
    let cases: Vec<(Source, usize)> = vec![
        (Box::new(move |n| format!("{}1", neg(n))), 5969),
        (Box::new(|n| format!("{}x", "not ".repeat(n))), 5970),
        (Box::new(|n| format!("{}x", "lambda: ".repeat(n))), 2985),
        (Box::new(|n| format!("2{}", "**2".repeat(n))), 2985),
        (Box::new(|n| format!("{}1", "1 if 1 else ".repeat(n))), 5969),
        (Box::new(|n| format!("x = {}1", "-".repeat(n))), 5967),
        (
            Box::new(|n| format!("def f():\n    return {}1", "-".repeat(n))),
            5961,
        ),
        (Box::new(|n| format!("print({}1)", "-".repeat(n))), 5964),
        (Box::new(|n| format!("({}1)", "-".repeat(n))), 5960),
        (Box::new(|n| format!("x = [{}1]", "-".repeat(n))), 5956),
        (Box::new(|n| format!("{}f()", "-".repeat(n))), 5945),
        (Box::new(|n| format!("a < {}1", "-".repeat(n))), 5966),
        (
            Box::new(|n| format!("def f(a={}1): pass", "-".repeat(n))),
            5964,
        ),
        (Box::new(|n| format!("f\"{{{}1}}\"", "-".repeat(n))), 5955),
    ];
    for (shape, first_refused) in &cases {
        let accepted = shape(first_refused - 1);
        let refused = shape(*first_refused);
        assert!(
            !parser_overflows(&accepted),
            "{:.30?}… must parse",
            accepted
        );
        assert!(
            parser_overflows(&refused),
            "{:.30?}… must overflow",
            refused
        );
    }
}

/// A left-recursive chain is not deep for pegen, which grows `a.b.c…`,
/// `1+1+1…` and `f()()…` in a loop; the tree it builds is, and the compiler's
/// walks are what run out of stack. CPython 3.14 raises `RecursionError: Stack
/// overflow (used N kB) during compilation` for these, where `N` is however
/// much of the stack was in use, and still compiles them at 20 000 links.
#[test]
fn left_recursive_chains_overflow_in_the_compiler() {
    for src in [
        format!("a{}", ".b".repeat(100_000)),
        format!("1{}", "+1".repeat(200_000)),
        format!("f{}", "()".repeat(100_000)),
        format!("x = a{}", "[0]".repeat(100_000)),
    ] {
        let e = pythonrs::compile(&src).err().expect("must raise");
        assert!(
            e.starts_with("RecursionError: Stack overflow (used ")
                && e.ends_with(" kB) during compilation"),
            "for a {}-char chain: {e}",
            src.len()
        );
    }
    assert!(pythonrs::compile(&format!("a{}", ".b".repeat(20_000))).is_ok());
    assert_eq!(g(&format!("x = 1{}", "+1".repeat(20_000)), "x"), "20001");
}

/// The parser's and the compiler's limits hold on an embedder's thread however
/// small its stack: each runs on a stack of its own when the caller's is short,
/// so a 256 KB thread compiles what CPython compiles and raises what CPython
/// raises, where it used to abort the whole process at the first deep source.
#[test]
fn deep_source_is_measured_the_same_on_a_small_thread() {
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(|| {
            let brackets = format!("x = {}1{}", "[".repeat(200), "]".repeat(200));
            assert!(pythonrs::compile(&brackets).is_ok());
            assert!(!parser_overflows(&format!("{}1", "-".repeat(5968))));
            assert!(parser_overflows(&format!("{}1", "-".repeat(5969))));
            let chain = pythonrs::compile(&format!("a{}", ".b".repeat(100_000))).err();
            assert!(chain
                .expect("must raise")
                .starts_with("RecursionError: Stack overflow"));
        })
        .expect("spawn a small thread")
        .join()
        .expect("deep source must raise, not abort");
}

/// A starred item of a display or an expression list is `'*' bitwise_or`, so
/// a boolean, conditional or `not` operand needs its own parentheses there —
/// only a call argument takes `'*' expression`. These ran instead of failing to
/// compile.
#[test]
fn a_starred_display_item_is_a_bitwise_or() {
    for src in [
        "x = [*[1] if 1 else [2]]",
        "x = *[1] or [2],",
        "x = {*[1] or [2]}",
        "x = [*not 1]",
    ] {
        assert_eq!(
            eval_str(src).expect_err("must not compile"),
            "SyntaxError: invalid syntax",
            "for {src}"
        );
    }
    assert_eq!(g("x = [*{1} | {2}, *(3,)]", "x"), "[1, 2, 3]");
    assert_eq!(
        g("def f(*a): return a\nx = f(*[1] if 1 else [2])", "x"),
        "(1,)"
    );
}

/// `OSError` is not a one-string exception.
///
/// CPython's `oserror_init` splits the arguments so `args == (errno, strerror)`
/// and `.errno` / `.strerror` / `.filename` / `.filename2` each read back;
/// `if e.errno == errno.ENOENT:` is the standard way to discriminate one.
/// pythonrs put the whole rendered line in `args[0]` and carried none of the
/// attributes, so that idiom raised `AttributeError` inside the handler.
///
/// Values captured with `LC_ALL=C TZ=UTC python3 -c`.
#[test]
fn oserror_carries_errno_strerror_and_filename() {
    let src = "\
try:
    open('/no/such/file')
except OSError as e:
    x = (type(e).__name__, e.args, e.errno, e.strerror, e.filename, e.filename2)
";
    assert_eq!(
        g(src, "x"),
        "('FileNotFoundError', (2, 'No such file or directory'), 2, \
         'No such file or directory', '/no/such/file', None)"
    );
    // Opening a directory used to SUCCEED — `std::fs::File::open` does not fail
    // on one and pythonrs never checked, so the handle came back and only
    // failed later at read time.
    let dir = "\
try:
    open('/etc')
except OSError as e:
    x = (type(e).__name__, e.errno, e.strerror)
";
    assert_eq!(g(dir, "x"), "('IsADirectoryError', 21, 'Is a directory')");
    // The class still follows the errno, and `except OSError` still catches.
    assert_eq!(
        g("x = isinstance(FileNotFoundError('x'), OSError)", "x"),
        "True"
    );
}

/// `NameError.name` and `AttributeError.name` (CPython 3.10+).
///
/// Both were absent, so `except NameError as e: e.name` — which `traceback` and
/// several linters use — raised `AttributeError` from inside the handler.
/// `AttributeError.obj` is still absent; see BUGS.md.
#[test]
fn name_and_attribute_errors_carry_the_offending_name() {
    assert_eq!(
        g(
            "try:\n    undefined_zz\nexcept NameError as e:\n    x = e.name",
            "x"
        ),
        "'undefined_zz'"
    );
    assert_eq!(
        g(
            "try:\n    (1).nope\nexcept AttributeError as e:\n    x = e.name",
            "x"
        ),
        "'nope'"
    );
    // The message is unchanged by the added attribute.
    assert_eq!(
        eval_str("(1).nope").expect_err("must raise"),
        "AttributeError: 'int' object has no attribute 'nope'"
    );
}

/// A group NUMBER outside the pattern's group count.
///
/// `Match.group` accepted any integer and read the span vector out of range,
/// answering `None` — the value CPython reserves for a group that EXISTS and did
/// not participate in the match. The two are not interchangeable: `None` means
/// "optional group did not match", and a caller distinguishing them saw the
/// wrong one. CPython raises `IndexError: no such group`.
#[test]
fn a_regex_group_number_out_of_range_raises_no_such_group() {
    for src in [
        "import re\nre.match('(a)', 'a').group(5)",
        "import re\nre.match('(a)', 'a').group(-1)",
        "import re\nre.match('(a)', 'a').group(0, 9)",
        "import re\nre.match('(a)', 'a').group('z')",
    ] {
        assert_eq!(
            eval_str(src).expect_err("must raise"),
            "IndexError: no such group",
            "for {src:?}"
        );
    }
    // A group that exists but did not participate is still `None`.
    assert_eq!(
        g("import re\nx = re.match('(a)(b)?', 'a').group(2)", "x"),
        "None"
    );
    assert_eq!(
        g("import re\nx = re.match('(a)', 'a').group(0, 1)", "x"),
        "('a', 'a')"
    );
    assert_eq!(
        g("import re\nx = re.match('(?P<n>a)', 'a').group('n')", "x"),
        "'a'"
    );
}

/// `sys.setrecursionlimit` validates its argument.
///
/// The whole call was `Ok(Value::Undef)`, so `sys.setrecursionlimit(0)` — which
/// CPython refuses outright — was accepted silently. The limit itself is still
/// not enforced (see BUGS.md); the ARGUMENT check is CPython's.
#[test]
fn setrecursionlimit_rejects_a_limit_below_one() {
    for src in [
        "import sys\nsys.setrecursionlimit(0)",
        "import sys\nsys.setrecursionlimit(-5)",
    ] {
        assert_eq!(
            eval_str(src).expect_err("must raise"),
            "ValueError: recursion limit must be greater or equal than 1",
            "for {src:?}"
        );
    }
    assert_eq!(
        eval_str("import sys\nsys.setrecursionlimit('x')").expect_err("must raise"),
        "TypeError: 'str' object cannot be interpreted as an integer"
    );
    assert!(eval_str("import sys\nsys.setrecursionlimit(2000)").is_ok());
}

/// A container dunder belongs to the types that implement it, not to every
/// value. CPython's answer is observable through `hasattr`/`getattr`, and
/// granting all six universally made 38 builtin-type answers wrong: `hasattr(5,
/// '__len__')` was True, and `(1, 2).__setitem__` handed back a bound method for
/// a method a tuple does not have.
///
/// Every expected value here is what CPython 3.14 answers for the same call.
#[test]
fn container_dunders_are_present_only_on_the_types_that_have_them() {
    // (expression, has __len__, __getitem__, __setitem__, __iter__, __contains__)
    let cases = [
        ("5", "False", "False", "False", "False", "False"),
        ("None", "False", "False", "False", "False", "False"),
        ("True", "False", "False", "False", "False", "False"),
        ("'ab'", "True", "True", "False", "True", "True"),
        ("(1,)", "True", "True", "False", "True", "True"),
        ("[1]", "True", "True", "True", "True", "True"),
        ("{1: 2}", "True", "True", "True", "True", "True"),
        // A set is sized and iterable but NOT subscriptable, which is the case a
        // single "is it a container?" flag gets wrong.
        ("{1}", "True", "False", "False", "True", "True"),
        ("frozenset()", "True", "False", "False", "True", "True"),
        ("range(3)", "True", "True", "False", "True", "True"),
        ("bytearray(b'a')", "True", "True", "True", "True", "True"),
        ("b'ab'", "True", "True", "False", "True", "True"),
        // A lazy iterator has `__iter__` and nothing else.
        (
            "(n for n in [])",
            "False",
            "False",
            "False",
            "True",
            "False",
        ),
        ("zip()", "False", "False", "False", "True", "False"),
    ];
    for (expr, len, getitem, setitem, iter, contains) in cases {
        for (dunder, want) in [
            ("__len__", len),
            ("__getitem__", getitem),
            ("__setitem__", setitem),
            ("__iter__", iter),
            ("__contains__", contains),
        ] {
            assert_eq!(
                g(&format!("x = hasattr({expr}, '{dunder}')"), "x"),
                want,
                "hasattr({expr}, {dunder})"
            );
        }
    }
    // `__bool__` is not universal either: a container's truth comes from
    // `__len__`, so CPython does not give it one.
    assert_eq!(g("x = hasattr(5, '__bool__')", "x"), "True");
    assert_eq!(g("x = hasattr([], '__bool__')", "x"), "False");
    assert_eq!(g("x = hasattr('a', '__bool__')", "x"), "False");
    // `__str__`/`__repr__` ARE universal — every object inherits them.
    assert_eq!(
        g("x = hasattr(5, '__repr__') and hasattr([], '__str__')", "x"),
        "True"
    );
    // A dict_values view has no `__contains__`; membership still works by
    // iterating it, which is exactly why CPython omits the method.
    assert_eq!(g("x = hasattr({}.values(), '__contains__')", "x"), "False");
    assert_eq!(g("x = 2 in {1: 2}.values()", "x"), "True");
    assert_eq!(g("x = 9 in {1: 2}.values()", "x"), "False");
}

/// Calling a dunder a type does not have must fail the same way READING it does.
/// The call path dispatched straight to the native operation without looking the
/// name up, so `(1, 2).__setitem__(0, 3)` reported the operation's own complaint
/// — `TypeError: 'tuple' object does not support item assignment` — where
/// CPython raises `AttributeError`, because there is no such method to call.
#[test]
fn calling_an_absent_dunder_is_an_attribute_error() {
    for (src, want) in [
        (
            "(1, 2).__setitem__(0, 3)",
            "AttributeError: 'tuple' object has no attribute '__setitem__'",
        ),
        (
            "(1, 2).__delitem__(0)",
            "AttributeError: 'tuple' object has no attribute '__delitem__'",
        ),
        (
            "b'ab'.__setitem__(0, 1)",
            "AttributeError: 'bytes' object has no attribute '__setitem__'",
        ),
    ] {
        assert_eq!(eval_str(src).expect_err("must raise"), want, "for {src}");
    }
    // The types that DO have the method still dispatch to it.
    assert_eq!(g("a = [1, 2]\na.__setitem__(0, 9)\nx = a", "x"), "[9, 2]");
    assert_eq!(g("x = {1: 2}.__getitem__(1)", "x"), "2");
    assert_eq!(g("x = 'ab'.__len__()", "x"), "2");
}

/// CPython warns at COMPILE time when a literal is called or a literal sequence
/// is subscripted by something that cannot index one — both are almost always a
/// comma left out of a display. Only the float/complex index case was covered,
/// so ten of the twelve shapes went unreported, including every call form.
#[test]
fn a_literal_called_or_wrongly_subscripted_warns_about_the_missing_comma() {
    let warn = |src: &str| {
        pythonrs::compile(src)
            .expect("compiles")
            .warnings
            .iter()
            .map(|(_, m)| m.clone())
            .collect::<Vec<_>>()
    };
    for (src, want) in [
        ("None()", "'NoneType' object is not callable"),
        ("1(2)", "'int' object is not callable"),
        ("1.5(2)", "'float' object is not callable"),
        ("'a'(2)", "'str' object is not callable"),
        ("True(1)", "'bool' object is not callable"),
        ("[1, 2](3)", "'list' object is not callable"),
        ("(1, 2)(3)", "'tuple' object is not callable"),
        ("{}(3)", "'dict' object is not callable"),
        ("{1, 2}(3)", "'set' object is not callable"),
        ("b'a'(1)", "'bytes' object is not callable"),
        ("...(3)", "'ellipsis' object is not callable"),
    ] {
        assert_eq!(
            warn(src),
            vec![format!("{want}; perhaps you missed a comma?")],
            "for {src}"
        );
    }
    for (src, want) in [
        (
            "[1, 2]['a']",
            "list indices must be integers or slices, not str",
        ),
        (
            "[1, 2][None]",
            "list indices must be integers or slices, not NoneType",
        ),
        (
            "[1, 2][b'x']",
            "list indices must be integers or slices, not bytes",
        ),
        (
            "[1, 2][0.5]",
            "list indices must be integers or slices, not float",
        ),
        (
            "[1, 2][1j]",
            "list indices must be integers or slices, not complex",
        ),
        (
            "[1, 2][...]",
            "list indices must be integers or slices, not ellipsis",
        ),
        (
            "(1, 2)['a']",
            "tuple indices must be integers or slices, not str",
        ),
        (
            "'ab'[0.5]",
            "str indices must be integers or slices, not float",
        ),
        (
            "b'ab'[0.5]",
            "bytes indices must be integers or slices, not float",
        ),
    ] {
        assert_eq!(
            warn(src),
            vec![format!("{want}; perhaps you missed a comma?")],
            "for {src}"
        );
    }
    // Silent where CPython is silent. An `int`/`bool` index is legal, a slice is
    // not an index, a `dict` accepts any hashable key, and a NAME has no type
    // the compiler can know however wrong it looks.
    for src in [
        "[1, 2][1]",
        "[1, 2][True]",
        "[1, 2][1:2]",
        "[1, 2]['a':'b']",
        "{}[0.5]",
        "{1: 2}[0.5]",
        "x[0.5]",
        "x(1)",
        "print(1)",
        "(lambda: 1)()",
    ] {
        assert!(
            warn(src).is_empty(),
            "{src} must not warn, got {:?}",
            warn(src)
        );
    }
}

/// An argument after a keyword one that CPython cannot lower is a `SyntaxError`
/// at compile time, not a silent reordering.
///
/// The AST keeps positionals and keywords in two separate lists, so by the time
/// anything downstream saw `f(a=1, 2)` the source order was already gone: it
/// lowered to `args=[2], keywords=[a=1]` and CALLED the function, printing
/// `(2,) {'a': 1}` and exiting 0 where CPython refuses the program and exits 1.
/// A wrong answer, not a missing diagnostic.
///
/// All three messages, and the precedence between them, were measured against
/// CPython 3.14.7: `**` unpacking wins the wording whenever it applies, so
/// `f(a=1, **k, 2)` reports the unpacking form even though a plain keyword came
/// first.
#[test]
fn an_argument_after_a_keyword_is_rejected_like_cpython() {
    const PRE: &str = "def f(*a, **k): pass\nb = [9]\nk2 = {'z': 1}\nclass Base: pass\n";
    const POS_KW: &str = "SyntaxError: positional argument follows keyword argument";
    const POS_UNPACK: &str = "SyntaxError: positional argument follows keyword argument unpacking";
    const STAR_UNPACK: &str =
        "SyntaxError: iterable argument unpacking follows keyword argument unpacking";
    for (tail, want) in [
        ("f(a=1, 2)", POS_KW),
        ("f(a=1, b=2, 3)", POS_KW),
        ("f(a=1, 2, 3)", POS_KW),
        ("f(a=1, *b, 2)", POS_KW),
        ("print(sep='', 1)", POS_KW),
        ("[f(a=1, 2) for _ in [0]]", POS_KW),
        ("class C(Base, a=1, 2): pass", POS_KW),
        ("f(**k2, 2)", POS_UNPACK),
        ("f(*b, **k2, 2)", POS_UNPACK),
        // A plain keyword came first, but `**` still decides the wording.
        ("f(a=1, **k2, 2)", POS_UNPACK),
        ("f(**k2, *b)", STAR_UNPACK),
        ("f(a=1, **k2, *b)", STAR_UNPACK),
    ] {
        assert_eq!(
            eval_str(&format!("{PRE}{tail}")).expect_err("must be rejected"),
            want,
            "for {tail}"
        );
    }
}

/// The other half: every ordering CPython DOES accept must still run. A check
/// that refused `f(a=1, *b)` or `f(**k, b=1)` would break working programs,
/// which is the more expensive way to be wrong.
#[test]
fn legal_argument_orderings_still_run() {
    const PRE: &str = "def f(*a, **k): pass\nb = [9]\nk2 = {'z': 1}\nclass Base: pass\n";
    for tail in [
        "f(*b, 2)",
        "f(a=1, *b)",
        "f(**k2, b=1)",
        "f(a=1, **k2)",
        "f(1, a=2)",
        "f(*b, a=1)",
        "f(1, 2, a=3, **k2)",
        "f(x for x in b)",
        "class C(Base, metaclass=type): pass",
    ] {
        eval_str(&format!("{PRE}{tail}")).unwrap_or_else(|e| panic!("{tail} should run: {e}"));
    }
}

/// Every repr that names a live object's TYPE and address. CPython prints a
/// distinct type name per iterator (`list_iterator`, `dict_keyiterator`, …), the
/// receiver's type and address for a native method, and `__qualname__` for a
/// function or generator — pythonrs answered `<iterator>`, `<bound method>`,
/// `<property object>` and `<function f>` for all of them, so the corpus could
/// not tell any two apart. Addresses are normalized away; every expectation was
/// measured against CPython 3.14.7 (`/opt/homebrew/bin/python3`).
#[test]
fn reprs_name_the_object_type_and_address() {
    fn r(src: &str) -> String {
        let mut out = String::new();
        let mut rest = g(src, "x").as_str().to_string();
        // Replace every `0x…` run with a fixed marker.
        while let Some(i) = rest.find("0x") {
            out.push_str(&rest[..i]);
            out.push_str("0xA");
            let tail = rest[i + 2..]
                .trim_start_matches(|c: char| c.is_ascii_hexdigit())
                .to_string();
            rest = tail;
        }
        out.push_str(&rest);
        out
    }
    // One repr per iterator type, not one shared `<iterator>`.
    assert_eq!(r("x = iter([1])"), "<list_iterator object at 0xA>");
    assert_eq!(r("x = iter((1,))"), "<tuple_iterator object at 0xA>");
    assert_eq!(r("x = iter('ab')"), "<str_ascii_iterator object at 0xA>");
    assert_eq!(r("x = iter('é')"), "<str_iterator object at 0xA>");
    assert_eq!(r("x = iter({1: 2})"), "<dict_keyiterator object at 0xA>");
    assert_eq!(r("x = iter({1})"), "<set_iterator object at 0xA>");
    assert_eq!(r("x = iter(range(3))"), "<range_iterator object at 0xA>");
    assert_eq!(
        r("x = reversed([1, 2])"),
        "<list_reverseiterator object at 0xA>"
    );
    // A native method carries its receiver; a Python one carries `__qualname__`.
    assert_eq!(
        r("x = [1].sort"),
        "<built-in method sort of list object at 0xA>"
    );
    assert_eq!(
        r("class C:\n  def f(self): pass\nx = C().f"),
        "<bound method C.f of <__main__.C object at 0xA>>"
    );
    assert_eq!(
        r("class C:\n  def f(self): pass\nx = C.f"),
        "<function C.f at 0xA>"
    );
    assert_eq!(
        r("def g():\n  def h(): pass\n  return h\nx = g()"),
        "<function g.<locals>.h at 0xA>"
    );
    assert_eq!(
        r("class C:\n  def g(self):\n    yield 1\nx = C().g()"),
        "<generator object C.g at 0xA>"
    );
    // A slot dunder is a method-wrapper, an ordinary dunder a built-in method —
    // and the split is per type, measured, not reasoned: `python3 -c "print(repr(
    // [].__getitem__), repr(''.__getitem__))"` prints a built-in method for the
    // list and a method-wrapper for the str.
    assert_eq!(
        r("x = {}.__len__"),
        "<method-wrapper '__len__' of dict object at 0xA>"
    );
    assert_eq!(
        r("x = {}.__getitem__"),
        "<built-in method __getitem__ of dict object at 0xA>"
    );
    assert_eq!(
        r("x = [].__getitem__"),
        "<built-in method __getitem__ of list object at 0xA>"
    );
    assert_eq!(
        r("x = ''.__getitem__"),
        "<method-wrapper '__getitem__' of str object at 0xA>"
    );
    assert_eq!(g("x = type([].__len__).__name__", "x"), "'method-wrapper'");
    assert_eq!(
        g("x = type([].sort).__name__", "x"),
        "'builtin_function_or_method'"
    );
    // A bound method-wrapper names the INSTANCE's class, not `object`.
    assert_eq!(
        r("class C: pass\nx = C().__init__"),
        "<method-wrapper '__init__' of C object at 0xA>"
    );
    // `object` is a builtin: no `__main__.` qualifier on it or its instances.
    assert_eq!(r("x = object()"), "<object object at 0xA>");
    assert_eq!(r("x = object().__class__"), "<class 'object'>");
    assert_eq!(
        r("class C: pass\nx = C().__class__"),
        "<class '__main__.C'>"
    );
    assert_eq!(r("x = property()"), "<property object at 0xA>");
}

/// A scope's bindings live in a Vec until they outgrow `EnvVars::SPILL` and then
/// in the hash map, and the two must be indistinguishable: same insertion order
/// out of `locals()`, same in-place rebind, same `del` semantics — across the
/// boundary, where a scope holds more names than the small form takes. Measured
/// against CPython 3.14.7: `f()` below prints the same list there.
#[test]
fn scope_bindings_survive_the_spill_to_the_hash_map() {
    // 14 locals, then a delete, a rebind, and one more name — crossing the
    // bound in both the pre- and post-spill direction.
    const BODY: &str = "def f():\n    \
        a=1; b=2; c=3; d=4; e=5; g=6; h=7; i=8; j=9; k=10; l=11; m=12; n=13; o=14\n    \
        del c\n    \
        b = 99\n    \
        p = 15\n    \
        return list(locals().items())\n\
        x = f()\n";
    assert_eq!(
        g(BODY, "x"),
        "[('a', 1), ('b', 99), ('d', 4), ('e', 5), ('g', 6), ('h', 7), ('i', 8), \
         ('j', 9), ('k', 10), ('l', 11), ('m', 12), ('n', 13), ('o', 14), ('p', 15)]"
    );
    // The small form: rebind in place, delete, rebind again — `locals()` must
    // not gain a duplicate or lose the order.
    assert_eq!(
        g(
            "def f(u, v):\n    w = u + v\n    del w\n    w = 5\n    u = 9\n    \
             return list(locals().items())\nx = f(1, 2)\n",
            "x"
        ),
        "[('u', 9), ('v', 2), ('w', 5)]"
    );
    // A closure writing through `nonlocal` must reach the same slot the
    // enclosing scope reads.
    assert_eq!(
        g(
            "def f():\n    q = 1\n    def inner():\n        nonlocal q\n        q += 1\n    \
             inner()\n    inner()\n    return q\nx = f()\n",
            "x"
        ),
        "3"
    );
}

/// `SyntaxError(msg, details)` runs `SyntaxError_init`: every one of `msg`,
/// `filename`, `lineno`, `offset`, `text`, `end_lineno`, `end_offset` and
/// `print_file_and_line` exists (`None` by default), a 4- to 7-item details
/// iterable fills them, and `str()` renders `msg (basename, line N)` from the
/// ATTRIBUTES. `IndentationError` and `TabError` share it. Recorded from
/// CPython 3.14.7.
#[test]
fn syntax_error_init_and_str() {
    let src = r##"def s(*a):
    try:
        e = SyntaxError(*a); return (str(e), e.args, e.msg, e.filename, e.lineno, e.offset, e.text, e.end_lineno, e.end_offset, e.print_file_and_line)
    except Exception as x: return (type(x).__name__, str(x))
for a in [(), (5,), ('m',), ('m', ('d/f.py', 3, 4, 't')), ('m', ('f.py', 3, 4, 't', 3, 6)), ('m', ('f.py', None, 4, 't')), ('m', (None, 3, 4, 't')), ('m', ('f.py', 3)), ('m', 'abcd'), ('m', ('a','b','c','d','e','f','g')), ('m', tuple(range(8))), ('m', 5), ('m', 1, 2), ('m', ('f', 'x', 1, 't')), (None, ('f',3,4,'t')), ('m', ('f', True, 1, 't')), ('m', ('/', 1, 1, 't')), (b'x', ('f', 1, 1, 't'))]:
    print(a, s(*a))
e = SyntaxError('m'); e.filename='x/y.py'; e.lineno=7; print(str(e))
e.msg = 'new'; print(str(e), e.args)
e = IndentationError('i', ('f', 1, 2, 't')); print(str(e), e.msg, isinstance(e, SyntaxError))
e = TabError('t', ('f', 1, 2, 't')); print(str(e), e.offset)
print(repr(SyntaxError('m', ('f', 3, 4, 't'))))
try:
    raise SyntaxError('boom', ('f.py', 2, 1, 'x'))
except SyntaxError as e:
    print(e, e.lineno, e.text)
"##;
    let (result, out) = pythonrs::eval_str_captured(src, &[]);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        out,
        r##"() ('None', (), None, None, None, None, None, None, None, None)
(5,) ('5', (5,), 5, None, None, None, None, None, None, None)
('m',) ('m', ('m',), 'm', None, None, None, None, None, None, None)
('m', ('d/f.py', 3, 4, 't')) ('m (f.py, line 3)', ('m', ('d/f.py', 3, 4, 't')), 'm', 'd/f.py', 3, 4, 't', None, None, None)
('m', ('f.py', 3, 4, 't', 3, 6)) ('m (f.py, line 3)', ('m', ('f.py', 3, 4, 't', 3, 6)), 'm', 'f.py', 3, 4, 't', 3, 6, None)
('m', ('f.py', None, 4, 't')) ('m (f.py)', ('m', ('f.py', None, 4, 't')), 'm', 'f.py', None, 4, 't', None, None, None)
('m', (None, 3, 4, 't')) ('m (line 3)', ('m', (None, 3, 4, 't')), 'm', None, 3, 4, 't', None, None, None)
('m', ('f.py', 3)) ('TypeError', 'function takes at least 4 arguments (2 given)')
('m', 'abcd') ('m (a)', ('m', 'abcd'), 'm', 'a', 'b', 'c', 'd', None, None, None)
('m', ('a', 'b', 'c', 'd', 'e', 'f', 'g')) ('m (a)', ('m', ('a', 'b', 'c', 'd', 'e', 'f', 'g')), 'm', 'a', 'b', 'c', 'd', 'e', 'f', None)
('m', (0, 1, 2, 3, 4, 5, 6, 7)) ('TypeError', 'function takes at most 7 arguments (8 given)')
('m', 5) ('TypeError', "'int' object is not iterable")
('m', 1, 2) ('m', ('m', 1, 2), 'm', None, None, None, None, None, None, None)
('m', ('f', 'x', 1, 't')) ('m (f)', ('m', ('f', 'x', 1, 't')), 'm', 'f', 'x', 1, 't', None, None, None)
(None, ('f', 3, 4, 't')) ('None (f, line 3)', (None, ('f', 3, 4, 't')), None, 'f', 3, 4, 't', None, None, None)
('m', ('f', True, 1, 't')) ('m (f)', ('m', ('f', True, 1, 't')), 'm', 'f', True, 1, 't', None, None, None)
('m', ('/', 1, 1, 't')) ('m (, line 1)', ('m', ('/', 1, 1, 't')), 'm', '/', 1, 1, 't', None, None, None)
(b'x', ('f', 1, 1, 't')) ("b'x' (f, line 1)", (b'x', ('f', 1, 1, 't')), b'x', 'f', 1, 1, 't', None, None, None)
m (y.py, line 7)
new (y.py, line 7) ('m',)
i (f, line 1) i True
t (f, line 1) 2
SyntaxError('m', ('f', 3, 4, 't'))
boom (f.py, line 2) 2 x
"##
    );
}

/// A `_` in a numeric literal sits between two digits of the literal's own
/// base (or directly after a `0x`/`0o`/`0b` prefix); anywhere else — last,
/// doubled, beside the point or the exponent marker — the literal is a
/// `SyntaxError` naming its kind. Recorded from CPython 3.14.7.
#[test]
fn numeric_literal_underscores_are_validated() {
    let src = r##"for src in ['1_000', '1_', '1__0', '1_.5', '1.5_', '1.0_1', '1e1_0', '1e_1', '1_e1', '0x_f', '0xf_', '0x_', '0b1_1', '0b1__1', '0o7_', '1_j', '1j', '10_0j', '0_0', '00', '1_000.000_1']:
    try:
        v = eval(src)
        print(repr(src), 'OK', repr(v))
    except SyntaxError as e:
        print(repr(src), 'SE', e.msg)
"##;
    let (result, out) = pythonrs::eval_str_captured(src, &[]);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        out,
        r##"'1_000' OK 1000
'1_' SE invalid decimal literal
'1__0' SE invalid decimal literal
'1_.5' SE invalid decimal literal
'1.5_' SE invalid decimal literal
'1.0_1' OK 1.01
'1e1_0' OK 10000000000.0
'1e_1' SE invalid decimal literal
'1_e1' SE invalid decimal literal
'0x_f' OK 15
'0xf_' SE invalid hexadecimal literal
'0x_' SE invalid hexadecimal literal
'0b1_1' OK 3
'0b1__1' SE invalid binary literal
'0o7_' SE invalid octal literal
'1_j' SE invalid decimal literal
'1j' OK 1j
'10_0j' OK 100j
'0_0' OK 0
'00' OK 0
'1_000.000_1' OK 1000.0001
"##
    );
}

/// A `yield` nested inside an expression — a call argument, an operand, a
/// condition, an iterable, a `with` item, a dict display, an `assert` or
/// `raise` — makes the function a generator, as CPython's symbol table
/// decides it. Only a statement-level `yield` was seen, so `print((yield 1))`
/// ran as a plain function and died with `'yield' outside a generator`; a
/// `yield` in a lambda body still belongs to the lambda.
#[test]
fn nested_yield_makes_a_generator() {
    let src = r##"
def g1():
    print((yield 1) + 1)
gen = g1(); print(next(gen))
try: gen.send(5)
except StopIteration: print('stop')
def g2():
    y = (yield 'a') * 2
    return y
gen = g2(); next(gen)
try: gen.send(21)
except StopIteration as e: print('ret', e.value)
def g3():
    if (yield 1): print('truthy')
    for x in (yield 3): print('x', x)
gen = g3(); next(gen); gen.send(1)
try: gen.send([7])
except StopIteration: pass
def g5():
    d = {'k': (yield 1)}
    print(d)
gen = g5(); next(gen)
try: gen.send('v')
except StopIteration: pass
def notgen():
    l = lambda: (yield)
    return 5
print(notgen())
def g7():
    raise ValueError((yield 'r'))
gen = g7(); print(next(gen))
try: gen.send('payload')
except ValueError as e: print('VE', e)
"##;
    let (result, out) = pythonrs::eval_str_captured(src, &[]);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        out,
        "1\n6\nstop\nret 42\ntruthy\nx 7\n{'k': 'v'}\n5\nr\nVE payload\n"
    );
}

/// `itertools.groupby` is lazy, as `itertoolsmodule.c` is: each group is an
/// `itertools._grouper` over the shared input, advancing the groupby empties
/// the previous grouper, it works over an infinite iterator, and keys compare
/// through a user `__eq__`. It used to materialize every group into a list up
/// front.
#[test]
fn groupby_is_lazy_and_invalidates_its_groupers() {
    let src = r##"
import itertools
print([(k, list(g)) for k, g in itertools.groupby('aabbbcaa')])
g = itertools.groupby('aab')
k, it = next(g)
print(k, type(it).__name__, type(g).__name__)
print(next(g)[0], list(it))
print([list(x) for _, x in list(itertools.groupby('aabb'))])
cnt = itertools.groupby(itertools.count(), key=lambda x: x // 3)
for _ in range(2):
    k, grp = next(cnt)
    print(k, list(grp))
class K:
    def __init__(s, v): s.v = v
    def __eq__(s, o): return s.v % 2 == o.v % 2
print([len(list(g)) for _, g in itertools.groupby([K(1), K(3), K(2), K(4), K(5)])])
"##;
    let (result, out) = pythonrs::eval_str_captured(src, &[]);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        out,
        r##"[('a', ['a', 'a']), ('b', ['b', 'b', 'b']), ('c', ['c']), ('a', ['a', 'a'])]
a _grouper groupby
b []
[[], []]
0 [0, 1, 2]
1 [3, 4, 5]
[2, 2, 1]
"##
    );
}

/// A metaclass `__repr__`/`__str__` renders the class in `repr`, `str`,
/// `print`, f-strings, `%`-formatting and containers (`type(cls).__repr__(cls)`).
#[test]
fn metaclass_repr_and_str_render_the_class() {
    let src = r##"
class Meta(type):
    def __str__(cls): return 'S-' + cls.__name__
class A(metaclass=Meta): pass
print(A, repr(A), [A], f'{A}', '%s' % A, str(A))
class M2(type):
    def __repr__(cls): return 'R-' + cls.__name__
class B(metaclass=M2): pass
print(B, f'{B!r}', '%r' % B, format(B), [B])
"##;
    let (result, out) = pythonrs::eval_str_captured(src, &[]);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        out,
        r##"S-A <class '__main__.A'> [<class '__main__.A'>] S-A S-A S-A
R-B R-B R-B R-B [R-B]
"##
    );
}

/// Argument checks CPython makes and pythonrs skipped: `%c`, `in <string>`,
/// `reversed` of a non-sequence, `map` arity, `bytes`/`bytearray` encoding
/// pairing, `isinstance`/`issubclass` class arguments, `print` `sep`/`end`
/// types (`end=None` printed `None`), and integer-only `maxsplit`/width/count.
#[test]
fn builtin_argument_checks_match_cpython() {
    let src = r##"
def t(f):
    try: print(f())
    except Exception as e: print(type(e).__name__ + ":", e)
t(lambda: "%c" % 1.5)
t(lambda: "%c" % "ab")
t(lambda: 1.5 in "a")
t(lambda: reversed(5))
t(lambda: reversed({1}))
t(lambda: reversed(x for x in []))
t(lambda: map(None))
t(lambda: bytes("x"))
t(lambda: bytes("x", errors="strict"))
t(lambda: bytearray("x"))
t(lambda: bytes(1, "utf-8"))
t(lambda: bytes(b"ab", errors="strict"))
t(lambda: isinstance(1, 2))
t(lambda: isinstance(1, (int, 2)))
t(lambda: isinstance(1, (2, int)))
t(lambda: issubclass(int, 2))
t(lambda: issubclass(1, int))
t(lambda: print(end=5))
t(lambda: print(sep=5))
t(lambda: print("a", "b", sep=None, end=None))
t(lambda: "x".split(None, "a"))
t(lambda: "x".split(1))
t(lambda: "x".center("a"))
t(lambda: "x".replace("x", "y", "1"))
t(lambda: "x".zfill(None))
"##;
    let (result, out) = pythonrs::eval_str_captured(src, &[]);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        out,
        r##"TypeError: format argument: %c requires an integer or a unicode character, not float
TypeError: format argument: %c requires an integer or a unicode character, not a string of length 2
TypeError: 'in <string>' requires string as left operand, not float
TypeError: 'int' object is not reversible
TypeError: 'set' object is not reversible
TypeError: 'generator' object is not reversible
TypeError: map() must have at least two arguments.
TypeError: string argument without an encoding
TypeError: string argument without an encoding
TypeError: string argument without an encoding
TypeError: encoding without a string argument
TypeError: errors without a string argument
TypeError: isinstance() arg 2 must be a type, a tuple of types, or a union
True
TypeError: isinstance() arg 2 must be a type, a tuple of types, or a union
TypeError: issubclass() arg 2 must be a class, a tuple of classes, or a union
TypeError: issubclass() arg 1 must be a class
TypeError: end must be None or a string, not int
TypeError: sep must be None or a string, not int
a b
None
TypeError: 'str' object cannot be interpreted as an integer
TypeError: must be str or None, not int
TypeError: 'str' object cannot be interpreted as an integer
TypeError: 'str' object cannot be interpreted as an integer
TypeError: 'NoneType' object cannot be interpreted as an integer
"##
    );
}

// `class C(*bases)` builds its base list at run time, as a call's `*iterable`
// argument is; expected values are CPython 3.14's.
#[test]
fn starred_class_bases_spread_at_run_time() {
    let src = "class A: pass\n\
               class B: pass\n\
               bs = (A, B)\n\
               class C(*bs, metaclass=type): pass\n\
               class D(*[], *(A,)): pass\n\
               class E(*iter([B])): pass\n\
               x = ([k.__name__ for k in C.__mro__], D.__bases__ == (A,), E.__bases__ == (B,))";
    assert_eq!(g(src, "x"), "(['C', 'A', 'B', 'object'], True, True)");
    assert_eq!(
        pythonrs::eval_str("class C(**{}, *()): pass").unwrap_err(),
        "SyntaxError: iterable argument unpacking follows keyword argument unpacking"
    );
}

// PEP 3131: every non-ASCII identifier is NFKC-normalized, so a ligature or a
// fullwidth spelling is the same name as its plain form — but keywords are
// recognized by the RAW spelling first, so `ｉｆ` is the name `if`. Expected
// values are CPython 3.14's.
#[test]
fn identifiers_are_nfkc_normalized() {
    assert_eq!(g("\u{fb01} = 3\nx = fi", "x"), "3");
    assert_eq!(
        g(
            "def \u{ff46}(\u{fb01}=1): return fi\nx = (\u{ff46}.__name__, f(fi=5))",
            "x"
        ),
        "('f', 5)"
    );
    assert_eq!(
        g(
            "class K:\n    \u{fb00} = 2\nx = (K.ff, getattr(K, '\u{fb00}', 'no'))",
            "x"
        ),
        "(2, 'no')"
    );
    assert_eq!(g("\u{ff49}\u{ff46} = 1\nx = globals()['if']", "x"), "1");
    assert_eq!(
        g(
            "def f(\u{ff49}\u{ff46}=1): return \u{ff49}\u{ff46}\nx = f(**{'if': 4})",
            "x"
        ),
        "4"
    );
    // A normalized soft keyword is a plain name: `ｍatch x:` is not a statement.
    assert_eq!(g("\u{ff4d}atch = 3\nx = match", "x"), "3");
    assert!(
        pythonrs::eval_str("x = 1\n\u{ff4d}atch x:\n    case 1: pass\n")
            .unwrap_err()
            .starts_with("SyntaxError: invalid syntax")
    );
    assert_eq!(
        pythonrs::eval_str("\u{ff2e}\u{ff4f}\u{ff4e}\u{ff45} = 1").unwrap_err(),
        "ValueError: identifier field can't represent 'None' constant"
    );
}

/// A sequence's repetition slot called BY NAME is `wrap_indexargfunc`, which
/// reads the count with `PyNumber_AsSsize_t`: a non-integer is `'T' object
/// cannot be interpreted as an integer` and an int past `Py_ssize_t` is
/// `OverflowError`. Only the `*` operator says `can't multiply sequence by
/// non-int`. Messages are CPython 3.14's.
#[test]
fn sequence_repeat_dunder_reads_its_count_as_an_index() {
    for (src, want) in [
        (
            "[1].__mul__('a')",
            "TypeError: 'str' object cannot be interpreted as an integer",
        ),
        (
            "'a'.__mul__(2.0)",
            "TypeError: 'float' object cannot be interpreted as an integer",
        ),
        (
            "(1,).__rmul__('a')",
            "TypeError: 'str' object cannot be interpreted as an integer",
        ),
        (
            "b'x'.__mul__(1.5)",
            "TypeError: 'float' object cannot be interpreted as an integer",
        ),
        (
            "bytearray(b'x').__imul__('q')",
            "TypeError: 'str' object cannot be interpreted as an integer",
        ),
        (
            "[1].__imul__(None)",
            "TypeError: 'NoneType' object cannot be interpreted as an integer",
        ),
        (
            "[1].__mul__(10**20)",
            "OverflowError: cannot fit 'int' into an index-sized integer",
        ),
        // The operator keeps its own wording.
        (
            "[1] * 'a'",
            "TypeError: can't multiply sequence by non-int of type 'str'",
        ),
        (
            "x = [1]\nx *= 'a'",
            "TypeError: can't multiply sequence by non-int of type 'str'",
        ),
    ] {
        assert_eq!(eval_str(src).expect_err(src), want, "{src}");
    }
    assert_eq!(
        g("class I:\n    def __index__(self): return 2\nx = ([1].__mul__(I()), 'ab'.__rmul__(True))", "x"),
        "([1, 1], 'ab')"
    );
}

/// An operator `TypeError` names an operand by its `tp_name`, which is
/// module-qualified for the C-accelerated `collections` containers — while a
/// user class spelled the same keeps its bare name.
#[test]
fn operator_errors_name_collections_types_by_tp_name() {
    let pre = "from collections import deque, OrderedDict, defaultdict, Counter\n";
    for (src, want) in [
        (
            "(1,) + deque()",
            "TypeError: can only concatenate tuple (not \"collections.deque\") to tuple",
        ),
        (
            "'a' + OrderedDict()",
            "TypeError: can only concatenate str (not \"collections.OrderedDict\") to str",
        ),
        (
            "b'a' + defaultdict()",
            "TypeError: can't concat collections.defaultdict to bytes",
        ),
        (
            "[1] * deque()",
            "TypeError: can't multiply sequence by non-int of type 'collections.deque'",
        ),
        (
            "1 / OrderedDict()",
            "TypeError: unsupported operand type(s) for /: 'int' and 'collections.OrderedDict'",
        ),
        (
            "-deque()",
            "TypeError: bad operand type for unary -: 'collections.deque'",
        ),
        (
            "~defaultdict()",
            "TypeError: bad operand type for unary ~: 'collections.defaultdict'",
        ),
        (
            "deque() < 1",
            "TypeError: '<' not supported between instances of 'collections.deque' and 'int'",
        ),
        // `Counter` is pure Python, so its `tp_name` is bare.
        (
            "[1] + Counter()",
            "TypeError: can only concatenate list (not \"Counter\") to list",
        ),
        (
            "class deque: pass\n[1] + deque()",
            "TypeError: can only concatenate list (not \"deque\") to list",
        ),
    ] {
        let src = format!("{pre}{src}");
        assert_eq!(eval_str(&src).expect_err(&src), want, "{src}");
    }
}

/// `PyDict_Pop` answers "absent" for an EMPTY dict before it hashes the key, so
/// an unhashable key there is a `KeyError` (or the default), not the
/// `cannot use 'list' as a dict key` `TypeError` a non-empty dict raises.
/// `OrderedDict.pop` hashes first, with the bare message.
#[test]
fn dict_pop_on_an_empty_dict_does_not_hash_the_key() {
    assert_eq!(
        eval_str("{}.pop([1])").expect_err("empty pop"),
        "KeyError: [1]"
    );
    assert_eq!(
        g("x = ({}.pop([1], 5), {}.pop({}, None))", "x"),
        "(5, None)"
    );
    assert_eq!(
        eval_str("{1: 2}.pop([1], 5)").expect_err("non-empty pop"),
        "TypeError: cannot use 'list' as a dict key (unhashable type: 'list')"
    );
    assert_eq!(
        eval_str("from collections import OrderedDict\nOrderedDict().pop([1])")
            .expect_err("odict pop"),
        "TypeError: unhashable type: 'list'"
    );
}

// `repr(float)` breaks an exact tie between two equally short round-tripping
// decimals toward the even last digit, as CPython's dtoa does: the double
// `…023.25` is nearest both `…023.2` and `…023.3`. Expected values are CPython
// 3.14's, including the layout cases around the scientific-notation switch.
#[test]
fn float_repr_breaks_shortest_ties_to_even() {
    let src = "xs = [2113325745016023.2, 1125899906842624.25, 1125899906842625.75,\n\
               \x20     -2113325745016023.25, 5e-324, 1e23, 1e16, 1.5e-05, 0.1 + 0.2,\n\
               \x20     -0.0, 123.0, 1.7976931348623157e308]\n\
               x = [repr(v) for v in xs]";
    assert_eq!(
        g(src, "x"),
        "['2113325745016023.2', '1125899906842624.2', '1125899906842625.8', \
         '-2113325745016023.2', '5e-324', '1e+23', '1e+16', '1.5e-05', \
         '0.30000000000000004', '-0.0', '123.0', '1.7976931348623157e+308']"
    );
}

/// `pow()` is the `**` operator: two arguments dispatch `__pow__`/`__rpow__`,
/// and three go through CPython 3.14's `ternary_op` — each distinct operand
/// type's `nb_power` in turn, a user class's being `a.__pow__(b, m)` then
/// `b.__rpow__(a, m)`. The builtin used to skip the dunders entirely.
#[test]
fn pow_builtin_dispatches_like_the_operator() {
    let cls = "class P:\n    def __pow__(s, o, m=None): return ('pow', o, m)\n    \
               def __rpow__(s, o, m=None): return ('rpow', o, m)\n\
               class Q:\n    def __pow__(s, o): return ('pow', o)\n\
               class MyInt(int): pass\n\
               class N: pass\n";
    assert_eq!(
        g(
            &format!("{cls}x = (pow(P(), 2), pow(2, P()), pow(P(), 2, 5), pow(2, P(), 5), pow(MyInt(2), 3, 5), pow(2, 3, None))"),
            "x"
        ),
        "(('pow', 2, None), ('rpow', 2, None), ('pow', 2, 5), ('rpow', 2, 5), 3, 8)"
    );
    for (src, want) in [
        (
            "pow(Q(), 2, 5)",
            "TypeError: Q.__pow__() takes 2 positional arguments but 3 were given",
        ),
        (
            "pow(N(), 2, 3)",
            "TypeError: unsupported operand type(s) for ** or pow(): 'N', 'int', 'int'",
        ),
        (
            "pow(2, 3, N())",
            "TypeError: unsupported operand type(s) for ** or pow(): 'int', 'int', 'N'",
        ),
        (
            "pow('a', 2, 3)",
            "TypeError: unsupported operand type(s) for ** or pow(): 'str', 'int', 'int'",
        ),
        (
            "pow(2, 3, 1.5)",
            "TypeError: pow() 3rd argument not allowed unless all arguments are integers",
        ),
        ("pow(1j, 2, 3)", "ValueError: complex modulo"),
        (
            "pow(N(), 2)",
            "TypeError: unsupported operand type(s) for ** or pow(): 'N' and 'int'",
        ),
        (
            "'a' ** 2",
            "TypeError: unsupported operand type(s) for ** or pow(): 'str' and 'int'",
        ),
        (
            "x = 'a'\nx **= 2",
            "TypeError: unsupported operand type(s) for **=: 'str' and 'int'",
        ),
    ] {
        let src = format!("{cls}{src}");
        assert_eq!(eval_str(&src).expect_err(&src), want, "{src}");
    }
}

/// The result checks CPython's slot wrappers make on a user dunder: `__bool__`
/// must return a `bool` (`1` is refused), `__format__` a `str`, and `bytes(x)`
/// consults `__bytes__`, which must return `bytes`.
#[test]
fn bool_format_and_bytes_dunders_are_called_and_checked() {
    let cls = "class B1:\n    def __bool__(s): return 1\n\
               class F:\n    def __format__(s, spec): return 5\n\
               class By:\n    def __bytes__(s): return b'by'\n\
               class BadBy:\n    def __bytes__(s): return 'no'\n";
    assert_eq!(g(&format!("{cls}x = bytes(By())"), "x"), "b'by'");
    for (src, want) in [
        (
            "bool(B1())",
            "TypeError: B1.__bool__() must return a bool, not int",
        ),
        (
            "not B1()",
            "TypeError: B1.__bool__() must return a bool, not int",
        ),
        (
            "1 if B1() else 2",
            "TypeError: B1.__bool__() must return a bool, not int",
        ),
        (
            "format(F())",
            "TypeError: F.__format__() must return a str, not int",
        ),
        (
            "f'{F()}'",
            "TypeError: F.__format__() must return a str, not int",
        ),
        (
            "bytes(BadBy())",
            "TypeError: BadBy.__bytes__() must return a bytes, not str",
        ),
        (
            "bytes(By(), 'utf-8')",
            "TypeError: encoding without a string argument",
        ),
    ] {
        let src = format!("{cls}{src}");
        assert_eq!(eval_str(&src).expect_err(&src), want, "{src}");
    }
}

// `type_repr` / `object_repr` qualify a class by its own `__module__` — a class
// body that sets `__module__` reprs under that module, and `builtins` is
// dropped — rather than prefixing every program-defined class with
// `__main__.`. Expected tuple produced by python3.14.
#[test]
fn a_class_reprs_under_its_own_module() {
    assert_eq!(
        g(
            "class Q:\n\
             \x20   __module__ = 'zz'\n\
             class B:\n\
             \x20   __module__ = 'builtins'\n\
             class M: pass\n\
             x = (repr(Q), repr(Q()).split(' object')[0], repr(B), repr(B()).split(' object')[0], repr(M))",
            "x"
        ),
        "(\"<class 'zz.Q'>\", '<zz.Q', \"<class 'B'>\", '<B', \"<class '__main__.M'>\")"
    );
}

// Every construct whose operands used to ride in one u8 `argc` accepts more
// than 255 of them, as CPython does: a call's positional and keyword
// arguments, a `{**a, …}` display, a `def`/`lambda` with that many defaults, a
// class header's keywords, and a class/mapping pattern's keys. Expected values
// are CPython 3.14's.
#[test]
fn more_than_255_operands_are_accepted_everywhere() {
    let join = |n: usize, f: &dyn Fn(usize) -> String| (0..n).map(f).collect::<Vec<_>>().join(", ");
    let pos = join(300, &|i| i.to_string());
    let kws = join(200, &|i| format!("k{i}={i}"));
    let src = [
        "def f(*a, **k): return (len(a), sum(a), len(k), sum(k.values()))".to_string(),
        format!("r1 = f({pos})"),
        "class O:\n    def m(self, *a, **k): return (len(a), a[-1], sorted(k)[:2])".to_string(),
        format!("r2 = O().m({pos}, {kws})"),
        format!("r3 = f({kws})"),
        format!(
            "a = {{'x': 1}}\nd = {{**a, {}, **{{'y': 2}}}}",
            join(150, &|i| format!("'e{i}': {i}"))
        ),
        "r4 = (len(d), d['x'], d['e149'], d['y'], list(d)[:3])".to_string(),
        format!(
            "def g({}, *, {}): return p0 + p259 + q9",
            join(260, &|i| format!("p{i}={i}")),
            join(10, &|i| format!("q{i}={i}"))
        ),
        "r5 = (g(), g(p259=1000), len(g.__defaults__), len(g.__kwdefaults__))".to_string(),
        format!(
            "lam = lambda {}: p0 + p259",
            join(260, &|i| format!("p{i}={i}"))
        ),
        "r6 = (lam(), lam(p0=5))".to_string(),
        "class S:\n    def __init_subclass__(cls, **kw): cls.n = len(kw)".to_string(),
        format!("class T(S, {}): pass", join(140, &|i| format!("c{i}={i}"))),
        "class P:\n    def __init__(self):\n        for i in range(260): setattr(self, f'a{i}', i)"
            .to_string(),
        format!(
            "match P():\n    case P({}):\n        r7 = (v0, v259)",
            join(260, &|i| format!("a{i}=v{i}"))
        ),
        format!(
            "match {{{}}}:\n    case {{{}, **rest}}:\n        r8 = sorted(rest)[:2]",
            join(300, &|i| format!("'m{i}': {i}")),
            join(260, &|i| format!("'m{i}': _"))
        ),
        "x = (r1, r2, r3, r4, r5, r6, T.n, r7, r8)".to_string(),
    ]
    .join("\n");
    assert_eq!(
        g(&src, "x"),
        "((300, 44850, 0, 0), (300, 299, ['k0', 'k1']), (0, 0, 200, 19900), \
         (152, 1, 149, 2, ['x', 'e0', 'e1']), (268, 1009, 260, 10), (259, 264), 140, \
         (0, 259), ['m260', 'm261'])"
    );
}

// PEP 649: a function's annotations are evaluated on the first
// `__annotations__` read, not at `def` time — an unresolvable name raises its
// `NameError` there (and on every read until it resolves), then the dict is
// cached; `__annotate__(1)` evaluates afresh. Expected values are CPython 3.14's.
#[test]
fn function_annotations_are_evaluated_lazily() {
    let src = "log = []\n\
               def g(x) -> NotYet: ...\n\
               def h(x: log.append('side')): pass\n\
               log.append('defined')\n\
               try:\n    g.__annotations__\n\
               except NameError as e:\n    log.append(str(e))\n\
               try:\n    g.__annotate__(1)\n\
               except NameError as e:\n    log.append(str(e))\n\
               NotYet = int\n\
               a = g.__annotations__\n\
               log.append(h.__annotations__)\n\
               class K:\n    def m(self, a: Later) -> None: pass\n\
               try:\n    K().m.__annotations__\n\
               except NameError as e:\n    log.append(str(e))\n\
               Later = float\n\
               def w(x: int): pass\n\
               w.__annotations__ = {'z': 1}\n\
               def u(x): pass\n\
               x = (log, a, a is g.__annotations__, g.__annotate__(1) is a,\n\
               \x20    K().m.__annotations__, w.__annotations__, w.__annotate__,\n\
               \x20    u.__annotations__, u.__annotate__)";
    assert_eq!(
        g(src, "x"),
        "(['defined', \"name 'NotYet' is not defined\", \"name 'NotYet' is not defined\", \
         'side', {'x': None}, \"name 'Later' is not defined\"], \
         {'return': <class 'int'>}, True, False, \
         {'a': <class 'float'>, 'return': None}, {'z': 1}, None, {}, None)"
    );
}

// PEP 695 `type` aliases: a lazily evaluated `typing.TypeAliasType` whose
// value is computed on the first `__value__` read (so it may refer to itself
// or to a later name), with real type parameters for the generic form.
// Expected values are CPython 3.15's, which names an alias by its qualified
// name, and by its module too inside another type.
#[test]
fn type_alias_statement_builds_a_lazy_type_alias_type() {
    let src = "log = []\n\
               type Alias = list[int]\n\
               type Rec = list[Rec] | int\n\
               type Later = Undefined\n\
               try:\n    Later.__value__\n\
               except NameError as e:\n    log.append(str(e))\n\
               Undefined = str\n\
               type G[T, *Ts, **P] = dict[T, P]\n\
               type C[T] = T | None\n\
               def f():\n    type Local = int\n    return Local\n\
               class K:\n    type Inner = float\n\
               for bad in ('Alias[int]', 'Alias()'):\n\
               \x20   try:\n        eval(bad)\n\
               \x20   except TypeError as e:\n        log.append(str(e))\n\
               kinds = [type(p).__name__ for p in G.__type_params__]\n\
               type = 5\n\
               x = (log, repr(Alias), Alias.__name__, Alias.__value__, Alias.__module__,\n\
               \x20    Alias.__type_params__, repr(Rec.__value__), Later.__value__,\n\
               \x20    G.__type_params__, kinds,\n\
               \x20    repr(G.__value__), repr(G[int]), repr(C[int]), repr(C.__value__),\n\
               \x20    f(), f().__value__, K.Inner.__value__, repr(Alias | None),\n\
               \x20    Alias.__class__.__name__, {Alias: 1}[Alias], type)";
    assert_eq!(
        g(src, "x"),
        "([\"name 'Undefined' is not defined\", 'Only generic type aliases are subscriptable', \
         \"'typing.TypeAliasType' object is not callable\"], 'Alias', 'Alias', list[int], \
         '__main__', (), 'list[__main__.Rec] | int', <class 'str'>, (T, Ts, P), \
         ['TypeVar', 'TypeVarTuple', 'ParamSpec'], 'dict[T, P]', '__main__.G[int]', \
         '__main__.C[int]', 'T | None', f.<locals>.Local, <class 'int'>, <class 'float'>, \
         '__main__.Alias | None', \
         'TypeAliasType', 1, 5)"
    );
}

// A native `type` alias is an instance of CPython's `typing.TypeAliasType`
// when `typing` is served by the bridge, as `isinstance` answers in CPython.
#[cfg(feature = "stdlib-ffi")]
#[test]
fn type_alias_is_an_instance_of_bridged_type_alias_type() {
    assert_eq!(
        g(
            "import typing\ntype A = int\nx = isinstance(A, typing.TypeAliasType)",
            "x"
        ),
        "True"
    );
}

/// Set iteration order where CPython presizes the table in one step rather than
/// growing it insert by insert: a constant display (`BUILD_SET 0; LOAD_CONST
/// frozenset; SET_UPDATE`), `set(s)`/`frozenset(s)`/`.copy()`/`|`/`|=`/
/// `.update()` of a set, `set(dict)`, and a starred display's spreads. A
/// display that is merely ITERATED (`for x in {…}`) is the folded frozenset
/// itself, built one element at a time. Numbers and tuples of numbers have
/// reproducible hashes; the order of each is CPython 3.14's.
#[test]
fn set_layout_follows_cpythons_presizing_merges() {
    assert_eq!(
        g(
            "s5 = {1, 2, 3, 10, 20}\n\
             x = (s5, list({100, 200, 300, 400, 500, 600}), [x for x in {100, 200, 300, 400, 500, 600}])",
            "x"
        ),
        "({1, 2, 3, 20, 10}, [400, 100, 500, 200, 600, 300], [100, 200, 300, 400, 500, 600])"
    );
    // A non-constant element keeps `BUILD_SET n`; a starred display builds its
    // leading run, then merges each spread.
    assert_eq!(
        g(
            "s5 = {1, 2, 3, 10, 20}\nv = 600\n\
             x = (list({100, 200, 300, 400, 500, v}), {*s5}, {1, 2, 3, *[10, 20]}, {1, 2, 3, 10, 20, *[]})",
            "x"
        ),
        "([100, 200, 300, 400, 500, 600], {1, 2, 3, 20, 10}, {1, 2, 3, 10, 20}, {1, 2, 3, 20, 10})"
    );
    assert_eq!(
        g(
            "t = set()\nfor v in [1, 2, 3, 10, 20]:\n    t.add(v)\n\
             x = (t, set(t), frozenset(t), t.copy(), t | set(), set(t) | t, set({1: 0, 2: 0, 3: 0, 10: 0, 20: 0}))",
            "x"
        ),
        "({1, 2, 3, 10, 20}, {1, 2, 3, 20, 10}, frozenset({1, 2, 3, 20, 10}), {1, 2, 3, 20, 10}, \
         {1, 2, 3, 20, 10}, {1, 2, 3, 10, 20}, {1, 2, 3, 20, 10})"
    );
    assert_eq!(
        g(
            "a = {1, 2, 3}\na |= {10, 20, 40, 80, 160}\nb = {1, 2, 3}\nb.update({10, 20, 40, 80, 160}, {7, 15})\n\
             x = (a, b, {-1, -2, 2**64, 7, 15, 31, 63}, {1.5, 2.5, 0.5, 3.25, -1.5}, \
             {(1, 2), (3, 4), (5, 6), (7, 8), (9, 10)})",
            "x"
        ),
        "({160, 1, 2, 3, 40, 10, 80, 20}, {160, 1, 2, 3, 7, 40, 10, 15, 80, 20}, \
         {-1, 7, 18446744073709551616, 31, 63, -2, 15}, {0.5, 1.5, 2.5, 3.25, -1.5}, \
         {(9, 10), (1, 2), (3, 4), (5, 6), (7, 8)})"
    );
}

/// `&`, `-` and `^` build their result the way `setobject.c` does — `&` walks
/// the smaller set in iteration order, `-` walks `a` (when `a` is not over four
/// times `b`'s size), `^` merges a copy of `b` and walks `a` — and `&=` takes
/// the body of `s & t`. `set.pop()` takes the first element in iteration order.
/// Orders are CPython 3.14's.
#[test]
fn set_algebra_results_iterate_in_cpythons_order() {
    assert_eq!(
        g(
            "a = set([286, 399, 238, 231, 260, 300, 97, 94, 262, 243, 322, 314, 95, 48])\n\
             b = set([155, 72, 46, 275, 355, 324, 21, 304, 202, 231, 334, 378, 315, 332])\n\
             c = set(a)\nc &= {95, 48, 94, 97, 1000}\n\
             x = (list(a & b), list(a - b), list(a ^ b), list(c), set([1, 300, 5, 77]).pop())",
            "x"
        ),
        "([231], [97, 322, 260, 262, 300, 238, 399, 48, 243, 95, 314, 94, 286], \
         [260, 262, 399, 275, 21, 155, 286, 300, 46, 304, 48, 314, 315, 322, 324, 72, 202, 332, 334, \
         94, 95, 97, 355, 238, 243, 378], [48, 97, 94, 95], 1)"
    );
}

// `dict_keys`/`dict_items` carry their own number slots (`dictviews_or`,
// `_PyDictView_Intersect`, ...), which take ANY iterable on either side and
// always build a plain `set`; `set`'s slots decline a non-set operand, so
// `{1} | [1]` is a TypeError while `range(3) - d.keys()` is a set. A keys or
// items membership test is a dict lookup, so an unhashable key is named as a
// dict key.
#[test]
fn dict_view_set_operators_take_any_iterable_while_set_operators_refuse_one() {
    let src = r#"def e(f):
    try:
        return f()
    except TypeError as ex:
        return str(ex)
d = {1: 2, 3: 4}
x = [
    sorted(d.keys() | range(3)), sorted(range(3) - d.keys()), sorted(d.keys() ^ (5, 1)),
    sorted(d.keys() & iter([3, 9])), sorted(d.items() & [(1, 2), (3, 5), [], 7]),
    sorted(d.items() ^ {3: 4, 5: 6}.items()), type(frozenset({1}) | d.keys()).__name__,
    e(lambda: d.keys() | 1), e(lambda: 1 - d.keys()), e(lambda: d.values() | [1]),
    e(lambda: {1} | [1]), e(lambda: [1] & {1}), e(lambda: frozenset() ^ (1,)), e(lambda: {1} - [1]),
    e(lambda: [] in d.keys()), e(lambda: ([], 1) in d.items()), e(lambda: d.keys() & [[]]),
]
"#;
    assert_eq!(
        g(src, "x"),
        r#"[[0, 1, 2, 3], [0, 2], [3, 5], [3], [(1, 2)], [(1, 2), (5, 6)], 'set', "'int' object is not iterable", "'int' object is not iterable", "unsupported operand type(s) for |: 'dict_values' and 'list'", "unsupported operand type(s) for |: 'set' and 'list'", "unsupported operand type(s) for &: 'list' and 'set'", "unsupported operand type(s) for ^: 'frozenset' and 'tuple'", "unsupported operand type(s) for -: 'set' and 'list'", "cannot use 'list' as a dict key (unhashable type: 'list')", "cannot use 'list' as a dict key (unhashable type: 'list')", "cannot use 'list' as a dict key (unhashable type: 'list')"]"#
    );
}

// The unsupported-operand message names the operator glyph, as
// `binop_type_error` does, never an internal family name.
#[test]
fn bitwise_operator_typeerror_names_the_operator() {
    let src = r#"def e(f):
    try:
        return f()
    except TypeError as ex:
        return str(ex)
x = [e(lambda: [1] | [2]), e(lambda: 1.0 & 2), e(lambda: 'a' ^ 'b'), e(lambda: [1] << 1), e(lambda: {} >> 1)]
"#;
    assert_eq!(
        g(src, "x"),
        r#"["unsupported operand type(s) for |: 'list' and 'list'", "unsupported operand type(s) for &: 'float' and 'int'", "unsupported operand type(s) for ^: 'str' and 'str'", "unsupported operand type(s) for <<: 'list' and 'int'", "unsupported operand type(s) for >>: 'dict' and 'int'"]"#
    );
}

// `set_symmetric_difference_update_impl`: a non-set iterable becomes a set
// before it is walked (a repeated element toggles once), and the set itself
// clears.
#[test]
fn symmetric_difference_update_makes_the_argument_a_set_first() {
    let src = r#"a = {1}
a.symmetric_difference_update([2, 2])
b = {1, 2}
b.symmetric_difference_update(b)
c = {1, 2}
c.symmetric_difference_update({2: 0, 3: 0})
x = [a, b, c, {1}.symmetric_difference([2, 2])]
"#;
    assert_eq!(g(src, "x"), r#"[{1, 2}, set(), {1, 3}, {1, 2}]"#);
}

// The inner name is the `tp_name` that failed to hash (`collections.deque`,
// the bare `Counter` of the pure-Python class, a list subclass's own name); the
// outer one is `%T`, fully qualified by module.
#[test]
fn unhashable_message_names_the_type_as_cpython_does() {
    let src = r#"import collections
def e(f):
    try:
        return f()
    except TypeError as ex:
        return str(ex)
class L(list): pass
x = [e(lambda: {collections.deque()}), e(lambda: hash(collections.OrderedDict())),
     e(lambda: {collections.Counter(): 1}), e(lambda: hash(collections.defaultdict(int))),
     e(lambda: {L()}), e(lambda: hash(L())), e(lambda: {(L(),): 1})]
"#;
    assert_eq!(
        g(src, "x"),
        r#"["cannot use 'collections.deque' as a set element (unhashable type: 'collections.deque')", "unhashable type: 'collections.OrderedDict'", "cannot use 'collections.Counter' as a dict key (unhashable type: 'Counter')", "unhashable type: 'collections.defaultdict'", "cannot use 'L' as a set element (unhashable type: 'L')", "unhashable type: 'L'", "cannot use 'tuple' as a dict key (unhashable type: 'L')"]"#
    );
}

// `dictkeys_contains`/`dictitems_contains` look the key up in the dict, so a
// user-hashed key collapses onto the dict's own key as it does for `k in d`;
// the view set operators test membership the same way.
#[test]
fn dict_view_membership_resolves_a_user_hashed_key() {
    let src = r#"class P:
    def __init__(s, v): s.v = v
    def __hash__(s): return hash(s.v)
    def __eq__(s, o): return isinstance(o, P) and s.v == o.v
d = {P(1): 0, P(2): 5}
x = (P(2) in d.keys(), (P(2), 5) in d.items(), (P(2), 4) in d.items(), P(3) in d.keys(),
     sorted((k.v, w) for k, w in d.items() ^ {P(2): 6}.items()), sorted(k.v for k in d.keys() & [P(2), P(7)]))
"#;
    assert_eq!(
        g(src, "x"),
        r#"(True, True, False, False, [(1, 0), (2, 5), (2, 6)], [2])"#
    );
}

/// `BaseException.add_note` / `with_traceback` are inherited by a user exception
/// class, as CPython's are: `add_note` appends to `__notes__` IN PLACE (the list
/// keeps its identity), rejects a non-`str` note with argument clinic's message,
/// refuses a `__notes__` that is not a list, and is reachable as a bound method
/// (`getattr(e, 'add_note')`, as `pickle.py` reaches it). Expected values are
/// python3.14's.
#[test]
fn user_exception_inherits_add_note_and_with_traceback() {
    let src = "\
class E(Exception): pass
class F(ValueError): pass
e = E('a'); e.add_note('n1'); n = e.__notes__; e.add_note('n2')
f = F(); f.add_note('z')
g = KeyError(1); g.add_note('k'); m = g.__notes__; g.add_note('j')
bad = []
for note in (1, None):
    try: E().add_note(note)
    except TypeError as x: bad.append(str(x))
h = E(); h.__notes__ = ()
try: h.add_note('q')
except TypeError as x: bad.append(str(x))
eb = E('b'); add = getattr(eb, 'add_note'); add('w')
x = (e.__notes__, n is e.__notes__, f.__notes__, f.with_traceback(None) is f,
     g.__notes__, m is g.__notes__, bad, eb.__notes__)
";
    assert_eq!(
        g(src, "x"),
        "(['n1', 'n2'], True, ['z'], True, ['k', 'j'], True, \
         ['add_note() argument must be str, not int', \
         'add_note() argument must be str, not None', \
         'Cannot add note: __notes__ is not a list'], ['w'])"
    );
}

/// An inherited `object` slot read off an instance is a BOUND method that can be
/// called later — `copy` and `pickle` do `r = getattr(obj, '__reduce_ex__')`
/// and then `r(proto)`; the bound form used to be an uncallable `method-wrapper`.
/// Expected values are python3.14's.
#[test]
fn bound_object_slots_read_off_an_instance_are_callable() {
    let src = "\
class P: pass
p = P(); p.x = 1
r = getattr(p, '__reduce_ex__')
init, eq, ne, setattr_, delattr_, getattribute = p.__init__, p.__eq__, p.__ne__, p.__setattr__, p.__delattr__, p.__getattribute__
setattr_('y', 2); had = p.y; delattr_('y')
x = (r(2)[0].__name__, r(2)[1][0] is P, p.__reduce__()[0].__name__, init(), eq(p), eq(1), ne(p),
     had, hasattr(p, 'y'), getattribute('x'), p.__format__('') == str(p), 'x' in p.__dir__())
";
    assert_eq!(
        g(src, "x"),
        "('__newobj__', True, '_reconstructor', None, True, NotImplemented, False, 2, False, 1, True, True)"
    );
}

/// A NaN is an object with an identity of its own. `PyObject_RichCompareBool`
/// shortcuts on identity before `==`, so one shared NaN compares equal to itself
/// inside a container and is found by `in`/`count`/`index`/`remove`, while two
/// NaNs `float('nan')` made separately are different objects — as is every NaN
/// arithmetic produces (`inf - inf`, `n + 1`), which still `is` itself once bound.
/// Expected values are python3.14's.
#[test]
fn a_nan_is_an_object_with_an_identity() {
    let src = "\
import math
n = float('nan')
shared = ([n] == [n], (n,) == (n,), n in [n], [n].count(n), [n].index(n), {'a': n} == {'a': n},
          n is n, n == n)
fresh = (float('nan') is float('nan'), [float('nan')] == [float('nan')],
         float('nan') in {n: 1}, n in {n: 1}, len({float('nan'), float('nan')}), len({n, n}))
consts = (math.nan is math.nan, [math.nan] == [math.nan], math.nan is float('nan'))
inf = float('inf')
y = inf - inf
computed = (y is y, [y] == [y], [inf - inf] == [inf - inf], (n + 1) is n, [n + 1] == [n * 2],
            abs(n) is n, math.fabs(n) is n, math.copysign(n, 1) is n, max(n, 1.0) is n)
L = [n]; L.remove(n)
x = (shared, fresh, consts, computed, L)
";
    assert_eq!(
        g(src, "x"),
        "((True, True, True, 1, 0, True, True, False), (False, False, False, True, 2, 1), \
         (True, True, False), (True, True, False, False, False, False, False, False, True), [])"
    );
}

/// A NaN's identity lives in its bits, which never leave the process: packed or
/// handed to CPython, `float('nan')` is CPython's own `Py_NAN` (sign kept), a NaN
/// read from bytes with a payload of its own writes the same bytes back (and its
/// payload propagates through arithmetic as in CPython), and a CPython NaN read
/// twice — `json`'s single `NaN` constant — is one object.
/// Expected values are python3.14's.
#[test]
fn a_nan_keeps_its_bytes_and_identity_across_the_bridge() {
    let src = "\
import struct, json
n = float('nan')
p = lambda f: struct.pack('<d', f).hex()
s = struct.unpack('<d', bytes.fromhex('010000000000f47f'))[0]
a, b = json.loads('[NaN, NaN]')
x = (p(n), p(-n), p(float('-nan')), p(n * 2), p(float('NaN')),
     p(s), p(s + 1), p(-s), struct.pack('<f', n).hex(), struct.pack('<e', n).hex(),
     a is b, [a] == [b], json.loads(json.dumps([n]))[0] is n)
";
    assert_eq!(
        g(src, "x"),
        "('000000000000f87f', '000000000000f8ff', '000000000000f8ff', '000000000000f87f', \
         '000000000000f87f', '010000000000f47f', '010000000000fc7f', \
         '010000000000f4ff', '0000c07f', '007e', True, True, False)"
    );
}

/// A memoryview has no `nb_bool`: its truthiness is `memory_length`, which
/// refuses a released view, so every truth test raises — `bool()`, a condition,
/// `not`, `and`/`or`, `any`/`all`, `filter`. Expected values are python3.14's.
#[test]
fn the_truth_of_a_released_memoryview_raises() {
    let src = "\
m = memoryview(b'ab'); m.release()
def t(f):
    try:
        return f()
    except ValueError as e:
        return str(e)
def loop():
    while m:
        return 1
x = (t(lambda: bool(m)), t(lambda: 1 if m else 0), t(lambda: not m), t(lambda: m and 1),
     t(lambda: m or 1), t(lambda: any([m])), t(lambda: all([m])), t(lambda: list(filter(None, [m]))),
     t(loop), t(lambda: [1 for _ in [1] if m]), bool(memoryview(b'')), bool(memoryview(b'a')))
";
    let msg = "'operation forbidden on released memoryview object'";
    assert_eq!(
        g(src, "x"),
        format!("({}, False, True)", [msg; 10].join(", "))
    );
}

/// `filter` and the predicate itertools test each value with
/// `PyObject_IsTrue`, so a `__bool__` decides (and its exception propagates)
/// rather than every instance counting as true. Expected values are python3.14's.
#[test]
fn filter_and_the_predicate_itertools_honor_bool() {
    let src = "\
import itertools
class F:
    def __bool__(self): return False
class E:
    def __bool__(self): raise KeyError('boom')
def raised(f):
    try:
        return f()
    except KeyError as e:
        return repr(e)
x = (list(filter(None, [F(), 1])), list(filter(lambda v: v, [F()])),
     [type(v).__name__ for v in itertools.filterfalse(None, [F(), 1])], list(itertools.compress([1, 2], [F(), 1])),
     list(itertools.takewhile(lambda v: F(), [1, 2])), list(itertools.dropwhile(lambda v: F(), [1, 2])),
     raised(lambda: list(filter(None, [E()]))))
";
    assert_eq!(
        g(src, "x"),
        "([1], [], ['F'], [2], [], [1, 2], \"KeyError('boom')\")"
    );
}

#[test]
fn asynchronous_generator_expressions() {
    // An `async for` or an `await` in a generator expression makes it an
    // asynchronous generator expression: calling it builds an async generator
    // (not awaited), and it is legal inside a plain `def` too.
    assert_eq!(
        g(
            "import asyncio\nasync def ag():\n    for i in range(3):\n        yield i\nasync def one(v):\n    return v\ndef plain():\n    return (await one(y) for y in range(2))\nasync def main():\n    g1 = (x * 2 async for x in ag())\n    g2 = (await one(x) for x in range(3))\n    return (type(g1).__name__, [x async for x in g1], [x async for x in g2], [x async for x in plain()])\nr = asyncio.run(main())",
            "r"
        ),
        "('async_generator', [0, 2, 4], [0, 1, 2], [0, 1])"
    );
}

/// PEP 682's `z` flag drops the `-` from a float that ROUNDS to zero, in every
/// float presentation type and in both parts of a complex; an int or str
/// formatted as itself refuses it. The corpus cannot carry this (the flag is
/// 3.11+ and the corpus is held to 3.9), so it is pinned here; expectations
/// measured against CPython 3.14.8.
#[test]
fn the_z_flag_coerces_a_rounded_negative_zero() {
    assert_eq!(
        g(
            "x = [format(-0.0001, 'z.1f'), format(-0.0, 'z'), format(-0.0, '+z.2f'), \
             format(-1e-9, 'z.3e'), format(-0.0, 'z%'), format(-0.4, 'z.0f'), \
             format(1, 'z.1f'), format(float('-inf'), 'z'), format(-0.001, 'z.1g'), \
             format(-0.0-0.0001j, 'z.2f'), format(-0.0, 'z#.0f')]",
            "x"
        ),
        "['0.0', '0.0', '+0.00', '-1.000e-09', '0.000000%', '0', '1.0', '-inf', \
         '-0.001', '0.00+0.00j', '0.']"
    );
    assert_eq!(
        pythonrs::eval_str("format(1, 'z')").unwrap_err(),
        "ValueError: Negative zero coercion (z) not allowed in integer format specifier"
    );
    assert_eq!(
        pythonrs::eval_str("format('a', 'z')").unwrap_err(),
        "ValueError: Negative zero coercion (z) not allowed in string format specifier"
    );
}

/// A `dict()`/`dict.update()` pair element that cannot be iterated is CPython
/// 3.14's `TypeError: object is not iterable` (3.13 and earlier said `cannot
/// convert dictionary update sequence element #0 to a sequence`), which is why
/// this lives here rather than in the version-spanning corpus.
#[test]
fn a_non_iterable_dict_pair_element_is_refused_with_the_3_14_wording() {
    assert_eq!(
        pythonrs::eval_str("dict([1])").unwrap_err(),
        "TypeError: object is not iterable"
    );
    assert_eq!(
        pythonrs::eval_str("{}.update([None])").unwrap_err(),
        "TypeError: object is not iterable"
    );
}

/// 3.14's mixed-mode complex arithmetic (C11 Annex G): a real operand is not
/// promoted to `complex` before `+ - * /`, so no `±0.0 * x` term flips the sign
/// of a zero; an infinity that computes as nan+nanj is recovered; and `**`
/// reports `complex_pow`'s `EDOM`/`ERANGE`. 3.13 and earlier promote, which is
/// why this is pinned here rather than in the version-spanning corpus;
/// expectations measured against CPython 3.14.8.
#[test]
fn complex_arithmetic_does_not_promote_a_real_operand() {
    assert_eq!(
        g(
            "x = [complex(0.0, 0.0) * -1, -0.0 - 0j, 0.0 + (-0.0j), (-0.0) * (1 + 0j), \
             3 - (1 - 0j), 2 / (1 + 1j), (1 + 2j) ** -3, \
             1 / complex(float('inf'), float('nan')), \
             complex(float('inf'), float('nan')) * (1 + 1j)]",
            "x"
        ),
        "[(-0-0j), (-0-0j), -0j, (-0-0j), (2+0j), (1-1j), (-0.08800000000000001+0.016j), \
         -0j, (inf+infj)]"
    );
    for (src, err) in [
        (
            "0j ** -1",
            "ZeroDivisionError: zero to a negative or complex power",
        ),
        (
            "complex('inf') ** 2",
            "OverflowError: complex exponentiation",
        ),
        (
            "(1e200 + 1j) ** 2.5",
            "OverflowError: complex exponentiation",
        ),
        ("(1 + 2j) / 0.0", "ZeroDivisionError: division by zero"),
    ] {
        assert_eq!(pythonrs::eval_str(src).unwrap_err(), err, "for {src}");
    }
}

// Builtins that take keywords check their names and bind them: an unknown name
// is Argument Clinic's "unexpected keyword argument", and `eval`/`exec` take
// their namespaces by keyword (3.13+). Each was dropped or ignored before.
// Expected value: CPython 3.14's output for the same program.
#[test]
fn builtin_keywords_are_checked_and_bound() {
    let src = r#"
def r(f):
    try:
        return repr(f())
    except TypeError as e:
        return str(e)
x = [r(lambda: print(1, flush=1, x=2, sep=3)), r(lambda: open('/dev/null', y=1)),
     r(lambda: property(x=1)), r(lambda: eval('1', x=1)),
     r(lambda: eval('x', globals={'x': 1})), r(lambda: eval('x', {}, locals={'x': 2})),
     r(lambda: eval('x', {'x': 1}, globals={})), r(lambda: exec('y = 1', globals={}))]
"#;
    assert_eq!(
        g(src, "x"),
        r#"["print() got an unexpected keyword argument 'x'", "open() got an unexpected keyword argument 'y'", "property() got an unexpected keyword argument 'x'", "eval() got an unexpected keyword argument 'x'", '1', '2', "argument for eval() given by name ('globals') and position (2)", 'None']"#
    );
}

// Bignum base: `int ** int` stays exact (it took the float route), and a
// non-finite float base does not become a complex result.
#[test]
fn int_pow_is_exact_for_bignum_operands() {
    assert_eq!(
        g("x = (10**20) ** 2", "x"),
        "10000000000000000000000000000000000000000"
    );
    assert_eq!(g("x = len(str((2**100 + 1) ** 32))", "x"), "964");
    assert_eq!(g("x = (-float('inf')) ** 0.5", "x"), "inf");
}

// `return` in `finally` discards the exception passing through it, and a
// `global` declaration never resolves to an enclosing function's local.
#[test]
fn finally_return_swallows_and_global_skips_enclosing_locals() {
    assert_eq!(
        g(
            "def f():\n    try:\n        raise KeyError('k')\n    finally:\n        return 'ok'\nx = f()",
            "x"
        ),
        "'ok'"
    );
    assert_eq!(
        g(
            "def outer():\n    gl = 1\n    def bump():\n        global gl\n        gl += 1\n    try:\n        bump()\n    except NameError:\n        return 'NameError'\nx = outer()",
            "x"
        ),
        "'NameError'"
    );
}

// Two classes that share a name are two types.
#[test]
fn classes_reusing_a_name_stay_distinct() {
    let src = "def mk(n):\n    class P:\n        def who(self): return n\n    return P\n\
               A, B = mk(1), mk(2)\n\
               x = (A is B, A().who(), B().who(), isinstance(B(), A), type(B()) is B, B.__name__)";
    assert_eq!(g(src, "x"), "(False, 1, 2, False, True, 'P')");
}

// Iteration over a user iterator is lazy: a `break` leaves the rest unread.
#[test]
fn for_loop_over_user_iterator_is_lazy() {
    let src = "class It:\n    def __init__(self): self.i = 0\n    def __iter__(self): return self\n    def __next__(self):\n        self.i += 1\n        return self.i\n\
               it = It()\nfor v in it:\n    if v >= 3: break\n\
               x = (it.i, any(v > 2 for v in It()), 4 in It())";
    assert_eq!(g(src, "x"), "(3, True, True)");
}

/// `python -c src`: its stdout.
fn run_stdout(src: &str) -> String {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_python"))
        .args(["-c", src])
        .output()
        .expect("spawn python");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// PEP 563 (`from __future__ import annotations`): annotations are stored as
/// the text CPython's `ast_unparse.c` writes for them and never evaluated, so
/// a forward reference neither fails nor drops a field. A function keeps the
/// strings in its annotate function; a module and a class body store them in
/// an eager `__annotations__` dict (names mangled, nested blocks included), and
/// `dataclasses` reads the strings as field types. Expected output is CPython
/// 3.14.8's.
#[test]
fn future_annotations_are_stored_as_strings() {
    assert_eq!(
        run_stdout(
            r##"from __future__ import annotations
import sys, dataclasses
x: int = 1
y: "Later"
if x:
    z: Undefined[1]
class C:
    a: Node | None
    b: list[Later] = 2
    __p: int
def f(a: int, *args: tuple[()], b: dict[str, Later] = 1, **kw: dict) -> Node: pass
@dataclasses.dataclass
class Node:
    left: Node | None = None
    val: int = 0
print(f.__annotations__)
print(C.__annotations__, C.b)
print(__annotations__)
print(sys.modules[__name__].__annotations__ is __annotations__)
print(Node(val=3), [fl.type for fl in dataclasses.fields(Node)])
print((lambda: 0).__annotations__)
"##
        ),
        r##"{'a': 'int', 'args': 'tuple[()]', 'b': 'dict[str, Later]', 'kw': 'dict', 'return': 'Node'}
{'a': 'Node | None', 'b': 'list[Later]', '_C__p': 'int'} 2
{'x': 'int', 'y': "'Later'", 'z': 'Undefined[1]'}
True
Node(left=None, val=3) ['Node | None', 'int']
{}
"##
    );
}

/// The annotation text `ast_unparse.c` writes: parentheses from precedence
/// (`2 ** (-1)`, `(-1) ** 2`, `(a | b) & c`), constants as their `repr` with an
/// infinity spelled `1e309`, `1 .real`, `lambda*a`, a lone generator argument
/// sharing the call's parentheses, a tuple subscript without parentheses, and
/// f-/t-strings rebuilt from their parts (`{x=}` as `x={x!r}`, a field opening
/// with a brace set off by a space, a t-string's top-level field as written).
#[test]
fn future_annotations_unparse_like_cpython() {
    assert_eq!(
        run_stdout(
            r##"exprs = r"""
int
list[int]
dict[str, list[int | None]]
"Later"
'it\'s'
"a\"b'c"
b'x\x00y'
1
-1
(-1) ** 2
-1 ** 2
2 ** -1
2 ** 3 ** 4
(2 ** 3) ** 4
1.5
1e400
-1e400
1j
1e400j
2.0j
1_000_000
0xff
123456789012345678901234567890
...
None
True
a and b or c
a and (b or c)
not a
not (a and b)
(not a) + 1
-(a + b)
~a
+a
a if b else c
(a if b else c) if d else e
a if (b if c else d) else e
lambda: 0
lambda x: x
lambda x, y=1, *a, z, w=2, **k: 0
lambda *a: 0
lambda *, k: 0
lambda a, /, b: 0
lambda a=1, /: 0
(lambda: 0)()
(lambda: 0).x
x.y.z
(1).real
1.5 .real
"s".upper
a[1:2]
a[1:2:3]
a[::]
a[:, 1]
a[1,]
a[()]
a[(1, 2)]
f(a, *b, c=1, **d)
f(x for x in y)
f((x for x in y), 1)
[x for x in y if z if w]
{x for x in y}
{k: v for k, v in y}
(x for x in y for z in w)
[x for x, in y]
[(a := 1) for x in y]
a < b <= c
a is not b
a not in b
a in (b, c)
(a < b) < c
a < (b < c)
{}
{1: 2, **a}
{1, 2}
[1, *a]
(1,)
(1, 2)
()
f"plain"
f"{x}"
f"{x!r}"
f"{x:>10}"
f"{x:{w}.{p}}"
f"{x=}"
f"{x = }"
f"a{{b}}c{d}"
f"{'q'}"
f"{ {1: 2} }"
f"{x!r:^{w}}"
f"\n{x}"
f"{x}" "y"
t"a{b}c"
t"{x!r:>4}"
t"{x=}"
a | b ^ c & d << e + f * g ** h
(a | b) & c
a - (b - c)
a - b - c
a / (b * c)
a @ b
a // b % c
a.b[c](d)
""".strip().splitlines()
for s in exprs:
    ns = {}
    exec("from __future__ import annotations\ndef f() -> " + s + ": pass\n", ns)
    print(ns['f'].__annotations__['return'])
"##
        ),
        r##"int
list[int]
dict[str, list[int | None]]
'Later'
"it's"
'a"b\'c'
b'x\x00y'
1
-1
(-1) ** 2
-1 ** 2
2 ** (-1)
2 ** 3 ** 4
(2 ** 3) ** 4
1.5
1e309
-1e309
1j
1e309j
2j
1000000
255
123456789012345678901234567890
...
None
True
a and b or c
a and (b or c)
not a
not (a and b)
(not a) + 1
-(a + b)
~a
+a
a if b else c
(a if b else c) if d else e
a if (b if c else d) else e
lambda: 0
lambda x: x
lambda x, y=1, *a, z, w=2, **k: 0
lambda*a: 0
lambda*, k: 0
lambda a, /, b: 0
lambda a=1, /: 0
(lambda: 0)()
(lambda: 0).x
x.y.z
1 .real
1.5.real
's'.upper
a[1:2]
a[1:2:3]
a[:]
a[:, 1]
a[1,]
a[()]
a[1, 2]
f(a, *b, c=1, **d)
f(x for x in y)
f((x for x in y), 1)
[x for x in y if z if w]
{x for x in y}
{k: v for k, v in y}
(x for x in y for z in w)
[x for x, in y]
[(a := 1) for x in y]
a < b <= c
a is not b
a not in b
a in (b, c)
(a < b) < c
a < (b < c)
{}
{1: 2, **a}
{1, 2}
[1, *a]
(1,)
(1, 2)
()
f'plain'
f'{x}'
f'{x!r}'
f'{x:>10}'
f'{x:{w}.{p}}'
f'x={x!r}'
f'x = {x!r}'
f'a{{b}}c{d}'
f"{'q'}"
f'{ {1: 2}}'
f'{x!r:^{w}}'
f'\n{x}'
f'{x}y'
t'a{b}c'
t'{x!r:>4}'
t'x={x!r}'
a | b ^ c & d << e + f * g ** h
(a | b) & c
a - (b - c)
a - b - c
a / (b * c)
a @ b
a // b % c
a.b[c](d)
"##
    );
}

/// `dict(globals(), **kw)` copies the module namespace: `globals()` is a
/// mapping, not a sequence of pairs.
#[test]
fn dict_of_a_module_namespace_is_a_mapping() {
    assert_eq!(
        g(
            "z = 1\nd = dict(globals(), a=2)\nx = (d['z'], d['a'], dict(vars(), q=3)['q'])",
            "x"
        ),
        "(1, 2, 3)"
    );
}

/// `asyncio.sleep` is a coroutine function (`async def sleep` in CPython):
/// its call is a coroutine `create_task` accepts, whose delay starts when it
/// runs; `asyncio.iscoroutine` answers for native coroutines and the
/// `Coroutine` protocol.
#[test]
fn asyncio_sleep_is_a_coroutine_function() {
    let src = r#"
import asyncio
async def co(): return 1
class C:
    def __await__(self): yield
    def send(self, v): pass
    def throw(self, *a): pass
    def close(self): pass
c = co()
def g(): yield
out = [asyncio.iscoroutine(c), asyncio.iscoroutine(C()), asyncio.iscoroutine(g()), asyncio.iscoroutine(1)]
c.close()
async def main():
    s = asyncio.sleep(0.01, 'early')
    kind = type(s).__name__
    t = asyncio.create_task(asyncio.sleep(0.02, 'late'))
    u = asyncio.create_task(s)
    return [kind, await t, await u, asyncio.sleep.__name__]
out += asyncio.run(main())
"#;
    assert_eq!(
        g(src, "out"),
        r#"[True, True, False, False, 'coroutine', 'late', 'early', 'sleep']"#
    );
}

/// `exec`/`eval` inside a generator or coroutine body: the body runs on a
/// frame stack of its own, which is set aside for a module-scope frame while
/// the code runs, and the caller's locals overlay a namespace-less call. A
/// globals dict gets `__builtins__`, as CPython inserts it.
#[test]
fn exec_and_eval_inside_generators_and_coroutines() {
    let src = r#"
import asyncio
def g(a):
    x = 1
    yield eval("a + x")
    d = {"k": 5, "x": x}
    exec("y = k + x", d)
    yield d["y"]
    yield eval("q", {"q": 3})
async def c(a):
    b = 3
    d = {}
    exec("def f(): return 7", d)
    return [eval("a * b"), d["f"](), sorted(locals())]
out = [list(g(2)), asyncio.run(c(2))]
d = {}; exec("", d); d2 = {}; eval("1", d2); gl = {}; lo = {}; exec("x = 1", gl, lo)
import builtins
out += [list(d), list(d2), list(gl), list(lo), d["__builtins__"] is builtins.__dict__]
"#;
    assert_eq!(
        g(src, "out"),
        r#"[[3, 6, 3], [6, 7, ['a', 'b', 'd']], ['__builtins__'], ['__builtins__'], ['__builtins__'], ['x'], True]"#
    );
}

/// A globals dict whose `__builtins__` is a dict of its own supplies the
/// builtins for the code run there; the builtins module or its dict is the
/// ordinary namespace.
#[test]
fn a_custom_builtins_dict_supplies_the_builtins() {
    let src = r#"
import builtins
out = [eval("len([1])", {"__builtins__": {"len": lambda x: 42}})]
try:
    eval("print", {"__builtins__": {}})
except NameError as e:
    out.append(str(e))
out += [eval("abs(-2)", {"__builtins__": builtins}), eval("abs(-3)", {"__builtins__": builtins.__dict__})]
"#;
    assert_eq!(
        g(src, "out"),
        r#"[42, "name 'print' is not defined", 2, 3]"#
    );
}

/// `type(obj.m)(func, obj)` — the method type — binds `func` to `obj`.
#[test]
fn the_method_type_binds_a_function() {
    let src = r#"
class C:
    def m(self):
        return 1
c = C()
out = [type(c.m)(C.m, c)(), type(c.m)(lambda s: s is c, c)()]
try:
    type(c.m)(1, c)
except TypeError as e:
    out.append(str(e))
"#;
    assert_eq!(
        g(src, "out"),
        r#"[1, True, 'first argument must be callable']"#
    );
}

/// A final builtin type is refused as a base (`best_base`), and the singleton
/// types construct their singleton (`type(None)() is None`).
#[test]
fn final_builtin_bases_and_singleton_types() {
    let src = r#"
out = []
for b in (bool, range, slice, memoryview, type(None), type(len), type(lambda: 0), type(iter([]))):
    try:
        class X(b):
            pass
        out.append('ok')
    except TypeError as e:
        out.append(str(e))
out += [type(None)() is None, type(...)() is ..., type(NotImplemented)() is NotImplemented]
for t in (type(None), type(...)):
    try:
        t(1)
    except TypeError as e:
        out.append(str(e))
def gen():
    yield 1
try:
    type(gen())()
except TypeError as e:
    out.append(str(e))
"#;
    assert_eq!(
        g(src, "out"),
        "[\"type 'bool' is not an acceptable base type\", \
         \"type 'range' is not an acceptable base type\", \
         \"type 'slice' is not an acceptable base type\", \
         \"type 'memoryview' is not an acceptable base type\", \
         \"type 'NoneType' is not an acceptable base type\", \
         \"type 'builtin_function_or_method' is not an acceptable base type\", \
         \"type 'function' is not an acceptable base type\", \
         \"type 'list_iterator' is not an acceptable base type\", \
         True, True, True, 'NoneType takes no arguments', \
         'EllipsisType takes no arguments', \"cannot create 'generator' instances\"]"
    );
}

/// `type_new_slots_impl`: a class derived from a variable-sized builtin
/// (`int`, `bytes`, `tuple`, `type`) takes no slots, judged before any slot
/// name is; empty `__slots__` and the fixed-size builtins are fine.
#[test]
fn nonempty_slots_on_a_variable_sized_base() {
    let src = r#"
out = []
class P(int):
    pass
for b, s in ((int, ('a',)), (bytes, 'a'), (tuple, (1,)), (P, ('__dict__',)), (int, ()), (str, ('a',))):
    try:
        class X(b):
            __slots__ = s
        out.append('ok')
    except TypeError as e:
        out.append(str(e))
"#;
    assert_eq!(
        g(src, "out"),
        "[\"nonempty __slots__ not supported for subtype of 'int'\", \
         \"nonempty __slots__ not supported for subtype of 'bytes'\", \
         \"nonempty __slots__ not supported for subtype of 'tuple'\", \
         \"nonempty __slots__ not supported for subtype of 'P'\", 'ok', 'ok']"
    );
}

/// An unbound `__str__`/`__repr__` slot wrapper belongs to the type whose
/// `__dict__` holds it: `int.__str__` is `object.__str__` (so it renders the
/// receiver's `repr`), the exceptions share `BaseException`'s. `int.__repr__`
/// renders an `int` — `True` as `1` — and is bounded by the digit limit like
/// `str()`.
#[test]
fn unbound_str_and_repr_slots_name_their_owner() {
    let src = r#"
import sys
out = [int.__str__(True), int.__repr__(True), repr(int.__str__), repr(int.__repr__),
       repr(ValueError.__str__), repr(KeyError.__repr__), repr(ModuleNotFoundError.__str__),
       repr(str.__str__), ValueError.__str__(ValueError('v')), KeyError.__str__(KeyError('a'))]
sys.set_int_max_str_digits(1000)
for f in (int.__repr__, int.__str__):
    try:
        f(10 ** 1200)
    except ValueError as e:
        out.append(str(e)[:30])
sys.set_int_max_str_digits(4300)
"#;
    assert_eq!(
        g(src, "out"),
        "['True', '1', \"<slot wrapper '__str__' of 'object' objects>\", \
         \"<slot wrapper '__repr__' of 'int' objects>\", \
         \"<slot wrapper '__str__' of 'BaseException' objects>\", \
         \"<slot wrapper '__repr__' of 'BaseException' objects>\", \
         \"<slot wrapper '__str__' of 'ImportError' objects>\", \
         \"<slot wrapper '__str__' of 'str' objects>\", 'v', \"'a'\", \
         'Exceeds the limit (1000 digits', 'Exceeds the limit (1000 digits']"
    );
}

/// A builtin-subclass operand reaches a user operator method as itself, not
/// as its payload (`Counter.__add__` tests `isinstance(other, Counter)`); when
/// every user method declines, the base type's operator answers
/// (`Counter(a=1) == {'a': 1}` is `dict.__eq__`'s). A user-hashed key stores,
/// reads, tests and deletes on a `dict` subclass as on a `dict`. Expected
/// values are CPython 3.14's.
#[test]
fn builtin_subclass_operands_and_user_keys() {
    let src = r#"
class C(dict):
    def __add__(self, o):
        if not isinstance(o, C):
            return NotImplemented
        return 'C+C'
    def __eq__(self, o):
        if not isinstance(o, C):
            return NotImplemented
        return 'C==C'
class P:
    def __eq__(s, o): return isinstance(o, P)
    def __hash__(s): return 7
class D(dict): pass
d = D()
d[P()] = 1
d[P()] = 2
out = [C(a=1) + C(), C(a=1) == C(), C(a=1) == {'a': 1}, C(a=1) != {'a': 1}, C(a=1) == {'a': 2},
       len(d), d[P()], P() in d, d.get(P())]
del d[P()]
out.append(len(d))
try:
    C() + {}
except TypeError as e:
    out.append(str(e))
"#;
    assert_eq!(
        g(src, "out"),
        "['C+C', 'C==C', True, False, False, 1, 2, True, 2, 0, \
         \"unsupported operand type(s) for +: 'C' and 'dict'\"]"
    );
}

/// `frame.clear()`: an executing frame refuses, a finished one returns `None`
/// (`unittest`'s `assertRaises` clears the frames of the traceback it caught).
#[test]
fn frame_clear_refuses_an_executing_frame() {
    let src = r#"
import sys
def finished():
    return sys._getframe()
out = [finished().clear()]
try:
    sys._getframe().clear()
except RuntimeError as e:
    out.append(str(e))
"#;
    assert_eq!(g(src, "out"), "[None, 'cannot clear an executing frame']");
}

/// An operator refusal names a builtin-subclass operand as written, and a
/// subclass of a sequence refuses as its base does (`list.__add__`). Expected
/// text is CPython 3.14's.
#[test]
fn subclass_operands_are_named_in_operator_errors() {
    let src = r#"
class D(dict): pass
class L(list): pass
out = []
for f in (lambda: [1] + D(), lambda: D() + [1], lambda: 'a' * D(), lambda: L([1]) + (1,),
          lambda: L([1]) * 'x', lambda: (1,) + L()):
    try:
        f()
    except TypeError as e:
        out.append(str(e))
"#;
    assert_eq!(
        g(src, "out"),
        "['can only concatenate list (not \"D\") to list', \
         \"unsupported operand type(s) for +: 'D' and 'list'\", \
         \"can't multiply sequence by non-int of type 'D'\", \
         'can only concatenate list (not \"tuple\") to list', \
         \"can't multiply sequence by non-int of type 'str'\", \
         'can only concatenate tuple (not \"L\") to tuple']"
    );
}

// ── CPython 3.15 parity: expected outputs below were captured from
// /opt/homebrew/bin/python3 (Python 3.15.2) running the same program. ──

/// A user dunder that hands back the wrong type is refused by the slot that
/// called it, worded as 3.15 words every one: `O.__index__() must return an
/// int, not float` (the receiver's qualified type, then what came back). A
/// `__str__`/`__repr__` returning a non-`str` used to print as its `str()`;
/// a `str` subclass is accepted.
#[test]
fn conversion_slots_refuse_a_wrong_result_type() {
    let src = r#"def t(label, f):
    try: print(label, repr(f()))
    except Exception as e: print(label, type(e).__name__ + ":", e)
def make():
    class O:
        def __index__(s): return 1.5
        def __int__(s): return 1.5
        def __float__(s): return 1
        def __complex__(s): return 1
        def __bool__(s): return 1
        def __str__(s): return 1
        def __repr__(s): return 2
        def __iter__(s): return 3
        def __bytes__(s): return 4
        def __format__(s, spec): return 5
    return O
O = make()
class S(str): pass
class Good:
    def __str__(s): return S('sub')
    def __repr__(s): return S('rsub')
t('index', lambda: [1][O()])
t('int', lambda: int(O()))
t('float', lambda: float(O()))
t('complex', lambda: complex(O()))
t('bool', lambda: bool(O()))
t('str', lambda: str(O()))
t('repr', lambda: repr(O()))
t('fstr-r', lambda: f'{O()!r}')
t('pct-s', lambda: '%s' % O())
t('in-list', lambda: str([O()]))
t('iter', lambda: iter(O()))
t('for', lambda: [x for x in O()])
t('bytes', lambda: bytes(O()))
t('format', lambda: format(O(), ''))
t('good', lambda: (str(Good()), repr(Good())))
"#;
    let (result, out) = pythonrs::eval_str_captured(src, &[]);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        out,
        r#"index TypeError: make.<locals>.O.__index__() must return an int, not float
int TypeError: make.<locals>.O.__int__() must return an int, not float
float TypeError: make.<locals>.O.__float__() must return a float, not int
complex TypeError: make.<locals>.O.__complex__() must return a complex, not int
bool TypeError: make.<locals>.O.__bool__() must return a bool, not int
str TypeError: make.<locals>.O.__str__() must return a str, not int
repr TypeError: make.<locals>.O.__repr__() must return a str, not int
fstr-r TypeError: make.<locals>.O.__repr__() must return a str, not int
pct-s TypeError: make.<locals>.O.__str__() must return a str, not int
in-list TypeError: make.<locals>.O.__repr__() must return a str, not int
iter TypeError: make.<locals>.O.__iter__() must return an iterator, not int
for TypeError: make.<locals>.O.__iter__() must return an iterator, not int
bytes TypeError: make.<locals>.O.__bytes__() must return a bytes, not int
format TypeError: make.<locals>.O.__format__() must return a str, not int
good ('sub', 'rsub')
"#
    );
}

/// A non-iterable `*` operand and a non-iterable unpacking source get their
/// own wording instead of the bare `'int' object is not iterable`, while an
/// error raised INSIDE a user `__iter__` passes through untouched.
#[test]
fn star_spread_and_unpacking_name_a_non_iterable_operand() {
    let src = r#"def t(label, f):
    try: print(label, repr(f()))
    except Exception as e: print(label, type(e).__name__ + ":", e)
def f(*a, **k): return a, k
class G:
    def __iter__(s): raise TypeError("'int' object is not iterable, from inside")
t('list', lambda: [*1])
t('tuple', lambda: (*None,))
t('call', lambda: f(1, *2.5))
t('inner', lambda: f(*G()))
t('dstar', lambda: f(**[]))
t('dstar-dict', lambda: dict(**{}, **[1]))
t('display', lambda: {**1})
def unpack(v):
    a, b = v
    return a, b
def unpack_star(v):
    a, *b = v
    return a, b
t('unpack', lambda: unpack(5))
t('unpack-none', lambda: unpack(None))
t('unpack-star', lambda: unpack_star(1.5))
def loop():
    for x, y in [1]: pass
t('for-target', loop)
t('ok', lambda: (unpack((1, 2)), f(*[1], *'ab')))
"#;
    let (result, out) = pythonrs::eval_str_captured(src, &[]);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        out,
        r#"list TypeError: Value after * must be an iterable, not int
tuple TypeError: Value after * must be an iterable, not NoneType
call TypeError: Value after * must be an iterable, not float
inner TypeError: 'int' object is not iterable, from inside
dstar TypeError: Value after ** must be a mapping, not list
dstar-dict TypeError: Value after ** must be a mapping, not list
display TypeError: 'int' object is not a mapping
unpack TypeError: cannot unpack non-iterable int object
unpack-none TypeError: cannot unpack non-iterable NoneType object
unpack-star TypeError: cannot unpack non-iterable float object
for-target TypeError: cannot unpack non-iterable int object
ok ((1, 2), ((1, 'a', 'b'), {}))
"#
    );
}

/// Keyword `r` for the combinatoric itertools, Argument Clinic's total-count
/// check, `math` refusing keywords, `bytes.replace(count=)`, the 3.15
/// wording of slice/`r`/`type()`/`bytearray` repr, and `gi_state`/
/// `cr_state`/`ag_state` with the `cr_*`/`ag_*` attributes.
#[test]
fn argument_binding_and_3_15_wording_of_builtins() {
    let src = r#"import itertools, math
def t(label, f):
    try: print(label, repr(f()))
    except Exception as e: print(label, type(e).__name__ + ":", e)
L = [1, 2, 3]
t('slice-list', lambda: L[:2.5])
t('slice-str', lambda: 'abc'['x':])
t('slice-range', lambda: range(5)[:1.5])
t('slice-indices', lambda: slice(None, 'a').indices(5))
t('comb-kw', lambda: list(itertools.combinations(r=1, iterable=[1, 2])))
t('cwr-kw', lambda: list(itertools.combinations_with_replacement([1, 2], r=2)))
t('perm-kw', lambda: list(itertools.permutations('ab', r=1)))
t('comb-neg', lambda: itertools.combinations([1], -1))
t('cwr-neg', lambda: itertools.combinations_with_replacement([1], r=-1))
t('perm-neg', lambda: itertools.permutations([1], -1))
t('comb-missing', lambda: itertools.combinations([1]))
t('comb-float', lambda: itertools.combinations([1], 1.5))
t('comb-many', lambda: itertools.combinations([1], 1, r=1))
t('perm-unknown', lambda: itertools.permutations([1], x=1))
t('round-many', lambda: round(1, 2, ndigits=3))
t('pow-many', lambda: pow(1, 2, 3, mod=4))
t('isqrt', lambda: math.isqrt(1, 2))
t('factorial', lambda: math.factorial())
t('gcd-kw', lambda: math.gcd(x=1))
t('sqrt-kw', lambda: math.sqrt(x=4))
t('isclose-kw', lambda: math.isclose(1, 1.0, rel_tol=0.1))
t('prod-kw', lambda: math.prod([2, 3], start=2))
t('brepl-kw', lambda: b'aaa'.replace(b'a', b'b', count=2))
t('barepl-kw', lambda: bytearray(b'aaa').replace(b'a', b'b', count=1))
t('brepl-none', lambda: b'aaa'.replace(b'a', b'b', count=None))
t('brepl-str', lambda: b'aaa'.replace(b'a', b'b', 'x'))
t('brepl-few', lambda: b'a'.replace(b'a'))
t('hex-big', lambda: b'abcd'.hex(':', 2**40))
t('hex-huge', lambda: b'ab'.hex(':', 2**70))
t('type-ns', lambda: type('A', (), 1))
t('ba-repr', lambda: (bytearray(b"a'b"), bytearray(b'a"b'), bytearray(b'a"\'b')))
def gen(): yield 1
x = gen(); s = [x.gi_state]; next(x); s.append(x.gi_state); x.close(); s.append(x.gi_state)
print(s)
async def coro(): pass
co = coro(); print(co.cr_state, co.cr_running, co.cr_suspended); co.close(); print(co.cr_state, co.cr_frame)
async def agen(): yield 1
a = agen(); print(a.ag_state)
t('wrong-prefix', lambda: a.cr_state)
"#;
    let (result, out) = pythonrs::eval_str_captured(src, &[]);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        out,
        r#"slice-list TypeError: slice indices must be integers or have an __index__ method
slice-str TypeError: slice indices must be integers or have an __index__ method
slice-range TypeError: slice indices must be integers or None or have an __index__ method
slice-indices TypeError: slice indices must be integers or None or have an __index__ method
comb-kw [(1,), (2,)]
cwr-kw [(1, 1), (1, 2), (2, 2)]
perm-kw [('a',), ('b',)]
comb-neg ValueError: r cannot be negative
cwr-neg ValueError: r cannot be negative
perm-neg ValueError: r must be non-negative
comb-missing TypeError: combinations() missing required argument 'r' (pos 2)
comb-float TypeError: 'float' object cannot be interpreted as an integer
comb-many TypeError: combinations() takes at most 2 arguments (3 given)
perm-unknown TypeError: permutations() got an unexpected keyword argument 'x'
round-many TypeError: round() takes at most 2 arguments (3 given)
pow-many TypeError: pow() takes at most 3 arguments (4 given)
isqrt TypeError: math.integer.isqrt() takes exactly one argument (2 given)
factorial TypeError: math.integer.factorial() takes exactly one argument (0 given)
gcd-kw TypeError: math.integer.gcd() takes no keyword arguments
sqrt-kw TypeError: math.sqrt() takes no keyword arguments
isclose-kw True
prod-kw 12
brepl-kw b'bba'
barepl-kw bytearray(b'baa')
brepl-none TypeError: 'NoneType' object cannot be interpreted as an integer
brepl-str TypeError: 'str' object cannot be interpreted as an integer
brepl-few TypeError: replace() takes at least 2 positional arguments (1 given)
hex-big '61626364'
hex-huge OverflowError: Python int too large to convert to C ssize_t
type-ns TypeError: type.__new__() argument 3 must be dict or frozendict, not int
ba-repr (bytearray(b"a'b"), bytearray(b'a"b'), bytearray(b'a"\'b'))
['GEN_CREATED', 'GEN_SUSPENDED', 'GEN_CLOSED']
CORO_CREATED False False
CORO_CLOSED None
AGEN_CREATED
wrong-prefix AttributeError: 'async_generator' object has no attribute 'cr_state'
"#
    );
}

/// The bridged `warnings.warn` names a non-Warning category as 3.15 does
/// (`not class 'int'` for a class, `not 'int'` for an instance), and
/// `inspect.getgeneratorstate`/`getcoroutinestate` read the 3.15 `*_state`
/// attributes off a pythonrs generator and coroutine.
#[cfg(feature = "stdlib-ffi")]
#[test]
fn warning_category_and_inspect_states_over_the_bridge() {
    let src = r#"import inspect, warnings
def t(label, f):
    try: print(label, repr(f()))
    except Exception as e: print(label, type(e).__name__ + ":", e)
for c in (int, 1, 'x', ValueError):
    t('warn', lambda: warnings.warn('m', c))
def gen(): yield 1
x = gen(); s = [inspect.getgeneratorstate(x)]; next(x); s.append(inspect.getgeneratorstate(x)); x.close(); s.append(inspect.getgeneratorstate(x))
print(s)
async def coro(): pass
co = coro(); print(inspect.getcoroutinestate(co)); co.close(); print(inspect.getcoroutinestate(co))
"#;
    let (result, out) = pythonrs::eval_str_captured(src, &[]);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        out,
        r#"warn TypeError: category must be a Warning subclass, not class 'int'
warn TypeError: category must be a Warning subclass, not 'int'
warn TypeError: category must be a Warning subclass, not 'str'
warn TypeError: category must be a Warning subclass, not class 'ValueError'
['GEN_CREATED', 'GEN_SUSPENDED', 'GEN_CLOSED']
CORO_CREATED
CORO_CLOSED
"#
    );
}

/// `%` formatting ported from 3.15's `unicode_format.c`/`bytesobject.c`:
/// every per-argument error is labelled (`format argument 2: `, `format
/// argument 'a': `, or `format argument: ` for the single argument), template
/// errors name the position of the `%`, a list/user `__getitem__` object is
/// the mapping (`'abc' % []` is `'abc'`), and a keyed conversion forbids a
/// later positional one.
#[test]
fn percent_format_errors_follow_unicode_format_c() {
    let src = r#"def t(src):
    try: print(src, '->', repr(eval(src)))
    except Exception as e: print(src, '!', type(e).__name__ + ":", e)
for src in [
 "'%d' % 'x'", "'%s %d' % (1, 'x')", "'%(a)d' % {'a': 'x'}", "'%x' % 1.5", "'%o' % None",
 "'%c' % 'ab'", "'%c' % 1.5", "'%c' % -1", "'%s %c' % (1, 10**20)",
 "'%*d' % ('a', 1)", "'%d %.*f' % (1, 'a', 1.0)", "'%*d' % (2**70, 1)", "'%.*d' % (2**40, 1)",
 "'%f' % 'x'", "'%(a)e' % {'a': [1]}",
 "'%s' % ()", "'%s %s' % (1,)", "'%s %s' % 1", "'%*d' % 1", "'%s' % (1, 2)", "'abc' % 1",
 "'abc' % []", "'abc' % {'a': 1}", "'%s' % {'a': 1}", "'%(a)s %s' % {'a': 1}", "'%(a)*d' % {'a': 1}",
 "'%' % 1", "'abc%' % ()", "'%(a' % {'a': 1}", "'%(a)' % {'a': 1}", "'%5' % 1",
 "'%z' % 1", "'ab%y' % 1", "'%!' % 1", "'%\\'' % 1", "'%\\xe9' % 1", "'%\\x07' % 1",
 "'%(a)d' % 1", "'%(a)d' % (1,)", "'%(a)d' % [1]", "'%(b)d' % {'a': 1}",
 "b'%d' % b'x'", "b'%c' % 'x'", "b'%c' % b'ab'", "b'%c' % bytearray(b'ab')", "b'%c' % 256", "b'%f' % 'x'",
 "b'%s' % 1", "b'%(a)s' % {b'a': 1}", "b'%s' % (b'1', b'2')", "b'%(a)s' % 1", "b'%\\x07' % 1",
 "'%s|%5.2f|%-4d|%(x)s' % (1, 2.5, 3, 4)" if False else "'%s|%5.2f|%-4d|' % (1, 2.5, 3)", "'%(x)s-%(y)05d' % {'x': 1, 'y': 2}",
]:
    t(src)
"#;
    let (result, out) = pythonrs::eval_str_captured(src, &[]);
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        out,
        r#"'%d' % 'x' ! TypeError: format argument: %d requires a real number, not str
'%s %d' % (1, 'x') ! TypeError: format argument 2: %d requires a real number, not str
'%(a)d' % {'a': 'x'} ! TypeError: format argument 'a': %d requires a real number, not str
'%x' % 1.5 ! TypeError: format argument: %x requires an integer, not float
'%o' % None ! TypeError: format argument: %o requires an integer, not NoneType
'%c' % 'ab' ! TypeError: format argument: %c requires an integer or a unicode character, not a string of length 2
'%c' % 1.5 ! TypeError: format argument: %c requires an integer or a unicode character, not float
'%c' % -1 ! OverflowError: format argument: %c argument not in range(0x110000)
'%s %c' % (1, 10**20) ! OverflowError: format argument 2: %c argument not in range(0x110000)
'%*d' % ('a', 1) ! TypeError: format argument 1: * requires int, not str
'%d %.*f' % (1, 'a', 1.0) ! TypeError: format argument 2: * requires int, not str
'%*d' % (2**70, 1) ! OverflowError: format argument 1: too big for width
'%.*d' % (2**40, 1) ! OverflowError: format argument 1: too big for precision
'%f' % 'x' ! TypeError: format argument: %f requires a real number, not str
'%(a)e' % {'a': [1]} ! TypeError: format argument 'a': %e requires a real number, not list
'%s' % () ! TypeError: not enough arguments for format string (got 0)
'%s %s' % (1,) ! TypeError: not enough arguments for format string (got 1)
'%s %s' % 1 ! TypeError: not enough arguments for format string (got 1)
'%*d' % 1 ! TypeError: not enough arguments for format string (got 1)
'%s' % (1, 2) ! TypeError: not all arguments converted during string formatting (required 1, got 2)
'abc' % 1 ! TypeError: not all arguments converted during string formatting (required 0, got 1)
'abc' % [] -> 'abc'
'abc' % {'a': 1} -> 'abc'
'%s' % {'a': 1} -> "{'a': 1}"
'%(a)s %s' % {'a': 1} ! ValueError: format requires a parenthesised mapping key at position 6
'%(a)*d' % {'a': 1} ! ValueError: * cannot be used with a parenthesised mapping key at position 0
'%' % 1 ! ValueError: stray % at position 0
'abc%' % () ! ValueError: stray % at position 3
'%(a' % {'a': 1} ! ValueError: stray % or incomplete format key at position 0
'%(a)' % {'a': 1} ! ValueError: stray % at position 0
'%5' % 1 ! ValueError: stray % at position 0
'%z' % 1 ! ValueError: unsupported format %z at position 0
'ab%y' % 1 ! ValueError: unsupported format %y at position 2
'%!' % 1 ! ValueError: stray % at position 0 or unexpected format character '!' at position 1
'%\'' % 1 ! ValueError: stray % at position 0 or unexpected format character "'" at position 1
'%\xe9' % 1 ! ValueError: stray % at position 0 or unexpected format character 'é' (U+00E9) at position 1
'%\x07' % 1 ! ValueError: stray % at position 0 or unexpected format character U+0007 at position 1
'%(a)d' % 1 ! TypeError: format requires a mapping, not int
'%(a)d' % (1,) ! TypeError: format requires a mapping, not tuple
'%(a)d' % [1] ! TypeError: list indices must be integers or slices, not str
'%(b)d' % {'a': 1} ! KeyError: 'b'
b'%d' % b'x' ! TypeError: format argument: %d requires a real number, not bytes
b'%c' % 'x' ! TypeError: format argument: %c requires an integer in range(256) or a single byte, not str
b'%c' % b'ab' ! TypeError: format argument: %c requires an integer in range(256) or a single byte, not a bytes object of length 2
b'%c' % bytearray(b'ab') ! TypeError: format argument: %c requires an integer in range(256) or a single byte, not a bytearray object of length 2
b'%c' % 256 ! OverflowError: format argument: %c argument not in range(256)
b'%f' % 'x' ! TypeError: format argument: %f requires a real number, not str
b'%s' % 1 ! TypeError: format argument: %b requires a bytes-like object, or an object that implements __bytes__, not int
b'%(a)s' % {b'a': 1} ! TypeError: format argument b'a': %b requires a bytes-like object, or an object that implements __bytes__, not int
b'%s' % (b'1', b'2') ! TypeError: not all arguments converted during bytes formatting (required 1, got 2)
b'%(a)s' % 1 ! TypeError: format requires a mapping, not int
b'%\x07' % 1 ! ValueError: stray % at position 0 or unexpected format character with code 0x07 at position 1
'%s|%5.2f|%-4d|' % (1, 2.5, 3) -> '1| 2.50|3   |'
'%(x)s-%(y)05d' % {'x': 1, 'y': 2} -> '1-00002'
"#
    );
}
