# Differential parity probes: each block between `#==#` markers is a complete
# program run under BOTH the reference `python3` and the built `python`, whose
# stdout, stderr and exit code must agree byte for byte. See tests/parity.rs.
#
# Every probe must be DETERMINISTIC for reasons unrelated to parity: no clock,
# no `random`, no `id()`/address in any repr, no bare `set` iteration order, no
# environment or filesystem reads. A probe that is merely flaky reports a
# divergence that is not one, and the harness cannot tell the difference.
#
# Probes must also be VERSION-STABLE back to CPython 3.9 on stdout, because the
# reference is whatever `python3` the machine has. Anything whose wording moved
# between releases belongs in the stderr-gated section the harness only compares
# against a new enough reference.

# ── float repr: shortest round-trip, boundaries, signed zero ─────────────────
print(repr(0.1), repr(1e16), repr(1e17), repr(1e-5), repr(1e-4))
print(repr(5e-324), repr(1.7976931348623157e308), repr(-0.0), 0.0 == -0.0)
print(repr(float('inf')), repr(float('-inf')), repr(float('nan')))
print(str(1e100), repr(1e100), repr(1.0), str(1.0), repr(100.0), repr(1e15))
print(repr(3.14), repr(2.675), repr(0.1 + 0.2), repr(1 / 3), repr(2 / 3))
print(repr(2.0 ** 1023), repr(1e-300 ** 2), repr(2.0 ** -10000))
#==#
# ── integer // and % sign rules, divmod, bignum ──────────────────────────────
print(7 // 2, -7 // 2, 7 // -2, -7 // -2, 7 % 2, -7 % 2, 7 % -2, -7 % -2)
print(7.0 // 2.0, -7.0 // 2.0, 7.0 % 2.0, -7.0 % 2.0)
print(divmod(-7, 2), divmod(7, -2), divmod(7.5, 2), divmod(10 ** 30, 7))
print(10 ** 20, (10 ** 20) // 7, (10 ** 20) % 7, -(10 ** 20) // 7)
print(2 ** 100, (2 ** 100).bit_length(), (-5).bit_length(), (0).bit_length())
print((-2) ** 3, (-2) ** 2, 2 ** 0.5, 0 ** 0, 0.0 ** 0, 2 ** -1)
#==#
# ── int/float conversion at the f64 boundary (exactness, not rounding) ───────
print((2 ** 2000) / (2 ** 1999), (2 ** 2000) / (2 ** 2000), (3 ** 200) / (3 ** 199))
print((10 ** 20) / 3, (2 ** 53 + 1) / 3, (7 ** 300) / (7 ** 150))
print(1 / (2 ** 2000), 1 / (2 ** 1074), 1 / (2 ** 1075), 0 / -1)
print(float(2 ** 1023), float(2 ** 53 + 1), float(2 ** 53 + 3), float(3 ** 100))
print((2 ** 2000) > 1.0, (2 ** 2000) == 1.0, 3 ** 34 == float(3 ** 34))
print((-1.0) ** float('inf'), (-2.0) ** float('-inf'), float('inf') ** 2)
#==#
# ── f-strings and the format mini-language ──────────────────────────────────
print(f"{3.14159:.2f}", f"{42:5d}", f"{42:<5}|", f"{42:>5}|", f"{42:^5}|", f"{42:05d}")
print(f"{255:x}", f"{255:X}", f"{255:o}", f"{255:b}", f"{255:#x}", f"{-255:#x}")
print(f"{1234567:,}", f"{1234567:_}", f"{1234.5678:,.2f}", f"{0.5:.0%}")
print(f"{1.5:e}", f"{1.5:E}", f"{0:g}", f"{1e20:g}", f"{1e-5:g}", f"{1234567:g}")
print(f"{'ab':*^8}", f"{'ab':*<8}", f"{'ab':*>8}", f"{'abc':.2}", f"{None}", f"{[1, 2]}")
print(format(3.14159, ".3f"), format(255, "x"), format(True), format(1.0), format(-0.0))
print("{0:{1}}".format(3.14159, ".2f"), "{!r}".format("a"), "{{}}".format())
#==#
# ── %-formatting ────────────────────────────────────────────────────────────
print("%d %s %r" % (1, "a", "a"), "%5.2f" % 3.14159, "%x" % 255, "%-5d|" % 3)
print("%+d" % 3, "%s" % (1,), "%(a)s" % {"a": 1}, "%c" % 65, "%%")
print("%e" % 1234.5, "%g" % 0.0001, "%o" % 8, "%X" % 255, "%.3s" % "abcdef")
print("%*d" % (5, 42), "%05.1f" % 3.14159, "%r" % (1.5,), "%s" % [1, 2])
#==#
# ── slicing with negative and None bounds ───────────────────────────────────
print([1, 2, 3][::-1], [1, 2, 3, 4, 5][1:4], [1, 2, 3, 4, 5][-2:], [1, 2, 3, 4, 5][:-2])
print([1, 2, 3, 4, 5][::2], [1, 2, 3, 4, 5][::-2], [1, 2, 3, 4, 5][None:None])
print([1, 2, 3][5:], [1, 2, 3][-10:], "abcdef"[::-1], "abcdef"[1:-1], "abc"[10:20])
a = [0, 1, 2, 3, 4, 5]
a[1:3] = [9]
print(a)
del a[::2]
print(a, a[::-1][:2])
print(list(range(10))[slice(2, 8, 3)], slice(1, 2, 3).indices(10))
#==#
# ── range semantics ─────────────────────────────────────────────────────────
print(list(range(5)), list(range(5, 0, -1)), list(range(0)), list(range(0, 10, 3)))
print(len(range(10 ** 6)), range(5) == range(5), range(0, 5, 2) == range(0, 6, 2))
print(range(5)[2], list(range(10)[2:5]), 3 in range(0, 10, 2), 4 in range(0, 10, 2))
print(repr(range(3)), repr(range(1, 3)), repr(range(1, 9, 2)), list(reversed(range(3))))
print(range(2 ** 70)[5], list(range(-5, -1)), list(range(5, 5)))
#==#
# ── dict/set ordering and iteration ─────────────────────────────────────────
d = {'b': 1, 'a': 2, 'c': 3}
print(d, list(d), list(d.items()), list(reversed(d)))
d2 = {'a': 1}
d2['b'] = 2
del d2['a']
d2['a'] = 3
print(d2, list(d2.keys()), list(d2.values()))
print({**{'x': 1}, **{'y': 2}}, dict(zip("ab", [1, 2])), dict([('k', 'v')]))
print(sorted({1, 2, 3} | {3, 4}), sorted({1, 2, 3} & {2, 3}), sorted({1, 2} ^ {2, 3}))
print(len({1, 1.0, True}), {1: 'a', 1.0: 'b', True: 'c'}, sorted(set("hello")))
print(d.get('z'), d.get('z', 0), d.pop('a'), d, {}.setdefault('k', []))
#==#
# ── sorted / list.sort: stability and key ───────────────────────────────────
print(sorted([3, 1, 2]), sorted("cba"), sorted([1, 2, 3], reverse=True))
print(sorted([(1, 'b'), (1, 'a'), (0, 'z')]), sorted(['bb', 'a', 'ccc'], key=len))
print(sorted([-3, 1, -2], key=abs), sorted([1, 2, 3, 4], key=lambda n: n % 2))
# Stability: equal keys keep their input order, and only a stable sort proves it.
pairs = [('a', 1), ('b', 0), ('c', 1), ('d', 0), ('e', 1)]
print(sorted(pairs, key=lambda p: p[1]))
x = [3, 1, 2]
x.sort()
print(x)
x.sort(key=lambda n: -n)
print(x, x.index(2), x.count(3))
print(min([3, 1, 2]), max([3, 1, 2]), min("cab"), max([1, 2], key=lambda n: -n))
#==#
# ── string methods ──────────────────────────────────────────────────────────
print("a b  c".split(), " a b ".split(), "a,b,,c".split(","), "a,b,c".split(",", 1))
print("".split(","), "a b c".rsplit(" ", 1), "  ".split(), "x".split("x"))
print("abc".partition("b"), "abc".rpartition("b"), "abc".partition("z"))
print("ab".center(6) + "|", "ab".center(7, "-"), "5".zfill(3), "-5".zfill(3), "+5".zfill(3))
print("abc".zfill(2), "Hello".upper(), "hello world".title(), "Hello".swapcase())
print("  x  ".strip() + "|", "xxaxx".strip("x"), "abc".removeprefix("a"), "abc".removesuffix("c"))
print("aaa".replace("a", "b", 2), "abc".find("z"), "abc".index("b"), "abc".count("a"))
print("abc".startswith(("x", "a")), "abc".endswith("c"), "-".join(["a", "b"]))
print("a\tb".expandtabs(4), "Ab1".isalnum(), "".isalpha(), "12".isdigit(), "a".ljust(3) + "|")
print("line1\nline2".splitlines(), "line1\nline2".splitlines(True))
#==#
# ── truthiness, bool arithmetic, chained comparison ─────────────────────────
print(bool(0), bool(""), bool([]), bool({}), bool(None), bool(0.0), bool(set()), bool((0,)))
print(True + True, True * 3, sum([True, False, True]), int(True), True == 1, [1, 2][True])
print(1 < 2 < 3, 3 > 2 > 1, 1 < 2 > 0, 1 == 1 != 2, (1 < 2) < 3, 1 < 1 < 1 / 0 if False else "skip")
print(any([]), all([]), any([0, 1]), all([1, 0]), None is None, [] == [])
print(0 or "x", 1 and "y", "" or 0, not 0, not [], 1 if [] else 2)
#==#
# ── augmented assignment on containers, repetition, concatenation ───────────
x = [1, 2]
x += [3]
print(x)
y = (1,)
y += (2,)
print(y)
s = {1}
s |= {2}
print(sorted(s))
n = 5
n //= 2
n **= 3
n %= 5
print(n)
print([1, 2] * 2, 2 * [1, 2], (1,) * 3, "ab" * 2, [0] * 0, [[0]] * 2, [1] + [2])
lst = [[0]] * 2
lst[0].append(1)
print(lst)
#==#
# ── comprehension scoping ───────────────────────────────────────────────────
x = 10
def f():
    return [x for x in range(3)]
print(f(), x)
print([y * z for y in range(3) for z in range(2)])
print({k: v for k, v in [("a", 1), ("b", 2)]}, sorted({n % 3 for n in range(10)}))
print([n for n in range(5) if n % 2 == 0], list(n for n in range(3)))
print([[c for c in row] for row in ["ab", "cd"]])
total = 0
print([total := total + n for n in range(4)], total)
#==#
# ── exception types and message text ────────────────────────────────────────
for code in ["1/0", "[][0]", "{}['k']", "int('x')", "None.foo", "undefined_xyz",
             "'a'+1", "1+'a'", "len(1)", "[1,2].remove(9)", "(1,2)[5]",
             "'abc'.index('z')", "float('x')", "None()", "(1,2).__setitem__(0,3)",
             "(1).foo", "sorted([1,'a'])", "next(iter([]))", "[].pop()",
             "{}.pop('z')", "'a'*'b'", "'a,b'.split('')", "range(1,2,0)",
             "1<'a'", "int('12',1)", "dict(1)",
             "2.0**10000", "float(2**2000)", "(2**2000)*1.0", "(2**2000)/1",
             "range(1.5)", "range('a')", "[1,2][0.5]", "abs('x')",
             "'{'.format()", "'%d' % 'x'", "min([])",
             "chr(-1)", "ord('ab')", "'a'.encode('nope')", "b'\\xff'.decode()"]:
    try:
        eval(code)
        print(code, "-> NO-RAISE")
    except BaseException as e:
        print(code, "->", type(e).__name__, ":", e)
# CPython REWORDED these three, so their MESSAGE is not version-stable, and
# this corpus is compared against any reference from 3.9 on (tests/parity.rs).
# 3.12 says "integer modulo by zero", "integer division or modulo by zero" and
# "1 is not in list"; 3.14 unified the first two to the bare "division by zero",
# which is the wording pythonrs targets — pinned by tests/lang.rs
# zero_division_messages_match_314. The exception TYPE is stable in every
# release, so that is what these three compare.
for code in ["1%0", "divmod(1,0)", "[].index(1)"]:
    try:
        eval(code)
        print(code, "-> NO-RAISE")
    except BaseException as e:
        print(code, "->", type(e).__name__)
#==#
# ── repr/str/ascii of every builtin container and scalar ────────────────────
print(repr("a'b"), repr('a"b'), repr("a\nb"), repr("a\tb"), repr("\\"), repr("\x00"))
print(repr("\x7f"), repr("é"), repr("\U0001F600"), len("\U0001F600"), ascii("é"))
print(str(b"ab"), repr(b"a\nb"), repr(bytearray(b"ab")), repr(b"\xff"), bytes([1, 2]))
print(chr(65), ord("A"), hex(255), oct(8), bin(5), hex(-255), abs(-2 ** 70))
print(repr([]), repr(()), repr((1,)), repr({}), repr(set()), repr({1}), repr([[]]))
print(repr(None), repr(True), repr(NotImplemented), repr(Ellipsis), repr(...))
print(str([1, "a", None, True]), str({'k': (1, [2])}), str(frozenset([1])))
#==#
# ── round / int / abs numeric coercions ─────────────────────────────────────
print(round(0.5), round(1.5), round(2.5), round(-0.5), round(-1.5), round(2.675, 2))
print(round(123.456, -1), round(2.5, 0), type(round(2.5, 0)).__name__, type(round(2.5)).__name__)
print(abs(-3), abs(-3.0), int(3.9), int(-3.9), int("0x1f", 16), int("  12  "))
print(float("1e3"), float("  .5 "), int(True), sum([1, 2, 3], 10), pow(2, 10, 7))
print(divmod(7.5, 2), 7.5 // 2, 7.5 % 2, -7.5 % 2, min(1, 2.0), type(min(1, 2.0)).__name__)
#==#
# ── iteration protocol and the lazy builtins ────────────────────────────────
print(list(enumerate("abc")), list(enumerate("abc", 1)), list(zip([1, 2], [3, 4, 5])))
print(list(map(str, [1, 2])), list(filter(None, [0, 1, 2, "", 3])), list(reversed("abc")))
it = iter([1, 2, 3])
print(next(it), next(it), list(it), next(it, "done"))
print(list(zip(*[[1, 2], [3, 4]])), tuple("ab"), list("ab"), set(), sorted(frozenset([2, 1])))
def gen():
    yield 1
    yield 2
    return 3
g = gen()
print(next(g), list(gen()), sum(gen()))
#==#
# ── dir(): every name it lists must be one getattr can produce ──────────────
# The invariant, not the list — the list itself moved between releases
# (`__getstate__` in 3.11, `__buffer__` in 3.12), but "listed implies reachable"
# has held since 3.9 and is exactly what was broken: `dir()` enumerated each
# builtin type's own methods and five inherited names, so it was 24 names short
# on `str` and 26 on `list`.
VALUES = ["'a'", "b'a'", "bytearray(b'a')", "5", "1.5", "True", "1j", "[1]", "(1,)",
          "{1: 2}", "{1}", "frozenset([1])", "range(3)", "slice(1, 2)", "None",
          "...", "NotImplemented", "object"]
for src in VALUES:
    x = eval(src)
    names = dir(x)
    print(src, len(names) > 20, names == sorted(names), sorted(set(names)) == names,
          [n for n in names if not hasattr(x, n)])
#==#
# ── the object surface every value inherits, reached as a bound method ──────
print((5).__eq__(5), (5).__eq__(1.5), (1.5).__eq__(5), (5).__eq__("a"), "a".__eq__(5))
print([].__eq__(()), {1}.__eq__(frozenset([1])), b"a".__eq__(bytearray(b"a")))
print(None.__eq__(None), None.__eq__(1), (...).__eq__(...), (5).__ne__(2), [].__ne__(5))
print((5).__lt__(2), (5).__lt__(1.5), (1.5).__lt__(5), "a".__lt__("b"), [].__lt__(5))
print((5).__hash__() == hash(5), "a".__hash__() == hash("a"), [].__hash__, {}.__hash__)
print((5).__str__(), (5).__repr__(), "a".__str__(), [1].__repr__(), (5).__format__("x"))
print([].__getstate__(), (5).__init__(), [].__init_subclass__(), "a".__subclasshook__(int))
print(type((5).__sizeof__()).__name__, type([].__sizeof__()).__name__)
print(sorted("a".__dir__()) == dir("a"), (5).__getattribute__("real"))
#==#
# ── the attributes dir() was hiding while getattr answered them ─────────────
print("a".isascii(), "é".isascii(), (5).real, (5).imag, (5).numerator, (5).denominator)
print(range(1, 7, 2).start, range(1, 7, 2).stop, range(1, 7, 2).step, range(5).start, range(5).step)
print(slice(1, 7, 2).start, slice(1, 7, 2).stop, slice(1, 7, 2).step, slice(3).start)
print((5).from_bytes(b"\x01\x02"), int.from_bytes(b"\x01\x02"), (1.5).fromhex("0x1.8p+0"))
print("ab".__getnewargs__(), (5).__getnewargs__(), True.__getnewargs__(), (1.5).__getnewargs__())
print((1, 2).__getnewargs__(), b"ab".__getnewargs__(), (1j).__getnewargs__())
print(list([1, 2].__reversed__()), list({1: 2, 3: 4}.__reversed__()), list(range(3).__reversed__()))
print(list({1: 2}.keys().__reversed__()), list({1: 2}.items().__reversed__()))
print([].__class_getitem__(int), dict.__class_getitem__(int), tuple.__class_getitem__(int))
print((1j).__neg__(), (1j).__pos__(), (1j).__complex__(), b"ab".__bytes__())
print(bytearray(b"ab").copy(), (1.5).__getformat__("double"), float.__getformat__("float"))
#==#
# ── a missing attribute must stay missing, with the type's own hint ─────────
# Each of these is a name that IS on some other builtin type. Granting the
# object surface must not have leaked any of them onto a type CPython does not
# put them on.
ABSENT = [("'a'", "__class_getitem__"), ("[1]", "__getnewargs__"), ("{1}", "__reversed__"),
          ("(1,)", "__setitem__"), ("5", "__len__"), ("[1]", "__bool__"),
          ("'a'", "__iadd__"), ("b'a'", "__alloc__"), ("5", "from_number"),
          ("[1]", "resize"), ("'a'", "__buffer__"), ("(1,)", "append")]
for src, attr in ABSENT:
    print(src, attr, hasattr(eval(src), attr))
#==#
# ── the object surface on a user class, and the type surface on a class ─────
class A:
    x = 1
class B(A):
    pass
a, b = A(), A()
print(a.__eq__(a), a.__eq__(b), a.__ne__(b), a.__lt__(b), a.__hash__() == hash(a))
print(a.__init__(), a.__getstate__(), A.__subclasshook__(int), A.__init_subclass__())
print(a.__setattr__("z", 1), a.z, a.__getattribute__("z"), a.__delattr__("z"), hasattr(a, "z"))
print(a.__format__("") == str(a), a.__repr__() == repr(a), a.__str__() == str(a))
print(type(a.__sizeof__()).__name__, sorted(a.__dir__()) == dir(a))
print(A.mro(), B.mro(), A.__base__, B.__base__, int.__base__, object.__base__)
print(A.__instancecheck__(a), A.__instancecheck__(B()), B.__instancecheck__(a))
print(A.__subclasscheck__(B), B.__subclasscheck__(A), int.__subclasscheck__(bool))
print(A.__prepare__(), A.__type_params__, A.__text_signature__, int.__type_params__)
print(A | int, int | A, list[A], type(A.__call__()).__name__, A.__subclasses__())
print(sorted(dir(object())), len(dir(object())) == len(dir(object)))
#==#
# ── an unbound descriptor type-checks its receiver ─────────────────────────
# Reached through the TYPE object, a method is CPython's unbound descriptor and
# rejects a receiver of the wrong type before running — with two distinct
# wordings, one for a C slot and one for a method-table entry. pythonrs answered
# `AttributeError: 'int' object has no attribute 'lower'`, the wrong exception
# type entirely, so `except TypeError` around descriptor plumbing missed it.
CALLS = ["str.lower(5)", "str.upper('a')", "list.append(5, 1)", "dict.get(5, 1)",
         "int.bit_length('a')", "int.bit_length(True)", "str.lower(True)",
         "str.join(5, [])", "str.encode(b'a')", "bytes.decode('a')",
         "float.is_integer(5)", "tuple.count((1, 2), 1)", "list.__len__([1, 2])",
         "str.__len__(5)", "str.__contains__(5, 'a')", "list.__getitem__(5, 0)",
         "dict.__contains__(5, 'a')", "set.__contains__(5, 1)", "str.__eq__(5, 'a')",
         "str.__add__(5, 'a')", "list.__init__(5)", "int.__or__(str)",
         "object.__repr__(5)[:12]", "object.__str__('a')"]
for src in CALLS:
    try:
        print(src, "->", repr(eval(src)))
    except BaseException as e:
        print(src, "->", type(e).__name__, e)
#==#
# ── the exception state is left behind on EVERY exit from a handler ─────────
# Returning out of an `except` block skipped the restore, so the handled
# exception stayed installed as "currently being handled" for the rest of the
# program and the next unrelated `raise` anywhere picked it up as its implicit
# `__context__` — printing a spurious "During handling of the above exception".
def ret_from_handler():
    try:
        raise KeyError("k")
    except KeyError:
        return "returned"
print(ret_from_handler())
try:
    raise ValueError("v")
except ValueError as e:
    print(repr(e.__context__), e.__suppress_context__)
def ret_with_finally():
    try:
        raise IndexError("i")
    except IndexError:
        return 1
    finally:
        pass
ret_with_finally()
try:
    raise TypeError("t")
except TypeError as e:
    print(repr(e.__context__))
# the context that SHOULD be there still is
try:
    try:
        raise KeyError("inner")
    except KeyError:
        raise ValueError("during")
except ValueError as e:
    print(repr(e.__context__), repr(e.__cause__))
#==#
# ── range over the whole word, and cyclic containers ───────────────────────
import sys
M = sys.maxsize
print(len(range(M)), len(range(-M, M, 2)), len(range(M, M)), len(range(0)))
print(range(-M - 1, M), range(-M - 1, M)[0], range(M)[M - 1], bool(range(M)))
for src in ["len(range(-M - 1, M))", "len(range(M, -M - 1, -1))"]:
    try:
        print(src, "->", eval(src))
    except BaseException as e:
        print(src, "->", type(e).__name__, e)
# A container that contains itself: the identity shortcut in element comparison
# is what makes this terminate at all.
a = [1, 2]
a.append(a)
b = [1, 2]
b.append(b)
print(a, a == a, len(a))
d = {}
d["self"] = d
print(d, d == d)
t = ([],)
t[0].append(t)
print(t)
# Two DIFFERENT cycles have no shortcut, and recursing the whole way used to
# abort the process outright. Only the exception TYPE is compared: 3.14 words it
# with a machine-dependent stack size.
for src in ["a == b", "d == {'self': {'self': 1}}"]:
    try:
        print(src, "->", eval(src))
    except BaseException as e:
        print(src, "->", type(e).__name__)
#==#
# ── property is a descriptor, and says so ──────────────────────────────────
# `C.x.fget` and `C.x.__get__(obj)` were AttributeErrors, so any code driving a
# property through the descriptor protocol by hand — which is how `abc` wraps an
# abstract property and how `inspect` tells a data descriptor from a plain one —
# could not touch one.
def get_v(self):
    return "bare"
class C:
    def __init__(self):
        self._x = 0
    @property
    def x(self):
        return self._x
    @x.setter
    def x(self, v):
        self._x = v * 2
    y = property(get_v)
p, c = C.x, C()
# `property.__name__` is 3.13+, and this corpus is compared against any
# reference from 3.9 on, so it is pinned in tests/lang.rs
# (property_name_is_the_attribute_it_was_bound_to) instead of here.
print(p.fget.__name__, p.fset.__name__, p.fdel)
print(p.__isabstractmethod__, p.__get__(None, C) is p)
print(p.__get__(c), p.__set__(c, 5), p.__get__(c), c._x)
try:
    p.__delete__(c)
except AttributeError as e:
    print("AttributeError:", e)
print([n for n in ["fget", "fset", "fdel", "__get__", "__set__", "__delete__",
                   "__set_name__", "__isabstractmethod__",
                   "getter", "setter", "deleter"] if n not in dir(p)])
#==#
# ── a generator knows its own name and whether it is parked ────────────────
def gen():
    yield 1
    yield 2
g = gen()
print(g.__name__, g.__qualname__, g.gi_running, g.gi_suspended)
next(g)
print(g.gi_running, g.gi_suspended)
list(g)
print(g.gi_running, g.gi_suspended)
def selfaware():
    yield (me.gi_running, me.gi_suspended)
me = selfaware()
print(next(me))
#==#
# ── iterator protocol: what __iter__ must return, and where it is checked ────
# `iter()` validated its result but `list(obj)` and `for x in obj` did not, so
# the same broken class reported CPython's message from one spelling and a bare
# "not an iterator" from the other two.
class BadIter:
    def __iter__(self):
        return 42
class Seq:
    def __init__(self, n):
        self.n = n
    def __getitem__(self, i):
        if i >= self.n:
            raise IndexError(i)
        return i * i
class Counter3:
    def __init__(self):
        self.i = 0
    def __iter__(self):
        return self
    def __next__(self):
        self.i += 1
        if self.i > 3:
            raise StopIteration
        return self.i
for label in ["list(BadIter())", "[x for x in BadIter()]", "iter(BadIter())",
              "tuple(BadIter())", "sum(BadIter())", "sorted(BadIter())"]:
    try:
        eval(label)
        print(label, "-> NO-RAISE")
    except TypeError as e:
        print(label, "->", e)
print(list(Seq(4)), [x for x in Seq(3)], sum(Seq(4)), max(Seq(4)))
print(list(Counter3()), sum(Counter3()), list(zip(Counter3(), "abcd")))
it = iter(Counter3())
print(next(it), list(it), next(it, "exhausted"))
print(iter(Counter3()) is not None, iter([1]) is not iter([1]))
#==#
# ── generators: send / throw / close, yield from, and the return value ──────
def echo():
    got = yield "first"
    got2 = yield f"got:{got}"
    return f"done:{got2}"
g = echo()
print(next(g), g.send("A"))
try:
    g.send("B")
except StopIteration as e:
    print("StopIteration value", e.value, e.args)
def inner():
    yield 1
    yield 2
    return "INNER"
def outer():
    got = yield from inner()
    yield f"after:{got}"
print(list(outer()))
def with_finally():
    try:
        yield 1
        yield 2
    finally:
        print("generator finalized")
gf = with_finally()
print(next(gf))
gf.close()
def catcher():
    try:
        yield "ready"
    except ValueError as e:
        yield f"caught:{e}"
c = catcher()
print(next(c), c.throw(ValueError("thrown")))
gexp = (n * n for n in range(4))
print(list(gexp), list(gexp))
#==#
# ── context managers: __exit__ suppression, nesting, parenthesized with ──────
class CM:
    def __init__(self, name, suppress=False):
        self.name = name
        self.suppress = suppress
    def __enter__(self):
        print("enter", self.name)
        return self.name
    def __exit__(self, et, ev, tb):
        print("exit", self.name, et.__name__ if et else None, ev)
        return self.suppress
with CM("plain") as v:
    print("body", v)
with CM("swallow", True):
    raise ValueError("suppressed by __exit__")
print("still running")
try:
    with CM("propagate"):
        raise KeyError("kept")
except KeyError as e:
    print("propagated", e)
with CM("x") as x, CM("y") as y:
    print("two", x, y)
with (CM("p") as p, CM("q") as q):
    print("parenthesized", p, q)
#==#
# ── __eq__ without __hash__ makes a class unhashable ────────────────────────
# CPython binds the slot to `None` rather than leaving it absent, so
# `C.__hash__ is None` -- the standard hashability test -- is True while
# `hasattr(C, '__hash__')` is also True, and only CALLING it fails. The rule is
# per class BODY: a subclass defining only `__eq__` is unhashable even when its
# base defined a real `__hash__`.
class OnlyEq:
    def __eq__(self, o):
        return isinstance(o, OnlyEq)
class EqHash:
    def __init__(self, v):
        self.v = v
    def __eq__(self, o):
        return isinstance(o, EqHash) and self.v == o.v
    def __hash__(self):
        return hash(self.v)
class Plain:
    pass
class NoneHash:
    __hash__ = None
class SubDropsHash(EqHash):
    def __eq__(self, o):
        return True
class SubKeepsHash(EqHash):
    pass
for cls in (OnlyEq, EqHash, Plain, NoneHash, SubDropsHash, SubKeepsHash):
    print(cls.__name__, cls.__hash__ is None, hasattr(cls, "__hash__"))
print(hash(Plain()) == hash(Plain()), len({EqHash(1), EqHash(1), EqHash(2)}))
print(hash(EqHash(5)) == hash(5), EqHash(1) == EqHash(1), EqHash(1) == EqHash(2))
for expr in ["hash(OnlyEq())", "hash(NoneHash())", "hash(SubDropsHash(1))"]:
    try:
        eval(expr)
        print(expr, "-> NO-RAISE")
    except TypeError as e:
        print(expr, "->", e)
#==#
# ── a user __len__ result is validated, and PEP 479 ─────────────────────────
# Each way `__len__` can be wrong has its own exception, and `bool()` raises
# the same ones because with no `__bool__` truth comes from `__len__`.
class NegLen:
    def __len__(self):
        return -1
class HugeLen:
    def __len__(self):
        return 2 ** 70
class StrLen:
    def __len__(self):
        return "x"
class OkLen:
    def __len__(self):
        return 3
for cls in (NegLen, HugeLen, StrLen, OkLen):
    for fn in (len, bool):
        try:
            print(cls.__name__, fn.__name__, "->", fn(cls()))
        except (ValueError, TypeError, OverflowError) as e:
            print(cls.__name__, fn.__name__, "->", type(e).__name__ + ":", e)
# PEP 479: a StopIteration escaping a generator BODY becomes RuntimeError, so an
# accidental one cannot masquerade as the generator returning.
def raises_stop():
    yield 1
    raise StopIteration("inner")
def exhausts_iterator():
    yield 1
    next(iter([]))
def returns_normally():
    yield 1
    return
for gen in (raises_stop, exhausts_iterator):
    try:
        print(gen.__name__, "->", list(gen()))
    except RuntimeError as e:
        print(gen.__name__, "->", type(e).__name__ + ":", e, "| cause:", type(e.__cause__).__name__)
    except StopIteration as e:
        print(gen.__name__, "-> LEAKED StopIteration:", e)
print(list(returns_normally()))
def catches_its_own():
    try:
        next(iter([]))
    except StopIteration:
        yield "handled"
print(list(catches_its_own()))
#==#
# ── an unhashable key names the role it was playing ─────────────────────────
# CPython reports the bare `unhashable type: 'X'` only from `hash()` itself.
# Reached through a container it says which role the key was in, and the two
# type names can DIFFER: the outer one is what the container was handed, the
# inner one is what actually failed to hash.
class U:
    def __eq__(self, o):
        return True
u = U()
d = {}
for label, expr in [
    ("set literal", "{u}"),
    ("dict literal", "{u: 1}"),
    ("dict merge", "{**d, u: 1}"),
    ("dict store", "d.__setitem__(u, 1)"),
    ("dict read", "d[u]"),
    ("set.add", "set().add(u)"),
    ("in set", "u in set()"),
    ("in dict", "u in {}"),
    ("frozenset", "frozenset([u])"),
    ("set()", "set([u])"),
    ("dict.fromkeys", "dict.fromkeys([u])"),
    ("setdefault", "{}.setdefault(u, 1)"),
    ("get", "{}.get(u)"),
    ("tuple key", "{(u,): 1}"),
    ("list key", "{[1]: 2}"),
    ("list element", "{[1]}"),
    ("hash()", "hash(u)"),
]:
    try:
        eval(expr)
        print(label, "-> NO-RAISE")
    except TypeError as e:
        print(label, "->", e)
#==#
# ── __index__ is honoured wherever an integer is wanted ─────────────────────
# `__index__` means "this object IS an integer", so CPython accepts it at every
# boundary that wants one, not just subscripting. `__int__` is NOT a substitute
# -- it means "can be CONVERTED to one" -- which is why the int-only class is
# rejected by all of these in CPython too.
class Idx:
    def __index__(self):
        return 3
class IntOnly:
    def __int__(self):
        return 7
class BadIdx:
    def __index__(self):
        return 1.5
a = [0, 1, 2, 3, 4, 5]
for label, expr in [
    ("subscript", "a[Idx()]"),
    ("slice bound", "a[Idx():]"),
    ("range", "list(range(Idx()))"),
    ("range 2-arg", "list(range(Idx(), 5))"),
    ("repeat r", "[0] * Idx()"),
    ("repeat l", "Idx() * [0]"),
    ("str repeat", "'ab' * Idx()"),
    ("bytes count", "bytes(Idx())"),
    ("chr", "chr(Idx())"),
    ("hex", "hex(Idx())"),
    ("bin", "bin(Idx())"),
    ("oct", "oct(Idx())"),
    ("int()", "int(Idx())"),
    ("int() int-only", "int(IntOnly())"),
    ("subscript int-only", "a[IntOnly()]"),
    ("range int-only", "list(range(IntOnly()))"),
    ("hex int-only", "hex(IntOnly())"),
    ("chr int-only", "chr(IntOnly())"),
    ("non-int __index__", "a[BadIdx()]"),
]:
    try:
        print(label, "->", repr(eval(expr)))
    except TypeError as e:
        print(label, "-> TypeError:", e)
#==#
# ── __slots__: restriction, inheritance, and the "__dict__" entry ───────────
class A:
    __slots__ = ("a",)
class Restricted(A):
    __slots__ = ("b",)
class Unrestricted(A):
    pass
class Empty(A):
    __slots__ = ()
# A literal "__dict__" entry asks for an instance dict ALONGSIDE the slots, so
# the instance is not restricted at all.
class WithDict:
    __slots__ = ("p", "__dict__")
r = Restricted()
r.a, r.b = 1, 2
print(r.a, r.b, A.__slots__, Restricted.__slots__)
u = Unrestricted()
u.a, u.anything = 1, 2
print(u.a, u.anything)
e = Empty()
e.a = 5
print(e.a)
w = WithDict()
w.p, w.other = 1, 2
print(w.p, w.other)
def try_set(obj, name):
    try:
        setattr(obj, name, 1)
        return "NO-RAISE"
    except AttributeError as ex:
        return type(ex).__name__ + ": " + str(ex)
print("restricted ->", try_set(r, "nope"))
print("empty slots ->", try_set(e, "nope"))
print("with-dict   ->", try_set(w, "nope"))
for label, fn in [("vars slotted", lambda: vars(r)),
                  ("dict slotted", lambda: r.__dict__)]:
    try:
        fn()
        print(label, "-> NO-RAISE")
    except (AttributeError, TypeError) as ex:
        print(label, "->", type(ex).__name__ + ":", ex)
#==#
# ── a module carries the dunders its KIND carries ───────────────────────────
# `sys` is compiled into the interpreter in both implementations, so it is the
# one module whose shape can be compared directly. A builtin has no `__file__`;
# everything else here it does have.
import sys
print(sorted(k for k in ("__name__", "__doc__", "__package__", "__loader__",
                         "__spec__") if hasattr(sys, k)))
print(sys.__name__, repr(sys.__package__), hasattr(sys, "__file__"))
# A module loaded FROM a file has one, and it is that file.
import os.path
print(os.path.__name__, hasattr(os.path, "__file__"))
#==#
# ── a memoryview is a WINDOW on live memory, not a snapshot ──────────────────
# pythonrs reported `mv.readonly == False` and then refused every write with
# `TypeError: 'memoryview' object does not support item assignment` — the view
# was read-only in fact while advertising otherwise. Each refusal below has its
# own wording in CPython, and generic text for any of them is a divergence: a
# read-only view, a non-int element, an out-of-range element, a non-buffer
# right-hand side and a delete are five different diagnoses.
ba = bytearray(b"hello")
mv = memoryview(ba)
ro = memoryview(b"hello")


def t(label, fn):
    try:
        fn()
        print(label, "->", ba)
    except BaseException as e:
        print(label, "->", type(e).__name__ + ":", e)


print(mv.readonly, ro.readonly, mv.itemsize, mv.format, mv.ndim, mv.shape)
t("item", lambda: mv.__setitem__(0, 88))
t("neg", lambda: mv.__setitem__(-1, 89))
t("ro", lambda: ro.__setitem__(0, 88))
t("big", lambda: mv.__setitem__(0, 256))
t("neg-elem", lambda: mv.__setitem__(0, -1))
t("float-elem", lambda: mv.__setitem__(0, 1.5))
t("bytes-elem", lambda: mv.__setitem__(0, b"a"))
t("oob", lambda: mv.__setitem__(9, 1))
t("oob-neg", lambda: mv.__setitem__(-9, 1))
t("strkey", lambda: mv.__setitem__("a", 1))
t("slice", lambda: mv.__setitem__(slice(1, 3), b"YZ"))
t("slice-short", lambda: mv.__setitem__(slice(1, 3), b"Y"))
t("slice-list", lambda: mv.__setitem__(slice(1, 3), [1, 2]))
t("slice-str", lambda: mv.__setitem__(slice(0, 2), "ab"))
t("slice-step", lambda: mv.__setitem__(slice(None, None, 2), b"abc"))
t("slice-rev", lambda: mv.__setitem__(slice(None, None, -1), b"12345"))
t("del", lambda: mv.__delitem__(0))
t("del-slice", lambda: mv.__delitem__(slice(0, 2)))
# A write lands in the BACKING buffer, so every other view sees it, and a
# sliced view's index 0 is the backing buffer's `start`, not its own.
win = memoryview(ba)[1:3]
t("window", lambda: win.__setitem__(0, 90))
print(bytes(mv), bytes(win), ba, mv.tolist(), mv.hex())
#==#
# ── `__index__` is honoured on the STORE side, not just the load ─────────────
# `__index__` means "this object IS an integer", so CPython reaches it wherever
# one is wanted. pythonrs consulted it when READING a subscript and nowhere
# else, so `L[Idx(1)]` returned a value and `L[Idx(1)] = 9` raised
# `TypeError: list indices must be integers`. The explicit dunder call is the
# same slot in CPython and had drifted the same way.
class Idx:
    def __init__(self, n):
        self.n = n

    def __index__(self):
        return self.n


class Bad:
    def __index__(self):
        raise ValueError("boom")


class NotInt:
    def __index__(self):
        return "x"


def r(label, fn):
    try:
        print(label, "->", fn())
    except BaseException as e:
        print(label, "->", type(e).__name__ + ":", e)


L = [10, 20, 30, 40]
b2 = bytearray(b"abcdef")
r("load", lambda: L[Idx(1)])
r("load-dunder", lambda: L.__getitem__(Idx(1)))
r("store", lambda: (L.__setitem__(Idx(1), 99), L)[1])
r("store-syntax", lambda: (L.__setitem__(Idx(2), 98), L)[1])
r("del", lambda: (L.__delitem__(Idx(0)), L)[1])
r("bounds", lambda: (L.__setitem__(slice(Idx(0), Idx(1)), [7]), L)[1])
r("ba-subscript", lambda: (b2.__setitem__(Idx(1), 65), b2)[1])
r("ba-element", lambda: (b2.__setitem__(0, Idx(66)), b2)[1])
r("mv-element", lambda: (memoryview(b2).__setitem__(2, Idx(67)), b2)[1])
r("raises", lambda: L.__setitem__(Bad(), 9))
r("nonint", lambda: L.__setitem__(NotInt(), 9))
r("elem-raises", lambda: b2.__setitem__(0, Bad()))
# A MAPPING is the exception: it keys on the OBJECT, so coercing an `__index__`
# key would merge `d[Idx(1)]` and `d[1]` into one slot.
d = {}
d[Idx(1)] = "obj"
d[1] = "int"
print(len(d), d[1], sorted(map(type(0).__name__.__eq__, [1])))
#==#
# ── the reflected operand goes first when its type is a subclass ─────────────
# CPython's `SLOT1BINFULL`/`do_richcompare` rule: with `class C(A)` overriding
# the reflected dunder, `A() op C()` runs `C.__rop__` and never reaches
# `A.__op__`. pythonrs always ran the forward half first, so a subclass could
# not intercept its own operations. The mirror-image rule is that two operands
# of the SAME type never consult the reflected dunder for ARITHMETIC (they do
# for comparison), so `A() + A()` whose `__add__` declines raises even though
# `__radd__` exists.
def t(label, fn):
    try:
        print(label, "->", fn())
    except BaseException as e:
        print(label, "->", type(e).__name__ + ":", e)


class A:
    def __init__(self, v=1):
        self.v = v

    def __add__(self, o):
        print("A.__add__")
        return NotImplemented

    def __lt__(self, o):
        print("A.__lt__")
        return NotImplemented


class C(A):
    def __radd__(self, o):
        return ("C.radd", self.v)

    def __gt__(self, o):
        return "C.gt"


class Inherit(A):
    pass


class OnlyRefl:
    def __radd__(self, o):
        return "only-radd"


t("subclass-first", lambda: A(1) + C(2))
t("subclass-cmp", lambda: A(1) < C(2))
t("inherited-no-reorder", lambda: A(1) + Inherit(2))
t("same-type-arith", lambda: A(1) + A(2))
t("same-type-refl-only", lambda: OnlyRefl() + OnlyRefl())
t("same-type-cmp", lambda: A(1) < A(2))
#==#
# ── an augmented assignment is named `op=` in its own failure ────────────────
# `x >>= y` that no dunder answers is `unsupported operand type(s) for >>=`.
# pythonrs reported the binary fallback it used internally (`for >>`, and
# `for ** or pow()` for `**=`), leaking an implementation detail into all
# thirteen messages.
class Bare:
    pass


for op in ("+=", "-=", "*=", "/=", "//=", "%=", "**=", "@=", "&=", "|=", "^=", "<<=", ">>="):
    try:
        exec("x = Bare()\nx " + op + " 2")
    except TypeError as e:
        print(op, e)
#==#
# ── a sequence reports its own concat/repeat refusal ─────────────────────────
# `[1] + obj` is `can only concatenate list (not "T") to list`, a bytes concat
# is `can't concat T to bytes`, and a repeat by a non-integer is `can't multiply
# sequence by non-int of type 'T'` whichever side the sequence is on — none of
# them the generic unsupported-operand message pythonrs gave.
class Plain:
    pass


for expr in (
    "[1] + Plain()",
    "(1,) + Plain()",
    "'a' + Plain()",
    "b'a' + Plain()",
    "bytearray(b'a') + Plain()",
    "[1] * Plain()",
    "Plain() * [1]",
    "'a' * Plain()",
    "Plain() + [1]",
    "{1} + Plain()",
):
    try:
        print(expr, "->", eval(expr))
    except TypeError as e:
        print(expr, "->", e)
#==#
# ── `math` reads its arguments through the numeric protocol ──────────────────
# Every arm read its argument as `as_f(v).unwrap_or(0.0)`, so a string, a None
# and a bignum all computed against `0.0` and returned a plausible NUMBER:
# `math.sqrt("s")` was `0.0` and `math.sqrt(10**30)` was `0.0`. The integer
# functions refused every `__index__` object and blamed `'float'` whatever the
# argument was, and `math.factorial(2.0)` answered `1`.
import math


class F:
    def __float__(self):
        return 2.25


class I:
    def __index__(self):
        return 7


class Nope:
    pass


def m(label, fn):
    try:
        print(label, "->", fn())
    except BaseException as e:
        print(label, "->", type(e).__name__ + ":", e)


for tag, arg in (("F", F()), ("I", I()), ("N", Nope()), ("str", "s"), ("none", None)):
    m("sqrt-" + tag, lambda a=arg: math.sqrt(a))
    m("floor-" + tag, lambda a=arg: math.floor(a))
    m("trunc-" + tag, lambda a=arg: math.trunc(a))
    m("isqrt-" + tag, lambda a=arg: math.isqrt(a))
    m("fact-" + tag, lambda a=arg: math.factorial(a))
# An INT argument stays exact: it must not travel through a double.
print(math.floor(10**30), math.ceil(-(10**30)), math.trunc(10**30), math.sqrt(10**30))
print(math.gcd(I(), 14), math.lcm(I(), 2), math.lcm(4, 6), math.lcm(0, 5))
m("fact-float", lambda: math.factorial(2.0))
# The SIGN is reported before the magnitude, and `perm(n)` is `n!` — so a
# negative argument to either is factorial's refusal, not an overflow and not
# perm's own "n must be a non-negative integer".
m("fact-neg", lambda: math.factorial(-5))
m("fact-neg-huge", lambda: math.factorial(-(10**30)))
m("perm-neg", lambda: math.perm(-5))
m("perm-neg-huge", lambda: math.perm(-(10**30)))
m("comb-neg", lambda: math.comb(-5, 2))
m("comb-neg-k", lambda: math.comb(5, -2))
m("perm-huge", lambda: math.perm(10**30))
m("comb-full", lambda: math.comb(10**30, 10**30))
# `fmod`/`remainder` raise where C answers NaN, and an exact zero remainder
# keeps the dividend's sign.
m("fmod-zero", lambda: math.fmod(1, 0))
m("fmod-inf", lambda: math.fmod(float("inf"), 2))
m("rem-zero", lambda: math.remainder(1, 0))
m("rem-inf", lambda: math.remainder(1, float("inf")))
print(math.remainder(-2.0, 2), math.remainder(2.0, 2), math.fmod(float("nan"), 2))
#==#
# ── the rounding dunders are consulted, and `complex()` is a protocol ────────
# `__trunc__`/`__floor__`/`__ceil__` and `__complex__` had no caller at all:
# `math.floor(obj)` answered `0` and `complex(obj)` answered `0j` for every
# object, including ones that define none of them.
import math


class R:
    def __trunc__(self):
        return "T"

    def __floor__(self):
        return "FL"

    def __ceil__(self):
        return "CE"

    def __round__(self, d=None):
        return ("R", d)


class Cx:
    def __complex__(self):
        return 3 + 4j


class Fl:
    def __float__(self):
        return 2.5


class Ix:
    def __index__(self):
        return 4


class Bare2:
    pass


def c(label, fn):
    try:
        print(label, "->", fn())
    except BaseException as e:
        print(label, "->", type(e).__name__ + ":", e)


print(math.floor(R()), math.ceil(R()), math.trunc(R()), round(R()), round(R(), 2))
c("cx-proto", lambda: complex(Cx()))
c("cx-float", lambda: complex(Fl()))
c("cx-index", lambda: complex(Ix()))
c("cx-none", lambda: complex(Bare2()))
c("cx-imag", lambda: complex(1, Bare2()))
c("cx-real-2arg", lambda: complex("1+2j", 1))
c("cx-pair", lambda: complex(Fl(), Ix()))
# `float()` names the defining type in a bad `__float__` return, and reads a
# bytes buffer as the numeric string it spells.
class BadFloat:
    def __float__(self):
        return 1


c("bad-float", lambda: float(BadFloat()))
c("float-bytes", lambda: float(b"1.5"))
c("float-bytearray", lambda: float(bytearray(b" 2.5 ")))
c("float-bytes-bad", lambda: float(b"x"))
c("divmod-unsupported", lambda: divmod([], 3))
#==#
# ── a slice bound that is not an integer is refused, not ignored ─────────────
# `slice_bounds` reads an unusable bound as "absent", so `L[:2.5]`, `L['x':]`
# and `L[::[]]` all returned the WHOLE sequence instead of raising. Silent
# wrong answers, not a missing error.
L = [1, 2, 3, 4, 5]


class Ix2:
    def __index__(self):
        return 2


for expr in (
    "L[:2.5]",
    "L['x':]",
    "L[::[]]",
    "'abcde'[:2.5]",
    "(1, 2, 3)[:{}]",
    "L[:Ix2()]",
    "L[Ix2():]",
    "L[None:2]",
    "L[:10**30]",
):
    try:
        print(expr, "->", eval(expr))
    except TypeError as e:
        print(expr, "->", type(e).__name__ + ":", e)
#==#
# ── `exec` inside a function persists a `global` binding ─────────────────────
# An in-function `exec` discards its writes because they belong to the caller's
# LOCALS mapping — but a `global` declaration retargets the write at the module
# globals, which persist. pythonrs dropped those too, so no `exec` inside a
# function could ever set a module global.
g1 = 1
g2 = 1
g3 = 1


def set_global():
    exec("global g1\ng1 = 99")


def aug_global():
    exec("global g2\ng2 += 10")


def keep_local():
    exec("g3 = 77")
    return "ran"


set_global()
aug_global()
print(keep_local(), g1, g2, g3)
#==#
# ── `gamma`/`lgamma` are CPython's OWN code, and `erf` is the platform's ─────
# pythonrs answered all four out of the pure-Rust `libm` crate, which is a
# different approximation from either: across `[-6, 6]` in steps of 0.01 that
# disagreed in the last place on 312/1201 points for `erf`, 390 for `erfc`,
# 907 for `gamma` and 976 for `lgamma`. CPython calls the platform's `erf`/
# `erfc` (`FUNC1A(erf, erf, …)`) but ships its own Lanczos `m_tgamma`/
# `m_lgamma`, because the platform ones are not accurate enough (gh-70309) —
# so matching means running each from the same source. `lgamma(-inf)` is `inf`,
# not the domain error pythonrs raised: it is the log of a MAGNITUDE.
import math

for i in range(-450, 451, 7):
    x = i / 100.0
    row = []
    for name in ("erf", "erfc", "gamma", "lgamma"):
        try:
            row.append(repr(getattr(math, name)(x)))
        except ValueError as e:
            row.append(str(e))
    print(x, " ".join(row))
for v in (0.0, -0.0, 1e-30, -1e-30, 170.0, 171.0, -140.5, 141.5, -200.5, 200.5,
          float("inf"), float("-inf")):
    for name in ("gamma", "lgamma"):
        try:
            print(name, repr(v), repr(getattr(math, name)(v)))
        except (ValueError, OverflowError) as e:
            print(name, repr(v), type(e).__name__ + ":", e)
print([math.gamma(n) for n in range(1, 24)] == [float(math.factorial(n - 1)) for n in range(1, 24)])
#==#
# ── keyword binding on builtins that read positionals only ──────────────────
# `pow`, `math.isclose` and `itertools.groupby` all accept by keyword what they
# also accept positionally. Each used to read the positional slots alone, so the
# keyword forms did not raise — they answered with a DEFAULT: `pow(2, exp=3)`
# was 2, `pow(2, 3, mod=5)` was 8, `isclose(a, b, rel_tol=<obj with __float__>)`
# compared at 1e-09, and `groupby(xs, key=f)` grouped by the raw element while
# reporting it as the key. Values only, no message text: this corpus is compared
# against any reference from 3.9 on and the wordings moved between releases.
import itertools
import math

print(pow(2, 3), pow(2, 3, 5), pow(base=2, exp=3), pow(2, exp=3))
print(pow(base=2, exp=3, mod=5), pow(2, 3, mod=5), pow(2, exp=3, mod=5))
print([(k, list(g)) for k, g in itertools.groupby([1, 1, 2, 3, 3], key=lambda v: v % 2)])
print([(k, list(g)) for k, g in itertools.groupby([1, 1, 2, 3, 3], lambda v: v % 2)])
print([(k, list(g)) for k, g in itertools.groupby(["a", "bb", "cc", "d"], key=len)])


class Half:
    def __float__(self):
        return 0.5


print(math.isclose(1.0, 1.4, rel_tol=Half()), math.isclose(1.0, 1.4, abs_tol=Half()))
print(math.isclose(1.0, 1.0001, rel_tol=1e-3), math.isclose(1.0, 1.4, abs_tol=1))
# `bool` inherits int's numeric descriptors, and they all yield an INT.
print(True.real, False.real, True.numerator, True.conjugate(), (3).real)
print(type(True.real) is int, True.real is True, (True.imag, True.denominator))
# A negative `r` is a ValueError from all three combinatoric generators, not an
# empty (or single-empty-tuple) result. `fn.__name__` is load-bearing here, not
# decoration: a module-level builtin reports its BARE name, and printing it is
# what caught `itertools.permutations.__name__` answering the dotted string.
for fn in (itertools.permutations, itertools.combinations,
           itertools.combinations_with_replacement):
    try:
        print(fn.__name__, list(fn("AB", -1)))
    except ValueError as e:
        print(fn.__name__, type(e).__name__, e)


# A slice reprs its BOUNDS, so an instance bound dispatches its own `__repr__`
# instead of falling back to the default `<Cls object at 0x…>`. The recursive
# shape is load-bearing: `slice_repr` takes no reentrancy guard, so the `[...]`
# marker comes from the list in between and the inner slice re-prints in full.
class Bound:
    def __init__(self, v):
        self.v = v

    def __repr__(self):
        return "Bound<%s>" % self.v


print(repr(slice(Bound(1), Bound(2))), repr(slice(None, Bound(5))))
print(repr(slice(Bound(1), Bound(2), Bound(3))))
_cyc = []
_cyc.append(slice(_cyc))
print(repr(_cyc[0]))

# Keyword arguments to builtins. A name the callee does not take is a TypeError;
# it must never be DROPPED, because dropping it silently re-runs the call in its
# zero-argument form and answers wrong rather than raising.
print(round(2.567, ndigits=2), round(number=2.567, ndigits=2), round(number=2.567))
print(sum([1, 2, 3], start=10), sum([1, 2, 3], 10))
print(str(object=5), str(object=b"ab", encoding="utf-8"), str(b"ab", encoding="utf-8"))
print(bytes(source=[1, 2]), bytes(source="ab", encoding="utf-8"))
print(complex(real=1, imag=2), complex(imag=2), complex(real=1))
print(list(enumerate(iterable=[1, 2], start=3)))
print(int("ff", base=16))
for expr in [
    "float(x='1.5')", "bool(x=1)", "list(iterable=[1,2])", "tuple(iterable=[1,2])",
    "set(iterable=[1])", "frozenset(iterable=[1])", "len(obj=[1])", "abs(x=-1)",
    "repr(obj=1)", "hash(obj=1)", "id(obj=1)", "any(iterable=[1])", "all(iterable=[1])",
    "divmod(x=7,y=2)", "chr(i=65)", "ord(c='a')", "hex(number=255)", "oct(number=8)",
    "bin(number=5)", "range(stop=3)", "slice(stop=3)", "iter(object=[1])",
    "dir(object=1)", "vars(object=1)", "ascii(obj=1)", "reversed(sequence=[1])",
    "getattr(object=1, name='real')", "isinstance(obj=1, class_or_tuple=int)",
    "format(value=3.5, format_spec='.2f')", "sorted([3,1], bad=1)",
    "sorted(iterable=[3,1])", "int(x='12')", "int(bad=1)", "int(base=16)",
    "type(object=1)", "object(x=1)", "map(func=str)", "map(str,[1],bad=1)",
    "zip([1], iterables=[2])", "sum(bad=1)", "sum([1], start=1, bad=2)",
    "pow(zz=1)", "round(x=1)", "round(2.567, 2, 3)", "enumerate(zz=1)",
    "str(bad=1)", "bytes(bad=1)", "complex(real=1, bad=2)",
    "eval(expression='1')", "exec(source='1')",
]:
    try:
        print(expr, "->", repr(eval(expr)))
    except TypeError as e:
        print(expr, "-> TypeError:", e)


import re

# CPython 3.13 renamed `re.error` to `re.PatternError` and kept the old name as
# an ALIAS of the same object, so both `__name__`s read `PatternError` and the
# two are identical. Either name must still catch a compile error.
print(re.error.__name__, re.PatternError.__name__, re.PatternError is re.error)
print(re.error.__module__)
try:
    re.compile("(")
except re.PatternError as _e:
    print("caught", type(_e).__name__, isinstance(_e, re.error))
#==#
# ── re: CPython's empty-match rule (3.7+) across findall/finditer/sub/split ──
# After a NON-empty match an empty one may sit right where it ended; after an
# EMPTY one the next may not be empty at the same spot. Both Rust engines'
# iterators refuse the first case, so `x*` over 'abxd' lost the empty match
# after the 'x'.
import re
for p, s in [("x*", "abxd"), ("", "abc"), (r"\b", "ab cd"), ("a*", "baaac"), ("a?", "aab"), ("a|", "bab")]:
    print(repr(p), re.findall(p, s), re.split(p, s), [m.span() for m in re.finditer(p, s)],
          re.sub(p, "-", s), re.subn(p, "-", s)[1])
#==#
# ── re: replacement templates parsed like re._parser.parse_template ─────────
import re
for r in [r"\.", r"\0", r"\101", r"[\2]", r"\g<n>\g<0>\g<1>$1", r"\a\b\f\t\v\\", r"\1\1",
          r"\q", r"\10", r"\g<5>", r"\g<x>", r"\gx", r"\x41", r"\400"]:
    try:
        print(repr(r), repr(re.sub(r"(?P<n>a)(b)?", r, "xa ab")))
    except (re.error, IndexError) as e:
        print(repr(r), type(e).__name__, e)
#==#
# ── re: `pos` keeps the text before it in view; endpos truncates ────────────
import re
p = re.compile(r"^a|b")
print(p.search("ba", 1), p.search("xa", 1), p.match("ba", 1), p.match("ab", 1).span())
print(re.compile(r"(?<=x)a").search("xa", 1).span(), re.compile(r"\ba").search("xa", 1))
print(re.compile("a$").search("ab", 0, 1).span(), re.compile("b").search("abc", 0, 1))
#==#
# ── re.Match / re.Pattern surface ───────────────────────────────────────────
import re
m = re.search(r"(?P<a>x)(?P<b>y)?(z)", "--xz--")
print(m[0], m["a"], m[2], m[3], m.regs, m.lastgroup, m.lastindex, m.re.pattern)
print(m.re is re.compile(r"(?P<a>x)(?P<b>y)?(z)"), m.expand(r"<\1|\g<a>|\2|\3>"))
print(re.match(r"(?P<k>a)(b)", "ab").lastgroup, re.match(r"(a)(?P<k>b)", "ab").lastgroup)
for bad in ["m.start(9)", "m.end('q')", "m.span(-1)", "m[5]", "m['zz']"]:
    try:
        print(eval(bad))
    except IndexError as e:
        print(bad, "IndexError:", e)
pat = re.compile("(a)(?P<n>b)")
print(pat.groupindex, pat.groupindex["n"], dict(pat.groupindex), pat.groups)
print(re.compile("a").flags, re.compile("a", re.I).flags, re.compile("(?im)a").flags,
      re.compile("a", re.A).flags, re.compile(b"a").flags)
#==#
# ── `**` and dict() take ANY mapping, and reject what is not one ────────────
# Only a plain dict used to spread: a dict subclass, a mappingproxy, ChainMap or
# a user class with keys()/__getitem__ spread as NOTHING, and `{**[1]}` was {}.
import collections, types
class M:
    def keys(self): return ["a", "b"]
    def __getitem__(self, k): return k.upper()
class D(dict): pass
class K(dict):                      # keys/__getitem__ overridden: storage wins
    def keys(self): return ["only"]
    def __getitem__(self, k): return 42
class K2(K):                        # __iter__ overridden: keys() is consulted
    def __iter__(self): return iter(["only"])
def f(**kw): return kw
for name, obj in [("M", M()), ("D", D(z=1)), ("ChainMap", collections.ChainMap({"p": 1}, {"q": 2})),
                  ("proxy", types.MappingProxyType({"m": 1})), ("K", K(only=1, other=2)),
                  ("K2", K2(only=1, other=2))]:
    print(name, {**obj}, {"k": 0, **obj}, dict(obj), f(**obj))
u = {}
u.update(M()); u.update(types.MappingProxyType({"z": 9})); u.update([("p", 1)], q=2)
print(u)
for bad in ["{**[1]}", "{**1}", "dict([(1, 2, 3)])", "dict([(1,)])", "{}.update([(1, 2, 3)])",
            "dict(**{1: 2})", "f(**{1: 2})", "f(**{'a': 1}, **{'a': 2})", "dict(a=1, **{'a': 2})"]:
    try:
        print(bad, eval(bad))
    except (TypeError, ValueError) as e:
        print(bad, type(e).__name__, e)
#==#
# ── `f(**x)` where x is not a mapping names the callable ────────────────────
def g(**kw): return kw
g(**[1])
#==#
# ── PEP 3131 identifiers ────────────────────────────────────────────────────
é = 1
π = 3.14
变量 = "v"
def función(año, *, größe=2): return año * größe
class Ñandú:
    peso = 5
    def método(self): return self.peso
x·y = 7
print(é, π, 变量, función(3), función(año=1, größe=4), Ñandú().método(), x·y)
for ñ in range(2): print(ñ)
print(f"{é + 1}", Ñandú.__name__, función.__code__.co_varnames)
#==#
# ── a non-ASCII character that cannot start a name is `invalid character` ───
y = a€b
#==#
# ── carets: `return f(...)` hides them only as the line's FIRST statement ───
def f(d): return d["missing"]
def g(): return f({})
g()
#==#
# ── a `**` merge error names the callee as `_PyObject_FunctionStr` does ─────
class B:
    def m(self, **kw): pass
class C(B): pass
def outer():
    def inner(**kw): pass
    fn = inner
    return [lambda: inner(**{'a': 1}, **{'a': 2}), lambda: fn(**[2])]
for call in outer() + [lambda: C().m(**[1]), lambda: C().m(a=1, **{'a': 2}),
                       lambda: [].append(**[1]), lambda: {}.update(**{'a': 1}, **{'a': 2})]:
    try:
        call()
    except TypeError as e:
        print(e)
#==#
# ── a bare `*` is a marker, not a `*args` parameter ─────────────────────────
def h(a, *, b=2): pass
def h3(a, *r, b=2, **k): x = 1
def h4(*, k): pass
for fn in (h, h3, h4):
    c = fn.__code__
    print(c.co_varnames, c.co_flags & 0xF, c.co_nlocals, c.co_argcount, c.co_kwonlyargcount)
#==#
# ── a `yield` nested in an expression makes a generator ─────────────────────
def g1():
    print((yield 1) + 1)
    d = {'k': (yield 2)}
    raise ValueError((yield d))
gen = g1()
print(next(gen), gen.send(5), gen.send('v'))
try:
    gen.send('payload')
except ValueError as e:
    print('VE', e)
#==#
# ── a comprehension has no frame of its own (PEP 709) ───────────────────────
def f(xs):
    return [x.z for x in xs]
f([1])
#==#
# ── a generator's frame is in the traceback; `for` advances on its iterable ─
def g(n):
    yield 1
    yield 1 / n
for v in g(0):
    pass
#==#
# ── `dict()` pair sequences, and the three-argument `__pow__` ───────────────
# A pair of the wrong length names its index and length (`dict_merge_from_seq2`);
# it used to be a TypeError with no index. `__pow__(exp, mod)` is three-argument
# `pow()` — the modulus was being dropped.
for bad in ([(1, 2, 3)], [(1, 2), 'abc'], [[1]]):
    for build in (dict, lambda s: {}.update(s)):
        try:
            build(bad)
        except ValueError as e:
            print(type(e).__name__, e)
print((5).__pow__(2, 3), (5).__rpow__(2, 3), (5).__pow__(2, None), True.__pow__(2, 3))
for args in ((2, 0), (2.5, 3)):
    try:
        print((5).__pow__(*args))
    except ValueError as e:
        print(type(e).__name__, e)
try:
    (2.0).__pow__(2, 3)
except TypeError as e:
    print(type(e).__name__, e)
#==#
# ── `OSError(...)` splits its arguments and picks the errno's subclass ───────
# `oserror_init`: two to five arguments are (errno, strerror, filename,
# winerror, filename2), `args` keeps the first two, and constructing `OSError`
# itself narrows to the subclass the errno maps to (`errno.EAGAIN` is 35 on
# macOS and 11 on Linux, so the map is keyed by the platform's constants).
import errno
for args in [(errno.ENOENT, 'nf'), (errno.ENOENT, 'nf', 'f.txt'),
             (errno.EACCES, 'pd', 'a', None, 'b'), ('just',), (),
             (errno.EAGAIN, 'again'), (errno.ECONNREFUSED, 'r'), (errno.ETIMEDOUT, 't'),
             (errno.EPIPE, 'p'), (errno.ESRCH, 's'), (errno.EISDIR, 'd'), (10 ** 6, 'x')]:
    e = OSError(*args)
    print(type(e).__name__, repr(e.args), '|', e, '|', e.errno, e.strerror, e.filename, e.filename2)
print(type(IOError(errno.ENOENT, 'x')).__name__, type(PermissionError(errno.ENOENT, 'x')).__name__)
b = BlockingIOError(errno.EAGAIN, 'again', 7)
print(b.characters_written, b.filename, b)
class MyOS(OSError):
    pass
class Wrapped(OSError):
    def __init__(self, *a):
        super().__init__(*a)
        self.extra = 1
for cls in (MyOS, Wrapped):
    e = cls(errno.ENOENT, 'm', 'p')
    print(type(e).__name__, e, e.args, e.errno, e.strerror, e.filename)
try:
    raise OSError(errno.EEXIST, 'exists', '/x')
except FileExistsError as e:
    print('caught', e, e.errno)
#==#
# ── `complex`: signed zeros survive construction and repr ────────────────────
# `complex(0, -0.0)` kept a `-0.0` imaginary part only if the first argument
# was not complex (`ci.real += cr.imag` runs only for a complex `real`), and
# repr chose the imaginary sign by `>= 0.0`, which a `-0.0` passes.
for c in [complex(0, -0.0), complex(-0.0, -0.0), complex(1, -0.0), -(0j),
          complex(-0.0, 1), complex('1-0j')]:
    print(repr(c), str(c), c.real, c.imag)
#==#
# ── `complex.__format__` ─────────────────────────────────────────────────────
# Each part is a float under the same spec; the imaginary part always carries a
# sign unless the real part is dropped; no presentation type means repr-style
# parts in parentheses. Zero padding and `=` alignment are refused.
for spec in ['', '.2f', '>20', '+.3e', 'g', '.3g', '^30.1f', '10', ',.2f', '.0f',
             'E', 'G', 'n', '#.0f', '+', ' ', '.0', '*^20.2f', '<12', '_.1e', ',']:
    print(repr(spec), [format(c, spec) for c in (1 + 2j, -1.5 - 0.25j, 3j, -0j, 1234.5 + 6789j)])
for spec in ['%', 'x', 's', '010', '=10', '0<10']:
    try:
        format(1j, spec)
    except ValueError as e:
        print(repr(spec), e)
print(f'{1+2j:*^20.2f}|{2j:.1f}|{(1+1j)!r:>10}|{complex("nan+infj"):F}')
#==#
# ── a format spec is parsed whole before it is applied ───────────────────────
# Trailing characters, a `.` with no precision, `,` with `_`, and a
# presentation type the value's `__format__` does not know are all errors,
# not silently ignored. (The trailing-junk message gained its operand in 3.11,
# so only the exception type is compared for those three.)
for value, spec in [(1.5, '.2fx'), (1, 'dd'), ('a', 'ss')]:
    try:
        format(value, spec)
    except ValueError as e:
        print(repr(spec), type(e).__name__)
for value, spec in [(1.5, '.f'), (1, ',_'),
                    (1, '_,'), (1.5, 'q'), (1, 'q'), (True, 'q'), (2 ** 70, 'q'),
                    (1.5, 'r'), (1.5, 'd'), (1, ',x'), (1, '_c'), (1, ',n')]:
    try:
        print(repr(spec), repr(format(value, spec)))
    except ValueError as e:
        print(repr(spec), e)
print(format(255, '_b'), format(255, '_x'), format(1.5, ',%'), format(1, 'e'), format(1, '%'))
#==#
# ── `round(x, ndigits)` rounds the exact binary value ────────────────────────
# A negative `ndigits` used to divide by a power of ten in floating point first,
# rounding twice: `round(1.5e300, -300)` was `1.0000000000000006e+300`.
for v in [1.5e300, 1250.0, 1350.0, -1250.0, 2.5e-5, 123456.789, 5e-324, -15.0,
          25.0, 1e22, 9.5e15, -0.0, 1234.5678]:
    print(v, [round(v, d) for d in (-1, -2, -3, -300, -308, -309, -400, 0, 2, 323, 324)])
try:
    round(1.7976931348623157e308, -308)
except OverflowError as e:
    print(type(e).__name__, e)
#==#
# ── the structured `UnicodeError`s ───────────────────────────────────────────
# `UnicodeDecodeError(encoding, object, start, end, reason)` and its two
# siblings validate their arguments, expose them as attributes, and render
# their message from them; a codec failure carries the same five arguments.
for make in ["UnicodeDecodeError('utf-8', b'\\xff', 0, 1, 'bad')",
             "UnicodeDecodeError('utf-8', b'ab\\xff\\xfe', 2, 4, 'bad')",
             "UnicodeDecodeError('utf-8', bytearray(b'\\xff'), 0, 1, 'r')",
             "UnicodeEncodeError('ascii', 'a\\xe9', 1, 2, 'nope')",
             "UnicodeEncodeError('ascii', '\\u20ac', 0, 1, 'nope')",
             "UnicodeEncodeError('ascii', '\\U0001f600', 0, 1, 'nope')",
             "UnicodeEncodeError('ascii', 'abcd', 1, 3, 'nope')",
             "UnicodeTranslateError('abc', 1, 2, 'why')",
             "UnicodeTranslateError('abc', 0, 3, 'why')",
             "UnicodeDecodeError('x')", "UnicodeDecodeError(1, b'', 0, 1, 'r')",
             "UnicodeDecodeError('u', 'str', 0, 1, 'r')",
             "UnicodeEncodeError('ascii', b'x', 0, 1, 'nope')"]:
    try:
        e = eval(make)
        print(repr(e), '|', e, '|', repr(e.encoding), repr(e.object), e.start, e.end, e.reason)
    except TypeError as x:
        print(make, '->', x)
for data, enc in [(b'a\xffb', 'ascii'), (b'\xe2\x82', 'utf-8'), (bytearray(b'\xff'), 'utf-8'),
                  (b'\x00\xd8', 'utf-16-le'), (b'\x00\xd8a\x00', 'utf-16-le'),
                  (b'\x00\xdca\x00', 'utf-16-le'), (b'ab\x00', 'utf-16-le'),
                  (b'\x00\x00\x11\x00', 'utf-32-le'), (b'\x00\xd8\x00\x00', 'utf-32-le')]:
    try:
        data.decode(enc)
    except UnicodeDecodeError as e:
        print(enc, e.args, e.start, e.end, repr(e.object), '|', e)
for text, enc in [('a€b€€', 'latin-1'), ('\U0001f600x', 'ascii')]:
    try:
        text.encode(enc)
    except UnicodeEncodeError as e:
        print(enc, e.args, e.start, e.end, '|', e)
e = UnicodeDecodeError('utf-8', b'\xff', 0, 1, 'bad')
e.reason = 'changed'
print(e, e.args)
#==#
# ── an iteration's own terminator is not left behind as exception context ────
# The `StopIteration` a user `__next__` ends with, and the `IndexError` that
# ends `__getitem__` iteration, are consumed by the loop; they used to stay
# installed and became the `__context__` of every later exception.
class Seq:
    def __getitem__(self, i):
        if i >= 3:
            raise IndexError
        return i
class It:
    def __init__(self):
        self.n = 0
    def __iter__(self):
        return self
    def __next__(self):
        self.n += 1
        if self.n > 2:
            raise StopIteration
        return self.n
def context_after(label):
    try:
        raise KeyError(label)
    except KeyError as e:
        print(label, repr(e.__context__))
for x in Seq():
    pass
context_after('for over __getitem__')
list(It()); context_after('list(iterator)')
sorted(It()); context_after('sorted(iterator)')
for x in It():
    pass
context_after('for over iterator')
x, y = It(); context_after('unpacking')
dict(zip(It(), It())); context_after('zip')
try:
    raise ValueError('outer')
except ValueError:
    list(Seq())
    try:
        raise KeyError('inner')
    except KeyError as e:
        print('inside a handler', repr(e.__context__))
#==#
# ── a bound method's `__self__`/`__func__`, equality and hash ────────────────
# Each `o.m` read is a new method object; two are equal (and hash alike) when
# they bind the same receiver to equal functions (`method_richcompare`).
class M:
    def m(self):
        return 'm'
    def n(self):
        pass
    @classmethod
    def c(cls):
        pass
o, p = M(), M()
bm = o.m
print(bm.__self__ is o, bm.__func__ is M.m, bm.__func__(o), M.c.__self__ is M, o.c.__self__ is M)
lst = []
print(lst.append.__self__ is lst, 'x'.upper.__self__)
try:
    lst.append.__func__
except AttributeError as e:
    print(e)
print(o.m == o.m, o.m != o.m, o.m == p.m, o.m == o.n, o.m is o.m, lst.append == lst.append, M.m == M.m)
print({o.m: 1}.get(o.m), o.m in {o.m}, [o.m].index(o.m), hash(o.m) == hash(o.m))
#==#
# ── `float()`/`complex()` read Unicode digits and check underscores ──────────
# The text is put through `_PyUnicode_TransformDecimalAndSpaceToASCII`, and an
# `_` is legal only between two digits.
for s in ['١.٥', '１２', ' 1.5 ', '1__0', '_1', '1_', '1_e5',
          '1e_5', '1_000.000_1', 'Infinity_', 'INF', '-NaN', '1.5\x00', 'nan(1)', 'é']:
    for conv in (float, complex):
        try:
            print(repr(s), conv.__name__, repr(conv(s)))
        except ValueError as e:
            print(repr(s), conv.__name__, e)
#==#
# ── `bytes()`/`bytearray()` and `int()` refuse arguments they cannot use ─────
# A `str` needs an encoding and is run through that codec; an encoding with no
# `str` is refused. An explicit `int()` base only reads str/bytes/bytearray.
for src in ["bytes('x')", "bytearray('x')", "bytes('x', errors='strict')",
            "bytes(b'x', 'utf-8')", "bytes(5, 'utf-8')", "bytearray(b'x', 'ascii')",
            "bytes(encoding='ascii')", "bytearray(errors='x')",
            "bytes('\\xe9', 'ascii')", "bytes('\\xe9', 'utf-16')", "bytes('x', 'nope')",
            "bytes('\\xe9a', 'ascii', 'ignore')", "bytearray('\\xe9', 'latin-1')",
            "int(5, 2)", "int(1.5, 10)", "int(True, 2)", "int(memoryview(b'1'), 10)",
            "int('5', 1.5)", "int('10', 2 ** 70)", "int(bytearray(b'11'), 2)", "int('11', base=2)"]:
    try:
        print(src, '->', repr(eval(src)))
    except Exception as e:
        print(src, '->', type(e).__name__, e)
#==#
# ── titlecase: the full mapping, `Lt` letters, and the final sigma ───────────
# `str.title`/`capitalize` titlecase through `_PyUnicode_ToTitleFull` (ligatures
# split, Georgian stays Mkhedruli, Greek iota-subscript letters keep their
# titlecase form), `istitle` counts category `Lt` as an uppercase start, and
# `title`/`capitalize`/`swapcase` lowercase a word-final capital sigma to `ς`.
for s in ['ﬁx ﬂow', 'ß', 'ა', 'ᾳ ᾲ ᾷ', 'ǆa', 'ΣΑΣ ΟΔΟΣ', 'aΣ b', '1st 2nd', 'ŉ']:
    print(ascii(s.title()), ascii(s.capitalize()), ascii(s.swapcase()))
print('ǅ'.istitle(), 'ǅa'.istitle(), 'Aǅ'.istitle(), 'ᾈ'.istitle(), 'ΑΣ'.capitalize())
import sys
print(sys.maxunicode)
#==#
# ── `builtin_function_or_method.__self__` ─────────────────────────────────────
# A module-level C function's `__self__` is its module (`builtins` for `len`), a
# classmethod's is its type, a staticmethod's is None.
import math, time
print(len.__self__ is __import__('builtins'), math.sqrt.__self__ is math, time.time.__self__ is time)
print(abs.__self__.__name__, dict.fromkeys.__self__, int.from_bytes.__self__, str.maketrans.__self__)
#==#
# ── calling a type's method with no receiver ─────────────────────────────────
# A method descriptor names the unbound method; a slot wrapper the descriptor.
for f in (list.append, str.upper, dict.get, list.__len__, int.__add__, object.__str__):
    try:
        f()
    except TypeError as e:
        print(e)
#==#
# ── an error raised natively inside a handler chains to the handled one ──────
# `[][0]` installs no exception object of its own; it must still carry the
# exception being handled as its `__context__`, uncaught or caught.
try:
    try:
        1 / 0
    except ZeroDivisionError:
        [][0]
except IndexError as e:
    print(repr(e.__context__))
try:
    {}['k']
except KeyError:
    int('x')
#==#
# ── a re-raised exception keeps its traceback ────────────────────────────────
# A bare `raise` adds no entry for its own frame; `raise e` adds one at its
# line before the entries the exception already had; an exception passing
# through `finally` is reported where it was raised.
def a():
    1 / 0
def b():
    try:
        a()
    except ZeroDivisionError:
        print('handled')
        raise
try:
    b()
except ZeroDivisionError as e:
    err = e
def later():
    raise err
later()
#==#
def f():
    try:
        raise TypeError('t')
    finally:
        print('finally')
f()
#==#
# ── an uncaught exception's line is its `str()` ──────────────────────────────
# `traceback` renders `str(exc)` at print time, so a user `__str__` decides the
# message, for the final exception and for one in its context chain; one that
# raises is `<exception str() failed>`.
class Shown(Exception):
    def __str__(self):
        return 'shown:' + repr(self.args)
class Broken(Exception):
    def __str__(self):
        raise RuntimeError
try:
    raise Shown(1, 2)
except Shown:
    raise Broken(3)
#==#
# ── a `raise` that does not fill its line is underlined ──────────────────────
def check(x):
    if x < 0: raise ValueError('negative: %d' % x)
    return x
check(-1)
#==#
# ── `type.__new__` refuses an MRO it cannot build ────────────────────────────
# `mro_implementation`: a base listed twice, or bases whose linearizations
# cannot be merged (the message names every unmerged list head once).
class X: pass
class Y(X): pass
for bases in [(X, Y), (X, X)]:
    try:
        type('Z', bases, {})
    except TypeError as e:
        print(e)
class A: pass
class B: pass
class C(A, B): pass
class D(B, A): pass
try:
    class E(C, D): pass
except TypeError as e:
    print(e)
class H(Y, X): pass
print([k.__name__ for k in H.__mro__])
#==#
# ── `open()` takes any path-like `file` ──────────────────────────────────────
# `os.fspath` semantics: a `__fspath__` object opens the path it names, a bytes
# path is named by its repr in the error, anything else is a TypeError.
import pathlib, tempfile, os
d = tempfile.mkdtemp()
p = pathlib.Path(d) / 'f.txt'
with open(p, 'w') as f:
    f.write('hi')
with open(str(p).encode()) as f:
    print(f.read())
class Where:
    def __fspath__(self):
        return str(p)
with open(Where()) as f:
    print(f.read())
os.remove(p)
os.rmdir(d)
for bad in [None, [], b'/no/such/file', "/no/such/it's"]:
    try:
        open(bad)
    except (TypeError, OSError) as e:
        print(type(e).__name__, e)
#==#
# ── `T.__new__(cls)`: tp_new_wrapper's checks; getattr & co. arity ───────────
# `cls` must be a type, a subtype of `T`, and its nearest base without a Python
# `__new__` must allocate with `T`'s own `tp_new`. getattr/setattr/delattr/
# hasattr check their argument count and that the name is a str. Wording that
# moved since 3.9 goes to stderr, which an old reference compares by final line.
import sys
class Foo: pass
class S(str): pass
class I(int): pass
class T(S):
    def __new__(cls):
        return 1
for e in ["object.__new__()", "object.__new__(1)", "object.__new__(Foo).__class__.__name__",
          "object.__new__(S)", "object.__new__(int)", "object.__new__(T)", "int.__new__(1)",
          "int.__new__()", "int.__new__(str)", "int.__new__(Foo)", "int.__new__(bool)",
          "int.__new__(I, '7')", "type(int.__new__(I, 5)).__name__", "str.__new__(T)",
          "list.__new__(dict)", "getattr()", "getattr(1, 'real', 2, 3)", "setattr(1, 2)",
          "delattr(1)", "hasattr(1)", "setattr(1, 2, 3)", "delattr(1, 2)"]:
    try:
        print(e, repr(eval(e)))
    except TypeError as x:
        print(e, x)
for e in ["getattr(1, 2)", "hasattr(1, 2)"]:
    try:
        eval(e)
    except TypeError as x:
        print(e, x, file=sys.stderr)
print('end', file=sys.stderr)
#==#
# ── attribute stores a builtin refuses ───────────────────────────────────────
# A static type refuses every store (`type_setattro`); a READONLY member says
# `readonly attribute`; a getset without a setter `is not writable`; a plain
# type-dict entry such as `__doc__` is `read-only`; function and exception
# setters type-check their value. Wording that moved since 3.9 goes to stderr.
import sys
def f(a=1):
    return a
class E(Exception):
    pass
def attempt(cases, out):
    for s in cases:
        try:
            exec(s)
            print(s, 'ok', file=out)
        except (TypeError, AttributeError) as x:
            print(s, type(x).__name__, x, file=out)
attempt(["range(3).start = 1", "del slice(1).stop", "(1j).real = 2", "f.__globals__ = 1",
         "property().fget = 1", "staticmethod(f).__func__ = 1", "(1).real = 2",
         "del [].append", "(1).__doc__ = 'x'", "[].__hash__ = 1", "f.__name__ = 1",
         "f.__qualname__ = 1", "f.__code__ = 1", "f.__defaults__ = 5", "f.__kwdefaults__ = 1",
         "f.__dict__ = 1", "del f.__name__", "e = ValueError(); e.__cause__ = 1",
         "e = E(); e.__context__ = 1", "e = E(); e.__traceback__ = 1",
         "e = ValueError(); del e.args", "e = E(); e.args = 5",
         "e = ValueError(); e.args = [1, 2]; print(e.args, str(e))"], sys.stdout)
attempt(["int.foo = 1", "del int.real", "type(None).x = 1", "del (1).x",
         "o = object(); del o.x"], sys.stderr)
print('end', file=sys.stderr)
#==#
# ── positional-count checks of builtins and builtin methods ──────────────────
# Each calling convention words its refusal its own way: METH_O "takes exactly
# one argument", METH_NOARGS "takes no arguments", METH_VARARGS "expected at
# most N arguments, got K", Argument Clinic "takes at most N arguments (K
# given)" counting keywords too. Wording that moved since 3.9 goes to stderr.
import sys
stable = ["ascii()", "callable(1, 2)", "divmod(1)", "isinstance(1)", "sorted([], [])",
          "iter()", "next(iter([]), 1, 2)", "range()", "slice()", "float(1, 2)",
          "list(1, 2)", "dict({}, {})", "locals(1)", "complex(1, 2, 3)", "'a'.upper(1)",
          "'a'.center()", "'a'.join()",
          "'a'.partition()", "'a'.encode('a', 'b', 'c')", "'a'.split(',', 1, maxsplit=2)",
          "'a'.splitlines(1, 2)", "b'a'.decode(1, 2, 3)", "b'a'.replace(b'a')",
          "bytearray().pop(1, 2)", "bytes.fromhex()", "(5).bit_length(1)", "(1.5).hex(1)",
          "range(3).count()", "{1}.issubset()", "frozenset().isdisjoint(1, 2)",
          "{}.fromkeys()", "[].sort(1)", "[].sort(1, 2, 3)",
          "enumerate([], 1, x=1)",
          "list(enumerate(start=3, iterable='ab'))", "enumerate('a', start='s')",
          "'a'.center(5, 'xy')", "'a'.ljust(3, 7)", "'a'.join(5)", "b'a'.join(5)",
          "format([1], 'x')", "format(None, '{}')",
          "issubclass(zip, BaseException)", "isinstance(map(len, []), Exception)"]
unstable = ["enumerate()", "'a'.replace('a')", "str(b'a', 'utf-8', 'x', 1)",
            "int.from_bytes()", "filter(1, 2, 3)", "map(len)",
            "'a'.count()", "'a'.find('a', 1, 2, 3)", "(5).to_bytes(1, 'big', True)",
            "enumerate(start=1)", "enumerate('ab', iterable=1)", "callable(aiter)"]
for group, out in [(stable, sys.stdout), (unstable, sys.stderr)]:
    for e in group:
        try:
            print(e, '->', repr(eval(e)), file=out)
        except (TypeError, ValueError, NameError) as x:
            print(e, '!', type(x).__name__, x, file=out)
print('end', file=sys.stderr)
#==#
# ── str.format: MarkupIterator / parse_field / get_field_object ──────────────
# Conversions are validated after the field's object is fetched; a nested
# spec is a full format string one level down; field names index by any
# script's decimal digits; format_map has no positional fields.
class M(dict):
    def __missing__(self, k):
        return '<' + k + '>'
class G:
    def __getattr__(self, n):
        return n.upper()
    def __repr__(self):
        return 'G()'
tests = ["{!z}", "{!}", "{!rr}", "{!r:}", "{0!}", "{!r", "{!z:>3}", "{", "}", "a}}b{{c",
         "{0[}", "{0[1]}x", "{a{b}", "{0:{1}}", "{0!r:>{1}}", "{!s:{}}", "{:",
         "{0:{", "{[0]}", "{0]}", "{0!r}}", "{}{{}}{}", "{a}", "{a.b}", "{a[x]}", "{a[0]}",
         "{a[]}", "{a.}", "{a[0]x}", "{a[0", "{a:{w}}", "{a:{w:{w}}}", "{+1}", "{-1}",
         "{٣}", "{0!\x01}"]
for t in tests:
    for f in [lambda t: t.format_map(M(a=G(), w=6)),
              lambda t: t.format('p', 5, 3, 4, a=[1, 'x'], w=4,
                                 **{'+1': 'plus', '-1': 'minus'})]:
        try:
            print(repr(t), repr(f(t)))
        except (ValueError, KeyError, IndexError, TypeError, AttributeError) as e:
            print(repr(t), type(e).__name__, e)
for t in ['{}{0}', '{0}{}']:
    try:
        t.format(1)
    except ValueError as e:
        print(e)
#==#
# ── min/max (min_max), round's ndigits, iter(v, w), super(), type() args ─────
# min/max parse `key`/`default` as keyword-only, refuse a default beside
# several positionals, and call the key as each item is pulled; round takes
# ndigits through __index__; iter's two-argument form needs a callable;
# super() and type() name the type they were handed.
import sys
def g():
    for i in range(3):
        print('y', i)
        yield i
print(max(g(), key=lambda v: print('k', v) or v))
stable = ["max(1, 2, default=3)", "max([], default=5)", "min(1, 2, key=None)",
          "min([3, 1, 1.0])", "max('abc', key=ord)", "round(2.567, True)", "round(25, -1.0)",
          "round(1.25, None)", "round(1.5, 'a')", "iter(1, 2)", "list(iter([1, 2, 3].pop, 1))",
          "type('a', 1, {})", "type('a', (), 1)", "type(1, (), {})", "type('a', [], {})",
          "type('T', (int,), {'x': 1}).x"]
unstable = ["max(1, 2, x=1)", "max([1], default=1, key=None, x=2)", "super(1)", "super(len)"]
for group, out in [(stable, sys.stdout), (unstable, sys.stderr)]:
    for e in group:
        try:
            print(e, '->', repr(eval(e)), file=out)
        except (TypeError, ValueError) as x:
            print(e, '!', type(x).__name__, x, file=out)
print('end', file=sys.stderr)
#==#
# ── warnings: invalid escapes at compile time, warnings.warn's location ──────
# The tokenizer warns once per literal, on the line of its first invalid
# escape (an unknown letter or an octal escape above \377), f-string pieces
# included. warnings.warn from pythonrs code is attributed to the pythonrs
# frame `stacklevel` out, with the module's own registry.
import sys
import warnings
a = "x\d\q"
b = b"\d"
c = "\400"
e = """line1
line2 \w
"""
f = f"""{a}
\p {a!r}"""
g = ("ok"
     "\z")
print(len(a + c + e + f + g), b)
def warn_twice():
    warnings.warn('careful', UserWarning)
for i in range(3):
    warn_twice()
def outer():
    warnings.warn('blame the caller', stacklevel=2)
outer()
warnings.warn(RuntimeWarning('an instance'))
try:
    warnings.warn('x', int)
except TypeError as exc:
    print(exc)
with warnings.catch_warnings(record=True) as w:
    warnings.simplefilter('always')
    warnings.warn('recorded')
    warn_twice()
    outer()
print([(x.lineno, str(x.message), x.category.__name__) for x in w])
warnings.simplefilter('error')
try:
    warnings.warn('boom')
except UserWarning as exc:
    print('raised', exc)
print('end', file=sys.stderr)
#==#
# ── an f-string piece's invalid escape is reported against its closing quotes ─
# CPython decodes each literal piece (split at fields and doubled braces)
# against the FSTRING_END token, so the warning's line is the closing quotes'
# line plus the newlines before the escape within that piece.
import sys
x = 5
print(f"a{{b}}c{x}d{{", f"{{}}", f"}}{x}{{", f"\N{DIGIT ONE}{x}", f"""{{
\q{x}""", f"{x!r:>4}{{x}}")
print(f"\d{{\q", f"x{{\n\y}}")
k = f"""{x}
\p
{x}
"""
print(len(k), 'end')
print('end', file=sys.stderr)
#==#
# ── `~` on a bool is a DeprecationWarning (3.12+), at the line doing it ──────
import sys
import warnings
x = True
print(~x, ~False, (True).__invert__(), ~5)
def f(b):
    return ~b
for i in range(2):
    print(f(i == 0))
with warnings.catch_warnings(record=True) as w:
    warnings.simplefilter('always')
    ~x
print([(r.category.__name__, r.lineno) for r in w], file=sys.stderr)
print('end', file=sys.stderr)
#==#
# ── an instruction's line is its node's; repeated traceback lines collapse ────
# A call or operator on a continuation line reports that line (f_lineno,
# tb_lineno, the traceback), and past three identical traceback entries the
# rest are counted as `[Previous line repeated N more times]`.
import sys
def where():
    return sys._getframe(1).f_lineno
x = (where(),
     where(),
     [where()
      for _ in range(1)])
print(x)
def boom():
    raise ValueError
try:
    y = (1 +
         boom())
except ValueError as e:
    print(e.__traceback__.tb_lineno, e.__traceback__.tb_next.tb_lineno)
def a(n):
    if n == 0:
        raise KeyError(n)
    return b(n)
def b(n):
    return a(n - 1)
def c(n):
    if n:
        return c(n - 1)
    return a(3)
nums = [1, 2, 0]
c(6) if nums[0] else \
    nums[1] / nums[2]
#==#
# ── code eval/exec compiled from a string is its own traceback frame ─────────
# `File "<string>", line N, in <module>` (or the compile() filename) sits
# between the caller and what the code called, and a function or generator
# the code defines is named by that file too.
def inner():
    raise KeyError('deep')
try:
    eval("(1 +\n inner())")
except KeyError as e:
    tb = e.__traceback__
    n = 0
    while tb:
        n += 1
        tb = tb.tb_next
    print('entries', n)
code = compile("x = 1\ny = x / 0", "myfile.py", "exec")
try:
    exec(code)
except ZeroDivisionError as e:
    print('caught', e.__traceback__.tb_next.tb_lineno)
exec("def k():\n    yield 1\n    raise ValueError('g')\n")
exec("x = 1\n\n\ndef h():\n    return [x][1]\n")
try:
    list(k())
except ValueError as e:
    print('gen', e.__traceback__.tb_next.tb_lineno)
h()
#==#
# ── bytes.translate(table, /, delete=b'') takes `delete` positionally too ────
print(b'abc'.translate(None, b'b'), bytearray(b'abc').translate(None, b'a'))
for call in (lambda: b'a'.translate(None, b'', b''), lambda: 'a'.translate(None, 1)):
    try:
        call()
    except TypeError as e:
        print(e)
#==#
# ── str/bytes method keywords: folded for bytes too, refused before the count ─
# `bytes` dropped every keyword but `decode`'s, so `split(maxsplit=1)` split
# everywhere; `_PyArg_UnpackKeywords`'s own diagnostics in their own order.
for T in (bytes, bytearray):
    b = T(b'a b\tc\nd')
    print(b.split(maxsplit=1), b.rsplit(sep=b' ', maxsplit=1))
    print(b.splitlines(keepends=True), b.expandtabs(tabsize=2))
    print(b.translate(None, delete=b'a'), b.hex(sep=':'), b.hex(b'-', bytes_per_sep=-3))
cases = [
    "b'a b'.split(b' ', sep=b'x')", "b'a'.center(3, fillchar=b'*')",
    "b'a'.translate(delete=b'')", "b'a'.replace(b'a', b'b', count=1)",
    "'a'.center(fillchar='x')", "'a'.translate(table=None)", "'a'.format_map(x=1)",
    "'a'.expandtabs(tabsize=1, foo=2)",
    "'a b'.split(' ', sep='x')", "'a'.encode('utf-8', encoding='x')",
    "b'ab'.hex(b'--')", "b'ab'.hex('\\xe9')", "b'ab'.hex(bytearray(b'-'))", "b'abc'.hex(':', 0)",
    "b'abc'.hex(':', 2**70)",
]
for c in cases:
    try:
        print(c, '->', repr(eval(c)))
    except Exception as e:
        print(c, '!', type(e).__name__, e)
#==#
# ── keywords refused by builtin methods of every type, and clinic name checks ─
# A keyword to a method that takes none used to be dropped (`{1}.update(x=…)`
# returned None, `(1).bit_length(x=1)` answered) or misreported as a missing
# argument; `int.from_bytes`/`to_bytes` never checked their keyword names.
import collections
cases = [
    "(1, 2).index(value=1)", "(1, 2).count(x=1)", "{1}.add(x=1)", "set().update(x=[1])",
    "frozenset({1}).union(x=1)", "collections.deque([1]).append(x=1)",
    "collections.deque([1]).rotate(n=1)", "range(3).count(value=1)", "slice(1, 2).indices(length=3)",
    "(1).bit_length(x=1)", "(1.5).hex(x=1)", "(1j).conjugate(x=1)", "{}.get(key=1)", "{}.pop(k=1)",
    "[].append(object=1)", "[3, 1].index(value=3)", "{1: 2}.setdefault(key=1)",
    "memoryview(b'ab').tolist(x=1)", "memoryview(b'abc').hex(sep=':', bytes_per_sep=2)",
    "(i for i in [1]).send(value=1)", "dict.fromkeys(iterable=[1])", "bytes.fromhex(string='61')",
    "float.fromhex(string='1')", "int.from_bytes(bytes=b'\\x01', byteorder='little', signed=True)",
    "int.from_bytes(b'\\x01', bytes=b'')", "(1).to_bytes(1, length=2)",
    "(1).to_bytes(2, 'little', byteorder='big')", "(-1).to_bytes(2, signed=True)",
]
for c in cases:
    try:
        print(c, '->', repr(eval(c)))
    except Exception as e:
        print(c, '!', type(e).__name__, e)
#==#
# ── builtins: keywords count toward the clinic total; str() decoding ─────────
# `memoryview(b'a', x=1)` named `x` instead of counting it, `type(1, x=1)`
# dropped it, and `str(b, errors=…)` read the error handler as the encoding.
cases = [
    "memoryview(b'a', x=1)", "property(None, None, None, None, x=1)", "open(mode='r')",
    "exec('1', None, None, None)", "complex(1, 2, imag=3)", "type(1, x=1)",
    "str(1, 'utf-8')", "str('a', 'utf-8')", "str(b'\\xff', errors='replace')",
    "str(memoryview(b'a'), 'ascii')", "str(b'a', encoding=1)", "str([1], errors='x')",
]
for c in cases:
    try:
        print(c, '->', repr(eval(c)))
    except Exception as e:
        print(c, '!', type(e).__name__, e)
#==#
# ── str/bytes argument conversion: partition, affix tuples, buffers, maketrans ─
# `partition('')` split at nothing, a tuple of affixes was type-checked whole
# before any match was tried, a non-buffer argument did not name its type, and
# an out-of-range byte needle read as "not an integer".
cases = [
    "'abc'.partition('')", "'abc'.rpartition(None)", "b'abc'.partition(None)",
    "'abc'.startswith(('a', 1))", "'abc'.endswith(('x', 'c', 1))", "'abc'.startswith(('x', 1))",
    "'abc'.startswith(1, 5)", "b'abc'.startswith((b'a', 1))", "b'abc'.startswith((b'x', 1))",
    "b'abc'.startswith(1, 5)", "b'abc'.endswith('a')", "b'a'.replace(None, b'')",
    "b'a'.removeprefix(1)", "b'a'.split(1)", "b'a'.strip(1)", "b'a'.find(None)",
    "b'a'.find(256)", "b'a'.find(-1)", "b'ab'.find(memoryview(b'b'))", "b'a'.translate(1)",
    "str.maketrans({'a': 1, True: None})",
]
for c in cases:
    try:
        print(c, '->', repr(eval(c)))
    except Exception as e:
        print(c, '!', type(e).__name__, e)
# The wording of these two moved between releases; the exception type did not.
for d in ({'ab': 1}, {1.0: 1}):
    try:
        str.maketrans(d)
    except Exception as e:
        print(type(e).__name__)
#==#
# ── index and byte arguments of list/deque/bytearray mutators ────────────────
# `bytearray.pop(i)` ignored `i` and popped the last byte; `insert`/`pop`
# read a non-integer or bignum index as 0 or "no index"; `bytearray` byte
# values said "an integer is required" where `_getbytevalue` names the type.
import collections
cases = [
    "bytearray(b'abc').pop(0)", "bytearray(b'abc').pop(-3)", "bytearray(b'abc').pop(5)",
    "bytearray(b'abc').pop('a')", "bytearray(b'abc').remove(300)", "bytearray(b'abc').remove('a')",
    "bytearray(b'a').insert(0, 'a')", "bytearray(b'a').insert('a', 1)", "bytearray(b'a').insert(2**70, 1)",
    "bytearray(b'a').append('a')", "bytearray(b'a').append(2**70)", "bytearray(b'a').append(1.0)",
    "[1].insert('a', 0)", "[1].insert(2**70, 0)", "[1].pop('a')", "[1].pop(2**70)", "[1].pop(None)",
    "collections.deque([1]).insert('a', 1)", "collections.deque([1]).insert(2**70, 1)",
]
for c in cases:
    try:
        print(c, '->', repr(eval(c)))
    except Exception as e:
        print(c, '!', type(e).__name__, e)
ba = bytearray(b'abcd')
print(ba.pop(1), ba.pop(-1), ba)
#==#
# ── property __doc__: doc=, the getter's docstring, getter()/setter() copies ──
# `property(doc=…)` dropped the doc and never borrowed the getter's docstring,
# so every `__doc__` read None; `getter()` must re-read the NEW getter's doc
# only when the original borrowed it, and an accessor of None keeps the old one.
def g(s):
    "getdoc"
def h(s):
    "hdoc"
def nd(s): pass
class Bad:
    @property
    def __doc__(self): raise ValueError("boom")
    def __call__(self, s): return 1
cases = [
    "property(nd, doc='hello').__doc__", "property(g).__doc__", "property(g, None, None, 'x').__doc__",
    "property(fget=g, doc=None).__doc__", "property().__doc__", "property(g).getter(h).__doc__",
    "property(g, doc='keep').getter(h).__doc__", "property(g).setter(h).__doc__",
    "property(g).getter(nd).__doc__", "property(g).getter(None).fget is g",
    "property(g, h).setter(None).fset is h", "property(Bad()).__doc__",
]
for c in cases:
    try:
        print(c, '->', repr(eval(c)))
    except Exception as e:
        print(c, '!', type(e).__name__, e)
p = property(g, h)
p.__doc__ = "assigned"
print(p.deleter(nd).__doc__)
class C:
    @property
    def x(self):
        "xdoc"
    @x.setter
    def x(self, v): pass
print(C.x.__doc__)
#==#
# ── type(name, bases, ns, **kw): the keywords reach __init_subclass__ ────────
# The 3-argument `type()` dropped its keywords, so `object.__init_subclass__`
# never refused them and a user hook received `{}`.
class B:
    def __init_subclass__(cls, **kw): print("isc", cls.__name__, kw)
for c in ["type('A', (), {}, x=1)", "type('A', (), {}, **{}).__name__", "type('C', (B,), {}, x=1).__name__"]:
    try:
        print(c, '->', repr(eval(c)))
    except Exception as e:
        print(c, '!', type(e).__name__, e)
#==#
# ── type.__new__ called directly ─────────────────────────────────────────────
# `type.__new__` resolved to `object.__new__`, so every direct call raised
# "object.__new__(type) is not safe"; the winning metaclass and a winner with
# its own `__new__` (`type_new_get_bases`) are part of the same call.
def t(c):
    try:
        print(c, "->", repr(eval(c)))
    except Exception as e:
        print(c, "!", type(e).__name__, e)
class B:
    def __init_subclass__(cls, **kw): print("isc", cls.__name__, kw)
class M(type):
    pass
class N(type):
    def __new__(m, name, bases, ns, **kw):
        print("N.__new__", m.__name__, name, kw)
        return super().__new__(m, name, bases, ns)
class WithN(metaclass=N): pass
for c in ["type.__new__(type, 'A', (), {}).__name__", "type.__new__(type, 'A', (), {}, x=1)",
          "type.__new__(type, 'D', (B,), {}, y=2).__name__", "type(type.__new__(M, 'E', (), {})).__name__",
          "type(type.__new__(type, 'F', (WithN,), {}, z=3)).__name__", "type.__new__(type, 1)",
          "type.__new__(type, 'A', [], {})", "type.__new__(int, 'A', (), {})", "type.__new__()",
          "type.__new__(1, 'A', (), {})", "type(type.__new__(type, 'G', (type.__new__(M, 'H', (), {}),), {})).__name__",
          "type.__new__(type, 'A', (), {}, **{}).__mro__"]:
    t(c)
#==#
# ── slot wrappers refuse keywords and count their arguments ──────────────────
# `it.__next__(x=1)`, `[].__len__(1)` and `(1).__add__(1, 2)` ignored what they
# were given; a slot wrapper refuses every keyword, then checks the count. An
# iterator's own `__iter__` was an AttributeError when called.
cases = [
    "iter([1]).__next__(x=1)", "iter([1]).__next__(1)", "iter('ab').__next__(x=1)",
    "iter(range(3)).__next__(1)", "iter({1: 2}).__next__(x=1)", "reversed([1]).__next__(x=1)",
    "enumerate([1]).__next__(x=1)", "zip([1]).__next__(x=1)", "map(abs, [1]).__next__(x=1)",
    "(i for i in [1]).__next__(x=1)", "(i for i in [1]).__next__(1)", "[].__len__(1)",
    "[].__len__(x=1)", "[1].__iter__(x=1)", "iter([]).__iter__(1)", "(1).__neg__(x=1)",
    "(1).__add__()", "(1).__add__(1, 2)", "(1).__radd__()", "[].__iadd__()",
    "[].__imul__(1, x=2)", "(1).__pow__(2, x=1)", "(1).__rpow__(2, 5)",
    "(1).__eq__()", "'a'.__lt__('b', 'c')", "(1).__hash__(1)", "None.__bool__(1)",
    "None.__repr__(x=1)", "'a'.__str__(1)", "(1.5).__int__(1)", "'a'.__mod__()",
]
for c in cases:
    try:
        print(c, '->', repr(eval(c)))
    except Exception as e:
        print(c, '!', type(e).__name__, e)
# The optional-modulus wrappers' count message was reworded in 3.13.
for c in ["(1).__pow__()", "(1).__pow__(1, 2, 3)", "(1).__rpow__()"]:
    try:
        print(c, '->', repr(eval(c)))
    except Exception as e:
        print(c, '!', type(e).__name__)
it = iter([1, 2])
print(it.__iter__() is it, list(iter(range(2)).__iter__()))
#==#
# ── memoryview method arguments: tobytes(order=), counts, keyword names ──────
# `tobytes` ignored its `order` (and any keyword at all), and `tolist`/`hex`
# accepted any number of positionals.
m = memoryview(b"abcd")
for c in ["m.tobytes(1, 2)", "m.tobytes(order=1)", "m.tobytes(1)", "m.tobytes('X')", "m.tobytes('C', order='C')", "m.tobytes(order='F')", "m.tobytes(None)", "m.tobytes('A\\0')", "m.tobytes(order='')", "m[1:3].tobytes(order='A')", "m.tolist(1)", "m.hex(1,2,3)"]:
    try:
        print(c, '->', repr(eval(c)))
    except Exception as e:
        print(c, '!', type(e).__name__, e)
# The unknown-keyword wording moved in 3.13; the exception type did not.
try:
    m.tobytes(foo=1)
except TypeError as e:
    print("tobytes(foo=1)", type(e).__name__)
r = memoryview(b"ab"); r.release()
for c in ["r.tobytes(1)", "r.tobytes('X')", "r.tobytes()"]:
    try:
        print(c, '->', repr(eval(c)))
    except Exception as e:
        print(c, '!', type(e).__name__, e)
#==#
# ── container dunders: METH_O methods vs slot wrappers ───────────────────────
# `x.__getitem__()` said "missing required argument" and `x.__getitem__(0, 1)`
# or `x.__setitem__(0)` ran anyway. `dict`/`list` `__getitem__` and the
# dict/set `__contains__` are `METH_O` methods; the rest are slot wrappers.
import collections
objs = {"str": "ab", "bytes": b"ab", "bytearray": bytearray(b"ab"), "list": [1, 2],
        "tuple": (1, 2), "dict": {0: 1}, "set": {1}, "frozenset": frozenset({1}),
        "range": range(2), "memoryview": memoryview(bytearray(b"ab")),
        "deque": collections.deque([1]), "defaultdict": collections.defaultdict(int, {0: 1}),
        "OrderedDict": collections.OrderedDict({0: 1}), "Counter": collections.Counter({0: 1}),
        "keys": {0: 1}.keys(), "items": {0: 1}.items()}
for n, o in objs.items():
    for d in ("__getitem__", "__setitem__", "__delitem__", "__contains__"):
        if not hasattr(o, d) or (n == "Counter" and d == "__delitem__"):
            continue
        for a, kw in [((), {}), ((0, 1, 2), {}), ((0,), {"k": 1})]:
            try:
                getattr(o, d)(*a, **kw)
                r = "ok"
            except TypeError as e:
                # The two-argument wrapper's count message gained its name in 3.13.
                r = "TypeError" if d == "__setitem__" and not kw else f"TypeError: {e}"
            except Exception as e:
                r = type(e).__name__
            print(n, d, len(a), sorted(kw), r)
#==#
# ── Counter/defaultdict through __getitem__ and del ──────────────────────────
# `Counter().__getitem__(k)` raised KeyError where `dict_subscript` runs
# `__missing__`, and `del counter[missing]` raised where `Counter.__delitem__`
# forgives it.
import collections
c = collections.Counter({'a': 1})
print(c['z'], 'z' in c, c.__getitem__('z'))
d = collections.defaultdict(list)
print(d.__getitem__('q'), dict(d))
class D(dict):
    def __missing__(self, k): return k * 2
print(D().__getitem__(3), D()[3])
del c['nope']
c.__delitem__('also-missing')
print(c)
# The unhashable-key wording moved in 3.13; the exception type did not.
for stmt in ["del c[[1]]", "c.__delitem__([1])", "del collections.defaultdict(int)['x']"]:
    try:
        exec(stmt)
        print(stmt, 'ok')
    except Exception as e:
        print(stmt, '!', type(e).__name__)
del c['a']
print(c, c.__getitem__('a'))

#==#
# ── int ** int stays an int whatever the operand width ────────────────────────
# A bignum BASE took the float route: `(10**20) ** 2` was `1e+40`, and
# `(2**100 + 1) ** 32` raised OverflowError. `(-inf) ** 0.5` is `inf` (C99
# `pow`), not the complex result a finite negative base gets.
print((10**20) ** 2, -(10**20) ** 2, (-3**50) ** 3 < 0)
print(len(str((2**100 + 1) ** 32)), (2**64) ** 0, (-2) ** 63, True ** 5)
print(pow(2**70, 3, 10**9 + 7), (-1) ** (2**70), 1 ** (2**70), 0 ** (2**70))
print((-float('inf')) ** 0.5, (-float('inf')) ** 1.5, (-float('inf')) ** 2.0)
print(type((-8.0) ** 0.5).__name__)
#==#
# ── str/bytes sets iterate in hash-table order ────────────────────────────────
# The hash secret is pinned (PYTHONHASHSEED=0 in this harness), so a set of
# strings has ONE legal order; it was insertion order.
print(list({'a', 'bb', 'ccc', 'dddd'}), {'x', 'y', 'z'})
print(list({b'a', b'bb', b'ccc'}), list({None, 'q', 1.5, (1, 'a')}))
s = set()
for w in ('alpha', 'beta', 'gamma', 'delta', 'epsilon', 'zeta', 'eta', 'theta', 'iota'):
    s.add(w)
print(list(s))
print(list(frozenset(['one', 'two', 'three'])), sorted(set('mississippi')))
print(list(set('hello world')), list({frozenset('ab'), frozenset('c')}))
#==#
# ── `return` in `finally` discards the exception passing through ──────────────
# The exception was kept pending, so the function raised, and then the next
# unrelated exception chained onto it as `__context__`.
def swallow():
    for i in range(2):
        try:
            continue
        finally:
            pass
    try:
        raise KeyError('k')
    finally:
        return 'swallowed'
print(swallow())
try:
    [][1]
except IndexError as e:
    print(e.__context__, e.__suppress_context__)
def loop_swallow():
    for i in range(3):
        try:
            raise ValueError(i)
        finally:
            if i == 1:
                break
    return i
print(loop_swallow())
#==#
# ── `global` names the module's variable, never an enclosing local ────────────
def outer():
    gl = 1
    def bump():
        global gl
        gl += 1
    try:
        bump()
    except NameError as e:
        print('NameError', e)
    return gl
print(outer())
gv = 10
def outer2():
    gv = 1
    def bump():
        global gv
        gv += 1
        return gv
    return bump(), gv
print(outer2(), gv)
#==#
# ── an unbound closure cell is not "name is not defined" ──────────────────────
def f():
    def g():
        return late
    try:
        g()
    except NameError as e:
        print(type(e).__name__, str(e).startswith('cannot access free variable'), e.name)
    late = 1
    return g()
print(f())
def deleted():
    d = 1
    def g():
        return d
    del d
    return g
try:
    deleted()()
except NameError as e:
    print(type(e).__name__, "free variable 'd'" in str(e))
#==#
# ── %-formatting honours __int__/__index__/__float__ and a lone mapping ───────
class V:
    def __int__(self): return 7
    def __index__(self): return 9
    def __float__(self): return 2.5
class I:
    def __index__(self): return 9
class F:
    def __float__(self): return 2.5
print('%d %i %x %o %c' % (V(), V(), V(), V(), V()))
print('%d|%x|%5.1f|%e' % (I(), I(), F(), F()))
print('%s' % {'a': 1}, '%r' % {'a': 1}, 'plain' % {'a': 1}, '%(a)s' % {'a': 1})
print('%*d|%-*d|' % (I(), 3, I(), 4)[:12])
for fmt, arg in (('%d', F()), ('%x', F()), ('%s %s', {'a': 1})):
    try:
        fmt % arg
    except TypeError as e:
        print('TypeError')
#==#
# ── itertools.islice validates its bounds ─────────────────────────────────────
import itertools
for args in ((-1,), (1, -1), (0, 5, 0), (0, 5, -1), (None, None, 0), (-2,), (1.5,), (2**70,)):
    try:
        print(list(itertools.islice(range(8), *args)))
    except Exception as e:
        print(args, type(e).__name__, str(e).split(':')[0])
print(list(itertools.islice(range(10), 2, None, 3)), list(itertools.islice('abcd', None)))
#==#
# ── generator frame introspection and the one-shot return value ───────────────
def g():
    yield 1
    return 'r'
x = g()
print(x.gi_frame is None, x.gi_running, x.gi_suspended, x.gi_code.co_name)
next(x)
print(x.gi_frame is None, x.gi_suspended)
try:
    next(x)
except StopIteration as e:
    print('first', repr(e.value))
try:
    next(x)
except StopIteration as e:
    print('second', repr(e.value), e.args)
print(x.gi_frame is None, x.gi_suspended)
import inspect
print(inspect.getgeneratorstate(g()))
def stopper():
    raise StopIteration('x')
    yield
try:
    list(stopper())
except RuntimeError as e:
    print(type(e.__cause__).__name__, type(e.__context__).__name__, e.__suppress_context__)
#==#
# ── a `for` loop (and `in`, `any`, `tee`) pulls lazily ────────────────────────
import itertools
log = []
class It:
    def __init__(self): self.i = 0
    def __iter__(self): return self
    def __next__(self):
        self.i += 1
        log.append(self.i)
        if self.i > 50: raise RuntimeError('drained')
        return self.i
it = It()
for v in it:
    if v >= 3: break
print(it.i, log)
log.clear()
print(4 in It(), log)
log.clear()
print(any(v > 2 for v in It()), log)
log.clear()
print(all(v < 2 for v in It()), log)
log.clear()
a, b = itertools.tee(It())
print(next(a), next(b), next(a), log)
class Seq:
    def __getitem__(self, i):
        log.append(i)
        if i > 50: raise RuntimeError('drained')
        return i * i
log.clear()
for v in Seq():
    if v > 10: break
print(log)
s = iter(Seq())
print(type(s).__name__, next(s), next(s), log[-2:])
print(list(itertools.islice(Seq(), 3)), list(zip(Seq(), 'ab')))
class Short:
    def __getitem__(self, i):
        if i >= 3: raise IndexError
        return i
print(list(Short()), 2 in Short(), 9 in Short(), tuple(Short()), sum(Short()))
#==#
# ── object.__setattr__/__delattr__/__getattribute__ run data descriptors ──────
class D:
    def __get__(self, o, t=None): print('get'); return 1
    def __set__(self, o, v): print('set', v)
    def __delete__(self, o): print('del')
class P:
    a = D()
p = P()
p.__setattr__('a', 3)
object.__setattr__(p, 'a', 4)
p.__delattr__('a')
object.__delattr__(p, 'a')
print(p.__getattribute__('a'), object.__getattribute__(p, 'a'), p.__dict__)
class Q(P):
    def __setattr__(self, n, v):
        super().__setattr__(n, v)
Q().a = 5
#==#
# ── a metaclass __getattr__ answers a missing class attribute ─────────────────
class M(type):
    def __getattr__(cls, name):
        return 'meta:' + name
class K(metaclass=M):
    present = 1
print(K.present, K.zzz, getattr(K, 'yyy'), hasattr(K, 'q'))
class MM(type):
    def __getattr__(cls, name):
        raise AttributeError(name)
class K2(metaclass=MM): pass
print(getattr(K2, 'nope', 'dflt'))
#==#
# ── slice.indices with bignum bounds, and bignum steps ───────────────────────
print(slice(None, 2**70).indices(5), slice(-2**70, 2**70, -2**70).indices(5))
print(slice(1, 2, 2**70).indices(5), slice(10**30, 10, 10**30).indices(10))
print('abc'[:2**70:2**70], list(range(10))[2**70::-1], list(range(10))[::-2**70])
print(slice(None, None, -1).indices(0), slice(5, None).indices(3))
try:
    slice(1, 2, 0).indices(5)
except ValueError as e:
    print('ValueError', e)
#==#
# ── math: remainder, hypot, floor of a non-finite ────────────────────────────
import math
print([math.remainder(x, y) for x, y in ((5, 3), (7, 2), (-5, 3), (5.5, 2), (1e16, 0.7), (123456789.125, 0.7), (3, math.inf), (-0.0, 3))])
print(math.hypot(3, 4, 0.30000000000000004), math.hypot(1e200, 1e200), math.hypot(0.1, 0.2, 0.3, 0.4, 0.7))
print(math.hypot(5e-324, 5e-324), math.hypot(1e308, 1e308), math.hypot(), math.hypot(math.inf, math.nan))
for fn in (math.floor, math.ceil, math.trunc):
    for v in (math.inf, -math.inf, math.nan):
        try:
            fn(v)
        except Exception as e:
            print(fn.__name__, type(e).__name__, e)
try:
    math.remainder(1, 0)
except ValueError as e:
    print('ValueError')
#==#
# ── re.fullmatch backtracks to reach the end; re.escape's set ────────────────
import re
print(re.fullmatch(r'a*?', 'aaa'), re.fullmatch(r'a+?b??', 'aab'), re.fullmatch(r'(a|ab)*?c', 'ababc'))
print(re.fullmatch(r'.*?', 'xyz').span(), re.fullmatch(r'a{1,3}?', 'aa').span(), re.fullmatch('a|ab', 'ab').group())
print(re.fullmatch(r'a|b', 'ab'), re.compile(r'x*?').fullmatch('xx', 1).span())
print(re.escape('a b\t\n-_.~é#&'), re.escape(b'a b-.'), re.escape('A_9'))
#==#
# ── ordering sequences whose elements order through user code ─────────────────
class V:
    def __init__(self, v): self.v = v
    def __eq__(self, o): return isinstance(o, V) and self.v == o.v
    def __hash__(self): return hash(self.v)
    def __lt__(self, o): return self.v < o.v
    def __repr__(self): return 'V(%d)' % self.v
print((V(1),) < (V(2),), [V(2)] > [V(1)], (V(1), 2) < (V(1), 3), [[V(1)]] < [[V(2)]])
print(sorted([(V(3), 'a'), (V(1), 'b'), (V(2), 'c')]), max([(V(3), 'a'), (V(9), 'b')]))
import heapq
h = []
for n in (5, 1, 4, 2):
    heapq.heappush(h, (V(n), n))
print([heapq.heappop(h)[1] for _ in range(4)])
print((None, 1) < (None, 2), [None, 3] > [None, 2], (1, None) == (1, None))
class W:
    def __init__(self, v): self.v = v
    def __lt__(self, o): print('lt'); return self.v < o.v
    def __eq__(self, o): print('eq'); return self.v == o.v
print((W(1),) < (W(2),))
#==#
# ── list.sort empties the list and reports mutation ──────────────────────────
L = [3, 1, 2]
seen = []
def key(v):
    seen.append(len(L))
    return v
L.sort(key=key)
print(L, seen)
M = [3, 1, 2]
try:
    M.sort(key=lambda v: M.append(9) or v)
except ValueError as e:
    print('ValueError', e)
print(M)
N = [2, 1]
try:
    N.sort(key=lambda v: 1 / 0)
except ZeroDivisionError:
    print(N)
#==#
# ── classes that reuse a name are distinct types ─────────────────────────────
def make(n):
    class Err(Exception):
        code = n
        def __str__(self): return 'err%d' % n
    class Pt:
        def __init__(self, v): self.v = v
        def __eq__(self, o): return type(o) is type(self) and o.v == self.v
        def __hash__(self): return hash(self.v)
        def who(self): return n
    return Err, Pt
E1, P1 = make(1)
E2, P2 = make(2)
print(E1 is E2, E1.code, E2.code, P1(1) == P1(1), P1(1) == P2(1), len({P1(1), P2(1)}))
print(P1(0).who(), P2(0).who(), isinstance(P2(0), P1), isinstance(P2(0), P2), issubclass(E2, E1))
print(type(P1(0)) is P1, type(P1(0)) is P2, P1.__name__, P1.__qualname__, P2.__mro__[0] is P2)
print(repr(P2), repr(E2('x')), P1.__subclasses__ is not None)
try:
    try:
        raise E1('a')
    except E2:
        print('wrong class')
except E1 as e:
    print('right', e, type(e).__name__)
class A:
    x = 1
a = A()
class A:
    x = 2
print(a.x, A().x, type(a) is A, isinstance(a, A), a.__class__.x, type(a).__name__)
import collections
nt1 = collections.namedtuple('NT', 'a b')
nt2 = collections.namedtuple('NT', 'a b c')
print(nt1(1, 2), nt2(1, 2, 3), type(nt1(1, 2)) is nt1)
#==#
# ── locals() inside a comprehension and a generator expression ───────────────
def h():
    b = 2
    return [sorted(locals()) for _ in range(1)][0], list(sorted(locals()) for _ in range(1))[0]
print(h())
def outer():
    a = 1
    def inner():
        c = 3
        return sorted([sorted(locals()) for _ in range(1)][0])
    return inner()
print(outer())
class C:
    z = 1
    print(sorted(k for k in locals() if not k.startswith('__')))
#==#
# ── type() with a base that is not a type; with_traceback; format 'c' ────────
class A: pass
for bases in ((None,), (A, 1), ('x',)):
    try:
        type('F', bases, {})
    except TypeError as e:
        print('TypeError', str(e).startswith('metaclass conflict'))
print(type('F', (A,), {}).__mro__[1].__name__, type('G', (), {}).__bases__)
try:
    BaseException().with_traceback(5)
except TypeError as e:
    print('TypeError', e)
print(repr(BaseException().with_traceback(None)))
for v in (2**100 + 1, 2**40, -1):
    try:
        print(repr(format(v, 'c')))
    except OverflowError as e:
        print('OverflowError', e)
#==#
# ── property accessors are callable attributes; json keeps its chain ─────────
class P:
    @property
    def p(self): return 'prop'
    @p.setter
    def p(self, v): print('set', v)
print(P.p.fget(P()), P.p.fset(P(), 3), P.p.fdel)
import json
try:
    json.loads('')
except json.JSONDecodeError as e:
    print(type(e.__context__).__name__, e.__suppress_context__, e.__cause__)
#==#
# ── int()/range/sorted corners surfaced by the batched fuzz ──────────────────
print(sorted([True, 2**70, 1.5, -0.0, 0]), sorted(['b', 'B', 'a', 'A', 'ä']))
print(divmod(-7, 2), divmod(7, -2), divmod(-7.5, 2), (-7) // 2.0, -7 % 3.0, 7 % -3.0)
print(round(2.5), round(3.5), round(-2.5), round(2.675, 2), round(1234, -2), round(1250, -2))
print(format(1234567.891, ',.2f'), format(255, '#010b'), format(-255, 'x'), format(0.000123, 'g'))
print(f'{3.14159:10.3e}|{255:#x}|{"ab":>5}|{1e22}|{1e-5}|{123456789012345678.0}')
#==#
# ── sys.setrecursionlimit is enforced: raised, lowered, and refused ──────────
import sys
def depth(n): return 0 if n == 0 else 1 + depth(n - 1)
sys.setrecursionlimit(60)
print(sys.getrecursionlimit(), depth(30))
try:
    depth(200)
except RecursionError:
    print('RecursionError at 200')
def refuse(k):
    if k:
        return refuse(k - 1)
    try:
        sys.setrecursionlimit(5)
    except RecursionError:
        print('limit 5 refused at depth', k)
    sys.setrecursionlimit(40)
refuse(10)
print(sys.getrecursionlimit())
sys.setrecursionlimit(3000)
print(sys.getrecursionlimit(), depth(2500))
#==#
# ── del of a name: DELETE_FAST / DELETE_DEREF / DELETE_GLOBAL scoping ────────
x = 'module'
def del_unbound():
    try:
        del x
    except NameError as e:
        print(type(e).__name__)
del_unbound()
print(x)
def del_cell():
    v = 1
    def inner():
        nonlocal v
        del v
    inner()
    try:
        return v
    except NameError as e:
        return type(e).__name__
print(del_cell())
def del_global():
    global x
    del x
del_global()
print('x' in globals())
class C:
    y = 1
    del y
    try:
        del y
    except NameError as e:
        print(type(e).__name__)
#==#
# ── an unbound local read carets the name ────────────────────────────────────
def counter():
    total += 1
    total = 0
counter()
#==#
# ── an augmented subscript target carets the subscript ───────────────────────
d = {}
d['k'] += 1
#==#
# ── an augmented attribute target carets recv.attr ───────────────────────────
class A:
    pass
a = A()
a.n += 1
#==#
# ── a @dataclass constructor error shows no bridge frame ─────────────────────
from dataclasses import dataclass
@dataclass
class Point:
    x: int
    y: int
Point(1)
#==#
# ── an uncaught KeyboardInterrupt ends the process by SIGINT ─────────────────
print('before')
raise KeyboardInterrupt
#==#
# ── input(): EOFError at end of input, sys.stdin reassignment, one \n dropped ─
import io, sys
try:
    input()
except EOFError as e:
    print('EOFError', e)
sys.stdin = io.StringIO('a\r\nb\n\nlast')
lines = []
while True:
    try:
        lines.append(input())
    except EOFError:
        break
print(lines)
#==#
# ── stdin keeps \r\n and a lone \r (newline="\n" outside Windows) ────────────
import subprocess, sys
r = subprocess.run([sys.executable, "-c", "import sys; print(repr(sys.stdin.readline()), sys.stdin.readlines())"], input=b"a\r\nb\rc\r\nd", capture_output=True)
print(r.stdout.decode(), r.returncode)
r = subprocess.run([sys.executable, "-c", "raise KeyboardInterrupt"], capture_output=True)
print(r.returncode)
#==#
# ── text files honour newline=: line ends, translation, f.newlines, writes ────
import os, tempfile
d = tempfile.mkdtemp(); p = os.path.join(d, "f.txt")
def w(b):
    with open(p, "wb") as f: f.write(b)
for data in [b"a\r\nb\rc\nd", b"\r\r\n\n\r", b"x\r", b"no newline", b"", b"\xc3\xa9\r\xc3\xa9\r\n"]:
    w(data)
    for nl in [None, "", "\n", "\r", "\r\n"]:
        with open(p, newline=nl) as f:
            a = []
            while True:
                l = f.readline()
                if not l: break
                a.append(l)
            print(repr(nl), a, f.newlines)
        with open(p, newline=nl) as f: print(" it", list(f), repr(f.read()))
        with open(p, newline=nl) as f: print(" rd", repr(f.read(2)), repr(f.read()), f.newlines)
        with open(p, newline=nl) as f: print(" rl", f.readline() and f.readlines())
for nl in [None, "", "\n", "\r", "\r\n"]:
    with open(p, "w", newline=nl) as f: f.write("a\nb\r\nc\r"); print("w", f.tell())
    with open(p, "rb") as f: print(repr(nl), f.read())
import shutil
shutil.rmtree(d)
#==#
# ── asyncio: TaskGroup, timeout, cancellation, queues, threads, subprocesses ──
import asyncio
async def bad(): raise ValueError('b')
async def slow(n,d=0.01):
    await asyncio.sleep(d); return n*2
async def main():
    try:
        async with asyncio.TaskGroup() as tg: tg.create_task(bad())
    except* ValueError as eg: print(eg.exceptions)
    try:
        async with asyncio.timeout(0.02): await asyncio.sleep(5)
    except TimeoutError as e: print('timeout', type(e), asyncio.TimeoutError is TimeoutError)
    try: await asyncio.wait_for(slow(1,5),0.02)
    except asyncio.TimeoutError as e: print('wf', repr(e))
    t=asyncio.create_task(slow(3,5)); await asyncio.sleep(0); t.cancel('why')
    try: await t
    except asyncio.CancelledError as e: print(repr(e), type(e) is asyncio.CancelledError, issubclass(type(e),Exception), t.cancelled())
    print(await asyncio.gather(slow(1),slow(2),bad(),return_exceptions=True))
    q=asyncio.Queue(2); await q.put(1)
    async def cons():
        while True:
            x=await q.get(); print('got',x); q.task_done()
    c=asyncio.create_task(cons())
    for i in range(4): await q.put(i)
    await q.join(); c.cancel()
    await asyncio.gather(c,return_exceptions=True)
    try: q.get_nowait()
    except asyncio.QueueEmpty as e: print(repr(e))
    loop=asyncio.get_running_loop()
    print(await loop.run_in_executor(None,lambda: 6*7), await asyncio.to_thread(sum,[1,2,3]))
    f=loop.create_future(); loop.call_later(0.001,f.set_result,9); print(await f)
    p=await asyncio.create_subprocess_exec('echo','hi',stdout=asyncio.subprocess.PIPE)
    o,_=await p.communicate(); print(o,p.returncode)
    done,pend=await asyncio.wait([asyncio.create_task(slow(i,i*0.05)) for i in (0,3)],return_when=asyncio.FIRST_COMPLETED)
    print(len(done),len(pend))
    for x in asyncio.as_completed([slow(2,.03),slow(1,.001)]): print(await x)
    s=asyncio.Semaphore(1); ev=asyncio.Event()
    async with s: print(s.locked())
    loop.call_soon(ev.set); await ev.wait(); print(ev.is_set())
asyncio.run(main())
#==#
# ── asynchronous iteration, aiter/anext, coroutine kinds and reuse ──
import asyncio, contextlib, inspect
class AI:
    def __init__(s): s.n=0
    def __aiter__(s): return s
    async def __anext__(s):
        s.n+=1
        if s.n>3: raise StopAsyncIteration
        return s.n
async def ag(n):
    try:
        for i in range(n):
            await asyncio.sleep(0); yield i
    finally: print('closed')
@contextlib.asynccontextmanager
async def cm():
    print('in'); yield 7; print('out')
async def main():
    a=aiter(AI()); print(await anext(a),await anext(a),await anext(a),await anext(a,'d'))
    g=ag(2); print(await anext(g),await anext(g),await anext(g,'e'))
    print([x async for x in ag(3)],{x:x async for x in AI()})
    async with cm() as v: print(v)
    async with contextlib.aclosing(ag(5)) as g:
        async for x in g:
            if x==1: break
    for f in (lambda: aiter(5), lambda: anext([]), lambda: aiter(), lambda: anext(1,2,3), lambda: aiter(x=1)):
        try: f()
        except TypeError as e: print(e)
    try: await 5
    except TypeError as e: print(e)
    c=ag(1); print(inspect.isasyncgen(c),inspect.iscoroutinefunction(ag),inspect.isasyncgenfunction(ag)); await c.aclose()
    async def two(): return 1
    k=two(); print(inspect.iscoroutine(k),inspect.isawaitable(k)); await k
    try: await k
    except RuntimeError as e: print(e)
asyncio.run(main())
#==#
# ── an uncaught exception out of asyncio.run lists every frame ──
import asyncio
async def f():
    await asyncio.sleep(0)
    raise ValueError('boom')
async def g(): await f()
asyncio.run(g())
#==#
# ── an uncaught TaskGroup failure renders its members ──
import asyncio
async def f():
    async with asyncio.TaskGroup() as tg:
        tg.create_task(bad(1)); tg.create_task(bad(2))
async def bad(n): raise KeyError(n)
asyncio.run(f())
#==#
# ── a Task names its coroutine ──
import asyncio
async def bad(): raise ValueError(1)
async def main():
    t=asyncio.create_task(bad(),name='n'); print(t.get_name(),t.get_coro().__name__,t.done())
    await asyncio.wait([t]); print(t); print(repr(t.exception()))
asyncio.run(main())
#==#
# ── asyncio streams over a local server ──
import asyncio
async def h(r,w):
    while (l:=await r.readline()): w.write(l.upper()); await w.drain()
    w.close()
async def main():
    s=await asyncio.start_server(h,'127.0.0.1',0)
    async with s:
        r,w=await asyncio.open_connection(*s.sockets[0].getsockname())
        for i in range(3): w.write(b'x%d\n'%i); await w.drain(); print(await r.readline())
        w.close(); await w.wait_closed()
    async def bg(): await asyncio.sleep(1)
    print(await asyncio.shield(asyncio.sleep(0,'s')))
    with asyncio.Runner() if 0 else __import__('contextlib').nullcontext(): pass
asyncio.run(main())
with asyncio.Runner() as r: print(r.run(asyncio.sleep(0,5)))
#==#
# ── coroutine and generator introspection ──
import inspect,types
async def bad(): raise ValueError(1)
def g(): yield 1
async def a(): yield 1
c=bad(); x=g(); y=a()
for o,p in ((c,'cr'),(x,'gi'),(y,'ag')):
    code=getattr(o,p+'_code'); print(code.co_name, code.co_firstlineno, type(code).__name__, code is type(o) )
    fr=getattr(o,p+'_frame'); print(fr is None or fr.f_lineno, getattr(o,p+'_running'))
print(c.cr_code is bad.__code__, x.gi_code==g.__code__)
print(inspect.getcoroutinestate(c), inspect.getgeneratorstate(x), inspect.getasyncgenstate(y))
print(c.cr_await, x.gi_yieldfrom, y.ag_await); c.close(); print(inspect.getcoroutinestate(c), c.cr_frame)
for i in x: pass
print(inspect.getgeneratorstate(x))
async def z(): return 1
k=z()
try: k.send(None)
except StopIteration as e: print(e.value)
for f in (lambda:k.send(None), lambda:k.throw(ValueError)):
    try: f()
    except RuntimeError as e: print(e)
#==#
# ── await / yield from / __exit__ failures point at their expression ──
async def f(): raise ValueError('boom')
async def g():
    x = 1 + await f()
def h():
    y = 2; yield from (1/z for z in [0])
try: list(h())
except Exception: import traceback; traceback.print_exc()
class C:
    async def __aenter__(s): return s
    async def __aexit__(s,*a): raise KeyError(2)
class D:
    def __enter__(s): return s
    def __exit__(s,*a): raise KeyError(3)
async def k():
    async with C() as c:
        pass
        a = 1
def m():
    with D() as c:
        pass
        a = 1
try: m()
except Exception: import traceback; traceback.print_exc()
try: k().send(None)
except Exception: import traceback; traceback.print_exc()
g().send(None)
#==#
# ── an exception through CPython code keeps its frames and notes ──
import json, inspect, traceback
def g(): yield
print(inspect.isgeneratorfunction(g))
def f(o): raise KeyError(o.real)
def run(): json.dumps([1j], default=f)
try: run()
except KeyError as e: print(repr(e)); traceback.print_exc()
try:
    try: run()
    except KeyError as e: raise ValueError('x') from e
except ValueError: traceback.print_exc()
import functools
@functools.lru_cache
def z(n): return 1/n
def deep(): return sorted([3,0],key=z)
try: deep()
except ZeroDivisionError as e:
    t=e.__traceback__; n=0
    while t: print(t.tb_lineno, t.tb_frame.f_code.co_name); t=t.tb_next
def q(o): 
    try: raise KeyError(1)
    except KeyError: raise
json.dumps([1j],default=q)
#==#
# ── frames behind partial/lru_cache/reduce, and notes in logging ──
import functools, traceback, logging, sys
logging.basicConfig(stream=sys.stdout,format='%(message)s')
def z(n): return 1/n
def t(f):
    try: f()
    except ZeroDivisionError as e:
        tb=e.__traceback__; r=[]
        while tb: r.append((tb.tb_lineno, tb.tb_frame.f_code.co_name)); tb=tb.tb_next
        print(r)
t(lambda: sorted([3,0],key=z)); t(lambda: functools.lru_cache(z)(0)); t(lambda: functools.partial(z,0)())
t(lambda: list(map(z,[0]))); t(lambda: functools.reduce(lambda a,b:z(0),[1,2])); t(lambda: functools.cache(z)(0))
try:
    e=ValueError('v'); e.add_note('n1'); raise e
except ValueError as x: logging.exception('oops'); x.add_note('n2'); print(traceback.format_exc()); logging.exception('again')
print((lambda:0).__code__==(lambda:0).__code__, z.__code__==z.__code__, {z.__code__:1}[z.__code__])
#==#
# ── a loop over a list sees the list as it is now ──
L = [1, 2, 3, 4]
for x in L:
    L.remove(x)
print(L)
queue = [0]
for x in queue:
    if x < 5:
        queue.append(x + 1)
print(queue)
it = iter(L)
L.append(9)
print(list(it), list(it))
L.append(10)
print(list(it))
r = reversed(L)
next(r)
L.append(11)
print(list(r))
b = bytearray(b'ab')
for c in b:
    if len(b) < 5:
        b.append(c + 2)
print(b, [i for i in zip(L, map(str, L))])
#==#
# ── a dict, set or deque changed under its iterator refuses to go on ──
from collections import deque, OrderedDict
def grow(kind, c, change):
    it = iter(c)
    try:
        for n, x in enumerate(it):
            change(c, x)
            if n > 10:
                break
        print(kind, 'finished', c)
    except RuntimeError as e:
        print(kind, e)
        try:
            print(next(it, 'end'))
        except RuntimeError as e:
            print('again', e)
grow('dict', {1: 1}, lambda d, k: d.update({k + 1: 1}))
grow('del', {1: 1, 2: 2}, lambda d, k: d.pop(k))
grow('rekey', {1: 1, 2: 2}, lambda d, k: d.update({-k: d.pop(k)}))
grow('value', {1: 1, 2: 2}, lambda d, k: d.update({k: 0}))
grow('set', {1}, lambda s, k: s.add(k + 1))
grow('deque', deque([1, 2]), lambda q, k: q.append(k))
grow('rotate', deque([1, 2, 3]), lambda q, k: q.rotate(1))
d = {1: 1, 2: 2}
try:
    for k, v in d.items():
        d[k * 10] = v
except RuntimeError as e:
    print(e)
try:
    for k in reversed(d):
        del d[k]
except RuntimeError as e:
    print(e)
print([k for k in list(d) if d.pop(k)], d)
#==#
# ── the length hint of the container iterators ──
import operator
from collections import deque
for c in ([1, 2, 3], (1, 2), {1: 1}, {1, 2}, 'abc', b'ab', bytearray(b'x'), range(1, 10, 3),
          range(5, 0, -2), {1: 2}.items(), deque([1, 2]), [], range(0)):
    it = iter(c)
    before = it.__length_hint__()
    next(it, None)
    print(type(it).__name__, before, it.__length_hint__(), operator.length_hint(it))
r = reversed([1, 2, 3])
next(r)
print(r.__length_hint__(), hasattr(iter([]), '__length_hint__'), hasattr(map(str, []), '__length_hint__'))
class S:
    def __len__(self): return 4
    def __getitem__(self, i): return i
it = iter(S())
next(it)
print(operator.length_hint(it), operator.length_hint(x for x in 'ab'))
#==#
# ── an enum body goes through its metaclass's namespace ──
from enum import Enum, Flag, IntEnum, IntFlag, StrEnum, auto, unique
class P(Flag):
    R = auto()
    W = auto()
    X = auto()
    RW = R | W
    ALL = RW | X
print(list(P), P.RW, P.ALL.value, P.R | P.X, P.RW in P.ALL)
class I(IntFlag):
    A = auto()
    B = A << 1
    C = A | B
print(I.C, I.B.value, I.A | 8)
class Color(Enum):
    _ignore_ = ['i']
    RED = 1
    GREEN = RED + 1
    names = {'r': RED}
    def __str__(self):
        return self.name.lower()
print(list(Color), Color.RED, Color.names.value, Color.__qualname__)
try:
    class Bad(Enum):
        A = 1
        A = 2
except TypeError as e:
    print(e)
class Outer:
    class Inner(StrEnum):
        ONE = auto()
print(Outer.Inner.__qualname__, repr(Outer.Inner.ONE), Outer.Inner.ONE == 'one')
#==#
# ── operators a class inherits from an abstract base ──
from collections.abc import MutableSequence, MutableSet, MutableMapping
class L(MutableSequence):
    def __init__(self, *a): self.d = list(a)
    def __getitem__(self, i): return self.d[i]
    def __setitem__(self, i, v): self.d[i] = v
    def __delitem__(self, i): del self.d[i]
    def __len__(self): return len(self.d)
    def insert(self, i, v): self.d.insert(i, v)
l = same = L(1, 2)
l += [3]
l += 'x'
print(l is same, l.d)
class S(MutableSet):
    def __init__(self, it=()): self.d = dict.fromkeys(it)
    def __contains__(self, x): return x in self.d
    def __iter__(self): return iter(self.d)
    def __len__(self): return len(self.d)
    def add(self, x): self.d[x] = None
    def discard(self, x): self.d.pop(x, None)
    def __repr__(self): return f'S{list(self.d)}'
a = S([1, 2, 3])
print(a & S([2, 3]), a | {9}, a - S([1]), a ^ S([1, 4]), {1, 2} & a)
b = a
b |= S([5])
b &= {2, 5}
b -= {2}
print(a, a is b, a <= S([5, 6]))
class M(MutableMapping):
    def __init__(self): self.d = {}
    def __getitem__(self, k): return self.d[k]
    def __setitem__(self, k, v): self.d[k] = v
    def __delitem__(self, k): del self.d[k]
    def __len__(self): return len(self.d)
    def __iter__(self): return iter(self.d)
m = M()
m.update(a=1, b=2)
print(dict(m), {**m}, m == {'a': 1, 'b': 2}, sorted(m.items()))
#==#
# ── str and repr of the exceptions the stdlib raises ──
import configparser, json, subprocess, urllib.error
def show(f):
    try:
        f()
    except Exception as e:
        print(str(e), '|', repr(e), '|', f'{e}')
show(lambda: subprocess.run(['false'], check=True))
show(lambda: configparser.ConfigParser().get('a', 'b'))
show(lambda: json.loads('{'))
def http():
    raise urllib.error.HTTPError('http://x', 404, 'NF', {}, None)
show(http)
class My(subprocess.CalledProcessError):
    pass
def my():
    raise My(3, 'cmd')
show(my)
#==#
# ── unittest, doctest and exec see the program's module ──
"""
>>> add(1, 2)
3
>>> add('a', 1)
Traceback (most recent call last):
TypeError: can only concatenate str (not "int") to str
"""
import doctest, io, sys, unittest
def add(a, b):
    """
    >>> add(2, 2)
    4
    """
    return a + b
print(doctest.testmod())
class T(unittest.TestCase):
    @classmethod
    def setUpClass(cls): print('class')
    def test_ok(self): self.assertEqual(add(1, 1), 2)
    def test_fail(self): self.assertEqual(add(1, 1), 3)
    def test_error(self): raise KeyError('z')
    def test_sub(self):
        for i in (1, 2):
            with self.subTest(i=i):
                self.assertLess(i, 2)
    @unittest.skip('no')
    def test_skip(self): pass
import __main__
s = unittest.defaultTestLoader.loadTestsFromModule(__main__)
r = s.run(unittest.TestResult())
print(r.testsRun, len(r.errors), len(r.failures), len(r.skipped))
for case, text in r.failures + r.errors:
    print(case, [line.strip() for line in text.splitlines() if '^' in line or 'Error' in line])
print(vars(__main__)['add'] is add, 'T' in dir(__main__))
#==#
# ── a callable object is callable from the stdlib ──
import functools, inspect, json, operator
from concurrent.futures import ThreadPoolExecutor
class D:
    def __call__(self, *a, k=0): return ['d', len(a), k]
class DI(D):
    def __index__(self): return 2
class N:
    pass
d = D()
print(json.dumps({1: N()}, default=d), functools.reduce(d, [1, 2, 3]), operator.call(DI(), 1, k=2))
print(operator.index(DI()), functools.lru_cache(d)(3), inspect.signature(d))
with ThreadPoolExecutor(1) as p:
    print(p.submit(d, 1, 2).result(), list(p.map(d, [1, 2])))
try:
    operator.call(N())
except TypeError as e:
    print('not callable')
#==#
# ── inspect on the program's classes, functions and frames ──
import functools, inspect, sys, types
class A:
    def __init__(self, a, b=2, *c, d: int = 3, **e): pass
    def m(self, x, /, y): return 1
    @classmethod
    def c(cls, z): pass
    @staticmethod
    def s(q=1): pass
class B(A): pass
class N:
    def __new__(cls, x): return object.__new__(cls)
class E: pass
def f(a, b: int = 1, *args, k, **kw) -> str: pass
@functools.wraps(f)
def w(*a, **k): pass
for o in (A, B, A.m, A(1).m, A.c, A.s, N, E, functools.partial(A.m, 1), lambda x, *, y=2: 0, w):
    print(inspect.signature(o))
print(f.__globals__ is globals(), 'f' in f.__globals__, isinstance(f.__code__, types.CodeType))
def who():
    return inspect.stack()[1].function, inspect.currentframe().f_back.f_code.co_name, inspect.currentframe().f_lineno
def caller(): return who()
print(caller(), isinstance(sys._getframe(), types.FrameType))
print(eval('N.__name__', globals()), sorted(k for k in globals() if k in 'ABN'), '__cached__' in globals())
import timeit
print(timeit.timeit('f(1, k=2)', globals=globals(), number=2) >= 0)
#==#
# ── an exception's whole trace and chain, on either side ──
import contextlib, io, json, logging, sys, traceback
def names(tb): return [f.name for f in traceback.extract_tb(tb)]
@contextlib.contextmanager
def cm():
    try:
        yield
    except Exception:
        print('cm', names(sys.exc_info()[2]))
def g():
    try:
        yield 1
    except Exception as e:
        print('g', names(e.__traceback__))
        yield 2
def h(): raise KeyError(1)
def k():
    with cm():
        h()
    with cm():
        json.loads('{')
    i = g()
    next(i)
    try:
        h()
    except KeyError as e:
        i.throw(e)
        print('k', names(e.__traceback__))
k()
def chained():
    try:
        json.loads('{')
    except ValueError as e:
        raise RuntimeError('outer') from e
log = io.StringIO()
logging.basicConfig(stream=log, format='%(message)s')
try:
    chained()
except RuntimeError:
    logging.exception('failed')
text = log.getvalue()
print([line for line in text.splitlines() if 'Error' in line or line.startswith('The above')])
print(text.count(' in chained'), text.count(' in loads'))
#==#
# ── names a decorator puts into the program's module ──
import enum
@enum.global_enum
class Level(enum.IntEnum):
    LOW = 1
    HIGH = 2
print(LOW, HIGH + 1, repr(LOW))
#==#
# ── a container shared with code CPython runs is one object ──
import functools, operator, collections, threading, bisect, random, types, copy
from concurrent.futures import ThreadPoolExecutor
out=[]; d={}; s=set(); b=bytearray(b'x'); dq=collections.deque([1],3)
def w(o,dd,ss,bb,q,i): o.append(i); dd[i]=[i]; ss.add(i); bb.append(65); q.append(i)
with ThreadPoolExecutor(1) as p:
    fs=[p.submit(w,out,d,s,b,dq,i) for i in range(4)]
print(out,d,s,b,dq)
def cb(x): x['a']=1; x.update(b=2); x.pop('z',None); return x
e={'z':0}; print(operator.call(cb,e) is e, e)
# closure append while CPython works
seen=[]
def key(x): seen.append(x); return -x
def reg(l): seen.append('r'); l.append(7)
operator.call(reg,seen); print(seen)
def nest(o): o['l'].append(1); o['n']['k']=2
n={'l':[],'n':{}}; l=n['l']; operator.call(nest,n); print(n,l is n['l'],l)
x=[3,1,2]; al=x; random.seed(1); random.shuffle(x); print(x,al)
objs=[object(),object()]; k=list(objs); operator.call(lambda q:q.reverse(),objs); print(objs[0] is k[1])
c=[1]; c.append(c); print(operator.call(lambda q:q is q[1],c)); 
def boom(q): q.append('b'); raise ValueError('x')
z=[]
try: operator.call(boom,z)
except ValueError as ex: print(z,ex)
print(operator.call(lambda a,b:a is b,z,z), operator.call(lambda a:a[0] is a[1],[z,z]))
m=[True,1.0]; operator.call(lambda q:q.__setitem__(0,1),m); print(m)
def body(ns): ns['z']=1; ns.update(q=2)
print(types.new_class('Y',(),{},body).q)
pf=functools.partial(w,out); 
class Acc:
    def __call__(self,l): l.append('acc')
r=[]; operator.call(Acc(),r); print(r)
g=functools.reduce(lambda a,v:(a.append(v) or a),[1,2,3],[]); print(g)
o={'b':1,'a':2}; operator.call(lambda q:(q.pop('b'),q.setdefault('b',5)),o); print(list(o.items()))
print(functools.reduce(lambda a,v:{**a,v:1},'ab',{}))
#==#
# ── containers CPython makes, changed by a callback ──
import json, xml.sax, html.parser, ast, contextlib, itertools, sched, time, argparse, re, sqlite3, shelve, code
class H(html.parser.HTMLParser):
    def handle_starttag(self,tag,attrs): attrs.append(('n','1')); print(tag,attrs)
H().feed('<a b="c">')
def hook(d): d['h']=1; return d
print(json.loads('{"a":{"b":1}}',object_hook=hook))
def dflt(o): return sorted(o)
print(json.dumps({'s':{2,1}},default=dflt))
q=sched.scheduler(time.time,time.sleep); log=[]
q.enter(0,1,log.append,('x',)); q.enter(0.001,1,lambda l:l.append('y'),(log,)); q.run(); print(log)
ns={'a':1}; exec(compile('b=a+1','x','exec'),ns); print(ns['b'])
class V(ast.NodeVisitor):
    def __init__(s): s.n=[]
    def visit_Name(s,n): s.n.append(n.id)
v=V(); v.visit(ast.parse('a+b')); print(v.n)
class T(ast.NodeTransformer):
    def visit_Constant(s,n): return ast.Constant(n.value*2)
print(ast.unparse(T().visit(ast.parse('f(1,2)'))))
db=sqlite3.connect(':memory:')
class Agg:
    def __init__(s): s.v=[]
    def step(s,x): s.v.append(x)
    def finalize(s): return ','.join(map(str,s.v))
db.create_aggregate('cat',1,Agg); print(db.execute('select cat(x) from (select 1 x union select 2)').fetchone())
