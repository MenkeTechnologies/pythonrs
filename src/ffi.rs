//! CPython stdlib FFI bridge (feature `stdlib-ffi`).
//!
//! pythonrs does not reimplement the standard library. When this feature is on,
//! `import <stdlib>` delegates to an embedded libpython over pyo3, so user code
//! gets the *real* CPython stdlib — pure `.py` modules **and** the C accelerators
//! (`_sre`, `_hashlib`, `_datetime`, `_json`, …). User code still runs on fusevm;
//! only the imported stdlib objects live on the CPython side.
//!
//! A stdlib object that pythonrs can represent by value (int/float/bool/None/str/
//! bytes/bytearray/list/tuple/dict/set/frozenset/range/complex/`deque`) is
//! marshaled across the boundary in both directions. Everything else (compiled
//! regex, `datetime`, sockets, file objects, iterators, …) stays on the CPython
//! side behind a [`PyObj::Foreign`] handle: an index
//! into the side-table below. Attribute access, calls, indexing, iteration,
//! `len`, `str`/`repr`, and membership on a `Foreign` route back through here;
//! pyo3 owns the refcounts and the GIL.
//!
//! A mutable container (`list`/`dict`/`set`/`bytearray`/`deque`) crosses as a
//! copy; `shared` keeps the copy and the original in agreement, so an in-place
//! stdlib mutator (`heapq.heapify`, `random.shuffle`, `struct.pack_into`) and a
//! callback that fills a container it was passed both reach the original.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use pyo3::prelude::*;
use pyo3::types::{
    PyBool, PyByteArray, PyBytes, PyDict, PyFloat, PyFrozenSet, PyInt, PyList, PySet, PyString,
    PyTuple,
};
use pyo3::IntoPyObjectExt;

mod shared;

use crate::host::{with_host, PyHost, PyObj};
use fusevm::Value;

/// Side-table of live CPython objects, indexed by the `u32` carried in a
/// `PyObj::Foreign`. Entries are never freed for the process lifetime — stdlib
/// objects (modules, compiled patterns) are effectively permanent, and pyo3's
/// `Py<PyAny>` keeps each alive across GIL drops.
static TABLE: OnceLock<Mutex<Vec<Py<PyAny>>>> = OnceLock::new();

fn table() -> &'static Mutex<Vec<Py<PyAny>>> {
    TABLE.get_or_init(|| Mutex::new(Vec::new()))
}

/// Module name → the side-table id its handle already occupies. `sys.modules`
/// makes every `py.import(name)` after the first hand back the SAME object, so
/// storing it again only grows the table. Without this, `module_ffi_fallback`
/// (which re-imports on every attribute miss — `math.isqrt`, `collections.ChainMap`)
/// allocated a slot per lookup, and per-thread host caches re-imported besides.
static MODULE_HANDLES: OnceLock<Mutex<rustc_hash::FxHashMap<String, u32>>> = OnceLock::new();

fn module_handles() -> &'static Mutex<rustc_hash::FxHashMap<String, u32>> {
    MODULE_HANDLES.get_or_init(|| Mutex::new(rustc_hash::FxHashMap::default()))
}

/// CPython type-object address → the side-table id its handle occupies. See
/// [`type_of`]; without it, `type(x)` on a foreign object in a loop would grow
/// the side-table once per call.
static TYPE_HANDLES: OnceLock<Mutex<rustc_hash::FxHashMap<usize, u32>>> = OnceLock::new();

fn type_handles() -> &'static Mutex<rustc_hash::FxHashMap<usize, u32>> {
    TYPE_HANDLES.get_or_init(|| Mutex::new(rustc_hash::FxHashMap::default()))
}

/// Resolve the CPython prefix to hand to `PYTHONHOME`, or `None` to let the
/// linked libpython locate its own stdlib (the system-CPython path).
///
/// Order: `PYTHONRS_STDLIB` env → bundled `<exe_dir>/../lib/python3.*` → the
/// same probe through the RESOLVED exe path → per-user `~/.pythonrs/lib/python3.*`
/// (the `install.sh` target) → an inherited `PYTHONHOME` → system.
///
/// The resolved-exe probe is not a duplicate of the first one. `current_exe()`
/// on macOS reports the path the process was INVOKED by, symlinks intact, and
/// Homebrew installs pythonrs as `bin/python -> ../libexec/bin/python`. Probing
/// only the invoked path therefore asked whether `/opt/homebrew/lib/python3.*`
/// was a stdlib — see [`has_stdlib`] for why the answer used to be "yes".
fn resolve_home() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("PYTHONRS_STDLIB") {
        return Some(PathBuf::from(p));
    }
    // A bundled tree next to the binary (`<prefix>/bin/python`,
    // `<prefix>/lib/python3.*`); `PYTHONHOME` wants the prefix (`<exe>/..`).
    if let Ok(exe) = std::env::current_exe() {
        for candidate in [Some(exe.clone()), std::fs::canonicalize(&exe).ok()]
            .into_iter()
            .flatten()
        {
            if let Some(prefix) = candidate.parent().and_then(|d| d.parent()) {
                if has_stdlib(prefix) {
                    return Some(prefix.to_path_buf());
                }
            }
        }
    }
    // The `~/.pythonrs` install (co-located with the bytecode cache), so a binary
    // placed anywhere on `PATH` still finds the vendored stdlib.
    if let Some(home) = dirs::home_dir() {
        let prefix = home.join(".pythonrs");
        if has_stdlib(&prefix) {
            return Some(prefix);
        }
    }
    // An inherited `PYTHONHOME` is the caller's explicit instruction, so it is
    // honoured — but only when it really holds a stdlib. Returning it here also
    // means the caller's value is never silently overwritten by one of ours.
    if let Some(p) = std::env::var_os("PYTHONHOME") {
        let prefix = PathBuf::from(p);
        if has_stdlib(&prefix) {
            return Some(prefix);
        }
    }
    None
}

/// Whether `prefix/lib/python3.*` is a REAL stdlib tree.
///
/// The directory existing is not enough, and the difference is the whole bug
/// this function exists to prevent. Homebrew's `/opt/homebrew/lib/python3.14`
/// exists on every Mac that has `python@3.14` installed and contains exactly one
/// entry — `site-packages`. No `encodings`, no `os.py`. Accepting it as a stdlib
/// set `PYTHONHOME=/opt/homebrew`, and CPython then aborted the whole process
/// with `Fatal Python error: Failed to import encodings module` before pythonrs
/// could report anything.
///
/// `encodings/__init__.py` is the file whose absence produces that exact fatal
/// error, and `os.py` is what `Py_Initialize` looks for to confirm a prefix, so
/// the two together are the check CPython itself is about to make.
fn has_stdlib(prefix: &std::path::Path) -> bool {
    stdlib_dir(prefix).is_some()
}

/// The `prefix/lib/python3.*` directory that is a usable stdlib, if any.
fn stdlib_dir(prefix: &std::path::Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(prefix.join("lib")).ok()?;
    entries.flatten().map(|e| e.path()).find(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("python3."))
            && p.join("encodings/__init__.py").is_file()
            && p.join("os.py").is_file()
    })
}

/// The error every bridged entry point reports when the embedded interpreter
/// cannot be started.
///
/// Deliberately an ordinary `ModuleNotFoundError`, byte-identical to the one a
/// genuinely absent module produces: it is catchable, it leaves the session
/// alive, and `try: import x / except ImportError:` — the shape every optional
/// dependency is written with — takes the branch it is supposed to take.
fn bridge_unavailable(name: &str) -> String {
    format!("ModuleNotFoundError: No module named '{name}'")
}

/// The candidate install prefixes of the libpython this binary is actually
/// linked against, derived from the loaded shared object's own path.
///
/// There is no single layout to assume, so both that exist are returned:
///   * `<prefix>/lib/libpython3.X.{dylib,so}` — the plain Unix install, prefix
///     two levels up.
///   * `<prefix>/Python` — the macOS framework install, where the dylib sits
///     directly in its own prefix (`Python.framework/Versions/3.X/Python`, with
///     the stdlib at `Python.framework/Versions/3.X/lib/python3.X`). This is how
///     Homebrew's `python@3.X` ships, so it is the layout on the common Mac.
///
/// Used only to decide whether starting the interpreter is safe when pythonrs
/// has no stdlib of its own to point at; [`init`] accepts the linked libpython
/// when ANY candidate holds a real stdlib. `dlsym`/`dladdr` are asked rather
/// than taking a symbol's address directly, because the address of an imported
/// function in this binary can be a stub that resolves back to this binary.
#[cfg(unix)]
fn linked_libpython_prefixes() -> Vec<PathBuf> {
    use std::ffi::{CStr, CString, OsStr};
    use std::os::unix::ffi::OsStrExt;

    let Ok(sym) = CString::new("Py_IsInitialized") else {
        return Vec::new();
    };
    // SAFETY: `dlsym` on the global handle with a NUL-terminated name, and
    // `dladdr` on the pointer it returned. Both are read-only lookups, and
    // `dli_fname` is owned by the loader and valid for the process lifetime.
    let path = unsafe {
        let addr = libc::dlsym(libc::RTLD_DEFAULT, sym.as_ptr());
        if addr.is_null() {
            return Vec::new();
        }
        let mut info: libc::Dl_info = std::mem::zeroed();
        if libc::dladdr(addr, &mut info) == 0 || info.dli_fname.is_null() {
            return Vec::new();
        }
        PathBuf::from(OsStr::from_bytes(CStr::from_ptr(info.dli_fname).to_bytes()))
    };
    let Some(libdir) = path.parent() else {
        return Vec::new();
    };
    // Framework layout first, plain Unix layout second.
    let mut out = vec![libdir.to_path_buf()];
    if let Some(prefix) = libdir.parent() {
        out.push(prefix.to_path_buf());
    }
    out
}

/// Non-Unix has no `dladdr`; nothing is reported, and [`init`] proceeds as it
/// always did rather than refusing to start on a platform it cannot inspect.
#[cfg(not(unix))]
fn linked_libpython_prefixes() -> Vec<PathBuf> {
    Vec::new()
}

/// Whether the embedded interpreter can be started at all.
///
/// `false` means every `import` of a bridged module raises a catchable
/// `ModuleNotFoundError` instead of starting CPython. See [`init`].
static BRIDGE_USABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Whether `Py_Initialize` has actually run. [`flush_open_files`] is called on
/// every exit, including runs that never touched the bridge, and must not start
/// an interpreter just to tear one down.
static INTERPRETER_STARTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Initialize the embedded interpreter once, after pinning `PYTHONHOME` so the
/// stdlib resolves to the intended (bundled or system) tree. Idempotent.
///
/// Returns `false` when the interpreter is not usable, which the callers turn
/// into an ordinary `ImportError`. **Failing to start CPython must never end the
/// process.** `Py_Initialize` reports its own failures through `Py_FatalError`,
/// which prints to stderr and calls `abort()`: there is no error to catch and no
/// stack to unwind, so an interactive session is simply gone — the user is
/// dropped back to their shell mid-line, and the next thing they type is eaten
/// by the shell. That outcome is not acceptable for any cause, so the decision is
/// made HERE, before CPython is started, by checking exactly what CPython is
/// about to check.
///
/// A `None` home is still initialised: that is the system-CPython path, where
/// the linked libpython finds its own compiled-in prefix and pythonrs has
/// nothing better to offer than letting it try.
pub fn init() -> bool {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // An explicit override that is not a stdlib is a hard stop. Honouring it
        // aborts the process, and quietly ignoring it would run against some
        // other tree than the one the caller named — so neither is done.
        if let Some(p) = std::env::var_os("PYTHONRS_STDLIB") {
            if !has_stdlib(std::path::Path::new(&p)) {
                BRIDGE_USABLE.store(false, std::sync::atomic::Ordering::Relaxed);
                return;
            }
        }
        match resolve_home() {
            // Set before the interpreter starts — CPython reads it at init only.
            Some(home) => std::env::set_var("PYTHONHOME", home),
            None => {
                // Nothing we found is usable. An inherited `PYTHONHOME` that did
                // NOT survive `resolve_home` is a broken one, and leaving it set
                // is precisely what aborts, so it is removed rather than trusted.
                if std::env::var_os("PYTHONHOME").is_some() {
                    std::env::remove_var("PYTHONHOME");
                }
                // With no home of our own, CPython falls back to the prefix
                // compiled into the libpython we are linked against. When NONE
                // of that libpython's candidate prefixes holds a stdlib there is
                // nothing left to try, and starting the interpreter would abort
                // the process, so the bridge is declared unusable instead and
                // every import reports it.
                let linked = linked_libpython_prefixes();
                if !linked.is_empty() && !linked.iter().any(|p| has_stdlib(p)) {
                    BRIDGE_USABLE.store(false, std::sync::atomic::Ordering::Relaxed);
                    return;
                }
            }
        }
        pyo3::Python::initialize();
        INTERPRETER_STARTED.store(true, std::sync::atomic::Ordering::Relaxed);
        set_int_max_str_digits(crate::host::int_max_str_digits());
        route_std_streams();
        install_main_module_hook();
        install_warn_hook();
        preload_unlocked_probes();
        if crate::host::threads::is_program_thread() {
            hold_gil();
        }
    });
    BRIDGE_USABLE.load(std::sync::atomic::Ordering::Relaxed)
}

/// Keep the GIL on the program's thread for good, as CPython's main thread
/// does: whoever holds it may touch the host, so a worker thread runs pythonrs
/// code only while this one is inside a CPython call (or an
/// [`allow_threads`]) that let go of it.
fn hold_gil() {
    // SAFETY: the interpreter is initialized. The state is never released, so
    // there is nothing to pair it with.
    unsafe {
        pyo3::ffi::PyGILState_Ensure();
    }
    // A pythonrs call nests through far more native stack than a CPython one;
    // a worker's default stack would overflow at a depth the program's own
    // thread takes easily. The reservation is virtual.
    let _ = Python::attach(|py| {
        py.import("_thread")?
            .getattr("stack_size")?
            .call1((WORKER_STACK,))
            .map(|_| ())
    });
}

/// Stack reserved for each thread the program starts.
const WORKER_STACK: usize = 256 * 1024 * 1024;

/// Run a blocking native operation (`time.sleep`, a read from the terminal)
/// with the GIL released when this thread holds it for the program, so its
/// other threads run meanwhile. `f` must not touch the host or CPython.
pub fn allow_threads<R>(f: impl FnOnce() -> R) -> R {
    if !crate::host::threads::bridged()
        || !INTERPRETER_STARTED.load(std::sync::atomic::Ordering::Relaxed)
    {
        return f();
    }
    // SAFETY: a thread running code for the program host holds the GIL once
    // the interpreter has started (`hold_gil`, or the CPython call that entered
    // a worker), which is what `PyEval_SaveThread` requires.
    unsafe {
        let state = pyo3::ffi::PyEval_SaveThread();
        let r = f();
        pyo3::ffi::PyEval_RestoreThread(state);
        r
    }
}

/// `threading._shutdown()`, as `Py_FinalizeEx` calls it first: wait for the
/// program's non-daemon threads.
pub fn join_threads() {
    if !INTERPRETER_STARTED.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    Python::attach(|py| {
        let Ok(threading) = py
            .import("sys")
            .and_then(|s| s.getattr("modules"))
            .and_then(|m| m.get_item("threading"))
        else {
            return;
        };
        if let Err(e) = threading.call_method0("_shutdown") {
            e.print(py);
        }
    });
}

/// Import, while the interpreter starts and before any program runs, the
/// stdlib modules CPython code reads out of `sys.modules` WITHOUT the import
/// lock. `dataclasses._process_class` does `sys.modules.get('typing')` and then
/// `typing.ClassVar`: while another thread is still executing `typing`'s module
/// body, that finds the partially initialized module and the decorator raises
/// `AttributeError: partially initialized module 'typing' has no attribute
/// 'ClassVar'`. Plain CPython has the same race between its own threads; here
/// every pythonrs host on every thread shares one interpreter, so programs that
/// share nothing hit it (two test threads, one importing `typing`, one
/// decorating a dataclass). With `typing` imported up front there is no window.
fn preload_unlocked_probes() {
    Python::attach(|py| {
        let _ = py.import("typing");
    });
}

/// CPython's `__main__` is the embedded interpreter's own, empty module, while
/// the program's names live in pythonrs's `__main__` (module slot 0). The
/// module's class is switched to one that answers from the program's namespace:
/// a name looked up there (`pickle` finding `__main__.P` by module path),
/// `dir()` (`unittest.main()` collecting test cases) and `__dict__`
/// (`doctest.testmod()`, whose examples run in a copy of it). It resolves
/// against the host of the calling thread, the one whose program handed the
/// object over.
fn install_main_module_hook() {
    // Best effort, as the other start-up hooks are.
    let _ = Python::attach(|py| -> PyResult<()> {
        let code = cr#"
import sys, types

own = types.ModuleType.__dict__["__dict__"].__get__

class module(types.ModuleType):
    def __getattr__(self, name):
        return getattr_(own(self)["_pyrs_slot"], name)

    def __dir__(self):
        return sorted({*own(self), *names(own(self)["_pyrs_slot"])} - {"_pyrs_slot"})

    @property
    def __doc__(self):
        return getattr_(own(self)["_pyrs_slot"], "__doc__")

    def __setattr__(self, name, value):
        setattr_(own(self)["_pyrs_slot"], name, value)

    @property
    def __dict__(self):
        ns = namespace(own(self))
        ns.slot = ns.pop("_pyrs_slot")
        for name in names(ns.slot):
            try:
                dict.__setitem__(ns, name, getattr_(ns.slot, name))
            except TypeError:
                # A value with no CPython form.
                pass
        return ns

class namespace(dict):
    # The names as they were when it was read; a store goes to the module too
    # (`sys.modules[cls.__module__].__dict__.update(...)`).
    def __setitem__(self, name, value):
        dict.__setitem__(self, name, value)
        if hasattr(self, "slot"):
            setattr_(self.slot, name, value)

    def update(self, *args, **kwargs):
        for name, value in dict(*args, **kwargs).items():
            self[name] = value

    def setdefault(self, name, default=None):
        if name not in self:
            self[name] = default
        return self[name]

    def copy(self):
        return dict(self)

module.__module__ = "builtins"

def install():
    main = sys.modules["__main__"]
    own(main)["_pyrs_slot"] = 0
    main.__class__ = module

def uninstall():
    main = sys.modules["__main__"]
    types.ModuleType.__setattr__(main, "__class__", types.ModuleType)
    own(main).pop("_pyrs_slot", None)

def view(name, slot):
    m = types.ModuleType(name)
    own(m)["_pyrs_slot"] = slot
    m.__class__ = module
    return m
"#;
        let helper = PyModule::from_code(py, code, c"<pythonrs-main>", c"_pythonrs_main")?;
        helper.setattr("getattr_", wrap_pyfunction!(module_getattr, py)?)?;
        helper.setattr("setattr_", wrap_pyfunction!(module_setattr, py)?)?;
        helper.setattr("names", wrap_pyfunction!(module_names, py)?)?;
        helper.call_method0("install")?;
        let _ = MODULE_VIEWS.set(helper.unbind());
        Ok(())
    });
}

/// The helper module of [`install_main_module_hook`]: `view(name, slot)` makes
/// the same kind of module for any pythonrs module.
static MODULE_VIEWS: OnceLock<Py<PyModule>> = OnceLock::new();

/// The CPython module pythonrs module `name` crosses as: `__main__`, the module
/// of that name for a stdlib one pythonrs implements natively, and a view of
/// the namespace in `slot` for one the program imported from its own files.
fn module_to_py<'py>(
    host: &PyHost,
    py: Python<'py>,
    name: &str,
    slot: usize,
) -> Result<Bound<'py, PyAny>, String> {
    let module = if slot == 0 || host.module_global(slot, "__file__").is_none() {
        let name = if slot == 0 { "__main__" } else { name };
        py.import(name).map(|m| m.into_any())
    } else {
        MODULE_VIEWS
            .get()
            .ok_or_else(|| bridge_unavailable(name))?
            .bind(py)
            .call_method1("view", (name, slot))
    };
    module.map_err(|e| e.to_string())
}

/// The pythonrs module a [`module_to_py`] view stands for.
fn module_from_view(host: &mut PyHost, obj: &Bound<PyAny>) -> Option<Value> {
    let module = obj.cast::<PyModule>().ok()?;
    let slot: usize = module.dict().get_item("_pyrs_slot").ok()??.extract().ok()?;
    let name = module.name().ok()?.to_string();
    Some(host.alloc(PyObj::Module { name, slot }))
}

/// Bind `name` in pythonrs module slot `slot`.
#[pyfunction]
fn module_setattr(py: Python, slot: usize, name: String, value: Bound<PyAny>) -> PyResult<()> {
    with_host(|h| {
        let v = py_to_value(h, py, &value)?;
        h.module_ns_mut(slot).insert(name, v);
        Ok(())
    })
    .map_err(rs_err)
}

/// The names bound in pythonrs module slot `slot`.
#[pyfunction]
fn module_names(slot: usize) -> Vec<String> {
    crate::host::try_with_host(|h| h.module_global_names(slot)).unwrap_or_default()
}

#[pyfunction]
fn module_getattr(py: Python, slot: usize, name: String) -> PyResult<Py<PyAny>> {
    if slot == 0 && matches!(name.as_str(), "__loader__" | "__builtins__") {
        crate::host::ensure_main_dunders();
    }
    match crate::host::try_with_host(|h| h.module_global(slot, &name)).flatten() {
        Some(v) => with_host(|h| value_to_py(h, py, &v))
            .map(|b| b.unbind())
            .map_err(rs_err_typed),
        None => {
            let module = crate::host::try_with_host(|h| {
                h.module_global(slot, "__name__").and_then(|n| h.as_str(&n))
            })
            .flatten()
            .unwrap_or_else(|| "__main__".into());
            Err(pyo3::exceptions::PyAttributeError::new_err(format!(
                "module '{module}' has no attribute '{name}'"
            )))
        }
    }
}

/// Point the embedded interpreter's `sys.stdout`/`sys.stderr` at pythonrs's own
/// standard streams.
///
/// One process has one `stdout`, and CPython buffers it in one place. With two
/// buffers — pythonrs's ([`crate::stdio`]) and the embedded interpreter's own
/// `TextIOWrapper` — anything that reaches CPython's real `print`
/// (`functools.partial(print, …)`, `ExitStack.callback(print, …)`,
/// `atexit.register(print, …)`, a bridged module writing `sys.stdout`) would
/// reach the descriptor in whichever order the two happened to flush, or be lost
/// entirely, since the embedded interpreter is never `Py_Finalize`d.
///
/// So each stream is replaced by a `TextIOWrapper` that keeps CPython's text
/// API (`encoding`, `errors`, `newline`, `write` returning a character count)
/// but is write-through over a [`PyrsStdStream`], which hands every write to
/// the same text layer pythonrs's `print` uses. The buffering decisions — line
/// vs block, `-u` — are then made once, by that layer. `sys.__stdout__` and
/// `sys.__stderr__` follow, as they name the same object in CPython.
fn route_std_streams() {
    Python::attach(|py| {
        let (Ok(sys), Ok(io)) = (py.import("sys"), py.import("io")) else {
            return;
        };
        for (name, stream) in [
            ("stdout", crate::stdio::Stream::Stdout),
            ("stderr", crate::stdio::Stream::Stderr),
        ] {
            let Ok(old) = sys.getattr(name) else { continue };
            // A stream CPython left as `None` (its descriptor was closed at
            // startup) stays `None`.
            if old.is_none() {
                continue;
            }
            let kw = PyDict::new(py);
            for attr in ["encoding", "errors"] {
                if let Ok(v) = old.getattr(attr) {
                    let _ = kw.set_item(attr, v);
                }
            }
            let _ = kw.set_item("newline", "\n");
            let _ = kw.set_item("write_through", true);
            let Ok(raw) = Py::new(py, PyrsStdStream { stream }) else {
                continue;
            };
            let Ok(new) = io
                .getattr("TextIOWrapper")
                .and_then(|cls| cls.call((raw,), Some(&kw)))
            else {
                continue;
            };
            let _ = new.setattr("mode", "w");
            let _ = sys.setattr(name, &new);
            let _ = sys.setattr(format!("__{name}__").as_str(), &new);
        }
        // A redirect pythonrs installed before the interpreter existed.
        for stderr in [false, true] {
            if let Some(target) =
                PENDING_STD_TARGET.with(|p| p.borrow_mut()[stderr as usize].take())
            {
                apply_std_target(py, stderr, target);
            }
        }
        watch_sys_streams(py);
    });
}

/// What the embedded interpreter's `sys.stdout`/`sys.stderr` should be — the
/// CPython half of [`crate::host::PyHost::set_std_target`].
pub enum StdTarget {
    /// Not redirected: the routed stream `sys.__stdout__` names.
    Native,
    /// `sys.stdout = None`.
    Null,
    /// A CPython object (an `io.StringIO`), installed as itself so CPython code
    /// sees the very object the program assigned.
    Foreign(u32),
    /// A pythonrs value, with the generation of the host that owns it.
    Pyrs(Value, u64),
}

thread_local! {
    /// A redirect set before the interpreter started, applied by
    /// [`route_std_streams`] once it does. Index 0 is stdout, 1 stderr.
    static PENDING_STD_TARGET: std::cell::RefCell<[Option<StdTarget>; 2]> =
        const { std::cell::RefCell::new([None, None]) };
}

/// Swap the embedded interpreter's `sys.stdout` (or `sys.stderr`) to match a
/// pythonrs redirect. Before the interpreter starts there is nothing to swap;
/// the target is held until `route_std_streams` runs.
pub fn set_std_target(stderr: bool, target: StdTarget) {
    if !INTERPRETER_STARTED.load(std::sync::atomic::Ordering::Relaxed) {
        PENDING_STD_TARGET.with(|p| {
            p.borrow_mut()[stderr as usize] = match target {
                StdTarget::Native => None,
                other => Some(other),
            }
        });
        return;
    }
    Python::attach(|py| apply_std_target(py, stderr, target));
}

fn apply_std_target(py: Python, stderr: bool, target: StdTarget) {
    let name = if stderr { "stderr" } else { "stdout" };
    let Ok(sys) = py.import("sys") else { return };
    // What CPython already wrote goes out before the stream changes hands.
    if let Ok(current) = sys.getattr(name) {
        if !current.is_none() {
            let _ = current.call_method0("flush");
        }
    }
    let new = match target {
        StdTarget::Native => sys.getattr(format!("__{name}__").as_str()),
        StdTarget::Null => Ok(py.None().into_bound(py)),
        StdTarget::Foreign(id) => fetch(py, id).map_err(pyo3::exceptions::PyRuntimeError::new_err),
        StdTarget::Pyrs(target, generation) => Py::new(
            py,
            PyrsRedirectStream {
                target,
                stderr,
                thread: std::thread::current().id(),
                generation,
            },
        )
        .map(|p| p.into_any().into_bound(py)),
    };
    if let Ok(new) = new {
        APPLYING_STD_TARGET.with(|a| a.set(true));
        let _ = sys.setattr(name, new);
        APPLYING_STD_TARGET.with(|a| a.set(false));
    }
}

// ── CPython-side `sys.stdout` / `sys.stderr` assignment ──────────────────────
//
// pythonrs's `print` writes to the host's `stdout_target`. CPython code can
// reassign the embedded interpreter's `sys.stdout` behind pythonrs's back —
// `unittest`'s `buffer=True` runner, a CPython-side `contextlib.redirect_stdout`
// — and CPython has exactly one `sys.stdout`, so pythonrs's `print` must follow.
//
// The assignment is observed with a dict watcher on `sys.__dict__`
// (`PyDict_AddWatcher`/`PyDict_Watch`, CPython >= 3.12): the callback runs as
// the dict is modified, classifies the new stream, and parks it here. The host
// applies it the next time it reads its target ([`take_cpython_std_assignment`]),
// so `print` pays one relaxed atomic load when nothing changed, and nothing
// changes `type(sys)`. The callback cannot apply it itself: it runs inside a
// CPython call, while the host may be mid-borrow.
//
// The watcher API is outside the limited API this crate builds against
// (`abi3-py39`), so it is resolved with `dlsym` at runtime: on a 3.9–3.11
// interpreter the symbols are absent and CPython-side assignments go unseen,
// as before.

/// The latest CPython-side assignment per stream (index 0 stdout, 1 stderr),
/// not yet applied to the host.
static STD_ASSIGNED: Mutex<[Option<StdTarget>; 2]> = Mutex::new([None, None]);
/// Whether [`STD_ASSIGNED`] holds anything — the fast path of every read.
static STD_ASSIGNED_DIRTY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

thread_local! {
    /// Set while [`apply_std_target`] installs a pythonrs-side redirect, whose
    /// own `sys.stdout = …` the watcher must not report back as CPython's.
    static APPLYING_STD_TARGET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The CPython-side assignment to `sys.stdout` (`stderr` false) or `sys.stderr`
/// made since the last call, if any. Called by the host before it reads the
/// stream it writes to.
pub fn take_cpython_std_assignment(stderr: bool) -> Option<StdTarget> {
    if !STD_ASSIGNED_DIRTY.load(std::sync::atomic::Ordering::Acquire) {
        return None;
    }
    let mut pending = STD_ASSIGNED.lock().expect("std assignment lock poisoned");
    let taken = pending[stderr as usize].take();
    if pending.iter().all(Option::is_none) {
        STD_ASSIGNED_DIRTY.store(false, std::sync::atomic::Ordering::Release);
    }
    taken
}

/// `PyDict_WatchEvent` values `ADDED` and `MODIFIED` (`cpython/dictobject.h`).
const PYDICT_EVENT_ADDED: std::ffi::c_int = 0;
const PYDICT_EVENT_MODIFIED: std::ffi::c_int = 1;

type DictWatchCallback = unsafe extern "C" fn(
    std::ffi::c_int,
    *mut pyo3::ffi::PyObject,
    *mut pyo3::ffi::PyObject,
    *mut pyo3::ffi::PyObject,
) -> std::ffi::c_int;

/// Watch `sys.__dict__` for `stdout`/`stderr` assignments. A no-op on an
/// interpreter without dict watchers.
fn watch_sys_streams(py: Python) {
    // SAFETY: `dlsym` with a NUL-terminated name only looks the symbol up. The
    // two signatures are CPython's own (`cpython/dictobject.h`, 3.12+).
    let (add, watch) = unsafe {
        (
            libc::dlsym(libc::RTLD_DEFAULT, c"PyDict_AddWatcher".as_ptr()),
            libc::dlsym(libc::RTLD_DEFAULT, c"PyDict_Watch".as_ptr()),
        )
    };
    if add.is_null() || watch.is_null() {
        return;
    }
    let Ok(sys) = py.import("sys") else { return };
    let Ok(dict) = sys.getattr("__dict__") else {
        return;
    };
    // SAFETY: the pointers were resolved from the running libpython and carry
    // the declared C signatures; the GIL is held, as both calls require.
    unsafe {
        let add: unsafe extern "C" fn(DictWatchCallback) -> std::ffi::c_int =
            std::mem::transmute(add);
        let watch: unsafe extern "C" fn(
            std::ffi::c_int,
            *mut pyo3::ffi::PyObject,
        ) -> std::ffi::c_int = std::mem::transmute(watch);
        let id = add(sys_dict_watcher);
        if id < 0 {
            pyo3::ffi::PyErr_Clear();
            return;
        }
        if watch(id, dict.as_ptr()) < 0 {
            pyo3::ffi::PyErr_Clear();
        }
    }
}

/// The `sys.__dict__` watcher: records an assignment to `stdout`/`stderr`.
/// Runs with the GIL held, before the dict changes; it must not raise.
unsafe extern "C" fn sys_dict_watcher(
    event: std::ffi::c_int,
    _dict: *mut pyo3::ffi::PyObject,
    key: *mut pyo3::ffi::PyObject,
    new_value: *mut pyo3::ffi::PyObject,
) -> std::ffi::c_int {
    if !(event == PYDICT_EVENT_ADDED || event == PYDICT_EVENT_MODIFIED)
        || key.is_null()
        || new_value.is_null()
        || APPLYING_STD_TARGET.with(|a| a.get())
    {
        return 0;
    }
    // SAFETY: the callback is invoked with the GIL held and with borrowed
    // references to a live key and value.
    let py = unsafe { Python::assume_attached() };
    let key = unsafe { Bound::from_borrowed_ptr(py, key) };
    let name = key.cast::<PyString>().ok().and_then(|s| s.to_cow().ok());
    let stderr = match name.as_deref() {
        Some("stdout") => false,
        Some("stderr") => true,
        _ => return 0,
    };
    let value = unsafe { Bound::from_borrowed_ptr(py, new_value) };
    let target = classify_std_assignment(py, stderr, &value);
    STD_ASSIGNED.lock().expect("std assignment lock poisoned")[stderr as usize] = Some(target);
    STD_ASSIGNED_DIRTY.store(true, std::sync::atomic::Ordering::Release);
    0
}

/// What a CPython-side `sys.stdout = value` means to pythonrs: the routed
/// native stream (`sys.__stdout__`, what a redirect restores), `None`, one of
/// pythonrs's own redirect streams (restoring a pythonrs-side redirect hands
/// back its target), or any other CPython object.
fn classify_std_assignment(py: Python, stderr: bool, value: &Bound<PyAny>) -> StdTarget {
    if value.is_none() {
        return StdTarget::Null;
    }
    let dunder = if stderr { "__stderr__" } else { "__stdout__" };
    let native = py.import("sys").and_then(|sys| sys.getattr(dunder));
    if native.is_ok_and(|n| n.is(value)) {
        return StdTarget::Native;
    }
    if let Ok(redirect) = value.cast::<PyrsRedirectStream>() {
        let r = redirect.borrow();
        return StdTarget::Pyrs(r.target.clone(), r.generation);
    }
    StdTarget::Foreign(store(value.clone().unbind()))
}

/// Run `python -m <modname> [args…]` on the embedded CPython by calling
/// `runpy._run_module_as_main` — the exact private entry CPython's own `-m` uses
/// (`Modules/main.c` → `pymain_run_module` → `runpy._run_module_as_main`). The
/// module runs on the real interpreter, not on fusevm, so `-m pip`, `-m venv`,
/// `-m http.server`, `-m json.tool`, … behave identically to `python3 -m`.
///
/// `sys.argv` is set to `[modname, *args]`; `_run_module_as_main(alter_argv=True)`
/// then overwrites `argv[0]` with the module's resolved file, matching CPython.
/// Returns the process exit code: a `SystemExit` maps to its `.code` (an int as
/// itself, `None` → 0, a str printed to stderr → 1); any other uncaught exception
/// prints the CPython traceback and returns 1.
pub fn run_module(modname: &str, args: &[String]) -> i32 {
    if !init() {
        eprintln!("python: {}", bridge_unavailable("<module>"));
        return 1;
    }
    Python::attach(|py| {
        let sys = match py.import("sys") {
            Ok(m) => m,
            Err(e) => {
                eprintln!("python: {e}");
                return 1;
            }
        };
        let argv = PyList::empty(py);
        let _ = argv.append(modname);
        for a in args {
            let _ = argv.append(a);
        }
        if let Err(e) = sys.setattr("argv", argv) {
            eprintln!("python: {e}");
            return 1;
        }
        // The module that runs as `__main__` is CPython's from here on.
        if let Some(helper) = MODULE_VIEWS.get() {
            let _ = helper.bind(py).call_method0("uninstall");
        }
        let runpy = match py.import("runpy") {
            Ok(m) => m,
            Err(e) => {
                eprintln!("python: {e}");
                return 1;
            }
        };
        // alter_argv=True → runpy replaces argv[0] with the module's origin path,
        // exactly as CPython's `-m` does.
        let code = match runpy.call_method1("_run_module_as_main", (modname, true)) {
            Ok(_) => 0,
            Err(e) => {
                if e.is_instance_of::<pyo3::exceptions::PySystemExit>(py) {
                    system_exit_code(py, &e)
                } else {
                    e.print(py);
                    1
                }
            }
        };
        // The embedded interpreter is never `Py_Finalize`d (the process just
        // exits), so its block-buffered `sys.stdout`/`stderr` would drop pending
        // output on a pipe. Flush both before returning so piped `-m` output
        // (e.g. `python -m pip --version | cat`) is not lost.
        for stream in ["stdout", "stderr"] {
            if let Ok(s) = sys.getattr(stream) {
                let _ = s.call_method0("flush");
            }
        }
        code
    })
}

/// The process exit code carried by a `SystemExit`: an int as itself, `None`
/// (or a missing `.code`) → 0, anything else → print `str(code)` to stderr, 1.
fn system_exit_code(py: Python, e: &PyErr) -> i32 {
    match e.value(py).getattr("code") {
        Ok(code) if code.is_none() => 0,
        Ok(code) => {
            if let Ok(n) = code.extract::<i32>() {
                n
            } else {
                eprintln!("{}", code.str().map(|s| s.to_string()).unwrap_or_default());
                1
            }
        }
        Err(_) => 0,
    }
}

thread_local! {
    /// How many side-table slots THIS thread has allocated. The table itself is
    /// process-global, so its length also counts every other thread's stores —
    /// useless as a leak metric when several interpreters run concurrently (the
    /// test suite). This counter attributes growth to the thread that caused it.
    static STORES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Store a CPython object in the side-table and hand back its `Foreign` id.
fn store(obj: Py<PyAny>) -> u32 {
    STORES.with(|n| n.set(n.get() + 1));
    let mut t = table().lock().expect("ffi table poisoned");
    t.push(obj);
    (t.len() - 1) as u32
}

/// Number of live entries in the side-table. Diagnostic only (used by the
/// bridge's own tests to assert bounded growth).
pub fn table_len() -> usize {
    table().lock().map(|t| t.len()).unwrap_or(0)
}

/// Side-table slots allocated by the CURRENT thread. Diagnostic only: the
/// bridge's leak tests take a delta of this rather than of [`table_len`], so a
/// concurrently-running test's stores cannot be mistaken for a leak in the path
/// under measurement.
pub fn table_stores_on_thread() -> usize {
    STORES.with(|n| n.get())
}

/// A fresh owned handle to the side-table object `id`, bound to `py`.
fn fetch<'py>(py: Python<'py>, id: u32) -> Result<Bound<'py, PyAny>, String> {
    let t = table().lock().expect("ffi table poisoned");
    match t.get(id as usize) {
        Some(obj) => Ok(obj.clone_ref(py).into_bound(py)),
        None => Err(format!("ffi: invalid foreign handle {id}")),
    }
}

/// The exception type's `(class name, __mro__ base names)`, so pythonrs's
/// `except` matching can resolve a specific base — `except ValueError` catching a
/// foreign `json.JSONDecodeError`. `None` when the chain can't be read.
fn pyerr_class_bases(py: Python, err: &PyErr) -> Option<(String, Vec<String>)> {
    let ty = err.get_type(py);
    let class = ty.name().ok()?.to_string();
    let mut bases: Vec<String> = Vec::new();
    if let Ok(mro) = ty.getattr("__mro__") {
        if let Ok(seq) = mro.try_iter() {
            for c in seq.flatten() {
                if let Ok(n) = c.getattr("__name__").and_then(|n| n.extract::<String>()) {
                    bases.push(n);
                }
            }
        }
    }
    (!bases.is_empty()).then_some((class, bases))
}

/// Convert a CPython exception to pythonrs's terse `"Class: message"` string,
/// registering its base chain via a fresh host borrow. For the **borrow-free**
/// call path only (`invoke_bound`, which drops the host borrow across the call);
/// a caller that already holds `&mut PyHost` must use [`pyerr_to_error_h`] to
/// avoid a double borrow.
fn pyerr_to_error(py: Python, err: &PyErr) -> String {
    if let Some((class, bases)) = pyerr_class_bases(py, err) {
        with_host(|h| {
            h.foreign_exc_bases.insert(class, bases);
        });
    }
    let line = err.to_string();
    with_host(|h| record_foreign_exc(h, py, err, &line));
    line
}

/// `(__cause__, __context__, __suppress_context__)` of a CPython exception, the
/// two links as pythonrs exception values (`None` links are `Undef`). An
/// exception the bridge already paired is that same pythonrs object; any other
/// is rebuilt from its type name and `args` and paired in turn, so
/// `e.__context__` on something the stdlib raised answers as it does in CPython.
fn exc_chain_links(host: &mut PyHost, py: Python, exc: &Bound<PyAny>) -> (Value, Value, bool) {
    let link = |host: &mut PyHost, name: &str| -> Value {
        match exc.getattr(name) {
            Ok(o) if !o.is_none() => foreign_exc_value(host, py, &o, 0),
            _ => Value::Undef,
        }
    };
    let cause = link(host, "__cause__");
    let context = link(host, "__context__");
    let suppress = exc
        .getattr("__suppress_context__")
        .and_then(|b| b.extract::<bool>())
        .unwrap_or(false);
    (cause, context, suppress)
}

/// A CPython exception object as a pythonrs exception value (see
/// [`exc_chain_links`]); `depth` bounds the walk of a long `__context__` chain.
fn foreign_exc_value(host: &mut PyHost, py: Python, o: &Bound<PyAny>, depth: u32) -> Value {
    if let Some(v) = paired_exception(host, o) {
        return v;
    }
    let Ok(name) = o.get_type().name().map(|n| n.to_string()) else {
        return Value::Undef;
    };
    let args: Vec<Value> = match o.getattr("args").and_then(|a| a.try_iter()) {
        Ok(it) => it
            .flatten()
            .filter_map(|a| py_to_value(host, py, &a).ok())
            .collect(),
        Err(_) => Vec::new(),
    };
    let err = PyErr::from_value(o.clone());
    if let Some((class, bases)) = pyerr_class_bases(py, &err) {
        host.foreign_exc_bases.insert(class, bases);
    }
    let e = host.alloc(crate::host::PyObj::Exception { class: name, args });
    host.exc_bridge
        .borrow_mut()
        .pair(&e, store(o.clone().unbind()), o.as_ptr() as usize, true);
    if depth < 8 {
        let link = |host: &mut PyHost, attr: &str| -> Value {
            match o.getattr(attr) {
                Ok(x) if !x.is_none() => foreign_exc_value(host, py, &x, depth + 1),
                _ => Value::Undef,
            }
        };
        let (cause, context) = (link(host, "__cause__"), link(host, "__context__"));
        host.set_exc_link(&e, cause, context);
    }
    if o.getattr("__suppress_context__")
        .and_then(|b| b.extract::<bool>())
        .unwrap_or(false)
    {
        host.suppress_context.insert(match &e {
            Value::Obj(i) => *i,
            _ => 0,
        });
    }
    e
}

/// Record what the raised exception carries beyond its rendered line — its real
/// `args` and its instance `__dict__` — so `synth_exc` can rebuild it without
/// re-parsing its own rendering (see [`ForeignExc`]).
fn record_foreign_exc(host: &mut PyHost, py: Python, err: &PyErr, line: &str) {
    host.foreign_exc = None;
    let value = err.value(py);
    let Ok(args) = value.getattr("args").and_then(|a| a.try_iter()) else {
        return;
    };
    let items: Vec<Bound<PyAny>> = args.flatten().collect();
    let Ok(args) = items
        .iter()
        .map(|a| py_to_value(host, py, a))
        .collect::<Result<Vec<Value>, String>>()
    else {
        return;
    };
    // `__dict__` holds only what the exception's own `__init__` set — the
    // `JSONDecodeError.lineno/colno/pos/msg/doc` family. A C-level exception
    // (`OSError`'s `errno`/`strerror`) keeps those in slots and reports an empty
    // dict here, which is why `synth_exc` still handles `OSError` on its own.
    let mut attrs: Vec<(String, Value)> = Vec::new();
    if let Some(d) = value
        .getattr("__dict__")
        .ok()
        .and_then(|d| d.cast_into::<PyDict>().ok())
    {
        for (k, v) in d.iter() {
            let (Ok(name), Ok(val)) = (k.extract::<String>(), py_to_value(host, py, &v)) else {
                continue;
            };
            attrs.push((name, val));
        }
        attrs.sort_by(|a, b| a.0.cmp(&b.0));
    }
    // An `ImportError`'s members are slots, not `__dict__` entries. Read
    // through the getters, an unset one and one set to `None` look alike;
    // only the non-`None` ones are carried.
    if value.is_instance_of::<pyo3::exceptions::PyImportError>() {
        for member in ["name", "path", "name_from"] {
            let Ok(v) = value.getattr(member) else {
                continue;
            };
            if v.is_none() {
                continue;
            }
            if let Ok(val) = py_to_value(host, py, &v) {
                attrs.push((member.to_string(), val));
            }
        }
    }
    let (cause, context, suppress_context) = exc_chain_links(host, py, value.as_any());
    host.foreign_exc = Some(crate::host::ForeignExc {
        line: line.to_string(),
        args,
        attrs,
        cause,
        context,
        suppress_context,
        origin: Some(match paired_exception(host, value.as_any()) {
            Some(exc) => {
                // Notes added on its way through CPython (`json`'s "when
                // serializing …") are the exception's. Read from its `__dict__`:
                // a mirror's `__getattr__` would call back into the host.
                let notes = value
                    .getattr("__dict__")
                    .and_then(|d| d.get_item("__notes__"))
                    .map_err(|e| e.to_string())
                    .and_then(|notes| py_to_value(host, py, &notes));
                if let Ok(notes) = notes {
                    let _ = host.set_attr(&exc, "__notes__", notes);
                }
                let theirs =
                    matches!(&exc, Value::Obj(id) if host.exc_bridge.borrow().foreign.contains(id));
                let traceback = err.traceback(py).filter(|_| !theirs);
                crate::host::ExcOrigin::Paired {
                    exc,
                    traceback: traceback.map(|tb| store(tb.into_any().unbind())),
                }
            }
            None => crate::host::ExcOrigin::Raised {
                handle: store(value.clone().into_any().unbind()),
                addr: value.as_ptr() as usize,
            },
        }),
    });
}

/// Like [`pyerr_to_error`] but registers through an already-held `&mut PyHost`
/// (the `get_item`/`set_attr` paths run inside `PyHost::get_item`/`set_attr`,
/// which hold the borrow — calling `with_host` there would double-borrow).
fn pyerr_to_error_h(host: &mut PyHost, py: Python, err: &PyErr) -> String {
    if let Some((class, bases)) = pyerr_class_bases(py, err) {
        host.foreign_exc_bases.insert(class, bases);
    }
    let line = err.to_string();
    record_foreign_exc(host, py, err, &line);
    line
}

/// Entries pythonrs's own `sys.path` holds that the embedded interpreter has not
/// been told about yet. The bridge delegates `import <unknown>` to CPython's
/// importer, which searches the EMBEDDED `sys.path` — a list built by libpython
/// at startup that contains the CPython stdlib and nothing of the running
/// program. The script's own directory (pythonrs `sys.path[0]`) and anything the
/// script inserted therefore never took part in resolution, so `import sibling`
/// beside the script raised `ModuleNotFoundError` on a bridged build.
fn pending_search_paths() -> &'static Mutex<Vec<String>> {
    static P: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    P.get_or_init(|| Mutex::new(Vec::new()))
}

/// Queue pythonrs's `sys.path` for the embedded interpreter. Called from the
/// importer just before it delegates, from OUTSIDE any `with_host` borrow (the
/// bridge cannot re-enter the host). Order is preserved and applied at the front
/// of CPython's `sys.path`, so the script directory wins over the stdlib exactly
/// as it does in CPython.
pub fn queue_search_paths(paths: Vec<String>) {
    if let Ok(mut q) = pending_search_paths().lock() {
        *q = paths;
    }
}

/// Splice any queued paths into the embedded `sys.path`, skipping entries it
/// already has. Idempotent: re-importing does not grow the list.
fn apply_pending_search_paths() {
    let paths = match pending_search_paths().lock() {
        Ok(mut q) if !q.is_empty() => std::mem::take(&mut *q),
        _ => return,
    };
    Python::attach(|py| {
        let Ok(sys) = py.import("sys") else { return };
        let Ok(path) = sys.getattr("path") else {
            return;
        };
        let Ok(path) = path.cast_into::<PyList>() else {
            return;
        };
        let have: Vec<String> = path
            .iter()
            .filter_map(|e| e.extract::<String>().ok())
            .collect();
        // Insert in reverse so the queued order survives repeated front-inserts.
        for p in paths.iter().rev() {
            if !have.iter().any(|h| h == p) {
                let _ = path.insert(0, p.as_str());
            }
        }
    });
}

/// pythonrs's `sys.argv`, waiting to be mirrored into the embedded interpreter.
///
/// The bridge delegates `import argparse` (and `getopt`, `unittest`, `pdb`, …) to
/// CPython, and those modules read the EMBEDDED `sys.argv` — the list libpython
/// builds at startup, which is `['']` because nothing passes the program's
/// arguments to `Py_Initialize`. `parser.parse_args()` therefore parsed an empty
/// argument list and every option came back at its default, silently: no error,
/// just the wrong answer.
fn pending_argv() -> &'static Mutex<Option<Vec<String>>> {
    static A: OnceLock<Mutex<Option<Vec<String>>>> = OnceLock::new();
    A.get_or_init(|| Mutex::new(None))
}

/// Queue pythonrs's `sys.argv` for the embedded interpreter. Called from the
/// importer just before it delegates, from OUTSIDE any `with_host` borrow (the
/// bridge cannot re-enter the host), and re-queued on every delegation so a
/// program that rewrote `sys.argv` before importing argparse is honoured.
pub fn queue_argv(argv: Vec<String>) {
    if let Ok(mut q) = pending_argv().lock() {
        *q = Some(argv);
    }
}

/// Copy any queued argv into the embedded `sys.argv`, replacing it wholesale —
/// unlike the search paths, argv is not a set to merge into but the exact list
/// the program was invoked with. A rewrite of `sys.argv` performed AFTER the last
/// bridged import is not mirrored; the queue is refreshed on every import, which
/// is where the modules that read argv come from.
fn apply_pending_argv() {
    let argv = match pending_argv().lock() {
        Ok(mut q) => match q.take() {
            Some(a) => a,
            None => return,
        },
        Err(_) => return,
    };
    Python::attach(|py| {
        let Ok(sys) = py.import("sys") else { return };
        let list = PyList::empty(py);
        for a in &argv {
            let _ = list.append(a.as_str());
        }
        let _ = sys.setattr("argv", list);
    });
}

/// Flush every writable CPython file still open, then the standard streams.
///
/// The embedded interpreter is never `Py_Finalize`d — the process just exits — so
/// nothing runs the teardown that flushes CPython's block-buffered files. A
/// handle the program opened through the bridge (`io.open`, `tempfile`,
/// `gzip`, …) and did not close therefore lost every byte written to it, and the
/// file was left on disk at the length `open` truncated it to. Refcounting does
/// not save the dropped-handle case either: the side-table holds a strong
/// reference to each `Foreign` for the process lifetime, so a file object stays
/// alive long after the program's last name for it is gone.
///
/// `gc.get_objects()` is CPython's own enumeration of live containers, which is
/// how `Py_FinalizeEx` finds these too. Anything whose flush raises (a stream
/// closed underneath, a broken pipe) is skipped: this runs at exit, where a
/// teardown error must not replace the program's own outcome.
pub fn flush_open_files() {
    if !INTERPRETER_STARTED.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    Python::attach(|py| {
        if let (Ok(gc), Ok(io_mod)) = (py.import("gc"), py.import("io")) {
            if let (Ok(objects), Ok(base)) =
                (gc.call_method0("get_objects"), io_mod.getattr("IOBase"))
            {
                if let Ok(objects) = objects.cast_into::<PyList>() {
                    for obj in objects.iter() {
                        let Ok(true) = obj.is_instance(&base) else {
                            continue;
                        };
                        // `closed` is a property on a real stream; a subclass may
                        // raise from it, in which case the object is left alone.
                        if !matches!(
                            obj.getattr("closed").and_then(|c| c.extract::<bool>()),
                            Ok(false)
                        ) {
                            continue;
                        }
                        if !matches!(
                            obj.call_method0("writable")
                                .and_then(|w| w.extract::<bool>()),
                            Ok(true)
                        ) {
                            continue;
                        }
                        let _ = obj.call_method0("flush");
                    }
                }
            }
        }
        // The standard streams last: a file flush above may have written a
        // diagnostic through them.
        if let Ok(sys) = py.import("sys") {
            for stream in ["stdout", "stderr"] {
                if let Ok(s) = sys.getattr(stream) {
                    let _ = s.call_method0("flush");
                }
            }
        }
    });
}

/// Import `name` (possibly dotted, e.g. `os.path`) via CPython's own importer and
/// return a `Foreign` handle to the module object.
pub fn import(name: &str) -> Result<u32, String> {
    if INTERPRETER_STARTED.load(std::sync::atomic::Ordering::Relaxed) {
        apply_pending_argv();
    }
    if let Some(id) = module_handles()
        .lock()
        .ok()
        .and_then(|m| m.get(name).copied())
    {
        return Ok(id);
    }
    if !init() {
        return Err(bridge_unavailable(name));
    }
    apply_pending_search_paths();
    apply_pending_argv();
    Python::attach(|py| match py.import(name) {
        Ok(module) => {
            install_logging_hook(py);
            install_inspect_hook(py);
            let id = store(module.into_any().unbind());
            if let Ok(mut m) = module_handles().lock() {
                m.insert(name.to_string(), id);
            }
            Ok(id)
        }
        Err(e) => Err(e.to_string()),
    })
}

/// The names `from m import *` binds from the CPython module at `id`: its
/// `__all__`, else every name in its namespace without a leading underscore
/// (`import_all_from`).
pub fn star_names(id: u32) -> Result<Vec<String>, String> {
    Python::attach(|py| {
        let module = fetch(py, id)?;
        let (names, listed) = match module.getattr("__all__") {
            Ok(all) => (all, true),
            Err(_) => (
                module.getattr("__dict__").map_err(|e| e.to_string())?,
                false,
            ),
        };
        names
            .try_iter()
            .and_then(|it| {
                it.map(|n| n?.extract::<String>())
                    .filter(|n| listed || !matches!(n, Ok(n) if n.starts_with('_')))
                    .collect()
            })
            .map_err(|e| pyerr_to_error(py, &e))
    })
}

/// Whether two `Foreign` handles point at the *same* CPython object (`is`
/// identity). Enum members and other CPython singletons compare equal under `is`
/// even when fetched into distinct handles.
pub fn same_object(a: u32, b: u32) -> bool {
    Python::attach(|py| match (fetch(py, a), fetch(py, b)) {
        (Ok(x), Ok(y)) => x.is(&y),
        _ => false,
    })
}

/// `PyObject_RichCompareBool(a, b, Py_EQ)` on two `Foreign` handles — CPython's
/// own identity-then-`__eq__`, the exact primitive `in` / `.index` / `.count` /
/// list-`==` use. Borrow-free: it reads only the FFI side-table (never the host),
/// so it is safe to call from `PyHost::equal` while the host is already borrowed
/// (unlike [`binary_op_cb`], which re-borrows the host to marshal a native
/// operand). Enum members — and any two equal CPython objects — compare True.
pub fn foreign_eq(a: u32, b: u32) -> bool {
    Python::attach(|py| match (fetch(py, a), fetch(py, b)) {
        (Ok(x), Ok(y)) => x.eq(&y).unwrap_or(false),
        _ => false,
    })
}

/// A native scalar to compare against a `Foreign` object without a host borrow —
/// the operand of `enum_member in [ints]`, `Decimal in [floats]`, etc.
pub enum Prim<'a> {
    Int(i64),
    Float(f64),
    Str(&'a str),
}

/// `a == b` where `a` is a `Foreign` handle and `b` is a native scalar — CPython's
/// `__eq__` (so `IntEnum.HIGH == 3`, `Decimal('1.5') == 1.5`). Borrow-free: the
/// scalar is built directly, no host marshaling, so it is safe to call from
/// `PyHost::equal` (which holds the host borrow) for `in`/`.index`/`.count`.
pub fn foreign_eq_prim(fid: u32, prim: Prim) -> bool {
    Python::attach(|py| {
        let Ok(x) = fetch(py, fid) else { return false };
        let other: Bound<PyAny> = match prim {
            Prim::Int(n) => match n.into_pyobject(py) {
                Ok(o) => o.into_any(),
                Err(_) => return false,
            },
            Prim::Float(f) => match crate::host::export_float(f).into_pyobject(py) {
                Ok(o) => o.into_any(),
                Err(_) => return false,
            },
            Prim::Str(s) => match s.into_pyobject(py) {
                Ok(o) => o.into_any(),
                Err(_) => return false,
            },
        };
        x.eq(&other).unwrap_or(false)
    })
}

/// The native number a `Foreign` object is EXACTLY equal to, if there is one.
///
/// CPython's numeric tower guarantees that numerically equal values hash
/// equally and therefore share one dict slot: `{1, Decimal(1)}` is a
/// one-element set. pythonrs keys a dict by a structural `PKey`, so a
/// `PKey::Foreign` and a `PKey::Int` can never be the same slot no matter how
/// their hashes compare — the equal pair stayed split. Reporting the native
/// equivalent lets the caller key such an object as that native number, which
/// puts both in one slot the way CPython's hash table does.
///
/// The equality is tested, not assumed, and that is the whole subtlety:
/// `int(Decimal('1.5'))` is `1` but `Decimal('1.5') != 1`, and
/// `float(Decimal('0.1'))` is `0.1` but `Decimal('0.1') != 0.1` (the decimal is
/// exactly one tenth, the float is not) — CPython keeps those as two distinct
/// keys, and so must this. `int` is tried before `float` so a large exact
/// integer is not forced through a lossy float.
///
/// A `str`, `bytes` or `tuple` subclass (a `StrEnum` member, a
/// `typing.NamedTuple`) keys as its plain value on the same terms: it must still
/// compare and hash as one.
///
/// Returns `None` for anything with no exact native equivalent — a `datetime`,
/// a plain `Enum` member (which compares equal to nothing), `Fraction(1, 3)`.
#[cfg(feature = "stdlib-ffi")]
pub fn foreign_native_key(fid: u32) -> Option<Value> {
    Python::attach(|py| {
        let obj = fetch(py, fid).ok()?;
        if let Some(plain) = plain_value(&obj) {
            let same = obj.eq(&plain).unwrap_or(false)
                && matches!((obj.hash(), plain.hash()), (Ok(a), Ok(b)) if a == b);
            return same
                .then(|| with_host(|h| py_to_value(h, py, &plain)).ok())
                .flatten();
        }
        let builtins = py.import("builtins").ok()?;
        // `bool`/`int`/`Decimal(1)`/`IntEnum.RED` → the equal integer.
        if let Ok(as_int) = builtins.getattr("int").ok()?.call1((&obj,)) {
            if obj.eq(&as_int).unwrap_or(false) {
                return with_host(|h| py_to_value(h, py, &as_int)).ok();
            }
        }
        // `Decimal('0.5')`/`Fraction(1, 2)`/`Decimal('Infinity')` → the equal float.
        if let Ok(as_float) = builtins.getattr("float").ok()?.call1((&obj,)) {
            if obj.eq(&as_float).unwrap_or(false) {
                return as_float.extract::<f64>().ok().map(Value::Float);
            }
        }
        None
    })
}

/// The exact `str`/`bytes`/`tuple` holding the contents of an instance of a
/// subclass of one, `None` for any other object.
fn plain_value<'py>(obj: &Bound<'py, PyAny>) -> Option<Bound<'py, PyAny>> {
    use pyo3::types::{PyBytes, PyString, PyTuple};
    let py = obj.py();
    if let Ok(s) = obj.cast::<PyString>() {
        // `str.__str__` copies a subclass instance into an exact `str`.
        return py.get_type::<PyString>().call_method1("__str__", (s,)).ok();
    }
    if let Ok(b) = obj.cast::<PyBytes>() {
        return Some(PyBytes::new(py, b.as_bytes()).into_any());
    }
    let t = obj.cast::<PyTuple>().ok()?;
    Some(PyTuple::new(py, t.iter()).ok()?.into_any())
}

/// The plain `tuple` of `Foreign` object `id` when it is one (a
/// `typing.NamedTuple` instance).
pub fn tuple_value(id: u32) -> Option<Value> {
    Python::attach(|py| {
        let o = fetch(py, id).ok()?;
        o.cast::<pyo3::types::PyTuple>().ok()?;
        let plain = plain_value(&o)?;
        with_host(|h| py_to_value(h, py, &plain)).ok()
    })
}

/// `PyMapping_Check` of `Foreign` object `id`, less `str` and `tuple`: what `%`
/// formatting takes as its mapping.
pub fn is_format_mapping(id: u32) -> bool {
    Python::attach(|py| {
        fetch(py, id).is_ok_and(|o| {
            // SAFETY: a live object, with the GIL held.
            let mapping = unsafe { pyo3::ffi::PyMapping_Check(o.as_ptr()) } != 0;
            mapping
                && !o.is_instance_of::<pyo3::types::PyString>()
                && !o.is_instance_of::<pyo3::types::PyTuple>()
        })
    })
}

/// CPython's `%T` for the type of `Foreign` object `id`: `decimal.Decimal`.
pub fn fq_type_name(id: u32) -> String {
    Python::attach(|py| {
        fetch(py, id)
            .and_then(|o| {
                o.get_type()
                    .fully_qualified_name()
                    .map(|n| n.to_string())
                    .map_err(|e| e.to_string())
            })
            .unwrap_or_else(|_| "object".into())
    })
}

/// The text of `Foreign` object `id` when it is a `str` (a `StrEnum` member).
pub fn str_value(id: u32) -> Option<String> {
    Python::attach(|py| {
        let o = fetch(py, id).ok()?;
        o.cast::<pyo3::types::PyString>()
            .ok()?
            .to_cow()
            .ok()
            .map(|s| s.into_owned())
    })
}

/// Rich-compare two `Foreign` handles for ordering (`<`), so foreign elements
/// order correctly inside a pythonrs list/tuple sort or comparison
/// (`sorted([(IntEnum, …)])`, `[date] < [date]`). Borrow-free. An error (two
/// unorderable foreign types) surfaces CPython's `TypeError`.
pub fn foreign_cmp(a: u32, b: u32) -> Result<std::cmp::Ordering, String> {
    Python::attach(|py| match (fetch(py, a), fetch(py, b)) {
        (Ok(x), Ok(y)) => x.compare(&y).map_err(|e| e.to_string()),
        _ => Err("ffi: invalid foreign handle".into()),
    })
}

/// `hash(obj)` for a `Foreign` handle — CPython's own `__hash__`, so equal
/// objects hash equal (`hash(Decimal('1.5')) == hash(Decimal('1.50'))`) and enum
/// members / dates / fractions can key a pythonrs set or dict. Borrow-free (reads
/// only the FFI table). An unhashable CPython object (a marshaled `list`/`dict`
/// never reaches here) surfaces its `TypeError`.
pub fn foreign_hash(id: u32) -> Result<i64, String> {
    Python::attach(|py| match fetch(py, id) {
        Ok(x) => x.hash().map(|h| h as i64).map_err(|e| e.to_string()),
        Err(e) => Err(e),
    })
}

/// What `types.prepare_class` settled for a class with foreign (CPython) bases,
/// before its body runs.
pub struct PreparedClass {
    /// `(resolved bases, bases, metaclass, namespace, keywords)`.
    parts: Py<PyAny>,
    /// The mirrors among its bases that stand for classes with no metaclass.
    mirrors: Vec<Py<PyAny>>,
    /// The namespace, when the metaclass prepared one of its own (Enum's
    /// `_EnumDict`), which the body then stores through name by name. `None` for
    /// a plain `dict`, filled when the body is done.
    pub namespace: Option<Value>,
}

/// The first half of creating a class with foreign bases: resolve the bases,
/// compute the metaclass and call its `__prepare__`.
pub fn prepare_foreign_class(
    name: &str,
    bases: &[Value],
    kwds: &[(String, Value)],
) -> Result<PreparedClass, String> {
    if !init() {
        return Err(bridge_unavailable(name));
    }
    Python::attach(|py| {
        let kwds_dict = PyDict::new(py);
        with_host(|h| -> Result<(), String> {
            for (k, v) in kwds {
                let pv = value_to_py(h, py, v)?;
                kwds_dict
                    .set_item(k.as_str(), pv)
                    .map_err(|e| e.to_string())?;
            }
            Ok(())
        })?;
        let (bases_tuple, mirrors) = with_host(|h| -> Result<_, String> {
            let base_objs: Vec<Bound<PyAny>> = bases
                .iter()
                .map(|b| value_to_py(h, py, b))
                .collect::<Result<_, _>>()?;
            let plain = |b: &Value| match h.get(b) {
                Some(PyObj::Class(c)) => h.classes.get(c).is_some_and(|d| d.metaclass == "type"),
                _ => false,
            };
            let mirrors: Vec<Bound<PyAny>> = bases
                .iter()
                .zip(&base_objs)
                .filter(|(b, _)| plain(b))
                .map(|(_, o)| o.clone())
                .collect();
            let tuple = PyTuple::new(py, &base_objs).map_err(|e| e.to_string())?;
            Ok((tuple, mirrors))
        })?;
        let parts = {
            let _plain = PlainMetaclass::new(&mirrors);
            class_helper(py, "prepare")?
                .call1((name, bases_tuple, kwds_dict))
                .map_err(|e| pyerr_to_error(py, &e))?
        };
        let ns = parts.get_item(3).map_err(|e| e.to_string())?;
        let namespace = (!ns.is_exact_instance_of::<PyDict>()).then(|| {
            let id = store(ns.unbind());
            with_host(|h| h.alloc(PyObj::Foreign(id)))
        });
        Ok(PreparedClass {
            parts: parts.unbind(),
            mirrors: mirrors.into_iter().map(Bound::unbind).collect(),
            namespace,
        })
    })
}

/// Shows CPython the mirrors of plain native classes as plain classes for as
/// long as it lives. A mirror's metaclass is this bridge's own, which the
/// program never wrote: `class C(Mixin, SomeABC)` would meet a metaclass
/// conflict over it, and a class derived from the mirror would inherit it.
struct PlainMetaclass<'a, 'py> {
    /// Each mirror this guard changed, with its metaclass. One another thread's
    /// guard already shows as plain is that guard's to restore.
    changed: Vec<(&'a Bound<'py, PyAny>, *mut pyo3::ffi::PyTypeObject)>,
}

impl<'a, 'py> PlainMetaclass<'a, 'py> {
    fn new(mirrors: &'a [Bound<'py, PyAny>]) -> Self {
        let plain = &raw mut pyo3::ffi::PyType_Type;
        let changed = mirrors
            .iter()
            // SAFETY: the GIL is held and each mirror is alive. `type` has the
            // layout of the heap metaclass it stands in for, which the saved
            // pointer and the mirrors' own references keep alive.
            .map(|m| unsafe { (m, std::mem::replace(&mut (*m.as_ptr()).ob_type, plain)) })
            .filter(|(_, meta)| *meta != plain)
            .collect();
        PlainMetaclass { changed }
    }
}

impl Drop for PlainMetaclass<'_, '_> {
    fn drop(&mut self) {
        for (m, meta) in &self.changed {
            // SAFETY: as above; the pointer is the one this guard replaced.
            unsafe { (*m.as_ptr()).ob_type = *meta };
        }
    }
}

/// Create the class `prepared` for from its body's `members`, through its
/// metaclass (`class C(enum.Enum): A = 1` → `EnumType`), as `types.new_class`
/// does. Returns a `Foreign` handle to the class.
pub fn build_foreign_class(
    name: &str,
    prepared: PreparedClass,
    members: &[(String, Value)],
) -> Result<Value, String> {
    Python::attach(|py| {
        // Marshal the members under a short host borrow; the metaclass call
        // runs with none held (a method body may re-enter fusevm).
        let members_dict = PyDict::new(py);
        with_host(|h| -> Result<(), String> {
            for (k, v) in members {
                let pv = value_to_py(h, py, v)?;
                members_dict
                    .set_item(k.as_str(), pv)
                    .map_err(|e| e.to_string())?;
            }
            Ok(())
        })?;
        let mirrors: Vec<Bound<PyAny>> = prepared
            .mirrors
            .iter()
            .map(|m| m.bind(py).clone())
            .collect();
        let cls = {
            let _plain = PlainMetaclass::new(&mirrors);
            class_helper(py, "create")?
                .call1((name, prepared.parts, members_dict))
                .map_err(|e| pyerr_to_error(py, &e))?
        };
        let id = store(cls.unbind());
        Ok(with_host(|h| h.alloc(PyObj::Foreign(id))))
    })
}

/// Store `val` under `name` in the metaclass namespace at ffi handle `id`, and
/// return the value the namespace holds for it afterwards.
pub fn store_in_namespace(id: u32, name: &str, val: &Value) -> Result<Value, String> {
    Python::attach(|py| {
        let ns = fetch(py, id)?;
        let pval = with_host(|h| value_to_py(h, py, val))?;
        ns.set_item(name, &pval)
            .map_err(|e| pyerr_to_error(py, &e))?;
        match ns.get_item(name) {
            Ok(held) if !held.is(&pval) => with_host(|h| py_to_value(h, py, &held)),
            // Kept as it was, or kept by the namespace to itself.
            _ => Ok(val.clone()),
        }
    })
}

/// The class creation helper `name`: `types.new_class` in two halves, so that
/// the body runs between them. `create` adds what the body did not store through
/// a prepared namespace itself, and refreshes the containers it went on to fill
/// after storing them, which crossed as copies.
fn class_helper<'py>(py: Python<'py>, name: &str) -> Result<Bound<'py, PyAny>, String> {
    static MODULE: OnceLock<Py<PyModule>> = OnceLock::new();
    let module = match MODULE.get() {
        Some(m) => m.bind(py).clone(),
        None => {
            let code = cr#"
import types

def prepare(name, bases, kwds):
    resolved = types.resolve_bases(bases)
    meta, ns, kwds = types.prepare_class(name, resolved, kwds)
    return resolved, bases, meta, ns, kwds

def create(name, prepared, members):
    resolved, bases, meta, ns, kwds = prepared
    for k, v in members.items():
        if k not in ns:
            ns[k] = v
        elif type(v) in (list, dict, set, bytearray) and isinstance(ns, dict):
            dict.__setitem__(ns, k, v)
    if resolved is not bases:
        ns['__orig_bases__'] = bases
    return meta(name, resolved, ns, **kwds)
"#;
            let m = PyModule::from_code(py, code, c"_pyrs_class.py", c"_pyrs_class")
                .map_err(|e| e.to_string())?;
            let _ = MODULE.set(m.clone().unbind());
            m
        }
    };
    module.getattr(name).map_err(|e| e.to_string())
}

/// The PEP 695 parameter list `specs` describes, as source, with each bound and
/// default a call of a helper in `scope`. The source is compiled by CPython, so
/// its parameters are its own objects and evaluate lazily.
fn type_param_source(
    py: Python,
    specs: &[crate::typeparams::TypeParamSpec],
    scope: &Bound<PyDict>,
) -> Result<String, String> {
    use crate::host::TypeVarKind;
    let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
    let all = names.join(", ");
    let bind = |helper: &str, f: &Value| -> Result<String, String> {
        let f = with_host(|h| value_to_py(h, py, f))?;
        scope.set_item(helper, f).map_err(|e| e.to_string())?;
        Ok(format!("{helper}({all})"))
    };
    let mut items = Vec::with_capacity(specs.len());
    for (i, s) in specs.iter().enumerate() {
        let stars = match s.kind {
            TypeVarKind::TypeVar => "",
            TypeVarKind::TypeVarTuple => "*",
            TypeVarKind::ParamSpec => "**",
        };
        let mut item = format!("{stars}{}", s.name);
        if !matches!(s.bound, Value::Undef) {
            let call = bind(&format!("_pyrs_bound{i}"), &s.bound)?;
            item += &if s.constrained {
                // A tuple display is what makes it a constraint list.
                format!(": (*{call},)")
            } else {
                format!(": {call}")
            };
        }
        if !matches!(s.default, Value::Undef) {
            item += &format!(" = {}", bind(&format!("_pyrs_default{i}"), &s.default)?);
        }
        items.push(item);
    }
    Ok(match items.is_empty() {
        true => String::new(),
        false => format!("[{}]", items.join(", ")),
    })
}

/// Run `source` in `scope` and read back the name `_pyrs_r`. `None` when the
/// linked CPython predates the syntax.
fn run_type_source(
    py: Python,
    source: &str,
    scope: &Bound<PyDict>,
) -> Result<Option<Value>, String> {
    let exec = py
        .import("builtins")
        .and_then(|m| m.getattr("exec"))
        .map_err(|e| e.to_string())?;
    match exec.call1((source, scope)) {
        Err(e) if e.is_instance_of::<pyo3::exceptions::PySyntaxError>(py) => return Ok(None),
        Err(e) => return Err(pyerr_to_error(py, &e)),
        Ok(_) => {}
    }
    let value = scope
        .get_item("_pyrs_r")
        .map_err(|e| e.to_string())?
        .ok_or("ffi: no type object")?;
    with_host(|h| py_to_value(h, py, &value)).map(Some)
}

/// A namespace whose `__name__` is `module`, which the objects made in it record.
fn type_scope<'py>(py: Python<'py>, module: &Value) -> Result<Bound<'py, PyDict>, String> {
    let scope = PyDict::new(py);
    let module = with_host(|h| value_to_py(h, py, module))?;
    scope
        .set_item("__name__", module)
        .map_err(|e| e.to_string())?;
    Ok(scope)
}

/// CPython's `TypeVar`/`TypeVarTuple`/`ParamSpec` objects for `specs`, as a
/// tuple. `None` when this CPython cannot make them.
pub fn type_params(
    module: &Value,
    specs: &[crate::typeparams::TypeParamSpec],
) -> Result<Option<Value>, String> {
    if !init() {
        return Ok(None);
    }
    Python::attach(|py| {
        let scope = type_scope(py, module)?;
        let params = type_param_source(py, specs, &scope)?;
        let source = format!("def _pyrs_f{params}(): pass\n_pyrs_r = _pyrs_f.__type_params__\n");
        run_type_source(py, &source, &scope)
    })
}

/// `statement`, which binds `name`, inside the classes and functions the
/// dotted `prefix` of a qualified name lists (`C.f.<locals>`), so that CPython
/// qualifies what it makes the same way. Binds `_pyrs_r` to it.
fn nest_source(prefix: &[&str], statement: &str, name: &str, indent: usize) -> String {
    let pad = " ".repeat(indent);
    match prefix {
        [] => format!("{pad}{statement}\n{pad}_pyrs_r = {name}\n"),
        [function, "<locals>", rest @ ..] => {
            let body = nest_source(rest, statement, name, indent + 1);
            format!(
                "{pad}def {function}():\n{body}{pad} return _pyrs_r\n{pad}_pyrs_r = {function}()\n"
            )
        }
        [class, rest @ ..] => {
            let body = nest_source(rest, statement, name, indent + 1);
            format!("{pad}class {class}:\n{body}{pad}_pyrs_r = {class}._pyrs_r\n")
        }
    }
}

/// CPython's `TypeAliasType` for `type name[specs] = evaluate(params)`, `name`
/// being the last part of `qualname`. `None` when this CPython cannot make one.
pub fn type_alias(
    module: &Value,
    qualname: &str,
    evaluate: &Value,
    specs: &[crate::typeparams::TypeParamSpec],
) -> Result<Option<Value>, String> {
    if !init() {
        return Ok(None);
    }
    Python::attach(|py| {
        let scope = type_scope(py, module)?;
        let params = type_param_source(py, specs, &scope)?;
        let evaluate = with_host(|h| value_to_py(h, py, evaluate))?;
        scope
            .set_item("_pyrs_value", evaluate)
            .map_err(|e| e.to_string())?;
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_str()).collect();
        let mut prefix: Vec<&str> = qualname.split('.').collect();
        let name = prefix.pop().unwrap_or(qualname);
        let statement = format!("type {name}{params} = _pyrs_value({})", names.join(", "));
        let source = nest_source(&prefix, &statement, name, 0);
        run_type_source(py, &source, &scope)
    })
}

// ── exceptions across the bridge ─────────────────────────────────────────────

/// [`crate::host::ExcBridge::pair`] for CPython object `obj`.
fn pair_exception(
    host: &PyHost,
    v: &Value,
    obj: &Bound<PyAny>,
    handle: u32,
    raised_by_cpython: bool,
) {
    host.exc_bridge
        .borrow_mut()
        .pair(v, handle, obj.as_ptr() as usize, raised_by_cpython);
}

/// The pythonrs exception CPython object `obj` stands for, if it has crossed
/// before (in either direction).
fn paired_exception(host: &PyHost, obj: &Bound<PyAny>) -> Option<Value> {
    host.exc_bridge
        .borrow()
        .from_py
        .get(&(obj.as_ptr() as usize))
        .cloned()
}

/// The CPython object for pythonrs exception `v`, or `None` when `v` is not an
/// exception. An exception that has crossed before is the object it crossed
/// as. Otherwise one is built and paired with it: a builtin class constructs
/// its CPython builtin from `args` (a parser `SyntaxError` also carrying its
/// `_metadata`), and any other class — a user exception, a native module's
/// (`struct.error`) — becomes an instance of its mirror class (see
/// [`exception_mirror`]).
fn exc_to_py<'py>(
    host: &PyHost,
    py: Python<'py>,
    v: &Value,
) -> Result<Option<Bound<'py, PyAny>>, String> {
    let Value::Obj(id) = v else {
        return Ok(None);
    };
    if let Some(&handle) = host.exc_bridge.borrow().to_py.get(id) {
        let exc = fetch(py, handle)?;
        // An exception CPython raised, coming back out of the pythonrs frames
        // that were running underneath it: those frames go IN FRONT of the
        // ones CPython recorded, so the traceback reads outermost-first.
        if host.exc_propagating_frames(v) {
            let spec = host.exc_traceback_frames(v);
            let tail = own_traceback(&exc).map_err(|e| e.to_string())?;
            set_traceback(py, &exc, spec, Some(tail));
        } else if !host.exc_bridge.borrow().foreign.contains(id) {
            sync_notes(host, py, v, &exc)?;
            // A pythonrs exception that was caught and is going out again
            // (`traceback.TracebackException.from_exception(e)`): its CPython
            // traceback is rebuilt from the frames it was caught through, which
            // include the catching frame.
            if let Some(spec) = host.exc_caught_frames(v) {
                set_traceback(py, &exc, spec, None);
            }
            sync_links(host, py, v, &exc)?;
        }
        return Ok(Some(exc));
    }
    let (class, args, builtin) = match host.get(v) {
        Some(PyObj::Exception { class, args }) => (class.clone(), args.clone(), true),
        Some(PyObj::Instance(i)) if host.class_is_exception(&i.class) => {
            let args = host.exc_instance_args(v);
            (i.class.clone(), args, false)
        }
        _ => return Ok(None),
    };
    let pargs = marshal_seq(host, py, &args)?;
    let tup = PyTuple::new(py, pargs).map_err(|e| e.to_string())?;
    let builtin_type = builtin
        .then(|| {
            py.import("builtins")
                .and_then(|m| m.getattr(class.as_str()))
                .ok()
        })
        .flatten()
        .filter(|t| is_exception_type(py, t));
    let exc = match builtin_type {
        Some(ty) => ty.call1(tup).map_err(|e| e.to_string())?,
        None => {
            let mirror = exception_mirror(host, py, &class)?;
            exception_helpers(py)?
                .getattr("new")
                .and_then(|new| new.call1((mirror, tup)))
                .map_err(|e| e.to_string())?
        }
    };
    // A parser-raised `SyntaxError`'s `_metadata` is set beside its `args`,
    // not from them; `traceback`'s keyword-typo hint reads it.
    let meta = host
        .func_attrs
        .get(id)
        .filter(|_| crate::host::is_syntax_error_class(&class))
        .and_then(|attrs| attrs.get("_metadata"))
        .filter(|m| !matches!(m, Value::Undef));
    if let Some(meta) = meta {
        let pmeta = value_to_py(host, py, meta)?;
        exc.setattr("_metadata", pmeta).map_err(|e| e.to_string())?;
    }
    // So are an `ImportError`'s `name` / `path` / `name_from` members (the
    // ones that were set): `pickle` and `traceback` read them.
    if builtin && crate::builtins::is_import_error_class(host, &class) {
        for member in ["name", "path", "name_from"] {
            if let Some(val) = host.func_attrs.get(id).and_then(|attrs| attrs.get(member)) {
                let pval = value_to_py(host, py, val)?;
                exc.setattr(member, pval).map_err(|e| e.to_string())?;
            }
        }
    }
    sync_notes(host, py, v, &exc)?;
    let handle = store(exc.clone().unbind());
    pair_exception(host, v, &exc, handle, false);
    // The frames it was caught through become a real CPython traceback, so
    // `traceback.TracebackException`, `logging.exception` and `unittest`'s
    // failure report see where it was raised.
    set_traceback(py, &exc, host.exc_traceback_frames(v), None);
    sync_links(host, py, v, &exc)?;
    Ok(Some(exc))
}

/// Give the CPython side of pythonrs exception `v` its `__cause__`,
/// `__context__` and `__suppress_context__`. A linked exception already set is
/// left alone, which also ends the walk of a chain that crossed before.
fn sync_links(host: &PyHost, py: Python, v: &Value, exc: &Bound<PyAny>) -> Result<(), String> {
    let (cause, context) = host.exc_link(v);
    for (name, link) in [("__context__", context), ("__cause__", cause)] {
        if matches!(link, Value::Undef) {
            continue;
        }
        if !exc.getattr(name).is_ok_and(|held| held.is_none()) {
            continue;
        }
        let paired = match &link {
            Value::Obj(id) => host.exc_bridge.borrow().to_py.get(id).copied(),
            _ => None,
        };
        let link = match paired {
            Some(handle) => Some(fetch(py, handle)?),
            None => exc_to_py(host, py, &link)?,
        };
        if let Some(link) = link {
            exc.setattr(name, link).map_err(|e| e.to_string())?;
        }
    }
    if matches!(v, Value::Obj(id) if host.suppress_context.contains(id)) {
        exc.setattr("__suppress_context__", true)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Hand the notes `add_note` put on pythonrs exception `v` to its CPython side.
fn sync_notes(host: &PyHost, py: Python, v: &Value, exc: &Bound<PyAny>) -> Result<(), String> {
    match host.exc_notes(v) {
        Some(notes) => exc
            .setattr("__notes__", value_to_py(host, py, &notes)?)
            .map_err(|e| e.to_string()),
        None => Ok(()),
    }
}

/// Give `exc` a genuine CPython traceback through `spec`'s frames, leading into
/// its own CPython tail or, without one, `tail`. Best effort: an exception
/// without its traceback is still the right exception.
fn set_traceback(
    py: Python,
    exc: &Bound<PyAny>,
    spec: crate::host::TbSpec,
    tail: Option<Bound<PyAny>>,
) {
    let tail = match spec.tail {
        Some(handle) => fetch(py, handle).ok(),
        None => tail,
    };
    if spec.frames.is_empty() {
        if let Some(tb) = tail {
            let _ = exc.setattr("__traceback__", tb);
        }
        return;
    }
    let _ = exception_helpers(py)
        .and_then(|m| m.getattr("with_tb").map_err(|e| e.to_string()))
        .and_then(|f| {
            f.call1((exc.clone(), spec.frames, tail))
                .map_err(|e| e.to_string())
        });
}

/// For the duration of a CPython call, gives an exception CPython raised and
/// pythonrs code caught its whole traceback: the pythonrs frames it unwound
/// through, then CPython's own (`__exit__(type, value, tb)` throwing `value`
/// into a generator, `logging.exception`). Between calls the CPython object
/// keeps only its own part, which pythonrs reads as such.
struct WholeTraces<'py>(Vec<WholeTrace<'py>>);

struct WholeTrace<'py> {
    exc: Bound<'py, PyAny>,
    own: Bound<'py, PyAny>,
    whole: Bound<'py, PyAny>,
}

thread_local! {
    /// `(exception address, its own traceback)` for each [`WholeTrace`] given
    /// out on this thread, for pythonrs code running underneath the call.
    static OWN_TRACES: std::cell::RefCell<Vec<(usize, Py<PyAny>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The CPython part of the traceback of `exc`, an exception CPython raised.
fn own_traceback<'py>(exc: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let addr = exc.as_ptr() as usize;
    let given = OWN_TRACES.with(|t| {
        let t = t.borrow();
        t.iter()
            .rfind(|(a, _)| *a == addr)
            .map(|(_, own)| own.clone_ref(exc.py()))
    });
    match given {
        Some(own) => Ok(own.into_bound(exc.py())),
        None => exc.getattr("__traceback__"),
    }
}

impl<'py> WholeTraces<'py> {
    fn enter<'v>(
        py: Python<'py>,
        host: &PyHost,
        excs: impl Iterator<Item = &'v Value>,
    ) -> WholeTraces<'py> {
        let mut given: Vec<WholeTrace> = Vec::new();
        for v in excs.flat_map(|v| host.exc_chain(v)) {
            let v = &v;
            let Some(exc) = host
                .cpython_raised_handle(v)
                .and_then(|handle| fetch(py, handle).ok())
            else {
                continue;
            };
            let spec = host.exc_caught_frames(v).filter(|s| s.tail.is_none());
            let (Some(spec), Ok(own)) = (spec, own_traceback(&exc)) else {
                continue;
            };
            if given.iter().any(|t| t.exc.is(&exc)) {
                continue;
            }
            set_traceback(py, &exc, spec, Some(own.clone()));
            if let Ok(whole) = exc.getattr("__traceback__") {
                let addr = exc.as_ptr() as usize;
                OWN_TRACES.with(|t| t.borrow_mut().push((addr, own.clone().unbind())));
                given.push(WholeTrace { exc, own, whole });
            }
        }
        WholeTraces(given)
    }

    /// The call is over. An exception it raised again keeps the trace it has
    /// gathered on its way out.
    fn leave(self, raised: bool) {
        for t in self.0 {
            OWN_TRACES.with(|own| own.borrow_mut().pop());
            let now = t.exc.getattr("__traceback__");
            if !raised || now.is_ok_and(|now| now.is(&t.whole)) {
                let _ = t.exc.setattr("__traceback__", t.own);
            }
        }
    }
}

fn is_exception_type(py: Python, t: &Bound<PyAny>) -> bool {
    t.cast::<pyo3::types::PyType>()
        .ok()
        .and_then(|t| {
            t.is_subclass(&py.get_type::<pyo3::exceptions::PyBaseException>())
                .ok()
        })
        .unwrap_or(false)
}

/// The CPython class standing for pythonrs exception class `class`, built once:
/// a subclass of its nearest builtin exception ancestor under the class's own
/// name, qualified name and module, whose `str`, `repr` and missing attributes
/// are answered by the pythonrs exception it mirrors — so a user exception
/// (`class MyErr(ValueError)`) is caught by a CPython `except ValueError`, and
/// prints and reads (`e.code`) as itself.
fn exception_mirror<'py>(
    host: &PyHost,
    py: Python<'py>,
    class: &str,
) -> Result<Bound<'py, PyAny>, String> {
    if let Some(&handle) = host.exc_bridge.borrow().mirrors.get(class) {
        return fetch(py, handle);
    }
    let builtins = py.import("builtins").map_err(|e| e.to_string())?;
    let (name, qualname, module, ancestors) = match host.classes.get(class) {
        Some(c) => (
            c.name.clone(),
            c.qualname.clone(),
            c.module.clone(),
            host.mro_of(class),
        ),
        None => {
            let (module, name) = class.rsplit_once('.').unwrap_or(("builtins", class));
            (
                name.to_string(),
                name.to_string(),
                module.to_string(),
                crate::builtins::builtin_mro(class),
            )
        }
    };
    let base = ancestors
        .iter()
        .filter(|a| !host.classes.contains_key(*a))
        .filter_map(|a| builtins.getattr(a.as_str()).ok())
        .find(|t| is_exception_type(py, t))
        .map_or_else(|| builtins.getattr("Exception"), Ok)
        .map_err(|e| e.to_string())?;
    let module = if module.is_empty() {
        "__main__".to_string()
    } else {
        module
    };
    let delegate = wrap_pyfunction!(exception_mirror_delegate, py).map_err(|e| e.to_string())?;
    let mirror = exception_helpers(py)?
        .getattr("mirror")
        .and_then(|f| f.call1((name, qualname, module, base, delegate)))
        .map_err(|e| e.to_string())?;
    let handle = store(mirror.clone().unbind());
    host.exc_bridge
        .borrow_mut()
        .mirrors
        .insert(class.to_string(), handle);
    Ok(mirror)
}

/// What a mirror class asks of the pythonrs exception behind `exc`: its
/// `str()` (`what == "__str__"`), its `repr()`, or attribute `what`.
#[pyfunction]
fn exception_mirror_delegate(py: Python, exc: Bound<PyAny>, what: String) -> PyResult<Py<PyAny>> {
    let missing = || pyo3::exceptions::PyAttributeError::new_err(what.clone());
    let v = with_host(|h| paired_exception(h, &exc)).ok_or_else(missing)?;
    match what.as_str() {
        "__str__" => {
            let s = crate::builtins::py_str(&v).map_err(rs_err)?;
            Ok(s.into_pyobject(py)?.into_any().unbind())
        }
        "__repr__" => {
            let s = crate::builtins::py_repr(&v).map_err(rs_err)?;
            Ok(s.into_pyobject(py)?.into_any().unbind())
        }
        _ => {
            let attr = with_host(|h| h.get_attr(&v, &what)).map_err(|_| missing())?;
            with_host(|h| value_to_py(h, py, &attr))
                .map(|b| b.unbind())
                .map_err(rs_err)
        }
    }
}

/// The pythonrs exception class whose mirror is CPython class `obj`, if any.
fn exception_mirror_class(host: &PyHost, py: Python, obj: &Bound<PyAny>) -> Option<String> {
    if !obj.is_instance_of::<pyo3::types::PyType>() {
        return None;
    }
    let bridge = host.exc_bridge.borrow();
    bridge.mirrors.iter().find_map(|(class, &handle)| {
        let mirror = fetch(py, handle).ok()?;
        (mirror.is(obj) && host.classes.contains_key(class)).then(|| class.clone())
    })
}

/// The native class a pythonrs exception mirror stands for, as a callable that
/// constructs it; `None` for any other class (a CPython subclass of a mirror).
#[pyfunction]
fn _native_exc(py: Python, cls: &Bound<PyAny>) -> PyResult<Option<Py<PyAny>>> {
    let Some(class) = crate::host::try_with_host(|h| exception_mirror_class(h, py, cls)).flatten()
    else {
        return Ok(None);
    };
    let target = with_host(|h| h.alloc(PyObj::Class(class)));
    let proxy = PyrsCallable {
        target,
        doc: None,
        module: None,
    };
    Ok(Some(Py::new(py, proxy)?.into_any()))
}

/// `__reduce_ex__(protocol)` of the pythonrs exception CPython object `exc`
/// is paired with — its recipe carries the native `__dict__`, which the CPython
/// copy does not hold. `None` when `exc` is no such object.
#[pyfunction]
fn _exc_reduce(py: Python, exc: &Bound<PyAny>, protocol: i64) -> PyResult<Option<Py<PyAny>>> {
    let Some(native) = crate::host::try_with_host(|h| paired_exception(h, exc)).flatten() else {
        return Ok(None);
    };
    let recipe =
        crate::host::call_method(&native, "__reduce_ex__", vec![Value::Int(protocol)], vec![])
            .map_err(rs_err)?;
    with_host(|h| value_to_py(h, py, &recipe))
        .map(|b| Some(b.unbind()))
        .map_err(rs_err)
}

/// An attribute CPython sets on the mirror instance of a pythonrs exception
/// (`BaseException.__setstate__` restoring a pickled `__dict__`) is set on the
/// pythonrs exception too: the two are one object.
#[pyfunction]
fn _exc_setattr(
    py: Python,
    exc: &Bound<PyAny>,
    attr: String,
    value: &Bound<PyAny>,
) -> PyResult<()> {
    let Some(native) = crate::host::try_with_host(|h| paired_exception(h, exc)).flatten() else {
        return Ok(());
    };
    let value = with_host(|h| py_to_value(h, py, value)).map_err(rs_err)?;
    let name = with_host(|h| h.new_str(attr));
    crate::builtins::call_builtin_function("setattr", vec![native, name, value], vec![])
        .map(|_| ())
        .map_err(rs_err)
}

/// The two Python-level helpers the mirrors need: `mirror(...)` builds a mirror
/// class, `new(cls, args)` an instance of one without running an `__init__`
/// (the pythonrs exception already ran its own).
fn exception_helpers(py: Python) -> Result<Bound<PyModule>, String> {
    static HELPERS: OnceLock<Py<PyModule>> = OnceLock::new();
    if let Some(m) = HELPERS.get() {
        return Ok(m.bind(py).clone());
    }
    let code = cr#"
class _NativeExcMeta(type):
    # Calling the mirror of a pythonrs exception class constructs the NATIVE
    # exception (`pickle` rebuilding `E(*args)` from `BaseException.__reduce__`),
    # which crosses back as an instance of this same mirror.
    def __call__(cls, /, *args, **kwargs):
        native = _native_exc(cls)
        if native is None:
            return super().__call__(*args, **kwargs)
        return native(*args, **kwargs)

def mirror(name, qualname, module, base, delegate):
    def __setattr__(self, attr, value):
        base.__setattr__(self, attr, value)
        if not attr.startswith("__"):
            _exc_setattr(self, attr, value)
    def __reduce_ex__(self, protocol):
        # The pythonrs exception's own recipe: its `__dict__` lives there.
        recipe = _exc_reduce(self, protocol)
        if recipe is None:
            return base.__reduce_ex__(self, protocol)
        return recipe
    def __str__(self):
        return delegate(self, '__str__')
    def __repr__(self):
        return delegate(self, '__repr__')
    def __getattr__(self, attr):
        return delegate(self, attr)
    namespace = {
        '__qualname__': qualname,
        '__module__': module,
        '__str__': __str__,
        '__repr__': __repr__,
        '__getattr__': __getattr__,
        '__setattr__': __setattr__,
        '__reduce_ex__': __reduce_ex__,
    }
    meta = _NativeExcMeta if type(base) is type else type(base)
    return meta(name, (base,), namespace)

def new(cls, args):
    return cls.__new__(cls, *args)

import ast
import functools

def _frame_function(filename, name, line, col, end_line, end_col):
    # A function whose single statement is `return _n()` placed at exactly
    # (line, col)..(end_line, end_col) of `filename`, so a traceback through it names that
    # file, line and caret span — all `traceback.py` reads off a frame.
    def at(node, a=0, b=1):
        node.lineno = node.end_lineno = line
        node.col_offset, node.end_col_offset = a, b
        return node
    def extent(node):
        at(node, col, end_col).end_lineno = end_line
        return node
    call = extent(ast.Call(func=at(ast.Name(id='_n', ctx=ast.Load())), args=[], keywords=[]))
    ret = extent(ast.Return(value=call))
    arg = at(ast.arg(arg='_n'))
    args = ast.arguments(posonlyargs=[], args=[arg], kwonlyargs=[], kw_defaults=[], defaults=[])
    fn = at(ast.FunctionDef(name='_f', args=args, body=[ret], decorator_list=[]))
    fn.end_lineno, fn.end_col_offset = end_line, end_col
    if hasattr(fn, 'type_params'):
        fn.type_params = []
    mod = ast.Module(body=[fn], type_ignores=[])
    ns = {}
    exec(compile(mod, filename, 'exec'), ns)
    f = ns['_f']
    try:
        f.__code__ = f.__code__.replace(co_name=name, co_qualname=name)
    except TypeError:
        f.__code__ = f.__code__.replace(co_name=name)
    return f

def with_tb(exc, frames, tail=None):
    # Give `exc` a traceback through `frames` (outermost first), as genuine
    # traceback objects: the frames are really run, nested, with the
    # exception raised at the bottom, and the driver's own entries cut off.
    # `tail` is a traceback to continue into (the frames CPython already
    # recorded when it raised the exception).
    keep = (exc.__context__, exc.__cause__, exc.__suppress_context__)
    def raiser():
        raise exc
    call = raiser
    for *where, in reversed(frames):
        call = functools.partial(_frame_function(*where), call)
    try:
        call()
    except BaseException as e:
        tb = e.__traceback__
    exc.__context__, exc.__cause__, exc.__suppress_context__ = keep
    # Drop the driver frame in front and the raiser frame behind.
    tb = tb.tb_next
    last = tb
    for _ in range(len(frames) - 1):
        last = last.tb_next
    last.tb_next = tail
    exc.__traceback__ = tb
"#;
    let module = PyModule::from_code(py, code, c"_pyrs_exceptions.py", c"_pyrs_exceptions")
        .map_err(|e| e.to_string())?;
    for f in [
        wrap_pyfunction!(_native_exc, &module),
        wrap_pyfunction!(_exc_setattr, &module),
        wrap_pyfunction!(_exc_reduce, &module),
    ] {
        module
            .add_function(f.map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    }
    let _ = HELPERS.set(module.clone().unbind());
    Ok(module)
}

// ── native classes and functions as CPython sees them ────────────────────────

/// The CPython objects this thread's native classes and callables cross as.
///
/// A CPython class or function is ONE object: `pickle` stores a class or a
/// function by module path and refuses one whose path leads to a different
/// object (`found is not obj`), and `is` on anything the stdlib hands back
/// relies on the same. So a native class crosses as one cached mirror and a
/// native callable as one cached proxy, per host generation (heap ids are
/// never reused within one).
#[derive(Default)]
struct BridgeIdentity {
    /// (generation, class key) → the class's mirror.
    mirrors: std::collections::HashMap<(u64, String), Py<PyAny>>,
    /// Mirror address → (generation, class key) while the mirror stands for
    /// the native class alone. CPython code that CHANGES a mirror —
    /// `@dataclass` setting `__init__` — makes it a CPython class in its own
    /// right (the decorated class the program continues with), which then
    /// crosses back as a `Foreign` handle rather than as the native class.
    pristine: std::collections::HashMap<usize, (u64, String)>,
    /// (generation, heap id) → the callable's proxy.
    callables: std::collections::HashMap<(u64, u32), Py<PyAny>>,
    /// (generation, heap id) → the instance's proxy.
    instances: std::collections::HashMap<(u64, u32), Py<PyAny>>,
    /// CPython instance of a mirror (by address) → (generation, the instance,
    /// the native instance it became); see [`instance_from_mirror`].
    converted: std::collections::HashMap<usize, (u64, Py<PyAny>, Value)>,
    /// The mutable containers with a copy on both sides.
    shared: shared::SharedTable,
}

thread_local! {
    static IDENTITY: std::cell::RefCell<BridgeIdentity> =
        std::cell::RefCell::new(BridgeIdentity::default());
}

/// This thread's [`IDENTITY`], for [`crate::host::threads`] to share with the
/// program's worker threads.
pub(crate) fn identity_ptr() -> *const () {
    IDENTITY.with(|m| m as *const _ as *const ())
}

/// Run `f` on the identity tables of the host this thread runs code for.
fn with_identity<R>(f: impl FnOnce(&std::cell::RefCell<BridgeIdentity>) -> R) -> R {
    match crate::host::threads::shared_identity() {
        // SAFETY: the pointer came from `identity_ptr` on the program thread,
        // whose tables outlive every worker (see `host::threads`).
        Some(p) => f(unsafe { &*(p as *const std::cell::RefCell<BridgeIdentity>) }),
        None => IDENTITY.with(f),
    }
}

/// The cached `_pyrs_mirror` helper module: the metaclass a mirror is built
/// with, and `make_mirror`. Calling a pristine mirror constructs the NATIVE
/// class (`pickle` rebuilding `P(*args)` from a `__reduce__`), and any change
/// to a mirror detaches it from the native class.
///
/// It is built once, a second thread waiting for the first: building it can hand
/// the GIL over, a second run would rebind the module's `PyrsMirror`, and mirrors
/// made with two such metaclasses cannot derive from each other.
fn mirror_helper(py: Python) -> Result<Bound<PyAny>, String> {
    use pyo3::sync::OnceLockExt;
    static HELPER: OnceLock<Result<Py<PyAny>, String>> = OnceLock::new();
    match HELPER.get_or_init_py_attached(py, || build_mirror_helper(py)) {
        Ok(m) => Ok(m.bind(py).clone()),
        Err(e) => Err(e.clone()),
    }
}

fn build_mirror_helper(py: Python) -> Result<Py<PyAny>, String> {
    let code = cr#"
import types

class ClassSignature:
    # What `inspect.signature` asks a class first. Without it the metaclass's
    # `__call__` would answer for every mirror.
    def __get__(self, cls, meta=None):
        if cls is None:
            return self
        return class_signature(cls)

def class_signature(cls):
    # The class part of `inspect._signature_from_callable`.
    import inspect
    for base in cls.__mro__[:-1]:
        for name in ('__new__', '__init__'):
            method = base.__dict__.get(name)
            if method is None or method is _mirror_new:
                continue
            if isinstance(method, staticmethod):
                method = method.__func__
            if isinstance(base, PyrsMirror) or isinstance(method, types.FunctionType):
                sig = inspect.signature(method)
                params = list(sig.parameters.values())
                if params and params[0].kind is not inspect.Parameter.VAR_POSITIONAL:
                    params = params[1:]
                return sig.replace(parameters=params)
    for base in cls.__mro__[:-1]:
        if not isinstance(base, PyrsMirror):
            return inspect.signature(base)
    return inspect.signature(object)

class PyrsMirror(type):
    __signature__ = ClassSignature()

    def __call__(cls, /, *args, **kwargs):
        native = _native_class(cls)
        if native is None:
            return super().__call__(*args, **kwargs)
        return native(*args, **kwargs)

    def __setattr__(cls, name, value):
        _detach(cls)
        super().__setattr__(name, value)

    def __delattr__(cls, name):
        _detach(cls)
        super().__delattr__(name)

def _mirror_new(cls, /, *args, **kwargs):
    new = _native_new(cls)
    if new is None:
        return object.__new__(cls)
    return new(cls, *args, **kwargs)

_building = False

def subclass_hook(hook):
    # `type.__new__` runs the nearest base's `__init_subclass__` on every class
    # it builds. For a native class the program's hook already ran when the
    # class statement executed, so it must not run again for the class's mirror
    # (on the mirror, with the host borrowed). A class CPython itself builds over
    # the mirror (`class C(B, Generic[T])`) does run it.
    def __init_subclass__(cls, /, **kwargs):
        if not _building:
            return getattr(hook, "__func__", hook)(cls, **kwargs)
    return classmethod(__init_subclass__)

def make_mirror(*args):
    global _building
    outer, _building = _building, True
    try:
        return _make_mirror(*args)
    finally:
        _building = outer

def _make_mirror(name, bases, members, native_new, builtin_base):
    def body(ns):
        for k in members:
            ns[k] = members[k]
        if native_new:
            ns["__new__"] = _mirror_new
    if builtin_base is not None:
        import builtins
        base = getattr(builtins, builtin_base)
        try:
            return types.new_class(name, bases + (base,), {'metaclass': PyrsMirror}, body)
        except TypeError:
            pass
    return types.new_class(name, bases or (object,), {'metaclass': PyrsMirror}, body)

def make_code(name, qualname, filename, firstlineno, argcount, posonly, kwonly,
              flags, varnames):
    # A code object carrying a pythonrs function's `co_*` attributes.
    def stub(): pass
    return stub.__code__.replace(
        co_name=name, co_qualname=qualname, co_filename=filename,
        co_firstlineno=firstlineno, co_argcount=argcount,
        co_posonlyargcount=posonly, co_kwonlyargcount=kwonly, co_flags=flags,
        co_varnames=varnames, co_nlocals=len(varnames))

def base_value(obj, base):
    # The builtin value a mirror instance (a CPython `str`/`list`/... subclass
    # instance `copyreg._reconstructor` built) holds, read through the base
    # type's own slots so no override of the native class runs on it.
    import builtins
    t = getattr(builtins, base)
    if base in ("bytes", "bytearray"):
        return t(memoryview(obj))
    if base == "dict":
        return dict(dict.items(obj))
    if base in ("list", "tuple", "set", "frozenset"):
        return t(t.__iter__(obj))
    return {"str": str.__str__, "int": int.__index__, "float": float.__float__,
            "complex": complex.__complex__}[base](obj)

def make_signature(varnames, argcount, posonly, kwonly, flags, defaults, kwdefaults,
                   annotations, bound):
    # `inspect._signature_from_function` over a pythonrs function's code
    # attributes, then `_signature_bound_method` for a bound method.
    import inspect
    P = inspect.Parameter
    empty = P.empty
    annotations = annotations or {}
    defaults = defaults or ()
    kwdefaults = kwdefaults or {}
    first_default = argcount - len(defaults)
    params = []
    for i, n in enumerate(varnames[:argcount]):
        kind = P.POSITIONAL_ONLY if i < posonly else P.POSITIONAL_OR_KEYWORD
        default = defaults[i - first_default] if i >= first_default else empty
        params.append(P(n, kind, default=default, annotation=annotations.get(n, empty)))
    idx = argcount + kwonly
    if flags & 0x04:
        n = varnames[idx]
        idx += 1
        params.append(P(n, P.VAR_POSITIONAL, annotation=annotations.get(n, empty)))
    for n in varnames[argcount:argcount + kwonly]:
        params.append(P(n, P.KEYWORD_ONLY, default=kwdefaults.get(n, empty),
                        annotation=annotations.get(n, empty)))
    if flags & 0x08:
        n = varnames[idx]
        params.append(P(n, P.VAR_KEYWORD, annotation=annotations.get(n, empty)))
    sig = inspect.Signature(params, return_annotation=annotations.get('return', empty))
    if bound:
        params = tuple(sig.parameters.values())
        if not params or params[0].kind in (P.VAR_KEYWORD, P.KEYWORD_ONLY):
            raise ValueError('invalid method signature')
        if params[0].kind in (P.POSITIONAL_OR_KEYWORD, P.POSITIONAL_ONLY):
            params = params[1:]
        sig = sig.replace(parameters=params)
    return sig
"#;
    let module = PyModule::from_code(py, code, c"_pyrs_mirror.py", c"_pyrs_mirror")
        .map_err(|e| e.to_string())?;
    let install = |f: PyResult<Bound<pyo3::types::PyCFunction>>| -> Result<(), String> {
        module
            .add_function(f.map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())
    };
    install(wrap_pyfunction!(_native_class, &module))?;
    install(wrap_pyfunction!(_native_new, &module))?;
    install(wrap_pyfunction!(_detach, &module))?;
    Ok(module.into_any().unbind())
}

/// The native class a pristine mirror stands for, as a callable that
/// constructs it, or `None` once the mirror has been changed (or belongs to
/// another thread's or an earlier host's heap).
#[pyfunction]
fn _native_class(py: Python, cls: &Bound<PyAny>) -> PyResult<Option<Py<PyAny>>> {
    let Some(generation) = crate::host::try_with_host(|h| h.generation) else {
        return Ok(None);
    };
    let Some(cname) = pristine_class(cls, generation) else {
        return Ok(None);
    };
    let class = with_host(|h| h.alloc(PyObj::Class(cname)));
    let proxy = PyrsCallable {
        target: class,
        doc: None,
        module: None,
    };
    Ok(Some(Py::new(py, proxy)?.into_any()))
}

/// The inherited `tp_new` of the native class a pristine mirror stands for
/// (`str.__new__` for `class S(str)`), as a callable. A mirror of a builtin
/// subclass carries it as its `__new__`, so `copyreg.__newobj__(S, 'q')` — how
/// `pickle` rebuilds a protocol-2 object — builds the native instance with its
/// payload instead of a payload-less `object.__new__` instance of the mirror.
#[pyfunction]
fn _native_new(py: Python, cls: &Bound<PyAny>) -> PyResult<Option<Py<PyAny>>> {
    let Some(generation) = crate::host::try_with_host(|h| h.generation) else {
        return Ok(None);
    };
    let Some(cname) = pristine_class(cls, generation) else {
        return Ok(None);
    };
    let new = with_host(|h| {
        let class = h.alloc(PyObj::Class(cname));
        h.get_attr(&class, "__new__")
    })
    .map_err(rs_err)?;
    let proxy = PyrsCallable {
        target: new,
        doc: None,
        module: None,
    };
    Ok(Some(Py::new(py, proxy)?.into_any()))
}

/// A mirror was changed by CPython code: it no longer stands for the native class.
#[pyfunction]
fn _detach(cls: &Bound<PyAny>) {
    let key = cls.as_ptr() as usize;
    with_identity(|m| m.borrow_mut().pristine.remove(&key));
}

/// The class key of the native class `obj` mirrors, if `obj` is a mirror that
/// still stands for it in the host of `generation` (this thread's live one).
fn pristine_class(obj: &Bound<PyAny>, generation: u64) -> Option<String> {
    with_identity(|m| {
        m.borrow()
            .pristine
            .get(&(obj.as_ptr() as usize))
            .filter(|(g, _)| *g == generation)
            .map(|(_, cname)| cname.clone())
    })
}

/// A native class as CPython sees it: a class over its native bases' mirrors
/// (over `object` when it has none) carrying the
/// native namespace — methods as `PyrsCallable` descriptors (they bind `self`),
/// `__annotations__` and class variables by value — so a decorator
/// (`@dataclass`) can read the fields and add methods, and introspection
/// (`dataclasses.fields(Cls)`) sees what CPython would. Built once per class
/// and refreshed from the namespace on every later crossing while it is
/// pristine, so a class changed after it first crossed is seen as it is now.
fn class_mirror<'py>(
    host: &PyHost,
    py: Python<'py>,
    cname: &str,
) -> Result<Bound<'py, PyAny>, String> {
    let class_def = host.classes.get(cname);
    let members: Vec<(String, Value)> = class_def
        .map(|c| {
            c.ns.iter()
                .map(|(k, val)| (k.clone(), val.clone()))
                .collect()
        })
        .unwrap_or_default();
    let ns_dict = PyDict::new(py);
    for (k, val) in &members {
        let mut pv = value_to_py(host, py, val)?;
        if k == "__init_subclass__" {
            pv = mirror_helper(py)?
                .getattr("subclass_hook")
                .and_then(|f| f.call1((pv,)))
                .map_err(|e| e.to_string())?;
        }
        ns_dict
            .set_item(k.as_str(), pv)
            .map_err(|e| e.to_string())?;
    }
    let name = class_def.map_or(cname, |c| c.name.as_str());
    let qualname = class_def
        .map(|c| c.qualname.as_str())
        .filter(|q| !q.is_empty())
        .unwrap_or(name);
    if !ns_dict.contains("__module__").unwrap_or(false) {
        let module = class_def.map_or("__main__", |c| c.module.as_str());
        let _ = ns_dict.set_item("__module__", module);
    }
    let _ = ns_dict.set_item("__qualname__", qualname);
    let key = (host.generation, cname.to_string());
    let cached = with_identity(|m| m.borrow().mirrors.get(&key).map(|o| o.clone_ref(py)));
    if let Some(mirror) = cached {
        let mirror = mirror.into_bound(py);
        let still_pristine = with_identity(|m| {
            m.borrow()
                .pristine
                .contains_key(&(mirror.as_ptr() as usize))
        });
        if still_pristine {
            // `type.__setattr__` itself: the metaclass's override would detach.
            let set = py
                .get_type::<pyo3::types::PyType>()
                .getattr("__setattr__")
                .map_err(|e| e.to_string())?;
            for (k, v) in ns_dict.iter() {
                set.call1((&mirror, k, v)).map_err(|e| e.to_string())?;
            }
        }
        return Ok(mirror);
    }
    // The native bases cross as THEIR mirrors, so the mirrors' `__mro__`
    // follows the program's: `issubclass(D_mirror, C_mirror)` holds, which is
    // what `ABCMeta` asks when `Base.register(C)` must cover `class D(C)`, and
    // an ABC's structural check (`Sized`, `Iterable`, …) finds a dunder a
    // subclass inherits. A base that is not a native class — a builtin type,
    // or a class CPython built — is left out: CPython's `list` or `ABC` would
    // demand its own layout or metaclass of the mirror.
    let mut bases: Vec<Bound<'py, PyAny>> = Vec::new();
    for base in class_def.map(|c| c.bases.as_slice()).unwrap_or_default() {
        if host.classes.contains_key(base) {
            bases.push(class_mirror(host, py, base)?);
        }
    }
    let bases = PyTuple::new(py, bases).map_err(|e| e.to_string())?;
    // A builtin subclass with no `__new__` of its own inherits the base's
    // `tp_new`; the mirror carries a `__new__` that reaches it (`_native_new`).
    let native_new =
        host.builtin_base_of(cname).is_some() && host.class_lookup(cname, "__new__").is_none();
    // The builtin base itself (`str` for `class S(str)`) is a base of the mirror
    // when no native base carries it already, so `copyreg._reconstructor`'s
    // `str.__new__(S, state)` (pickle protocols 0 and 1) accepts the mirror.
    let inherited = class_def.is_some_and(|c| {
        c.bases
            .iter()
            .any(|b| host.classes.contains_key(b) && host.builtin_base_of(b).is_some())
    });
    let builtin_base = host
        .builtin_base_of(cname)
        .filter(|b| !inherited && !b.starts_with("collections."));
    let mirror = mirror_helper(py)?
        .getattr("make_mirror")
        .and_then(|f| f.call1((name, bases, ns_dict, native_new, builtin_base)))
        .map_err(|e| e.to_string())?;
    with_identity(|m| {
        let mut m = m.borrow_mut();
        m.pristine.insert(mirror.as_ptr() as usize, key.clone());
        m.mirrors.insert(key, mirror.clone().unbind());
    });
    Ok(mirror)
}

/// A pythonrs callable (lambda / def / builtin / bound method / lru_cache)
/// passed as a callback (`functools.reduce(f, …)`, `sorted(key=f)`, …), wrapped
/// so CPython can call back into fusevm — the same wrapper every time.
fn callable_proxy<'py>(
    host: &PyHost,
    py: Python<'py>,
    v: &Value,
) -> Result<Bound<'py, PyAny>, String> {
    let Value::Obj(id) = v else {
        return Err(crate::host::type_error(
            "unsupported value for CPython call",
        ));
    };
    let key = (host.generation, *id);
    if let Some(p) = with_identity(|m| m.borrow().callables.get(&key).map(|o| o.clone_ref(py))) {
        return Ok(p.into_bound(py));
    }
    let proxy = PyrsCallable {
        target: v.clone(),
        doc: None,
        module: None,
    };
    let proxy = Py::new(py, proxy).map_err(|e| e.to_string())?.into_any();
    with_identity(|m| m.borrow_mut().callables.insert(key, proxy.clone_ref(py)));
    Ok(proxy.into_bound(py))
}

/// A property or `cached_property` accessor crossing into CPython: a callback
/// into the pythonrs function whose `__doc__` is already filled in. CPython's
/// `property()` and `cached_property()` read the getter's `__doc__` (and
/// `cached_property` its `__module__`) while the
/// mirror is still being marshalled, with the host borrowed, so the proxy
/// cannot ask the host for it then.
fn accessor_proxy<'py>(
    host: &PyHost,
    py: Python<'py>,
    f: &Value,
) -> Result<Bound<'py, PyAny>, String> {
    let Some(PyObj::Func(fv)) = host.get(f) else {
        return value_to_py(host, py, f);
    };
    let doc = match host.funcs.get(fv.def_id).and_then(|d| d.doc.clone()) {
        Some(s) => PyString::new(py, &s).into_any().unbind(),
        None => py.None(),
    };
    let module = match host
        .module_global(fv.module, "__name__")
        .and_then(|m| host.as_str(&m))
    {
        Some(s) => PyString::new(py, &s).into_any().unbind(),
        None => py.None(),
    };
    let proxy = PyrsCallable {
        target: f.clone(),
        doc: Some(doc),
        module: Some(module),
    };
    Py::new(py, proxy)
        .map(|p| p.into_any().into_bound(py))
        .map_err(|e| e.to_string())
}

/// A CPython instance of a pristine mirror — made by `object.__new__(mirror)`,
/// which is how `pickle` (`copyreg.__newobj__`, `copyreg._reconstructor`)
/// rebuilds an object before restoring its state — crosses back as an instance
/// of the native class carrying the same attributes.
///
/// It is ONE native object however often it crosses: a class's own
/// `__setstate__` runs on it mid-load, and the finished object crosses again at
/// the end, so the pair is recorded for the life of the process (like the
/// side-table, never freed — the CPython object is kept alive with it, so its
/// address is not reused). It registers itself before its attributes are
/// converted, so an attribute that refers back to the object is the native one.
fn instance_from_mirror(
    host: &mut PyHost,
    py: Python,
    obj: &Bound<PyAny>,
    cname: String,
) -> Result<Value, String> {
    let key = obj.as_ptr() as usize;
    let known = with_identity(|m| {
        m.borrow()
            .converted
            .get(&key)
            .filter(|(generation, _, _)| *generation == host.generation)
            .map(|(_, _, v)| v.clone())
    });
    if let Some(inst) = known {
        return Ok(inst);
    }
    // A mirror over a builtin base (`class S(str)`) carries the value its
    // native payload is made of.
    let inst = match host
        .builtin_base_of(&cname)
        .filter(|b| !b.starts_with("collections."))
    {
        Some(base) => {
            let value = mirror_helper(py)?
                .getattr("base_value")
                .and_then(|f| f.call1((obj, base)))
                .map_err(|e| e.to_string())?;
            let payload = py_to_value(host, py, &value)?;
            host.new_instance_payload(cname.clone(), payload)
        }
        None => host.new_instance(cname.clone(), crate::host::NameMap::default()),
    };
    with_identity(|m| {
        m.borrow_mut()
            .converted
            .insert(key, (host.generation, obj.clone().unbind(), inst.clone()))
    });
    remember_from_py(obj, &inst);
    // `BUILD` puts the state into `__dict__` and the slot values (named as
    // `copyreg._slotnames` names them, mangled) through `setattr`. A value is
    // routed by the NATIVE class's slots, wherever the mirror instance kept it
    // (a slot descriptor of its own or an inherited one, or its `__dict__`).
    let mut dict_attrs: Vec<(Bound<PyAny>, Bound<PyAny>)> = Vec::new();
    if let Ok(dict) = obj.getattr("__dict__") {
        if let Ok(dict) = dict.cast::<PyDict>() {
            dict_attrs.extend(dict.iter());
        }
    }
    // Slot values are read by the native class's slot names: asking CPython's
    // `copyreg._slotnames` would cache `__slotnames__` on the mirror, a change
    // that detaches it.
    let native_slots = host.slot_names(&cname);
    let mut slot_attrs: Vec<(Bound<PyAny>, Bound<PyAny>)> = Vec::new();
    for name in &native_slots {
        if let Ok(value) = obj.getattr(name.as_str()) {
            slot_attrs.push((PyString::new(py, name).into_any(), value));
        }
    }
    for (k, v) in dict_attrs.into_iter().chain(slot_attrs) {
        let name = k.extract::<String>().map_err(|e| e.to_string())?;
        let value = py_to_value(host, py, &v)?;
        if native_slots.contains(&name) {
            host.set_attr(&inst, &name, value)?;
        } else {
            host.instance_dict_set(&inst, &name, value);
        }
    }
    Ok(inst)
}

// ── marshaling: pythonrs Value ↔ CPython object ──────────────────────────────

/// The containers one marshal has already converted, so the object GRAPH
/// crosses rather than a tree: a container reached twice (`[x, x]`, or the same
/// list passed as two arguments) becomes ONE object on the far side, and a
/// container that reaches itself (`l.append(l)`) terminates instead of
/// recursing until the native stack is gone — which aborted the process for
/// `json.dumps(l)` and `pickle.dumps(l)` where CPython raises or round-trips.
/// A mutable container registers itself BEFORE its elements are converted, so
/// a cycle back to it finds the object under construction. The memo lives for
/// one outermost marshal ([`MemoScope`]), never across a call.
struct Memo<K, V> {
    depth: usize,
    seen: std::collections::HashMap<K, V>,
}

impl<K, V> Default for Memo<K, V> {
    fn default() -> Self {
        Memo {
            depth: 0,
            seen: std::collections::HashMap::new(),
        }
    }
}

type MemoKey<K, V> = std::thread::LocalKey<std::cell::RefCell<Memo<K, V>>>;

thread_local! {
    /// pythonrs heap id → the CPython object it crossed as.
    static TO_PY_MEMO: std::cell::RefCell<Memo<u32, Py<PyAny>>> =
        std::cell::RefCell::new(Memo::default());
    /// CPython object address → the pythonrs value it crossed as.
    static FROM_PY_MEMO: std::cell::RefCell<Memo<usize, Value>> =
        std::cell::RefCell::new(Memo::default());
}

/// One (possibly nested) marshal: the memo is cleared when the outermost scope
/// ends, so it never holds an object past the conversion that made it.
struct MemoScope<K: 'static, V: 'static>(&'static MemoKey<K, V>);

impl<K: 'static, V: 'static> MemoScope<K, V> {
    fn enter(key: &'static MemoKey<K, V>) -> Self {
        key.with(|m| m.borrow_mut().depth += 1);
        MemoScope(key)
    }
}

impl<K: 'static, V: 'static> Drop for MemoScope<K, V> {
    fn drop(&mut self) {
        // Taken out of the cell before it is dropped: releasing a `Py` can run
        // CPython code, which must not find the memo borrowed.
        let finished = self.0.with(|m| {
            let mut m = m.borrow_mut();
            m.depth -= 1;
            (m.depth == 0).then(|| std::mem::take(&mut m.seen))
        });
        drop(finished);
    }
}

/// Record that pythonrs container `v` crossed as `obj`.
fn remember_to_py(v: &Value, obj: &Bound<PyAny>) {
    if let Value::Obj(id) = v {
        TO_PY_MEMO.with(|m| m.borrow_mut().seen.insert(*id, obj.clone().unbind()));
    }
}

/// Record that CPython container `obj` crossed as `v`.
fn remember_from_py(obj: &Bound<PyAny>, v: &Value) {
    FROM_PY_MEMO.with(|m| m.borrow_mut().seen.insert(obj.as_ptr() as usize, v.clone()));
}

/// pythonrs `Value` → CPython object. By value for the representable types;
/// a `Foreign` handle passes the underlying CPython object straight through.
/// A container already converted in this marshal is the same object again.
fn value_to_py<'py>(
    host: &PyHost,
    py: Python<'py>,
    v: &Value,
) -> Result<Bound<'py, PyAny>, String> {
    let _scope = MemoScope::enter(&TO_PY_MEMO);
    let Value::Obj(id) = v else {
        return value_to_py_node(host, py, v);
    };
    if let Some(obj) = TO_PY_MEMO.with(|m| m.borrow().seen.get(id).map(|o| o.clone_ref(py))) {
        return Ok(obj.into_bound(py));
    }
    let obj = value_to_py_node(host, py, v)?;
    if matches!(
        host.get(v),
        Some(
            PyObj::List(_)
                | PyObj::Tuple(_)
                | PyObj::Dict(_)
                | PyObj::Set(_)
                | PyObj::Frozenset(_)
                | PyObj::Bytearray(_)
                | PyObj::Deque { .. }
                | PyObj::Instance(_)
        )
    ) {
        remember_to_py(v, &obj);
    }
    Ok(obj)
}

/// NaN identity across the bridge.
///
/// A float crosses by value, but a NaN's identity is observable (`[n] == [n]`,
/// `n in d`), and pythonrs carries it in the NaN's bits (`host::fresh_nan`).
/// This table pairs each CPython NaN object that crossed with the minted NaN
/// that stands for it, in both directions: a CPython NaN read twice
/// (`json.loads('[NaN, NaN]')`, whose two elements are its one `NaN` constant)
/// is the same pythonrs NaN, and a pythonrs NaN handed over twice (`[n, n]`) is
/// the same CPython object, and comes back as itself.
///
/// Only a NaN with CPython's own `Py_NAN` payload is paired. A NaN carrying a
/// payload of its own (read with `struct.unpack`) crosses with its bits
/// untouched, so packing it again writes the same bytes.
///
/// Each entry holds its CPython object alive, so its address cannot be reused
/// while the entry exists. An entry whose object nothing but this table
/// references can never be read back from CPython again, so it is dropped when
/// the table has doubled since the last sweep; the pythonrs copies keep their
/// minted bits, which no later NaN reuses.
#[derive(Default)]
struct NanBridge {
    /// CPython object address → (the object, the minted NaN standing for it).
    by_addr: rustc_hash::FxHashMap<usize, (Py<PyAny>, f64)>,
    /// Minted NaN bits → the CPython object's address.
    by_bits: rustc_hash::FxHashMap<u64, usize>,
    /// Entry count at which the next sweep runs.
    sweep_at: usize,
}

static NAN_BRIDGE: OnceLock<Mutex<NanBridge>> = OnceLock::new();

impl NanBridge {
    fn with<R>(f: impl FnOnce(&mut NanBridge) -> R) -> R {
        let m = NAN_BRIDGE.get_or_init(|| Mutex::new(NanBridge::default()));
        f(&mut m.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn insert(&mut self, _py: Python<'_>, obj: Py<PyAny>, nan: f64) {
        if self.by_addr.len() >= self.sweep_at {
            self.by_addr
                .retain(|_, (o, _)| unsafe { pyo3::ffi::Py_REFCNT(o.as_ptr()) } > 1);
            let live: rustc_hash::FxHashSet<usize> = self.by_addr.keys().copied().collect();
            self.by_bits.retain(|_, addr| live.contains(addr));
            self.sweep_at = (self.by_addr.len() * 2).max(64);
        }
        let addr = obj.as_ptr() as usize;
        self.by_bits.insert(nan.to_bits(), addr);
        self.by_addr.insert(addr, (obj, nan));
    }
}

/// A CPython `float` as a pythonrs float, keeping a NaN's identity (see
/// [`NanBridge`]).
fn float_from_py(obj: &Bound<'_, PyAny>) -> PyResult<f64> {
    let f = obj.extract::<f64>()?;
    if f.to_bits() & !(1 << 63) != crate::host::PY_NAN_BITS {
        return Ok(f);
    }
    let addr = obj.as_ptr() as usize;
    Ok(NanBridge::with(|t| {
        if let Some((_, nan)) = t.by_addr.get(&addr) {
            return *nan;
        }
        let nan = crate::host::fresh_nan(f.is_sign_negative());
        t.insert(obj.py(), obj.clone().unbind(), nan);
        nan
    }))
}

/// A pythonrs float as a CPython `float`: a minted NaN is the CPython object
/// already paired with it, or a new one paired from now on (see [`NanBridge`]).
fn float_to_py<'py>(py: Python<'py>, f: f64) -> PyResult<Bound<'py, PyAny>> {
    if !crate::host::is_minted_nan(f) {
        return crate::host::export_float(f).into_bound_py_any(py);
    }
    NanBridge::with(|t| {
        if let Some(addr) = t.by_bits.get(&f.to_bits()) {
            if let Some((obj, _)) = t.by_addr.get(addr) {
                return Ok(obj.bind(py).clone());
            }
        }
        let obj = crate::host::export_float(f).into_bound_py_any(py)?;
        t.insert(py, obj.clone().unbind(), f);
        Ok(obj)
    })
}

/// One node of [`value_to_py`]: converts `v`, going back through
/// [`value_to_py`] for its elements.
fn value_to_py_node<'py>(
    host: &PyHost,
    py: Python<'py>,
    v: &Value,
) -> Result<Bound<'py, PyAny>, String> {
    let conv = |b: Result<Bound<'py, PyAny>, PyErr>| b.map_err(|e| e.to_string());
    match v {
        Value::Undef => Ok(py.None().into_bound(py)),
        Value::Bool(b) => conv(b.into_bound_py_any(py)),
        Value::Int(n) => conv(n.into_bound_py_any(py)),
        Value::Float(f) => conv(float_to_py(py, *f)),
        Value::Str(s) => conv(s.as_str().into_bound_py_any(py)),
        Value::Obj(_) => {
            match host.get(v) {
                Some(PyObj::Str(s)) => conv(s.as_str().into_bound_py_any(py)),
                Some(PyObj::Bytes(b)) => Ok(PyBytes::new(py, b).into_any()),
                // A `bytearray` is mutable, so it crosses as a CPython `bytearray`
                // (not immutable `bytes`) — an in-place stdlib mutator such as
                // `struct.pack_into` writes into it, and the write-back after the call
                // reflects that back into the pythonrs object.
                Some(PyObj::Bytearray(b)) => Ok(PyByteArray::new(py, b).into_any()),
                Some(PyObj::BigInt(b)) => {
                    // pyo3 has no num-bigint bridge enabled; round-trip through a
                    // HEX string. Decimal would be bounded by the embedded
                    // interpreter's `sys.get_int_max_str_digits()`, so any int past
                    // 4300 digits failed to cross; a power-of-two base is exempt.
                    let int_ctor = py
                        .import("builtins")
                        .and_then(|m| m.getattr("int"))
                        .map_err(|e| e.to_string())?;
                    int_ctor
                        .call1((b.to_str_radix(16), 16))
                        .map_err(|e| e.to_string())
                }
                Some(PyObj::List(items)) => {
                    let list = PyList::empty(py);
                    remember_to_py(v, list.as_any());
                    for item in items {
                        list.append(value_to_py(host, py, item)?)
                            .map_err(|e| e.to_string())?;
                    }
                    Ok(list.into_any())
                }
                Some(PyObj::Tuple(items)) => {
                    let elems = marshal_seq(host, py, items)?;
                    Ok(PyTuple::new(py, elems)
                        .map_err(|e| e.to_string())?
                        .into_any())
                }
                Some(PyObj::Set(s)) => {
                    let elems = marshal_seq(host, py, &host.set_ordered_values(s))?;
                    Ok(PySet::new(py, &elems)
                        .map_err(|e| e.to_string())?
                        .into_any())
                }
                Some(PyObj::Frozenset(s)) => {
                    let elems = marshal_seq(host, py, &host.set_ordered_values(s))?;
                    Ok(PyFrozenSet::new(py, &elems)
                        .map_err(|e| e.to_string())?
                        .into_any())
                }
                Some(PyObj::Range { start, stop, step }) => {
                    let range = py
                        .import("builtins")
                        .and_then(|m| m.getattr("range"))
                        .map_err(|e| e.to_string())?;
                    range
                        .call1((*start, *stop, *step))
                        .map_err(|e| e.to_string())
                }
                Some(PyObj::Complex(re, im)) => {
                    let cplx = py
                        .import("builtins")
                        .and_then(|m| m.getattr("complex"))
                        .map_err(|e| e.to_string())?;
                    let (re, im) = (
                        crate::host::export_float(*re),
                        crate::host::export_float(*im),
                    );
                    cplx.call1((re, im)).map_err(|e| e.to_string())
                }
                Some(PyObj::Deque { items, maxlen }) => {
                    let elems = marshal_seq(host, py, &items.iter().cloned().collect::<Vec<_>>())?;
                    let pylist = PyList::new(py, elems).map_err(|e| e.to_string())?;
                    let deque = py
                        .import("collections")
                        .and_then(|m| m.getattr("deque"))
                        .map_err(|e| e.to_string())?;
                    match maxlen {
                        Some(n) => deque.call1((pylist, *n)),
                        None => deque.call1((pylist,)),
                    }
                    .map_err(|e| e.to_string())
                }
                Some(PyObj::Dict(d)) => {
                    let dict = PyDict::new(py);
                    remember_to_py(v, dict.as_any());
                    for (k, val) in d.values() {
                        let pk = value_to_py(host, py, k)?;
                        let pv = value_to_py(host, py, val)?;
                        dict.set_item(pk, pv).map_err(|e| e.to_string())?;
                    }
                    Ok(dict.into_any())
                }
                // `globals()`, `vars(module)`: a dict of the namespace as it is now,
                // without the names whose value has no CPython form.
                Some(PyObj::ModuleDict { slot }) => {
                    let dict = PyDict::new(py);
                    remember_to_py(v, dict.as_any());
                    for (name, val) in host.module_globals_pairs(*slot) {
                        if let Ok(pv) = value_to_py(host, py, &val) {
                            dict.set_item(name, pv).map_err(|e| e.to_string())?;
                        }
                    }
                    Ok(dict.into_any())
                }
                // A frame or its code object: the attributes answer from the
                // pythonrs one (`inspect.getframeinfo(sys._getframe())`).
                Some(PyObj::PyFrame { .. } | PyObj::FrameCode { .. }) => {
                    Py::new(py, PyrsInstance { target: v.clone() })
                        .map(|p| p.into_any().into_bound(py))
                        .map_err(|e| e.to_string())
                }
                Some(PyObj::Ellipsis) => Ok(py.Ellipsis().into_bound(py)),
                Some(PyObj::Foreign(id)) => fetch(py, *id),
                // `type(f)`, `type(obj.m)`, `type(None)`: the CPython type of the same
                // name, the object `types.FunctionType` / `MethodType` / `NoneType` are.
                Some(PyObj::Builtin(name)) if types_module_type(name).is_some() => {
                    cpython_types_type(py, name)
                }
                // A pythonrs lazy iterator (generator / zip / map / filter /
                // enumerate / composite iterator) passed into a CPython call
                // (`itertools.takewhile(pred, gen())`, `"".join(gen())`, …) is wrapped
                // as a CPython iterator whose `__next__` drives fusevm one step at a
                // time — so an infinite generator is never materialized.
                Some(
                    PyObj::Generator { .. }
                    | PyObj::Iter(_)
                    | PyObj::Zip { .. }
                    | PyObj::MapObj { .. }
                    | PyObj::FilterObj { .. }
                    | PyObj::EnumerateObj { .. }
                    | PyObj::CallIter { .. }
                    | PyObj::SeqIter { .. },
                ) => {
                    let it = PyrsIterator { target: v.clone() };
                    match host.gen_kind(v) {
                        Some(crate::host::GenKind::Coroutine) => {
                            Py::new(py, (PyrsCoroutine, it)).map(|p| p.into_any())
                        }
                        Some(crate::host::GenKind::AsyncGen) => {
                            Py::new(py, (PyrsAsyncGen, it)).map(|p| p.into_any())
                        }
                        _ => Py::new(py, it).map(|p| p.into_any()),
                    }
                    .map(|p| p.into_bound(py))
                    .map_err(|e| e.to_string())
                }
                // A bare builtin type/function (`int`, `str`, `len`, `sorted`, …)
                // crosses as the REAL CPython object when one exists: so `Optional
                // [int]` holds CPython's `int` (its repr needs no callback into a
                // borrowed host), and `reduce(min, …)` calls the real function. Only a
                // pythonrs-only or method-qualified builtin (`dict.fromkeys`) falls
                // through to the callback proxy below.
                Some(PyObj::Builtin(name))
                    if !name.contains('.')
                        && py
                            .import("builtins")
                            .and_then(|m| m.getattr(name.as_str()))
                            .is_ok() =>
                {
                    py.import("builtins")
                        .and_then(|m| m.getattr(name.as_str()))
                        .map_err(|e| e.to_string())
                }
                // A pythonrs callable (lambda / def / builtin / bound method / partial
                // / lru_cache) passed as a callback (`functools.reduce(f, …)`,
                // `sorted(key=f)`, …) is wrapped so CPython can call back into fusevm.
                Some(
                    PyObj::Func(_)
                    | PyObj::Builtin(_)
                    | PyObj::BoundMethod { .. }
                    | PyObj::Partial { .. }
                    | PyObj::LruCache { .. }
                    | PyObj::StaticMethod(_)
                    | PyObj::ClassMethod(_),
                ) => callable_proxy(host, py, v),
                // A native pythonrs class passed into a CPython call (`@dataclass`,
                // `dataclasses.fields(Cls)`): build a CPython mirror over `object`
                // with the class namespace — methods cross as `PyrsCallable`
                // descriptors (they bind `self`), `__annotations__`/class-vars by
                // value — so the decorator can read the fields and add methods.
                // An exception class crosses as the mirror its instances cross as,
                // so `except E` and `isinstance(e, E)` hold on the CPython side and
                // `pickle` finds the class it reduced an instance to.
                Some(PyObj::Class(cname)) if host.class_is_exception(cname) => {
                    exception_mirror(host, py, cname)
                }
                Some(PyObj::Class(cname)) => class_mirror(host, py, cname),
                // An exception passed into a CPython call — the value handed to a
                // foreign context manager's `__exit__`, a `gen.throw` argument, an
                // error leaving a callback: the CPython object it is paired with.
                Some(PyObj::Exception { .. }) => exc_to_py(host, py, v)?
                    .ok_or_else(|| "ffi: exception did not cross".to_string()),
                // A pythonrs `open()` handle passed into a CPython call
                // (`json.dump(cfg, f)`, `csv.writer(f)`, `csv.DictReader(f)`) is
                // wrapped as a file-like object whose read/write/iteration route
                // back to the native handle — so the stdlib writes the real file.
                Some(PyObj::File { .. }) => {
                    let proxy = PyrsFile { target: v.clone() };
                    Py::new(py, proxy)
                        .map(|p| p.into_any().into_bound(py))
                        .map_err(|e| e.to_string())
                }
                // A pythonrs instance passed into a CPython call (`operator.attrgetter
                // ("x")(pt)`, `sorted(objs, key=itemgetter(0))`, `json.dumps(obj,
                // default=...)`) is wrapped so CPython's attribute/item access,
                // comparison, hashing, and repr route back to the fusevm object.
                //
                // A class that defines `__index__` crosses as the subclass that fills
                // CPython's `nb_index` slot, so `operator.index(obj)`, `range(obj)`
                // and `lst[obj]` on the CPython side accept it. Only such a class:
                // CPython probes that slot (`PyIndex_Check`) to CHOOSE a path —
                // `bytes(x)` takes a length from an index-able `x` — so every other
                // instance must keep answering "no slot".
                //
                // The proxy is the same object every time the instance crosses,
                // as the instance is one object: `pickle` reaches an object again
                // through its own state (`a.me = a`) and recognises it by identity.
                // A weak reference crosses as an instance proxy: CPython code keys a
                // dict by it (`WeakKeyDictionary.data`, a dict on a CPython-built
                // instance), and the proxy hashes and compares as the reference does.
                Some(PyObj::WeakRef { .. }) => {
                    let Value::Obj(id) = v else { unreachable!() };
                    let key = (host.generation, *id);
                    if let Some(p) =
                        with_identity(|m| m.borrow().instances.get(&key).map(|o| o.clone_ref(py)))
                    {
                        return Ok(p.into_bound(py));
                    }
                    let proxy = Py::new(py, PyrsInstance { target: v.clone() })
                        .map(|p| p.into_any())
                        .map_err(|e| e.to_string())?;
                    with_identity(|m| m.borrow_mut().instances.insert(key, proxy.clone_ref(py)));
                    Ok(proxy.into_bound(py))
                }
                Some(PyObj::Instance(i)) => {
                    if let Some(exc) = exc_to_py(host, py, v)? {
                        return Ok(exc);
                    }
                    let Value::Obj(id) = v else {
                        return Err(crate::host::type_error(
                            "unsupported value for CPython call",
                        ));
                    };
                    let key = (host.generation, *id);
                    if let Some(p) =
                        with_identity(|m| m.borrow().instances.get(&key).map(|o| o.clone_ref(py)))
                    {
                        return Ok(p.into_bound(py));
                    }
                    let proxy = PyrsInstance { target: v.clone() };
                    let has = |slot| crate::builtins::instance_has(host, i, slot);
                    let proxy = PyClassInitializer::from(proxy);
                    let proxy =
                        match (has("__index__"), has("__call__")) {
                            (false, false) => Py::new(py, proxy).map(|p| p.into_any()),
                            (false, true) => Py::new(py, proxy.add_subclass(PyrsCallInstance))
                                .map(|p| p.into_any()),
                            (true, false) => Py::new(py, proxy.add_subclass(PyrsIndexInstance))
                                .map(|p| p.into_any()),
                            (true, true) => Py::new(
                                py,
                                proxy
                                    .add_subclass(PyrsIndexInstance)
                                    .add_subclass(PyrsIndexCallInstance),
                            )
                            .map(|p| p.into_any()),
                        }
                        .map_err(|e| e.to_string())?;
                    with_identity(|m| m.borrow_mut().instances.insert(key, proxy.clone_ref(py)));
                    Ok(proxy.into_bound(py))
                }
                // `foreign[1:]` — a mutable container held behind a handle (see
                // `get_attr`) is sliced through CPython's own `__getitem__`, so the
                // slice object has to cross. Each bound is `None` or an int.
                Some(PyObj::Slice { lo, hi, step }) => {
                    // Built through the `slice` builtin rather than `PySlice::new`,
                    // because an omitted bound must cross as `None`: `xs[1:]` is
                    // `slice(1, None)`, and a sentinel integer would be wrong the
                    // moment the step is negative.
                    let (lo, hi, step) = (lo.clone(), hi.clone(), step.clone());
                    let bound = |b: &Value| match b {
                        Value::Undef => Ok(py.None().into_bound(py)),
                        other => value_to_py(host, py, other),
                    };
                    let a = bound(&lo)?;
                    let b = bound(&hi)?;
                    let c = bound(&step)?;
                    py.import("builtins")
                        .and_then(|m| m.getattr("slice"))
                        .and_then(|f| f.call1((a, b, c)))
                        .map_err(|e| e.to_string())
                }
                // A native `list[int]` / `tuple[int, bool]` handed to the CPython
                // `typing` module (`Optional[tuple[int, int]]` in an annotation)
                // crosses as a real `types.GenericAlias` over the converted origin
                // and args, so `typing`'s `_type_check` accepts it.
                Some(PyObj::GenericAlias { origin, args }) => {
                    let (origin, args) = (origin.clone(), args.clone());
                    let porigin = value_to_py(host, py, &origin)?;
                    let pargs = marshal_seq(host, py, &args)?;
                    let tup = PyTuple::new(py, pargs).map_err(|e| e.to_string())?;
                    py.import("types")
                        .and_then(|m| m.getattr("GenericAlias"))
                        .and_then(|ga| ga.call1((porigin, tup)))
                        .map_err(|e| e.to_string())
                }
                // A native PEP 604 union (`int | str`) crosses as `typing.Union[...]`
                // over the converted members — CPython's own union of the same types.
                Some(PyObj::Union { args }) => {
                    let args = args.clone();
                    let pargs = marshal_seq(host, py, &args)?;
                    let tup = PyTuple::new(py, pargs).map_err(|e| e.to_string())?;
                    py.import("typing")
                        .and_then(|m| m.getattr("Union"))
                        .and_then(|u| u.get_item(tup))
                        .map_err(|e| e.to_string())
                }
                // A `property` (a class-namespace member crossing in a mirror, so
                // `@dataclass` and `inspect` see a class that has one) crosses as
                // CPython's own `property` over its accessors, each a callback
                // into the pythonrs function.
                Some(PyObj::Property {
                    fget, fset, fdel, ..
                }) => {
                    let (fget, fset, fdel) = (fget.clone(), fset.clone(), fdel.clone());
                    let pget = accessor_proxy(host, py, &fget)?;
                    let pset = accessor_proxy(host, py, &fset)?;
                    let pdel = accessor_proxy(host, py, &fdel)?;
                    py.import("builtins")
                        .and_then(|m| m.getattr("property"))
                        .and_then(|p| p.call1((pget, pset, pdel)))
                        .map_err(|e| e.to_string())
                }
                // A native function's code object crosses as a real CPython code
                // object with the same `co_*` surface (no bytecode of its own), so
                // `inspect.getsourcelines`, `inspect.isgeneratorfunction` and friends
                // read what they read off a CPython function.
                Some(PyObj::Code { def_id }) => {
                    let p = host.code_parts(*def_id);
                    mirror_helper(py)?
                        .getattr("make_code")
                        .and_then(|f| {
                            f.call1((
                                p.name,
                                p.qualname,
                                p.filename,
                                p.firstlineno,
                                p.argcount,
                                p.posonly,
                                p.kwonly,
                                p.flags,
                                PyTuple::new(py, &p.varnames)?,
                            ))
                        })
                        .map_err(|e| e.to_string())
                }
                // Likewise a `functools.cached_property`; the class it lands in
                // names it through `__set_name__`.
                Some(PyObj::CachedProperty { func, .. }) => {
                    let pfunc = accessor_proxy(host, py, &func.clone())?;
                    py.import("functools")
                        .and_then(|m| m.getattr("cached_property"))
                        .and_then(|p| p.call1((pfunc,)))
                        .map_err(|e| e.to_string())
                }
                Some(PyObj::Module { name, slot }) => module_to_py(host, py, name, *slot),
                // A traceback (`e.__traceback__`, the third `__exit__` argument)
                // crosses as its exception's CPython `__traceback__` — rebuilt by
                // `exc_to_py` from the frames the exception was caught through —
                // advanced to this node, so `traceback.format_exception(t, v, tb)`
                // and `extract_tb(tb)` read the same frames on either side.
                Some(PyObj::Traceback { idx, exc, .. }) => {
                    let (idx, exc) = (*idx, exc.clone());
                    let Some(pexc) = exc_to_py(host, py, &exc)? else {
                        return Ok(py.None().into_bound(py));
                    };
                    let mut tb = pexc.getattr("__traceback__").map_err(|e| e.to_string())?;
                    for _ in 0..idx {
                        if tb.is_none() {
                            break;
                        }
                        tb = tb.getattr("tb_next").map_err(|e| e.to_string())?;
                    }
                    Ok(tb)
                }
                _ => Err(crate::host::type_error(&format!(
                    "cannot pass '{}' to a CPython stdlib call",
                    host.type_name(v)
                ))),
            }
        }
        _ => Err(crate::host::type_error(
            "unsupported value for CPython call",
        )),
    }
}

fn marshal_seq<'py>(
    host: &PyHost,
    py: Python<'py>,
    items: &[Value],
) -> Result<Vec<Bound<'py, PyAny>>, String> {
    items.iter().map(|it| value_to_py(host, py, it)).collect()
}

/// A CPython `int` outside `i64` as a `BigInt`, read through `format(n, "x")`.
/// Its decimal `str()` is refused past the embedded interpreter's
/// `sys.get_int_max_str_digits()`, which made any int over 4300 digits returned
/// by a bridged call fail to come back at all; hex is never limited.
fn big_from_py(obj: &Bound<PyAny>) -> Result<num_bigint::BigInt, String> {
    let hex = obj
        .call_method1("__format__", ("x",))
        .and_then(|s| s.extract::<String>())
        .map_err(|e| e.to_string())?;
    let (neg, digits) = match hex.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, hex.as_str()),
    };
    let b = num_bigint::BigInt::parse_bytes(digits.as_bytes(), 16)
        .ok_or_else(|| format!("ffi: cannot marshal int 0x{hex}"))?;
    Ok(if neg { -b } else { b })
}

/// CPython object → pythonrs `Value`. Only the *exact* representable types come
/// back by value; a subclass (namedtuple, `OrderedDict`, `Counter`, `IntEnum`, a
/// `str` subclass, …) stays a `Foreign` handle so its CPython repr/behavior is
/// preserved. Anything unrepresentable is likewise kept as `Foreign`.
fn py_to_value(host: &mut PyHost, py: Python, obj: &Bound<PyAny>) -> Result<Value, String> {
    let _scope = MemoScope::enter(&FROM_PY_MEMO);
    let key = obj.as_ptr() as usize;
    if let Some(v) = FROM_PY_MEMO.with(|m| m.borrow().seen.get(&key).cloned()) {
        return Ok(v);
    }
    let v = py_to_value_node(host, py, obj)?;
    if obj.is_exact_instance_of::<PyTuple>()
        || obj.is_exact_instance_of::<PySet>()
        || obj.is_exact_instance_of::<PyFrozenSet>()
    {
        remember_from_py(obj, &v);
    }
    Ok(v)
}

/// One node of [`py_to_value`]: converts `obj`, going back through
/// [`py_to_value`] for its elements. A list or dict registers itself (see
/// [`Memo`]) before its elements are converted.
fn py_to_value_node(host: &mut PyHost, py: Python, obj: &Bound<PyAny>) -> Result<Value, String> {
    if obj.is_none() {
        return Ok(Value::Undef);
    }
    // CPython `Ellipsis` (`...`) crosses back as the native singleton (distinct
    // from `None`) so identity and repr match.
    if obj.is(py.Ellipsis()) {
        return Ok(host.alloc(PyObj::Ellipsis));
    }
    if obj.is_exact_instance_of::<PyBool>() {
        return Ok(Value::Bool(
            obj.extract::<bool>().map_err(|e| e.to_string())?,
        ));
    }
    if obj.is_exact_instance_of::<PyInt>() {
        return Ok(match obj.extract::<i64>() {
            Ok(n) => Value::Int(n),
            // Out of i64 range → arbitrary-precision, read back in hex (see
            // `big_from_py`).
            Err(_) => host.alloc(PyObj::BigInt(big_from_py(obj)?)),
        });
    }
    if obj.is_exact_instance_of::<PyFloat>() {
        return Ok(Value::Float(float_from_py(obj).map_err(|e| e.to_string())?));
    }
    if obj.is_exact_instance_of::<pyo3::types::PyString>() {
        return Ok(host.new_str(obj.extract::<String>().map_err(|e| e.to_string())?));
    }
    if obj.is_exact_instance_of::<PyBytes>() {
        let b = obj.cast::<PyBytes>().map_err(|e| e.to_string())?;
        return Ok(host.alloc(PyObj::Bytes(b.as_bytes().to_vec())));
    }
    if obj.is_exact_instance_of::<PyList>() {
        let list = obj.cast::<PyList>().map_err(|e| e.to_string())?;
        let out = host.new_list(Vec::new());
        remember_from_py(obj, &out);
        let items = unmarshal_seq(host, py, list.iter())?;
        if let Some(PyObj::List(slot)) = host.get_mut(&out) {
            *slot = items;
        }
        return Ok(out);
    }
    if obj.is_exact_instance_of::<PyTuple>() {
        let tup = obj.cast::<PyTuple>().map_err(|e| e.to_string())?;
        let items = unmarshal_seq(host, py, tup.iter())?;
        return Ok(host.new_tuple(items));
    }
    if obj.is_exact_instance_of::<PyDict>() {
        let dict = obj.cast::<PyDict>().map_err(|e| e.to_string())?;
        let out = host.new_dict(Default::default());
        remember_from_py(obj, &out);
        let mut map = crate::host::DictMap::default();
        for (k, v) in dict.iter() {
            let kv = py_to_value(host, py, &k)?;
            let vv = py_to_value(host, py, &v)?;
            let key = host.to_key(&kv)?;
            map.insert(key, (kv, vv));
        }
        if let Some(PyObj::Dict(slot)) = host.get_mut(&out) {
            *slot = map;
        }
        return Ok(out);
    }
    if obj.is_exact_instance_of::<PySet>() || obj.is_exact_instance_of::<PyFrozenSet>() {
        let mut map = crate::host::SetMap::default();
        for it in obj.try_iter().map_err(|e| e.to_string())? {
            let iv = py_to_value(host, py, &it.map_err(|e| e.to_string())?)?;
            let key = host.to_key(&iv)?;
            map.add(key, iv);
        }
        // A `frozenset` stays one (`TypedDict.__optional_keys__`).
        if obj.is_exact_instance_of::<PyFrozenSet>() {
            return Ok(host.new_frozenset(map));
        }
        return Ok(host.new_set(map));
    }
    // A pythonrs value that crossed OUT through one of the proxy pyclasses is
    // coming back: hand back the ORIGINAL value, not a Foreign handle wrapping
    // the proxy. Without this the round trip mints a new object every time, so
    // `is` fails on anything the stdlib merely stores and returns —
    // `functools.wraps(f)` left `wrapper.__wrapped__ is f` False, and every
    // stdlib API that hands a callback back (a re-raised exception, a registered
    // hook, a memoized function) had the same silent identity break.
    if let Some(v) = unwrap_proxy(obj) {
        return Ok(v);
    }
    // An exception that crossed before is the object it crossed as.
    if let Some(v) = paired_exception(host, obj) {
        return Ok(v);
    }
    // A native class's mirror is the native class; an instance CPython made of
    // one (`pickle` rebuilding it) is an instance of the native class.
    if let Some(cname) = pristine_class(obj, host.generation) {
        return Ok(host.alloc(PyObj::Class(cname)));
    }
    if let Some(cname) = exception_mirror_class(host, py, obj) {
        return Ok(host.alloc(PyObj::Class(cname)));
    }
    if let Some(module) = module_from_view(host, obj) {
        return Ok(module);
    }
    if let Some(cname) = pristine_class(obj.get_type().as_any(), host.generation) {
        return instance_from_mirror(host, py, obj, cname);
    }
    // A CPython builtin type pythonrs implements natively (`int`, `list`, …)
    // comes back as the native type object — the one a bare `int` names — so
    // `dataclasses.fields(dc)[0].type is int` holds and the type constructs
    // native values.
    if let Some(name) = native_builtin_type(py, obj) {
        return Ok(host.builtin_object(name));
    }
    // Likewise a `types` type pythonrs's `type()` hands out natively
    // (`types.MethodType` is `type(obj.m)`), so `type(c.m) is types.MethodType`.
    if let Some(name) = native_types_module_type(py, obj) {
        return Ok(host.builtin_object(name));
    }
    // Anything else stays on the CPython side behind a Foreign handle.
    Ok(host.alloc(PyObj::Foreign(store(obj.clone().unbind()))))
}

/// The native name of `obj` when it IS one of CPython's builtin type objects
/// that pythonrs also implements ([`crate::builtins::BUILTIN_TYPES`] and the
/// exception classes: `asyncio.TimeoutError is TimeoutError`).
fn native_builtin_type(py: Python, obj: &Bound<PyAny>) -> Option<&'static str> {
    if !obj.is_instance_of::<pyo3::types::PyType>() {
        return None;
    }
    let name: String = obj.getattr("__name__").ok()?.extract().ok()?;
    let native = crate::builtins::BUILTIN_TYPES
        .iter()
        .copied()
        .find(|n| *n == name)
        .or_else(|| crate::builtins::exception_class_name(&name))?;
    let builtin = py.import("builtins").ok()?.getattr(native).ok()?;
    builtin.is(obj).then_some(native)
}

/// The C types `types` names whose objects pythonrs makes natively, keyed by the
/// name `type()` reports for them (`PyHost::type_name`), with their `types`
/// attribute. Every one is final in CPython (`Py_TPFLAGS_BASETYPE` unset), so
/// standing in for the CPython type never loses a subclass; `module`,
/// `SimpleNamespace` and the other subclassable ones stay CPython's.
const TYPES_MODULE_TYPES: &[(&str, &str)] = &[
    ("function", "FunctionType"),
    ("method", "MethodType"),
    ("builtin_function_or_method", "BuiltinFunctionType"),
    ("NoneType", "NoneType"),
    ("NotImplementedType", "NotImplementedType"),
    ("ellipsis", "EllipsisType"),
    ("frame", "FrameType"),
    ("code", "CodeType"),
    ("generator", "GeneratorType"),
    ("coroutine", "CoroutineType"),
    ("async_generator", "AsyncGeneratorType"),
    ("mappingproxy", "MappingProxyType"),
    ("method-wrapper", "MethodWrapperType"),
    ("wrapper_descriptor", "WrapperDescriptorType"),
    ("method_descriptor", "MethodDescriptorType"),
    ("classmethod_descriptor", "ClassMethodDescriptorType"),
    ("getset_descriptor", "GetSetDescriptorType"),
    ("member_descriptor", "MemberDescriptorType"),
];

/// The `types` attribute naming the CPython type of native name `name`.
fn types_module_type(name: &str) -> Option<&'static str> {
    TYPES_MODULE_TYPES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, attr)| *attr)
}

/// The CPython type a [`TYPES_MODULE_TYPES`] name stands for.
fn cpython_types_type<'py>(py: Python<'py>, name: &str) -> Result<Bound<'py, PyAny>, String> {
    let attr = types_module_type(name).ok_or_else(|| format!("no types type for '{name}'"))?;
    py.import("types")
        .and_then(|m| m.getattr(attr))
        .map_err(|e| e.to_string())
}

/// `types.FunctionType(code, globals, …)` and the other `TYPES_MODULE_TYPES`
/// pythonrs has no constructor for: the CPython type builds the object.
pub fn call_types_type(
    name: &str,
    args: Vec<Value>,
    kwargs: Vec<(String, Value)>,
) -> Result<Value, String> {
    if !init() {
        return Err(bridge_unavailable("types"));
    }
    Python::attach(|py| {
        let ty = cpython_types_type(py, name)?;
        invoke_bound(py, &ty, &args, &kwargs)
    })
}

/// The native type name standing for the CPython type object behind handle
/// `tid`, when pythonrs implements that type: a builtin (`list`) or one of
/// `TYPES_MODULE_TYPES` (`function`).
pub fn native_type_name(tid: u32) -> Option<&'static str> {
    Python::attach(|py| {
        let ty = fetch(py, tid).ok()?;
        native_builtin_type(py, &ty).or_else(|| native_types_module_type(py, &ty))
    })
}

/// The native name of `obj` when it IS one of [`TYPES_MODULE_TYPES`].
fn native_types_module_type(py: Python, obj: &Bound<PyAny>) -> Option<&'static str> {
    if !obj.is_instance_of::<pyo3::types::PyType>() {
        return None;
    }
    let name: String = obj.getattr("__name__").ok()?.extract().ok()?;
    let (native, attr) = TYPES_MODULE_TYPES.iter().find(|(n, _)| *n == name)?;
    let ty = py.import("types").ok()?.getattr(*attr).ok()?;
    ty.is(obj).then_some(*native)
}

/// The pythonrs value behind a proxy pyclass, if `obj` is one. Every proxy this
/// module hands to CPython holds the `Value` it stands for; this is the single
/// place that reads it back, so a proxy added later only has to be listed here.
fn unwrap_proxy(obj: &Bound<PyAny>) -> Option<Value> {
    if let Ok(c) = obj.cast::<PyrsCallable>() {
        return Some(c.borrow().target.clone());
    }
    if let Ok(c) = obj.cast::<PyrsIterator>() {
        return Some(c.borrow().target.clone());
    }
    if let Ok(c) = obj.cast::<PyrsInstance>() {
        return Some(c.borrow().target.clone());
    }
    if let Ok(c) = obj.cast::<PyrsFile>() {
        return Some(c.borrow().target.clone());
    }
    if let Ok(c) = obj.cast::<PyrsRedirectStream>() {
        return Some(c.borrow().target.clone());
    }
    None
}

fn unmarshal_seq<'py, I>(host: &mut PyHost, py: Python, items: I) -> Result<Vec<Value>, String>
where
    I: Iterator<Item = Bound<'py, PyAny>>,
{
    items.map(|it| py_to_value(host, py, &it)).collect()
}

// ── operations routed on a Foreign handle ────────────────────────────────────

/// A value reached THROUGH a bridged object — its attribute or its item.
///
/// A mutable container has to keep its identity here, where
/// [`py_to_value`] would copy it. That copy is right for a call RESULT (a fresh
/// object the caller owns, and arguments are written back by
/// [`writeback_mutated_args`]) and wrong for a reference into a live object:
/// `p.tags is p.tags` was `False` and `p.tags.append(3)` mutated a temporary
/// that was then discarded. Keeping the handle preserves identity and makes the
/// mutation land; the mutators, `len`, iteration, `in`, `repr`, and
/// subscripting all route back through this module.
///
/// Applies at every depth: `d.m['k'].append(2)` reaches the inner list through
/// [`get_item`] on an already-`Foreign` dict, so the item path needs the rule
/// as much as the attribute path.
///
/// Immutable containers (`tuple`, `frozenset`, `bytes`, `str`, scalars) still
/// cross by value — nothing can observe the difference, and operations on them
/// stay native.
fn reference_to_value(host: &mut PyHost, py: Python, obj: &Bound<PyAny>) -> Result<Value, String> {
    if obj.is_exact_instance_of::<PyList>()
        || obj.is_exact_instance_of::<PyDict>()
        || obj.is_exact_instance_of::<PySet>()
    {
        return Ok(host.alloc(PyObj::Foreign(store(obj.clone().unbind()))));
    }
    py_to_value(host, py, obj)
}

/// `foreign.name` — attribute access (submodules, functions, constants, …).
/// Whether the CPython object at handle `id`, found in a native class's
/// namespace, is a descriptor: `(has __get__, has __set__ or __delete__)` on
/// its TYPE, as `_PyObject_GenericGetAttrWithDict` asks (`functools.partialmethod`,
/// `functools.singledispatchmethod`).
pub fn foreign_descriptor_kind(id: u32) -> (bool, bool) {
    Python::attach(|py| {
        let Ok(obj) = fetch(py, id) else {
            return (false, false);
        };
        let ty = obj.get_type();
        let has = |n: &str| ty.hasattr(n).unwrap_or(false);
        (has("__get__"), has("__set__") || has("__delete__"))
    })
}

pub fn get_attr(host: &mut PyHost, id: u32, name: &str) -> Result<Value, String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        // The `traceback` entry points that report the exception being handled
        // are answered natively: CPython's own would see no exception (its
        // `sys.exc_info()` is empty) and no frames for a pythonrs exception.
        if native_traceback_entry(&obj, name) {
            return Ok(host.alloc(PyObj::Builtin(format!("traceback.{name}"))));
        }
        let attr = obj
            .getattr(name)
            .map_err(|e| pyerr_to_error_h(host, py, &e))?;
        reference_to_value(host, py, &attr)
    })
}

/// [`get_attr`] with the host borrow released while CPython looks the name
/// up: the lookup can run pythonrs code -- a `property` or `cached_property`
/// a class mirror carried over (a `@dataclass` with a property), or any other
/// descriptor whose accessor is a pythonrs callback -- and that code borrows
/// the host. Only the result is converted under the borrow.
pub fn get_attr_released(id: u32, name: &str) -> Result<Value, String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        if native_traceback_entry(&obj, name) {
            return Ok(with_host(|h| {
                h.alloc(PyObj::Builtin(format!("traceback.{name}")))
            }));
        }
        match obj.getattr(name) {
            Ok(attr) => with_host(|h| reference_to_value(h, py, &attr)),
            Err(e) => Err(with_host(|h| pyerr_to_error_h(h, py, &e))),
        }
    })
}

/// `dir(foreign)` — CPython's own `dir()` for a bridged object, so a module's
/// or an instance's real attribute list is what a caller sees. Returns an empty
/// list rather than an error if CPython declines: `dir()` never raises.
pub fn dir_names(id: u32) -> Vec<String> {
    Python::attach(|py| {
        let Ok(obj) = fetch(py, id) else {
            return Vec::new();
        };
        obj.dir()
            .ok()
            .map(|names| {
                names
                    .iter()
                    .filter_map(|n| n.extract::<String>().ok())
                    .collect()
            })
            .unwrap_or_default()
    })
}

/// `foreign.name = value` — set an attribute on a foreign (CPython) object, e.g.
/// `decimal.getcontext().prec = 6`.
pub fn set_attr(host: &mut PyHost, id: u32, name: &str, value: &Value) -> Result<(), String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        let v = value_to_py(host, py, value)?;
        obj.setattr(name, v)
            .map_err(|e| pyerr_to_error_h(host, py, &e))
    })
}

/// [`set_attr`] and [`del_attr`] with the host borrow released while CPython
/// stores or deletes, as [`get_attr_released`] reads: a property setter or
/// deleter carried over in a class mirror is a pythonrs callback.
pub fn set_attr_released(id: u32, name: &str, value: &Value) -> Result<(), String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        let v = with_host(|h| value_to_py(h, py, value))?;
        obj.setattr(name, v)
            .map_err(|e| with_host(|h| pyerr_to_error_h(h, py, &e)))
    })
}

pub fn del_attr_released(id: u32, name: &str) -> Result<(), String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        obj.delattr(name)
            .map_err(|e| with_host(|h| pyerr_to_error_h(h, py, &e)))
    })
}

/// `del foreign.name` — delete an attribute of a foreign (CPython) object.
pub fn del_attr(host: &mut PyHost, id: u32, name: &str) -> Result<(), String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        obj.delattr(name)
            .map_err(|e| pyerr_to_error_h(host, py, &e))
    })
}

/// `foreign(*args, **kwargs)` — call the foreign object.
///
/// The host borrow is dropped for the duration of the CPython call so a pythonrs
/// callback (a `PyrsCallable` passed as an argument) can re-enter the host.
pub fn call(id: u32, args: Vec<Value>, kwargs: Vec<(String, Value)>) -> Result<Value, String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        invoke_bound(py, &obj, &args, &kwargs)
    })
}

/// `traceback.extract_tb(tb)` for a pythonrs traceback: CPython's own
/// `StackSummary` of `FrameSummary` objects built from the frames' recorded
/// `(file, line, scope, caret columns)`, so `.format()`/`print()` of it draw the
/// same carets CPython would.
pub fn stack_summary(
    host: &mut PyHost,
    parts: &[crate::host::SummaryPart],
) -> Result<Value, String> {
    Python::attach(|py| {
        let tb = py
            .import("traceback")
            .map_err(|e| pyerr_to_error_h(host, py, &e))?;
        let frame_summary = tb
            .getattr("FrameSummary")
            .map_err(|e| pyerr_to_error_h(host, py, &e))?;
        let items = PyList::empty(py);
        for (file, line, name, extent) in parts {
            let kw = PyDict::new(py);
            let end_line = extent.map_or(*line, |at| at.end_line);
            kw.set_item("end_lineno", end_line)
                .map_err(|e| e.to_string())?;
            if let Some(at) = extent {
                kw.set_item("colno", at.start).map_err(|e| e.to_string())?;
                kw.set_item("end_colno", at.end)
                    .map_err(|e| e.to_string())?;
            }
            let fs = frame_summary
                .call((file.as_str(), *line, name.as_str()), Some(&kw))
                .map_err(|e| pyerr_to_error_h(host, py, &e))?;
            items.append(fs).map_err(|e| e.to_string())?;
        }
        let summary = tb
            .getattr("StackSummary")
            .and_then(|c| c.call_method1("from_list", (items,)))
            .map_err(|e| pyerr_to_error_h(host, py, &e))?;
        reference_to_value(host, py, &summary)
    })
}

/// CPython's "exception being handled" slot, held for the length of one call
/// into CPython (`PyErr_SetHandledException`, 3.11+). Looked up by name so the
/// bridge still links against the 3.9 floor; on an older CPython `enter`
/// reports `None` and nothing is set.
struct HandledException {
    previous: *mut pyo3::ffi::PyObject,
    set: unsafe extern "C" fn(*mut pyo3::ffi::PyObject),
}

impl HandledException {
    fn enter(exc: &Bound<PyAny>) -> Option<HandledException> {
        type Get = unsafe extern "C" fn() -> *mut pyo3::ffi::PyObject;
        type Set = unsafe extern "C" fn(*mut pyo3::ffi::PyObject);
        static FNS: OnceLock<Option<(usize, usize)>> = OnceLock::new();
        let fns = FNS.get_or_init(|| {
            // SAFETY: read-only symbol lookups on the global handle with
            // NUL-terminated names.
            let (get, set) = unsafe {
                (
                    libc::dlsym(libc::RTLD_DEFAULT, c"PyErr_GetHandledException".as_ptr()),
                    libc::dlsym(libc::RTLD_DEFAULT, c"PyErr_SetHandledException".as_ptr()),
                )
            };
            (!get.is_null() && !set.is_null()).then_some((get as usize, set as usize))
        });
        let (get, set) = (*fns)?;
        // SAFETY: both symbols are CPython's stable-ABI functions of these
        // exact signatures (3.11+); the interpreter is attached (we hold a
        // `Python` token's thread state) and `exc` is a live object.
        unsafe {
            let get: Get = std::mem::transmute(get);
            let set: Set = std::mem::transmute(set);
            let previous = get();
            set(exc.as_ptr());
            Some(HandledException { previous, set })
        }
    }
}

impl Drop for HandledException {
    fn drop(&mut self) {
        // SAFETY: restores the exception `enter` saved, then releases the
        // reference `PyErr_GetHandledException` returned.
        unsafe {
            (self.set)(self.previous);
            if !self.previous.is_null() {
                pyo3::ffi::Py_DECREF(self.previous);
            }
        }
    }
}

/// Whether `obj.name` is one of the `traceback` entry points pythonrs answers
/// itself (see [`get_attr`]).
fn native_traceback_entry(obj: &Bound<PyAny>, name: &str) -> bool {
    matches!(
        name,
        "format_exc"
            | "print_exc"
            | "format_exception"
            | "print_exception"
            | "format_tb"
            | "print_tb"
            | "extract_tb"
    ) && obj
        .getattr("__name__")
        .and_then(|n| n.extract::<String>())
        .is_ok_and(|n| n == "traceback")
}

/// `foreign.name(*args, **kwargs)` — call a method on the foreign object.
pub fn call_method(
    id: u32,
    name: &str,
    args: Vec<Value>,
    kwargs: Vec<(String, Value)>,
) -> Result<Value, String> {
    let native = Python::attach(|py| fetch(py, id).is_ok_and(|o| native_traceback_entry(&o, name)));
    if native {
        return crate::builtins::call_builtin_function(&format!("traceback.{name}"), args, kwargs);
    }
    call_method_cpython(id, name, args, kwargs)
}

/// [`call_method`] without the native `traceback` entry points: CPython's own
/// implementation of the method.
pub fn call_method_cpython(
    id: u32,
    name: &str,
    args: Vec<Value>,
    kwargs: Vec<(String, Value)>,
) -> Result<Value, String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        let method = obj.getattr(name).map_err(|e| pyerr_to_error(py, &e))?;
        invoke_bound(py, &method, &args, &kwargs)
    })
}

/// `format(foreign, spec)` — `PyObject_Format`, which looks `__format__` up on
/// `type(foreign)`. Reading `foreign.__format__` and calling it would bind the
/// INSTANCE method when `foreign` is itself a class: `format(Color)` for an
/// `Enum` class fetched the unbound `Enum.__format__` and called it with the
/// spec as `self`, raising `missing 1 required positional argument`, where
/// CPython runs `EnumType.__format__` and answers `<enum 'Color'>`.
pub fn format(id: u32, spec: &str) -> Result<String, String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        let spec = PyString::new(py, spec);
        // SAFETY: both pointers are live, GIL-bound objects; `PyObject_Format`
        // returns a new reference or NULL with an exception set.
        let out = unsafe {
            Bound::from_owned_ptr_or_err(
                py,
                pyo3::ffi::PyObject_Format(obj.as_ptr(), spec.as_ptr()),
            )
        }
        .map_err(|e| pyerr_to_error(py, &e))?;
        out.extract::<String>().map_err(|e| pyerr_to_error(py, &e))
    })
}

/// `T.__new__(*args, **kwargs)` for the builtin type `builtins.T`, looked up
/// and called on the CPython side, so neither the type nor its `__new__` is
/// marshalled back into the native type it would map to.
pub fn call_builtin_type_new(
    t: &str,
    args: Vec<Value>,
    kwargs: Vec<(String, Value)>,
) -> Result<Value, String> {
    if !init() {
        return Err(bridge_unavailable("builtins"));
    }
    Python::attach(|py| {
        let new = py
            .import("builtins")
            .and_then(|b| b.getattr(t))
            .and_then(|ty| ty.getattr("__new__"))
            .map_err(|e| pyerr_to_error(py, &e))?;
        invoke_bound(py, &new, &args, &kwargs)
    })
}

/// The `__warningregistry__` CPython keeps per module, held on the CPython
/// side by module name so `default`/`once`/`module` actions de-duplicate
/// across calls.
static WARN_REGISTRIES: OnceLock<Mutex<rustc_hash::FxHashMap<String, u32>>> = OnceLock::new();

/// `warnings.warn(message, category=None, stacklevel=1, source=None)` called
/// from pythonrs code. CPython's `_warnings.warn` locates the warning by
/// walking CPython frames, of which a pythonrs caller has none, so the call is
/// answered here as `warn` does it: the category from `get_category`, the
/// location from the pythonrs frame `stacklevel` out ([`PyHost::warning_context`]),
/// then `warnings.warn_explicit` with that module's registry. `None` when
/// `callable` is not `warnings.warn` or the call is not one this binds
/// (CPython then reports its own argument error).
fn warn_from_pythonrs(
    py: Python,
    callable: &Bound<PyAny>,
    args: &[Value],
    kwargs: &[(String, Value)],
) -> Option<Result<Value, String>> {
    let warnings = py.import("warnings").ok()?;
    if !callable.is(&warnings.getattr("warn").ok()?) {
        return None;
    }
    let names = ["message", "category", "stacklevel", "source"];
    if args.len() > names.len() {
        return None;
    }
    let mut slots: [Option<Value>; 4] = Default::default();
    for (slot, v) in slots.iter_mut().zip(args) {
        *slot = Some(v.clone());
    }
    for (k, v) in kwargs {
        let i = names.iter().position(|n| n == k)?;
        if slots[i].is_some() {
            return None;
        }
        slots[i] = Some(v.clone());
    }
    let [message, category, stacklevel, source] = slots;
    let message = message?;
    let stacklevel = match &stacklevel {
        None => 1,
        Some(v) => with_host(|h| h.as_int(v))?,
    };
    Some((|| {
        let location = warning_location(stacklevel);
        let to_py = |v: &Value| with_host(|h| value_to_py(h, py, v));
        let message = to_py(&message)?;
        let category = match &category {
            None | Some(Value::Undef) => None,
            Some(c) => Some(to_py(c)?),
        };
        let category = warning_category(py, &message, category)?;
        let source = match &source {
            Some(v) => to_py(v)?,
            None => py.None().into_bound(py),
        };
        warn_explicit_at(py, message, category, location, source)?;
        Ok(Value::Undef)
    })())
}

/// Where a warning `stacklevel` pythonrs frames out is shown, or CPython's
/// `<sys>:0` when the stack is not that deep.
fn warning_location(stacklevel: i64) -> (String, u32, String) {
    crate::host::try_with_host(|h| h.warning_context(stacklevel))
        .flatten()
        .unwrap_or_else(|| ("<sys>".into(), 0, "sys".into()))
}

/// `get_category`: a `Warning` instance's class, else `category` (a `Warning`
/// subclass), else `UserWarning`.
fn warning_category<'py>(
    py: Python<'py>,
    message: &Bound<'py, PyAny>,
    category: Option<Bound<'py, PyAny>>,
) -> Result<Bound<'py, PyAny>, String> {
    let warning = py.get_type::<pyo3::exceptions::PyWarning>();
    if message.is_instance(&warning).unwrap_or(false) {
        return Ok(message.get_type().into_any());
    }
    let Some(c) = category.filter(|c| !c.is_none()) else {
        return Ok(py.get_type::<pyo3::exceptions::PyUserWarning>().into_any());
    };
    let ok = c
        .cast::<pyo3::types::PyType>()
        .is_ok_and(|t| t.is_subclass(&warning).unwrap_or(false));
    if !ok {
        // 3.15 names a non-Warning CLASS as itself (`not class 'int'`) and any
        // other object by its type (`not 'int'`), both fully qualified.
        let fq = |t: &Bound<'_, pyo3::types::PyType>| {
            t.fully_qualified_name()
                .map(|n| n.to_string())
                .unwrap_or_default()
        };
        return Err(match c.cast::<pyo3::types::PyType>() {
            Ok(t) => format!(
                "TypeError: category must be a Warning subclass, not class '{}'",
                fq(t)
            ),
            Err(_) => format!(
                "TypeError: category must be a Warning subclass, not '{}'",
                fq(&c.get_type())
            ),
        });
    }
    Ok(c)
}

thread_local! {
    /// The address (`id()`) of the CPython frame the innermost running
    /// CPython-to-pythonrs callback was entered from, 0 for none: where a
    /// CPython frame walk that started below the callback crosses into
    /// pythonrs frames. [`run_for_cpython`] saves and restores it.
    static CALLBACK_FRAME: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// [`CALLBACK_FRAME`], for the `warnings.warn` of [`install_warn_hook`].
#[pyfunction]
fn _callback_frame() -> usize {
    CALLBACK_FRAME.get()
}

/// The pythonrs half of the `warnings.warn` installed by [`install_warn_hook`]:
/// a warning whose `stacklevel` reaches past the CPython frames, located
/// `stacklevel` pythonrs frames out.
#[pyfunction]
#[pyo3(signature = (message, category, stacklevel, source))]
fn _warn_native<'py>(
    py: Python<'py>,
    message: Bound<'py, PyAny>,
    category: Bound<'py, PyAny>,
    stacklevel: i64,
    source: Bound<'py, PyAny>,
) -> PyResult<()> {
    let category = warning_category(py, &message, Some(category)).map_err(|e| {
        pyo3::exceptions::PyTypeError::new_err(e.trim_start_matches("TypeError: ").to_string())
    })?;
    let (filename, lineno, module) = warning_location(stacklevel);
    let registry = warn_registry(py, &module).map_err(rs_err)?;
    py.import("warnings")?.getattr("warn_explicit")?.call1((
        message,
        category,
        filename,
        lineno,
        module,
        registry,
        py.None(),
        source,
    ))?;
    Ok(())
}

/// Replace CPython's `warnings.warn` with one that, when `stacklevel` walks
/// off the CPython frames (`warnings._deprecated`'s `stacklevel=3` called from
/// a pythonrs function, or any stdlib `warn(…, stacklevel=2)` whose caller is
/// pythonrs code), keeps counting through the pythonrs frame stack instead of
/// reporting `sys:1`, as `setup_context` would over one continuous stack. A
/// walk that stays inside CPython frames is CPython's own `warn`.
fn install_warn_hook() {
    // Best effort, as the other start-up hooks are: without it a deep
    // `stacklevel` from CPython code reads `sys:1`, as it did before.
    let _ = Python::attach(|py| -> PyResult<()> {
        let code = cr#"
import sys, warnings

def install(native_warn, callback_frame):
    orig = warnings.warn

    def warn(message, category=None, stacklevel=1, source=None, *, skip_file_prefixes=()):
        if skip_file_prefixes:
            # `warn` raises the level to 2 here; one more skips this frame.
            if type(stacklevel) is int:
                stacklevel = max(stacklevel, 2) + 1
            return orig(message, category, stacklevel, source,
                        skip_file_prefixes=skip_file_prefixes)
        if type(stacklevel) is not int:
            return orig(message, category, stacklevel, source)
        level = max(stacklevel, 1)
        stop = callback_frame()
        f = sys._getframe(0).f_back
        seen = 0
        while seen < level and f is not None and id(f) != stop:
            seen += 1
            f = f.f_back
        if seen < level:
            return native_warn(message, category, level - seen, source)
        return orig(message, category, level + 1, source)

    warn.__doc__ = orig.__doc__
    warnings.warn = warn
"#;
        let helper = PyModule::from_code(py, code, c"<pythonrs-warnings>", c"_pythonrs_warnings")?;
        helper.getattr("install")?.call1((
            wrap_pyfunction!(_warn_native, py)?,
            wrap_pyfunction!(_callback_frame, py)?,
        ))?;
        Ok(())
    });
}

/// Whether CPython module `name` has been imported since `installed` was last
/// asked about it, which then is set: the moment its hook goes in.
fn first_seen(py: Python, name: &str, installed: &AtomicBool) -> bool {
    if installed.load(Ordering::Relaxed) {
        return false;
    }
    let loaded = py
        .import("sys")
        .and_then(|s| s.getattr("modules"))
        .and_then(|m| m.contains(name))
        .unwrap_or(false);
    loaded && !installed.swap(true, Ordering::Relaxed)
}

/// Make `inspect.currentframe` and `inspect.stack` start at the pythonrs frame
/// that calls them, which has no CPython frame.
fn install_inspect_hook(py: Python) {
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if !first_seen(py, "inspect", &INSTALLED) {
        return;
    }
    let code = cr#"
import inspect

def install(getframe):
    def stack(context=1):
        return inspect.getouterframes(getframe(), context)
    stack.__doc__ = inspect.stack.__doc__
    inspect.currentframe = getframe
    inspect.stack = stack
"#;
    let _ = PyModule::from_code(py, code, c"<pythonrs-inspect>", c"_pythonrs_inspect").and_then(
        |helper| {
            helper
                .getattr("install")?
                .call1((wrap_pyfunction!(_native_frame, py)?,))
        },
    );
}

/// `sys._getframe(0)` of the pythonrs code that made the running call.
#[pyfunction]
fn _native_frame(py: Python) -> PyResult<Option<Py<PyAny>>> {
    with_host(|h| {
        h.current_frame_object(0)
            .map(|f| value_to_py(h, py, &f).map(|b| b.unbind()))
            .transpose()
    })
    .map_err(rs_err)
}

/// Make `logging`'s `findCaller` see pythonrs frames: a record's `funcName`,
/// `lineno` and `pathname` are the caller's, which has no CPython frame. The
/// walk starts as CPython's own and, where it would step out of the CPython
/// frames of the call, continues through the pythonrs stack. Installed once, by
/// the first import that brings `logging` in.
fn install_logging_hook(py: Python) {
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if !first_seen(py, "logging", &INSTALLED) {
        return;
    }
    let code = cr#"
import logging, sys

def install(callback_frame, native_caller):
    cls = logging.Logger
    orig = cls.findCaller
    internal = logging._is_internal_frame

    def findCaller(self, stack_info=False, stacklevel=1):
        f = sys._getframe(0)
        stop = callback_frame()
        level = stacklevel
        while level > 0:
            f = f.f_back
            if f is None or id(f) == stop:
                caller = native_caller(level)
                if caller is None:
                    break
                filename, lineno, name, stack = caller
                if stack_info:
                    sinfo = "Stack (most recent call last):\n" + stack.rstrip("\n")
                else:
                    sinfo = None
                return filename, lineno, name, sinfo
            if not internal(f):
                level -= 1
        return orig(self, stack_info, stacklevel)

    findCaller.__doc__ = orig.__doc__
    findCaller.__code__ = findCaller.__code__.replace(co_filename=logging._srcfile)
    cls.findCaller = findCaller
"#;
    let _ = PyModule::from_code(py, code, c"<pythonrs-logging>", c"_pythonrs_logging").and_then(
        |helper| {
            helper.getattr("install")?.call1((
                wrap_pyfunction!(_callback_frame, py)?,
                wrap_pyfunction!(_native_caller, py)?,
            ))
        },
    );
}

/// The pythonrs half of [`install_logging_hook`]: `(filename, line, scope,
/// stack text)` of the pythonrs frame `level` out from the call.
#[pyfunction]
fn _native_caller(level: usize) -> Option<(String, u32, String, String)> {
    let ((file, line, name), stack) =
        crate::host::try_with_host(|h| h.caller_frame(level)).flatten()?;
    Some((file, line, name, stack))
}

/// The `__warningregistry__` of pythonrs module `module` ([`WARN_REGISTRIES`]).
fn warn_registry<'py>(py: Python<'py>, module: &str) -> Result<Bound<'py, PyAny>, String> {
    let registry_id = {
        let mut map = WARN_REGISTRIES
            .get_or_init(|| Mutex::new(Default::default()))
            .lock()
            .map_err(|e| e.to_string())?;
        match map.get(module) {
            Some(&id) => id,
            None => {
                let id = store(pyo3::types::PyDict::new(py).into_any().unbind());
                map.insert(module.to_string(), id);
                id
            }
        }
    };
    fetch(py, registry_id)
}

/// `warnings.warn_explicit` for a warning located at `(filename, lineno,
/// module)`, with that module's registry.
fn warn_explicit_at<'py>(
    py: Python<'py>,
    message: Bound<'py, PyAny>,
    category: Bound<'py, PyAny>,
    (filename, lineno, module): (String, u32, String),
    source: Bound<'py, PyAny>,
) -> Result<(), String> {
    let registry = warn_registry(py, &module)?;
    py.import("warnings")
        .and_then(|w| w.getattr("warn_explicit"))
        .and_then(|f| {
            f.call1((
                message,
                category,
                filename,
                lineno,
                module,
                registry,
                py.None(),
                source,
            ))
        })
        .map_err(|e| pyerr_to_error(py, &e))?;
    Ok(())
}

/// A warning the runtime itself raises (`PyErr_WarnEx(category, msg, 1)`),
/// attributed to the pythonrs line now executing. `category` names a builtin
/// warning class.
pub fn warn_native(category: &str, msg: &str) -> Result<(), String> {
    if !init() {
        return Ok(());
    }
    Python::attach(|py| {
        let context = with_host(|h| h.warning_context(1));
        let location = context.unwrap_or_else(|| ("<sys>".into(), 0, "sys".into()));
        let category = py
            .import("builtins")
            .and_then(|b| b.getattr(category))
            .map_err(|e| pyerr_to_error(py, &e))?;
        let message = pyo3::types::PyString::new(py, msg).into_any();
        warn_explicit_at(py, message, category, location, py.None().into_bound(py))
    })
}

/// Marshal args (host borrow held only here, no user code runs), make the CPython
/// call (no host borrow — reverse callbacks are free to run), then marshal the
/// result back (fresh host borrow).
fn invoke_bound(
    py: Python,
    callable: &Bound<PyAny>,
    args: &[Value],
    kwargs: &[(String, Value)],
) -> Result<Value, String> {
    if let Some(r) = warn_from_pythonrs(py, callable, args, kwargs) {
        return r;
    }
    let traces = with_host(|h| WholeTraces::enter(py, h, args.iter().chain(&h.exc)));
    let marshalled = with_host(|h| {
        // One marshal for the whole call, so an object passed twice is one object.
        let _scope = MemoScope::enter(&TO_PY_MEMO);
        let marshalled = build_call_args(h, py, args, kwargs)?;
        Ok((marshalled, shared::begin_call(h, py)))
    });
    let ((arg_tuple, kw), containers) = match marshalled {
        Ok(marshalled) => marshalled,
        Err(e) => {
            traces.leave(false);
            return Err(e);
        }
    };
    // The exception pythonrs is handling is the one CPython's `sys.exc_info()`
    // reports for the duration of the call.
    let handled = with_host(|h| {
        h.exc
            .clone()
            .and_then(|e| exc_to_py(h, py, &e).ok().flatten())
    });
    let _handling = handled.as_ref().and_then(HandledException::enter);
    let result = callable.call(&arg_tuple, kw.as_ref());
    traces.leave(result.is_err());
    let result = match result {
        Ok(result) => result,
        Err(e) => {
            with_host(|h| {
                let _scope = MemoScope::enter(&FROM_PY_MEMO);
                shared::settle(h, py, &containers);
            });
            let raised = pyerr_to_error(py, &e);
            drop((e, arg_tuple, kw));
            shared::release(containers);
            return Err(raised);
        }
    };
    let value = with_host(|h| {
        // The call returned normally, so any exception that passed through a
        // pythonrs callback underneath it was handled on CPython's side: the
        // frames it unwound through belong to nobody now, and must not be
        // counted into the next exception's traceback.
        if h.error.is_none() {
            h.reset_traceback();
        }
        // Take over what the call did to the containers it was passed
        // (`heapq.heapify(lst)`, `random.shuffle(lst)`, `struct.pack_into(fmt,
        // buf, …)`); one that comes back in the result is the original.
        let _scope = MemoScope::enter(&FROM_PY_MEMO);
        shared::settle(h, py, &containers);
        call_result_to_value(h, py, &result, &arg_tuple, kw.as_ref())
    });
    drop((result, arg_tuple, kw));
    shared::release(containers);
    value
}

/// Marshal a call's result, keeping identity where the result is not fresh.
///
/// A call that hands back one of its own (by-value) arguments returns the
/// pythonrs original, which [`shared::settle`] has already updated.
/// Otherwise a mutable container is copied only when the call created it: one
/// that something else still holds (refcount above the result's own
/// reference) is a live object — `catch_warnings(record=True).__enter__()`
/// returns the list `warnings.warn` goes on appending to — and stays behind a
/// handle, like an attribute read ([`reference_to_value`]). The arguments'
/// own marshalled copies are excluded from that test: the argument tuple is
/// what holds them.
fn call_result_to_value(
    host: &mut PyHost,
    py: Python,
    result: &Bound<PyAny>,
    arg_tuple: &Bound<PyTuple>,
    kwargs: Option<&Bound<PyDict>>,
) -> Result<Value, String> {
    let is_arg = arg_tuple.iter().any(|a| a.is(result));
    let is_kwarg = kwargs.is_some_and(|d| d.values().iter().any(|v| v.is(result)));
    if !shared::is_paired(result)
        && !is_arg
        && !is_kwarg
        && unsafe { pyo3::ffi::Py_REFCNT(result.as_ptr()) } > 1
    {
        return reference_to_value(host, py, result);
    }
    py_to_value(host, py, result)
}

#[allow(clippy::type_complexity)]
fn build_call_args<'py>(
    host: &PyHost,
    py: Python<'py>,
    args: &[Value],
    kwargs: &[(String, Value)],
) -> Result<(Bound<'py, PyTuple>, Option<Bound<'py, PyDict>>), String> {
    let py_args = marshal_seq(host, py, args)?;
    let arg_tuple = PyTuple::new(py, py_args).map_err(|e| e.to_string())?;
    let kw = if kwargs.is_empty() {
        None
    } else {
        let d = PyDict::new(py);
        for (k, v) in kwargs {
            let pv = value_to_py(host, py, v)?;
            d.set_item(k.as_str(), pv).map_err(|e| e.to_string())?;
        }
        Some(d)
    };
    Ok((arg_tuple, kw))
}

// A fusevm-side callable (lambda / def / builtin / …) exposed to CPython so it
// can be used as a stdlib callback. `__call__` marshals the CPython arguments to
// pythonrs values, runs the callable on fusevm (no host borrow held here), and
// marshals the result back. (Plain `//`, not `///`: a doc comment would become
// the pyclass `__doc__` and leak as every wrapped callable's `__doc__`.)
// `dict` gives each proxy a `__dict__`, so CPython code can set attributes on it
// (`functools.update_wrapper` does `setattr(wrapper, '__module__', …)` and
// `wrapper.__dict__.update(...)`). Attributes it doesn't set fall through to
// `__getattr__`, which delegates the wrapped callable's dunders.
#[pyclass(dict)]
struct PyrsCallable {
    target: Value,
    // `__doc__` and `__module__` need their own slots. Every pyclass ALREADY
    // answers both from its type (`None` and `"builtins"`), so normal lookup
    // succeeds and `__getattr__` never fires for those two names —
    // `functools.wraps(f)` therefore copied `None` over the wrapped function's
    // docstring and `"builtins"` over its module. A getset pair intercepts both
    // directions: the getter delegates to the target until something assigns.
    // Every other function dunder (`__name__`, `__qualname__`, …) is absent
    // from the pyclass type and reaches `__getattr__` normally.
    doc: Option<Py<PyAny>>,
    module: Option<Py<PyAny>>,
}

/// `inspect.signature` of a pythonrs function or bound method crossing as a
/// callable proxy: an `inspect.Signature` built from the function's
/// `__code__`, `__defaults__`, `__kwdefaults__` and `__annotations__` the way
/// `inspect._signature_from_function` reads them (the code object itself
/// cannot cross). `None` for any other callable, which keeps CPython's own
/// path.
fn native_signature(py: Python, target: &Value) -> PyResult<Option<Py<PyAny>>> {
    let (func, bound) = match with_host(|h| h.get(target).cloned()) {
        // A `functools.wraps` wrapper's signature is that of what it wraps,
        // which `inspect` finds through `__wrapped__`.
        Some(PyObj::Func(_)) if crate::builtins::raw_getattr(target, "__wrapped__").is_ok() => {
            return Ok(None)
        }
        Some(PyObj::Func(_)) => (target.clone(), false),
        Some(PyObj::StaticMethod(f)) => return native_signature(py, &f),
        Some(PyObj::BoundMethod { func, .. })
            if with_host(|h| matches!(h.get(&func), Some(PyObj::Func(_)))) =>
        {
            (func, true)
        }
        _ => return Ok(None),
    };
    let read = |v: &Value, n: &str| crate::builtins::raw_getattr(v, n).map_err(rs_err);
    let code = read(&func, "__code__")?;
    let mut parts: Vec<Value> = Vec::new();
    for n in [
        "co_varnames",
        "co_argcount",
        "co_posonlyargcount",
        "co_kwonlyargcount",
        "co_flags",
    ] {
        parts.push(read(&code, n)?);
    }
    for n in ["__defaults__", "__kwdefaults__", "__annotations__"] {
        parts.push(read(&func, n)?);
    }
    let mut args: Vec<Bound<PyAny>> = Vec::new();
    for v in &parts {
        args.push(with_host(|h| value_to_py(h, py, v)).map_err(rs_err)?);
    }
    args.push(pyo3::types::PyBool::new(py, bound).to_owned().into_any());
    let make = mirror_helper(py)
        .map_err(rs_err)?
        .getattr("make_signature")?;
    Ok(Some(make.call1(PyTuple::new(py, args)?)?.unbind()))
}

#[pymethods]
impl PyrsCallable {
    /// The wrapped callable's `__doc__`, or whatever was last assigned here.
    #[getter(__doc__)]
    fn get_doc(&self, py: Python) -> PyResult<Py<PyAny>> {
        self.shadowed_dunder(py, self.doc.as_ref(), "__doc__")
    }

    /// `functools.update_wrapper` assigns `__doc__` directly; without a setter
    /// the getset descriptor would make that an `AttributeError`.
    #[setter(__doc__)]
    fn set_doc(&mut self, value: Py<PyAny>) {
        self.doc = Some(value);
    }

    /// The wrapped callable's `__module__` (`'__main__'` for a script-level
    /// `def`), not the pyclass's own `'builtins'`.
    #[getter(__module__)]
    fn get_module(&self, py: Python) -> PyResult<Py<PyAny>> {
        self.shadowed_dunder(py, self.module.as_ref(), "__module__")
    }

    #[setter(__module__)]
    fn set_module(&mut self, value: Py<PyAny>) {
        self.module = Some(value);
    }

    /// A pythonrs function reports `types.FunctionType` as its `__class__`, a
    /// method bound to one `types.MethodType`. `isinstance` falls back to
    /// `__class__` when the real type does not match (`object_isinstance`), so
    /// `inspect.isfunction`/`ismethod` — and everything built on them,
    /// `getsourcelines`, `getmembers(C, isfunction)` — recognize the proxy.
    #[getter(__class__)]
    fn get_class<'py>(slf: Bound<'py, Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let kind = with_host(|h| match h.get(&slf.borrow().target) {
            Some(PyObj::Func(_)) => Some("FunctionType"),
            Some(PyObj::BoundMethod { func, .. })
                if matches!(h.get(func), Some(PyObj::Func(_))) =>
            {
                Some("MethodType")
            }
            _ => None,
        });
        match kind {
            Some(name) => py.import("types")?.getattr(name),
            None => Ok(slf.get_type().into_any()),
        }
    }
    /// Delegate a missing attribute (function dunder like `__name__` /
    /// `__qualname__` / `__module__`) to the wrapped fusevm callable, so
    /// `functools.update_wrapper` can copy them off it. `__getattr__` runs only
    /// after normal lookup (including the instance `__dict__`) misses, so a
    /// wraps-assigned attribute wins over the delegate. A dunder the target
    /// lacks becomes `AttributeError` (which `update_wrapper` silently skips).
    fn __getattr__(&self, py: Python, name: String) -> PyResult<Py<PyAny>> {
        // Through the descriptor-aware read, outside the host borrow: a lazy
        // `__annotations__` runs user code, and its `NameError` must reach
        // CPython as itself rather than as a missing attribute.
        let outer = with_host(|h| h.exc.clone());
        if name == "__signature__" {
            if let Some(sig) = native_signature(py, &self.target)? {
                return Ok(sig);
            }
        }
        match crate::builtins::raw_getattr(&self.target, &name) {
            Ok(v) => with_host(|h| value_to_py(h, py, &v))
                .map(|b| b.unbind())
                .map_err(pyo3::exceptions::PyRuntimeError::new_err),
            Err(e) if !e.starts_with("AttributeError") => Err(call_err(e, outer)),
            Err(e) => Err(pyo3::exceptions::PyAttributeError::new_err(e)),
        }
    }

    /// Write an assigned attribute THROUGH to the wrapped pythonrs callable
    /// instead of into the proxy's own `__dict__`.
    ///
    /// `functools.wraps` is the case that forces this: it does
    /// `setattr(wrapper, '__name__' / '__qualname__' / '__doc__' / '__wrapped__',
    /// …)` and then RETURNS the wrapper. Stored on the proxy, every one of those
    /// assignments died with the proxy the moment the value crossed back — the
    /// decorated function kept its own `__name__` and had no `__wrapped__` at
    /// all. Writing through makes the mutation land on the object the caller
    /// actually keeps, which is what CPython's in-place semantics mean.
    ///
    /// A target that cannot hold attributes (a builtin) reports the host's
    /// AttributeError, exactly as assigning to `len.x` does in CPython.
    fn __setattr__(&self, py: Python, name: String, value: Bound<PyAny>) -> PyResult<()> {
        let v = with_host(|h| py_to_value(h, py, &value))
            .map_err(pyo3::exceptions::PyRuntimeError::new_err)?;
        with_host(|h| h.set_attr(&self.target, &name, v))
            .map_err(pyo3::exceptions::PyAttributeError::new_err)
    }

    /// Descriptor protocol: a pythonrs function stored in a CPython-built class
    /// (an `enum`/`dataclass`/`NamedTuple` method) binds `self` on instance
    /// access, and — because it now has `__get__` — CPython recognizes it as a
    /// method rather than a plain attribute (Enum's `_EnumDict` would otherwise
    /// make it a member). Class access (`obj is None`) yields the unbound proxy.
    fn __get__<'py>(
        slf: Bound<'py, Self>,
        py: Python<'py>,
        obj: Option<Bound<'py, PyAny>>,
        _owner: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        // `classmethod.__get__` binds the owner (or `type(obj)`), and
        // `staticmethod.__get__` binds nothing, on instance and class access alike.
        // Either binds the wrapped FUNCTION, as CPython's do: `C.s` is the plain
        // function and `C.c.__func__` the function itself.
        let kind = with_host(|h| match h.get(&slf.borrow().target) {
            Some(PyObj::ClassMethod(inner)) => Some((true, inner.clone())),
            Some(PyObj::StaticMethod(inner)) => Some((false, inner.clone())),
            _ => None,
        });
        match kind {
            Some((true, inner)) => {
                let cls = match (_owner, obj) {
                    (Some(owner), _) if !owner.is_none() => owner,
                    (_, Some(instance)) if !instance.is_none() => instance.get_type().into_any(),
                    _ => return Ok(slf.into_any()),
                };
                let func = with_host(|h| value_to_py(h, py, &inner)).map_err(rs_err)?;
                return py
                    .import("types")?
                    .getattr("MethodType")?
                    .call1((func, cls));
            }
            Some((false, inner)) => {
                return with_host(|h| value_to_py(h, py, &inner)).map_err(rs_err);
            }
            None => {}
        }
        match obj {
            Some(instance) if !instance.is_none() => py
                .import("types")?
                .getattr("MethodType")?
                .call1((slf, instance)),
            _ => Ok(slf.into_any()),
        }
    }

    /// How CPython pickles a callable: a function or builtin BY NAME — its
    /// qualified name, looked up again in its module on load (the proxy is the
    /// one object that lookup finds) — and a bound method as `getattr(obj,
    /// name)`, as `method.__reduce__` does.
    fn __reduce__(&self, py: Python) -> PyResult<Py<PyAny>> {
        let bound = with_host(|h| match h.get(&self.target) {
            Some(PyObj::BoundMethod { recv, func }) => Some((recv.clone(), func.clone())),
            _ => None,
        });
        if let Some((recv, func)) = bound {
            let name = run_for_cpython(|| crate::builtins::raw_getattr(&func, "__name__"))?;
            let getattr = py.import("builtins")?.getattr("getattr")?;
            let args = with_host(|h| -> Result<_, String> {
                Ok((value_to_py(h, py, &recv)?, value_to_py(h, py, &name)?))
            })
            .map_err(rs_err)?;
            return Ok((getattr, args).into_pyobject(py)?.into_any().unbind());
        }
        let qualname =
            run_for_cpython(|| crate::builtins::raw_getattr(&self.target, "__qualname__"))?;
        with_host(|h| value_to_py(h, py, &qualname))
            .map(|b| b.unbind())
            .map_err(rs_err)
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn __call__(
        &self,
        py: Python,
        args: &Bound<PyTuple>,
        kwargs: Option<&Bound<PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        call_native(py, &self.target, args, kwargs)
    }
}

/// Call pythonrs callable `target` for CPython code.
fn call_native(
    py: Python,
    target: &Value,
    args: &Bound<PyTuple>,
    kwargs: Option<&Bound<PyDict>>,
) -> PyResult<Py<PyAny>> {
    let _entry = crate::host::threads::Entry::new();
    // Marshal CPython args → pythonrs values (host borrow window).
    let mut containers = shared::Callback::default();
    let rs_args: Vec<Value> = with_host(|h| {
        args.iter()
            .map(|a| containers.argument(h, py, &a))
            .collect::<Result<_, _>>()
    })
    .map_err(rs_err)?;
    let rs_kwargs: Vec<(String, Value)> = match kwargs {
        None => Vec::new(),
        Some(d) => with_host(|h| {
            d.iter()
                .map(|(k, v)| {
                    let key = k.str().map_err(|e| e.to_string())?.to_string();
                    Ok((key, containers.argument(h, py, &v)?))
                })
                .collect::<Result<_, String>>()
        })
        .map_err(rs_err)?,
    };
    // Run the fusevm callable with NO host borrow held (invoke re-enters it).
    let result = run_for_cpython(|| crate::host::invoke(target, rs_args, rs_kwargs));
    // Marshal the result back to a CPython object (host borrow window).
    with_host(|h| {
        let _scope = MemoScope::enter(&TO_PY_MEMO);
        containers.end(h, py, result.as_ref().ok());
        let result = result?;
        value_to_py(h, py, &result)
            .map(|b| b.unbind())
            .map_err(rs_err)
    })
}

impl PyrsCallable {
    /// Read a dunder the pyclass type already shadows: the assigned override if
    /// there is one, else the wrapped callable's own value, else `None` (an
    /// `AttributeError` here would be wrong — CPython's every function has both
    /// `__doc__` and `__module__`).
    fn shadowed_dunder(
        &self,
        py: Python,
        override_value: Option<&Py<PyAny>>,
        name: &str,
    ) -> PyResult<Py<PyAny>> {
        if let Some(v) = override_value {
            return Ok(v.clone_ref(py));
        }
        match with_host(|h| h.get_attr(&self.target, name)) {
            Ok(v) => with_host(|h| value_to_py(h, py, &v))
                .map(|b| b.unbind())
                .map_err(pyo3::exceptions::PyRuntimeError::new_err),
            Err(_) => Ok(py.None()),
        }
    }
}

// A CPython iterator backed by a pythonrs lazy iterator (generator / zip / map /
// filter / enumerate / composite). `__next__` advances fusevm one step with NO
// host borrow held (`iter_step` manages its own borrows and may re-enter
// pythonrs), so CPython can consume `itertools.takewhile(pred, gen())` and the
// like without materializing an (possibly infinite) source. Plain `//` (not
// `///`) so the doc text doesn't become a leaking `__doc__`.
#[pyclass(subclass)]
struct PyrsIterator {
    target: Value,
}

// A pythonrs coroutine: what `asyncio` drives. A class of its own because
// `__await__` is found on the type, and a generator must not look awaitable.
#[pyclass(extends = PyrsIterator)]
struct PyrsCoroutine;

#[pymethods]
impl PyrsCoroutine {
    fn __await__(slf: Py<Self>) -> Py<Self> {
        slf
    }
}

// A pythonrs asynchronous generator. Its awaitables carry the operation they
// perform when driven.
#[pyclass(extends = PyrsIterator)]
struct PyrsAsyncGen;

#[pymethods]
impl PyrsAsyncGen {
    fn __aiter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __anext__(slf: PyRef<Self>) -> PyrsAsyncStep {
        PyrsAsyncStep::new(slf.as_super(), crate::host::AGenOp::Send(Value::Undef))
    }

    fn asend(slf: PyRef<Self>, py: Python, value: Bound<PyAny>) -> PyResult<PyrsAsyncStep> {
        let v = with_host(|h| py_to_value(h, py, &value)).map_err(rs_err)?;
        Ok(PyrsAsyncStep::new(
            slf.as_super(),
            crate::host::AGenOp::Send(v),
        ))
    }

    #[pyo3(signature = (*args))]
    fn athrow(slf: PyRef<Self>, py: Python, args: &Bound<PyTuple>) -> PyResult<PyrsAsyncStep> {
        let exc = pyexc_to_value(py, &normalize_throw_args(py, args)?)?;
        Ok(PyrsAsyncStep::new(
            slf.as_super(),
            crate::host::AGenOp::Throw(exc),
        ))
    }

    fn aclose(slf: PyRef<Self>) -> PyrsAsyncStep {
        PyrsAsyncStep::new(slf.as_super(), crate::host::AGenOp::Close)
    }
}

// The awaitable of one `__anext__`/`asend`/`athrow`/`aclose`: driven, it runs
// the generator's body until it produces a value or ends, passing whatever the
// body awaits up to the driver meanwhile (`async_gen_asend_iternext`,
// `Objects/genobject.c`).
#[pyclass]
struct PyrsAsyncStep {
    target: Value,
    /// The queued operation, until the first step performs it.
    op: Option<crate::host::AGenOp>,
    closing: bool,
}

impl PyrsAsyncStep {
    fn new(agen: &PyrsIterator, op: crate::host::AGenOp) -> PyrsAsyncStep {
        PyrsAsyncStep {
            target: agen.target.clone(),
            closing: matches!(op, crate::host::AGenOp::Close),
            op: Some(op),
        }
    }

    fn advance(&self, py: Python, op: crate::host::AGenOp) -> PyResult<Py<PyAny>> {
        use crate::host::{gen_resume, gen_throw, AGenOp};
        let _entry = crate::host::threads::Entry::new();
        let agen = PyrsIterator {
            target: self.target.clone(),
        };
        let outer = with_host(|h| h.exc.clone());
        let stepped = match op {
            AGenOp::Send(v) => gen_resume(&self.target, v),
            AGenOp::Throw(exc) => gen_throw(&self.target, exc),
            AGenOp::Close if !crate::host::gen_started(&self.target) => {
                with_host(|h| h.close_unstarted_gen(&self.target));
                Ok(None)
            }
            AGenOp::Close => {
                let exit = with_host(|h| {
                    h.alloc(PyObj::Exception {
                        class: "GeneratorExit".into(),
                        args: vec![],
                    })
                });
                gen_throw(&self.target, exit)
            }
        };
        match stepped {
            Ok(Some(v)) => {
                let awaited = crate::host::cur_gen_awaiting(&self.target);
                let v = with_host(|h| value_to_py(h, py, &v))
                    .map_err(rs_err)?
                    .unbind();
                if awaited {
                    Ok(v)
                } else if self.closing {
                    Err(pyo3::exceptions::PyRuntimeError::new_err(
                        "async generator ignored GeneratorExit",
                    ))
                } else {
                    Err(pyo3::exceptions::PyStopIteration::new_err((v,)))
                }
            }
            Ok(None) if self.closing => Err(pyo3::exceptions::PyStopIteration::new_err(())),
            Ok(None) => Err(pyo3::exceptions::PyStopAsyncIteration::new_err(())),
            Err(e)
                if self.closing
                    && (e.starts_with("GeneratorExit") || e.starts_with("StopAsyncIteration")) =>
            {
                hand_off_error(outer);
                Err(pyo3::exceptions::PyStopIteration::new_err(()))
            }
            Err(e) => Err(agen.body_err(e, outer)),
        }
    }
}

#[pymethods]
impl PyrsAsyncStep {
    fn __await__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __iter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __next__(&mut self, py: Python) -> PyResult<Py<PyAny>> {
        self.send(py, None)
    }

    #[pyo3(signature = (value = None))]
    fn send(&mut self, py: Python, value: Option<Bound<PyAny>>) -> PyResult<Py<PyAny>> {
        let op = match (self.op.take(), value) {
            (Some(op), _) => op,
            (None, None) => crate::host::AGenOp::Send(Value::Undef),
            (None, Some(v)) => {
                let v = with_host(|h| py_to_value(h, py, &v)).map_err(rs_err)?;
                crate::host::AGenOp::Send(v)
            }
        };
        self.advance(py, op)
    }

    #[pyo3(signature = (*args))]
    fn throw(&mut self, py: Python, args: &Bound<PyTuple>) -> PyResult<Py<PyAny>> {
        self.op = None;
        let exc = pyexc_to_value(py, &normalize_throw_args(py, args)?)?;
        self.advance(py, crate::host::AGenOp::Throw(exc))
    }

    fn close(&mut self) {
        self.op = None;
    }
}

/// The iterator `await v` drives when `v` is a CPython object: what its type's
/// `__await__` returns (`_PyCoro_GetAwaitableIter`). `None` for a native value.
pub fn awaitable_iter(v: &Value) -> Option<Result<Value, String>> {
    let id = with_host(|h| match h.get(v) {
        Some(PyObj::Foreign(id)) => Some(*id),
        _ => None,
    })?;
    Some(Python::attach(|py| {
        let obj = fetch(py, id)?;
        let Ok(method) = obj.get_type().getattr("__await__") else {
            let name = obj.get_type().name().map_err(|e| e.to_string())?;
            return Err(format!("TypeError: '{name}' object can't be awaited"));
        };
        let it = method.call1((obj,)).map_err(|e| pyerr_to_error(py, &e))?;
        with_host(|h| py_to_value(h, py, &it))
    }))
}

/// Resume the CPython iterator at `id` that a native `yield from`/`await`
/// delegates to: `next(it)`, or `it.send(value)` for a value other than `None`.
pub fn delegate_send(id: u32, value: Value) -> Result<crate::host::SubStep, String> {
    Python::attach(|py| {
        let it = fetch(py, id)?;
        let r = if matches!(value, Value::Undef) {
            it.call_method0("__next__")
        } else {
            let v = with_host(|h| value_to_py(h, py, &value))?;
            it.call_method1("send", (v,))
        };
        delegate_step(py, r)
    })
}

/// Throw `exc` into the CPython iterator at `id`; one without a `throw` leaves
/// it to be raised in the delegating frame.
pub fn delegate_throw(id: u32, exc: &Value) -> Result<crate::host::SubStep, String> {
    Python::attach(|py| {
        let it = fetch(py, id)?;
        let throw = match it.getattr("throw") {
            Ok(t) => t,
            Err(_) => return Err(crate::host::raise_value(exc).unwrap_or_else(|e| e)),
        };
        let e = match exc_value_to_pyerr(exc) {
            Some(e) => e.into_value(py).into_bound(py).into_any(),
            None => with_host(|h| value_to_py(h, py, exc))?,
        };
        delegate_step(py, throw.call1((e,)))
    })
}

/// Close the CPython iterator at `id`, if it can be.
pub fn delegate_close(id: u32) {
    Python::attach(|py| {
        if let Ok(close) =
            fetch(py, id).and_then(|it| it.getattr("close").map_err(|e| e.to_string()))
        {
            let _ = close.call0();
        }
    });
}

/// A resumed CPython iterator's outcome: `StopIteration` carries its result.
fn delegate_step(py: Python, r: PyResult<Bound<PyAny>>) -> Result<crate::host::SubStep, String> {
    match r {
        Ok(v) => with_host(|h| py_to_value(h, py, &v)).map(crate::host::SubStep::Yield),
        Err(e) if e.is_instance_of::<pyo3::exceptions::PyStopIteration>(py) => {
            let v = e.value(py).getattr("value").map_err(|e| e.to_string())?;
            with_host(|h| py_to_value(h, py, &v)).map(crate::host::SubStep::Return)
        }
        Err(e) => Err(pyerr_to_error(py, &e)),
    }
}

#[pymethods]
impl PyrsIterator {
    /// The type `types` gives a generator, a coroutine or an asynchronous
    /// generator, so that `inspect.iscoroutine` and the ABCs, which fall back
    /// to `__class__`, tell them apart.
    #[getter(__class__)]
    fn get_class<'py>(slf: Bound<'py, Self>, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        use crate::host::GenKind;
        let kind = with_host(|h| h.gen_kind(&slf.borrow().target));
        let name = match kind {
            Some(GenKind::Generator) => "GeneratorType",
            Some(GenKind::Coroutine) => "CoroutineType",
            Some(GenKind::AsyncGen) => "AsyncGeneratorType",
            None => return Ok(slf.get_type().into_any()),
        };
        py.import("types")?.getattr(name)
    }

    /// Whatever else the native object answers (`__name__`, `cr_code`, …).
    fn __getattr__(&self, py: Python, name: String) -> PyResult<Py<PyAny>> {
        match crate::builtins::raw_getattr(&self.target, &name) {
            Ok(v) => with_host(|h| value_to_py(h, py, &v))
                .map(|b| b.unbind())
                .map_err(rs_err),
            Err(e) => Err(rs_err_typed(e)),
        }
    }

    fn __repr__(&self) -> String {
        crate::host::repr_of(&self.target)
    }

    fn __iter__(slf: PyRef<Self>) -> PyRef<Self> {
        slf
    }

    /// `operator.length_hint` and the constructors that presize ask this.
    fn __length_hint__(&self, py: Python) -> PyResult<Py<PyAny>> {
        match crate::builtins::iterator_length_hint(&self.target).map_err(rs_err_typed)? {
            Value::Int(n) => Ok(PyInt::new(py, n).into_any().unbind()),
            _ => Ok(py.NotImplemented()),
        }
    }

    fn __next__(&self, py: Python) -> PyResult<Option<Py<PyAny>>> {
        let _entry = crate::host::threads::Entry::new();
        // A coroutine's result, or a generator's, travels in `StopIteration`.
        if with_host(|h| h.gen_kind(&self.target)).is_some() {
            let outer = with_host(|h| h.exc.clone());
            let step = crate::host::gen_resume(&self.target, Value::Undef);
            return self.finish_step(py, step, outer).map(Some);
        }
        match crate::host::iter_step(&self.target).map_err(rs_err_typed)? {
            // `None` from `__next__` raises `StopIteration` in pyo3.
            None => Ok(None),
            Some(v) => with_host(|h| value_to_py(h, py, &v))
                .map(|b| Some(b.unbind()))
                .map_err(rs_err),
        }
    }

    // The generator's introspection attributes, which `inspect.getgeneratorstate`
    // (and so `asyncio`, `contextlib` debugging helpers) reads off whatever it
    // is handed.
    #[getter]
    fn gi_running(&self) -> PyResult<bool> {
        self.require_generator("gi_running")?;
        Ok(with_host(|h| h.gen_state(&self.target)).is_some_and(|(_, running, _)| running))
    }

    #[getter]
    fn gi_suspended(&self) -> PyResult<bool> {
        self.require_generator("gi_suspended")?;
        Ok(with_host(|h| h.gen_state(&self.target)).is_some_and(|(_, _, suspended)| suspended))
    }

    /// `GEN_CREATED`/`GEN_RUNNING`/`GEN_SUSPENDED`/`GEN_CLOSED` — the 3.15
    /// attribute `inspect.getgeneratorstate` returns directly.
    #[getter]
    fn gi_state(&self) -> PyResult<String> {
        self.state_attr("gi_state")
    }

    /// `inspect.getcoroutinestate` reads this off a coroutine.
    #[getter]
    fn cr_state(&self) -> PyResult<String> {
        self.state_attr("cr_state")
    }

    #[getter]
    fn ag_state(&self) -> PyResult<String> {
        self.state_attr("ag_state")
    }

    /// `None` once the generator has finished; else a frame stand-in with the
    /// two fields `inspect` reads (`f_lasti` is `-1` until the first resume).
    #[getter]
    fn gi_frame(&self, py: Python) -> PyResult<Py<PyAny>> {
        self.require_generator("gi_frame")?;
        let Some((_, done, line)) = with_host(|h| h.gen_frame_info(&self.target)) else {
            return Ok(py.None());
        };
        if done {
            return Ok(py.None());
        }
        let started = crate::host::gen_started(&self.target);
        let kwargs = PyDict::new(py);
        kwargs.set_item("f_lasti", if started { 0 } else { -1 })?;
        kwargs.set_item("f_lineno", line)?;
        py.import("types")?
            .getattr("SimpleNamespace")?
            .call((), Some(&kwargs))
            .map(|o| o.unbind())
    }

    #[getter]
    fn gi_yieldfrom(&self, py: Python) -> Py<PyAny> {
        py.None()
    }

    // `gen.send(value)` — resume the wrapped pythonrs generator with `value`.
    // The stdlib drives a generator this way whenever it owns the pull side:
    // `contextlib.contextmanager`'s `__enter__` is `next(self.gen)`, and any
    // coroutine-style helper sends into it.
    #[pyo3(signature = (value = None))]
    fn send(&self, py: Python, value: Option<Bound<'_, PyAny>>) -> PyResult<Py<PyAny>> {
        let _entry = crate::host::threads::Entry::new();
        self.require_generator("send")?;
        let sent = match value {
            None => Value::Undef,
            Some(v) => with_host(|h| py_to_value(h, py, &v)).map_err(rs_err)?,
        };
        if !crate::host::gen_started(&self.target) && !matches!(sent, Value::Undef) {
            return Err(pyo3::exceptions::PyTypeError::new_err(
                "can't send non-None value to a just-started generator",
            ));
        }
        let outer = with_host(|h| h.exc.clone());
        self.finish_step(py, crate::host::gen_resume(&self.target, sent), outer)
    }

    // `gen.throw(exc)` / the legacy `gen.throw(type, value, tb)` — raise `exc` at
    // the generator's current `yield`. This is the whole mechanism behind
    // `@contextlib.contextmanager`: `_GeneratorContextManager.__exit__` throws
    // the body's exception into the generator so a `try/except` around the
    // `yield` can handle it, and reads `StopIteration` back as "suppressed".
    // Without it a `with cm():` block that raised died with `AttributeError:
    // 'builtins.PyrsIterator' object has no attribute 'throw'`.
    #[pyo3(signature = (*args))]
    fn throw(&self, py: Python, args: &Bound<'_, PyTuple>) -> PyResult<Py<PyAny>> {
        let _entry = crate::host::threads::Entry::new();
        self.require_generator("throw")?;
        let exc = normalize_throw_args(py, args)?;
        let exc_v = pyexc_to_value(py, &exc)?;
        let outer = with_host(|h| h.exc.clone());
        self.finish_step(py, crate::host::gen_throw(&self.target, exc_v), outer)
    }

    // `gen.close()` — throw `GeneratorExit` in and require the body to finish.
    // `contextlib.closing(gen)` and `ExitStack` both call it, as does CPython's
    // own generator finalization.
    fn close(&self) -> PyResult<()> {
        let _entry = crate::host::threads::Entry::new();
        self.require_generator("close")?;
        if with_host(|h| h.close_unstarted_gen(&self.target)) {
            return Ok(());
        }
        let outer = with_host(|h| h.exc.clone());
        let ge = with_host(|h| {
            h.alloc(PyObj::Exception {
                class: "GeneratorExit".into(),
                args: vec![],
            })
        });
        match crate::host::gen_throw(&self.target, ge) {
            Ok(Some(_)) => {
                hand_off_error(outer);
                Err(pyo3::exceptions::PyRuntimeError::new_err(
                    "generator ignored GeneratorExit",
                ))
            }
            Ok(None) => Ok(()),
            // `GeneratorExit` (or a clean `StopIteration`) reaching the top is the
            // normal outcome of `close()`; CPython swallows both.
            Err(e) if e.contains("GeneratorExit") || e.contains("StopIteration") => {
                hand_off_error(outer);
                Ok(())
            }
            Err(e) => Err(self.body_err(e, outer)),
        }
    }
}

impl PyrsIterator {
    /// The CPython exception for an error raised by the wrapped generator's body,
    /// taken from the parked exception OBJECT when there is one (so `args` — and
    /// therefore `str(exc)` — survive the crossing) and from the error string
    /// otherwise. Clears the pythonrs-side error last: ownership moves to CPython.
    fn body_err(&self, e: String, outer: Option<Value>) -> pyo3::PyErr {
        if let Some(exc) = crate::host::gen_pending_exc(&self.target) {
            with_host(|h| h.exc = Some(exc));
        }
        call_err(e, outer)
    }

    /// `send`/`throw`/`close` exist on CPython generators only. A pythonrs `zip`/
    /// `map`/`filter`/`enumerate` object reaches CPython through the same wrapper,
    /// and asking one for `.throw` must raise `AttributeError` exactly as it does
    /// on the real `zip` object.
    fn require_generator(&self, name: &str) -> PyResult<()> {
        if with_host(|h| matches!(h.get(&self.target), Some(PyObj::Generator { .. }))) {
            return Ok(());
        }
        Err(pyo3::exceptions::PyAttributeError::new_err(format!(
            "'{}' object has no attribute '{name}'",
            with_host(|h| h.type_name(&self.target))
        )))
    }

    /// A `gi_state`/`cr_state`/`ag_state` read, answered by the host, which
    /// refuses the prefix that does not match the wrapped object's kind.
    fn state_attr(&self, name: &str) -> PyResult<String> {
        self.require_generator(name)?;
        match with_host(|h| h.get_attr(&self.target, name).map(|v| h.as_str(&v))) {
            Ok(Some(s)) => Ok(s),
            Ok(None) => Err(pyo3::exceptions::PyAttributeError::new_err(
                name.to_string(),
            )),
            Err(e) => Err(pyo3::exceptions::PyAttributeError::new_err(
                e.strip_prefix("AttributeError: ").unwrap_or(&e).to_string(),
            )),
        }
    }

    /// Shared tail of `send`/`throw`: a yielded value crosses back, an exhausted
    /// generator becomes `StopIteration(return_value)`, and a body exception
    /// becomes the CPython exception of the same class.
    fn finish_step(
        &self,
        py: Python,
        step: Result<Option<Value>, String>,
        outer: Option<Value>,
    ) -> PyResult<Py<PyAny>> {
        match step {
            Ok(Some(v)) => with_host(|h| value_to_py(h, py, &v))
                .map(|b| b.unbind())
                .map_err(rs_err),
            Ok(None) => {
                let ret = crate::host::coro_return_value(&self.target);
                let arg = match ret {
                    Value::Undef => None,
                    v => Some(with_host(|h| value_to_py(h, py, &v)).map_err(rs_err)?),
                };
                Err(match arg {
                    Some(a) => pyo3::exceptions::PyStopIteration::new_err((a.unbind(),)),
                    None => pyo3::exceptions::PyStopIteration::new_err(()),
                })
            }
            Err(e) => Err(self.body_err(e, outer)),
        }
    }
}

/// Normalize `throw`'s argument forms to a single CPython exception INSTANCE:
/// `throw(instance)` (the only form CPython's own stdlib uses since 3.13) and the
/// legacy `throw(type[, value[, tb]])`.
fn normalize_throw_args<'py>(
    py: Python<'py>,
    args: &Bound<'py, PyTuple>,
) -> PyResult<Bound<'py, PyAny>> {
    let first = args.get_item(0).map_err(|_| {
        pyo3::exceptions::PyTypeError::new_err("throw() takes at least 1 argument (0 given)")
    })?;
    let base_exc = py.get_type::<pyo3::exceptions::PyBaseException>();
    // `throw(SomeError, ...)`: instantiate unless arg 1 already is an instance.
    let is_exc_class = first
        .cast::<pyo3::types::PyType>()
        .ok()
        .map(|t| t.is_subclass(&base_exc).unwrap_or(false))
        .unwrap_or(false);
    if is_exc_class {
        let second = args.get_item(1).ok().filter(|v| !v.is_none());
        return match second {
            Some(v) if v.is_instance(&first)? => Ok(v),
            Some(v) if v.is_instance_of::<PyTuple>() => first.call1(v.cast::<PyTuple>()?.clone()),
            Some(v) => first.call1((v,)),
            None => first.call0(),
        };
    }
    if !first.is_instance(&base_exc)? {
        return Err(pyo3::exceptions::PyTypeError::new_err(
            "exceptions must derive from BaseException",
        ));
    }
    Ok(first)
}

/// `raise obj` for a CPython object held at `id`: an exception instance is
/// raised as the pythonrs exception it is paired with (see `exc_to_py`), an
/// exception class is instantiated first (`raise struct.error`), and anything
/// else is CPython's `TypeError`.
pub fn raised_foreign(id: u32) -> Result<Value, String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        let exc = if is_exception_type(py, &obj) {
            obj.call0().map_err(|e| pyerr_to_error(py, &e))?
        } else {
            obj
        };
        let base_exc = py.get_type::<pyo3::exceptions::PyBaseException>();
        if !exc.is_instance(&base_exc).unwrap_or(false) {
            return Err(crate::host::type_error(
                "exceptions must derive from BaseException",
            ));
        }
        pyexc_to_value(py, &exc).map_err(|e| e.to_string())
    })
}

/// CPython's own rendering of the frames the exception at ffi handle `handle`
/// passed through on the CPython side — `traceback.format_tb` over its
/// `__traceback__` — or `None` when it has none.
pub fn traceback_text(handle: u32) -> Option<String> {
    Python::attach(|py| {
        let exc = fetch(py, handle).ok()?;
        let tb = exc
            .getattr("__traceback__")
            .ok()
            .filter(|tb| !tb.is_none())?;
        format_tb_text(py, &tb)
    })
}

/// `traceback.format_tb(tb)` joined, or, while the uncaught-exception report
/// is being coloured ([`crate::tbcolor`]), the same frames formatted with
/// `colorize=True` as `sys.excepthook` formats them (3.13+; an interpreter
/// whose `StackSummary.format` takes no `colorize` gives the plain text).
fn format_tb_text(py: Python, tb: &Bound<PyAny>) -> Option<String> {
    let traceback = py.import("traceback").ok()?;
    if crate::tbcolor::enabled() {
        let kwargs = PyDict::new(py);
        let coloured = kwargs
            .set_item("colorize", true)
            .and_then(|_| traceback.getattr("walk_tb")?.call1((tb,)))
            .and_then(|frames| {
                traceback
                    .getattr("StackSummary")?
                    .call_method1("extract", (frames,))
            })
            .and_then(|summary| summary.call_method("format", (), Some(&kwargs)))
            .and_then(|lines| lines.extract::<Vec<String>>());
        if let Ok(lines) = coloured {
            return Some(without_mirror_frames(lines));
        }
    }
    let lines: Vec<String> = traceback
        .getattr("format_tb")
        .and_then(|f| f.call1((tb,)))
        .ok()?
        .extract()
        .ok()?;
    Some(without_mirror_frames(lines))
}

/// Whether the CPython object at ffi handle `id` is a traceback.
pub fn is_traceback(id: u32) -> bool {
    Python::attach(|py| fetch(py, id).is_ok_and(|o| o.is_instance_of::<pyo3::types::PyTraceback>()))
}

/// The ffi handle of the `__traceback__` of the CPython exception at `handle`.
pub fn traceback_handle(handle: u32) -> Option<u32> {
    Python::attach(|py| {
        let tb = own_traceback(&fetch(py, handle).ok()?).ok()?;
        (!tb.is_none()).then(|| store(tb.unbind()))
    })
}

/// `traceback.format_tb` of the CPython traceback at ffi handle `handle`.
pub fn traceback_lines(handle: u32) -> Vec<String> {
    Python::attach(|py| {
        fetch(py, handle)
            .ok()
            .and_then(|tb| {
                py.import("traceback")
                    .and_then(|m| m.call_method1("format_tb", (tb,)))
                    .and_then(|lines| lines.extract())
                    .ok()
            })
            .unwrap_or_default()
    })
}

/// `traceback.extract_tb` of the CPython traceback at ffi handle `handle`, as
/// the parts a native `StackSummary` is built from.
pub fn traceback_summary(handle: u32) -> Vec<crate::host::SummaryPart> {
    let read = |py: Python| -> PyResult<Vec<crate::host::SummaryPart>> {
        let tb = fetch(py, handle).map_err(rs_err)?;
        py.import("traceback")?
            .call_method1("extract_tb", (tb,))?
            .try_iter()?
            .map(|frame| {
                let frame = frame?;
                let col = |name| frame.getattr(name)?.extract::<Option<u32>>();
                let extent = (|| {
                    Some(crate::host::Extent {
                        start: col("colno").ok()??,
                        end_line: col("end_lineno").ok()??,
                        end: col("end_colno").ok()??,
                    })
                })();
                Ok((
                    frame.getattr("filename")?.extract()?,
                    col("lineno")?.unwrap_or(0),
                    frame.getattr("name")?.extract()?,
                    extent,
                ))
            })
            .collect()
    };
    Python::attach(|py| read(py).unwrap_or_default())
}

/// The formatted frames joined, less those of the `_pyrs_mirror` helper
/// ([`mirror_helper`]). A mirror's metaclass `__call__` is a pythonrs
/// implementation detail standing between CPython code and the native class it
/// constructs (`P()` on a `@dataclass` class), not a frame of the program, so a
/// traceback through it reads as CPython's: the caller's frame, then the error.
/// Each entry `format_tb` returns is one frame, its `File "…"` line first.
fn without_mirror_frames(lines: Vec<String>) -> String {
    lines
        .into_iter()
        .filter(|entry| {
            let head = entry.lines().next().unwrap_or("");
            !(head.trim_start().starts_with("File") && head.contains("_pyrs_mirror.py"))
        })
        .collect()
}

/// CPython's rendering (`traceback.format_tb`) of the traceback chain at ffi
/// handle `handle` — the CPython frames an exception passed through between
/// two pythonrs frames (see [`crate::host::TbEntry::CPython`]).
pub fn traceback_segment_text(handle: u32) -> Option<String> {
    Python::attach(|py| {
        let tb = fetch(py, handle).ok()?;
        format_tb_text(py, &tb)
    })
}

/// The name a traceback's last line gives the type of the CPython exception at
/// ffi handle `handle`: `module.qualname`, without a `builtins` or `__main__`
/// module (`traceback.TracebackException.format_exception_only`).
pub fn exception_type_name(handle: u32) -> Option<String> {
    Python::attach(|py| {
        let ty = fetch(py, handle).ok()?.get_type();
        let qualname: String = ty.getattr("__qualname__").ok()?.extract().ok()?;
        let module: Option<String> = ty.getattr("__module__").ok().and_then(|m| m.extract().ok());
        Some(match module {
            Some(m) if m != "builtins" && m != "__main__" => format!("{m}.{qualname}"),
            _ => qualname,
        })
    })
}

/// A CPython exception instance as the pythonrs exception value a fusevm
/// `except` clause can match. The type's `__mro__` is registered first so a
/// pythonrs `except ValueError` catches a thrown `json.JSONDecodeError`.
fn pyexc_to_value(py: Python, exc: &Bound<PyAny>) -> PyResult<Value> {
    if let Some(v) = with_host(|h| paired_exception(h, exc)) {
        return Ok(v);
    }
    let ty = exc.get_type();
    let class = ty
        .name()
        .map(|n| n.to_string())
        .unwrap_or_else(|_| "Exception".into());
    let mut bases: Vec<String> = Vec::new();
    if let Ok(mro) = ty.getattr("__mro__") {
        if let Ok(seq) = mro.try_iter() {
            for c in seq.flatten() {
                if let Ok(n) = c.getattr("__name__").and_then(|n| n.extract::<String>()) {
                    bases.push(n);
                }
            }
        }
    }
    let args: Vec<Bound<PyAny>> = match exc.getattr("args").and_then(|a| a.try_iter()) {
        Ok(it) => it.flatten().collect(),
        Err(_) => Vec::new(),
    };
    with_host(|h| {
        if !bases.is_empty() {
            h.foreign_exc_bases.insert(class.clone(), bases);
        }
        let args = args
            .iter()
            .map(|a| py_to_value(h, py, a))
            .collect::<Result<Vec<_>, _>>()?;
        let v = h.alloc(PyObj::Exception { class, args });
        pair_exception(h, &v, exc, store(exc.clone().unbind()), true);
        Ok::<Value, String>(v)
    })
    .map_err(rs_err)
}

/// A pythonrs exception OBJECT as the CPython exception it crosses as (see
/// [`exc_to_py`]). `None` when the value is not an exception or cannot cross —
/// the caller then falls back to parsing the terse error string.
fn exc_value_to_pyerr(v: &Value) -> Option<pyo3::PyErr> {
    Python::attach(|py| {
        let exc = with_host(|h| exc_to_py(h, py, v)).ok()??;
        Some(pyo3::PyErr::from_value(exc))
    })
}

/// Map a pythonrs error raised by USER CODE running under a CPython caller to the
/// CPython exception of the same class.
///
/// Every wrapper used to answer `PyRuntimeError(e)`, so a `raise KeyError(k)` or a
/// failed `assertEqual` arrived on the CPython side as
/// `RuntimeError: KeyError: 'k'`. Anything that branches on the class was then
/// wrong: `unittest` reported a failed assertion as an ERROR rather than a FAIL,
/// and a caller's `except KeyError` did not fire at all.
///
/// Same two steps as [`PyrsCallable::body_err`], which already did this for
/// generator bodies: rebuild from the live exception object when it is the one
/// that just propagated (its class must head the error string, so a stale `h.exc`
/// from an earlier caught exception cannot claim this failure), else parse the
/// class out of pythonrs's terse `"Class: message"` rendering.
fn call_err(e: String, outer: Option<Value>) -> pyo3::PyErr {
    with_host(|h| h.adopt_returned_exception(&e));
    let pending = with_host(|h| h.exc.clone());
    let class = pending.as_ref().and_then(|v| {
        with_host(|h| match h.get(v) {
            Some(PyObj::Exception { class, .. }) => Some(class.clone()),
            Some(PyObj::Instance(i)) if h.class_is_exception(&i.class) => Some(h.type_name(v)),
            _ => None,
        })
    });
    let from_value = match class {
        Some(c) if e == c || e.starts_with(&format!("{c}: ")) => {
            let err = pending.as_ref().and_then(exc_value_to_pyerr);
            // The frames it unwound through are now in the CPython exception's
            // traceback; keep them with the pythonrs object too, so it carries
            // them if CPython hands it straight back.
            if err.is_some() {
                if let Some(Value::Obj(id)) = &pending {
                    with_host(|h| {
                        let tb: Vec<crate::host::TbEntry> =
                            h.traceback.iter().rev().cloned().collect();
                        h.exc_tb.insert(*id, tb);
                    });
                }
            }
            err
        }
        _ => None,
    };
    // An exception CPython itself raised, whose pythonrs rendering is `e`: it
    // crosses back as that same object, with the pythonrs frames it has
    // unwound through placed ahead of the ones CPython recorded.
    let from_value = from_value.or_else(|| {
        let handle = with_host(|h| h.cpython_raised_for_err(&e))?;
        Python::attach(|py| {
            let exc = fetch(py, handle).ok()?;
            let tail = own_traceback(&exc).ok()?;
            set_traceback(py, &exc, with_host(|h| h.unwound_frames()), Some(tail));
            Some(pyo3::PyErr::from_value(exc))
        })
    });
    let err = from_value.unwrap_or_else(|| {
        // Built from the error string alone: its frames go on as a CPython
        // traceback of their own.
        let err = rs_err_typed(e);
        let spec = with_host(|h| h.unwound_frames());
        Python::attach(|py| set_traceback(py, err.value(py).as_any(), spec, None));
        err
    });
    // Whatever frames it unwound through travelled with it.
    with_host(|h| h.reset_traceback());
    hand_off_error(outer);
    err
}

/// Run pythonrs code on behalf of a CPython caller: an error it raises leaves
/// as the CPython exception of its class ([`call_err`]).
/// The CPython frame that made the call is recorded for the duration
/// ([`CALLBACK_FRAME`]).
fn run_for_cpython<T>(f: impl FnOnce() -> Result<T, String>) -> PyResult<T> {
    let _entry = crate::host::threads::Entry::new();
    let outer = with_host(|h| h.exc.clone());
    // SAFETY: every caller is a pymethod, so the GIL is held; the borrowed
    // frame pointer is kept only as an address to compare against.
    let frame = unsafe { pyo3::ffi::PyEval_GetFrame() } as usize;
    let outer_frame = CALLBACK_FRAME.replace(frame);
    let result = f();
    CALLBACK_FRAME.set(outer_frame);
    result.map_err(|e| call_err(e, outer))
}

/// Drop the pythonrs-side error state once its exception has been handed to
/// CPython as a `PyErr`. Ownership moves with it: leaving `h.error` set would
/// make the next fusevm step abort on an exception CPython is already carrying.
/// The exception the pythonrs side was HANDLING when CPython called in
/// (`outer`) is handled again: the error belonged to the callee, and a bare
/// `raise` in the handler that called out — the one a `with` statement
/// re-raises through after `__exit__` declines — must still find its own.
fn hand_off_error(outer: Option<Value>) {
    with_host(|h| {
        h.error = None;
        h.exc = outer;
    });
}

// A CPython view of a pythonrs instance: attribute/item access, comparison,
// hashing, and repr/str route back to the fusevm object, so an instance can be
// passed into a CPython call (`operator.attrgetter("x")(obj)`, `sorted(objs,
// key=itemgetter(0))`, a custom `json.dumps` default). Each host call runs with
// no host borrow held (CPython invokes these outside the marshalling window).
#[pyclass(subclass)]
struct PyrsInstance {
    target: Value,
}

#[pymethods]
impl PyrsInstance {
    /// The object's class as CPython sees it — the class's mirror — so
    /// `pickle`'s `obj.__class__ is cls` check, `isinstance` against the
    /// mirror and `type(obj).__name__`-style reporting through `__class__`
    /// all name the program's class rather than the proxy type.
    #[getter(__class__)]
    fn get_class(&self, py: Python) -> PyResult<Py<PyAny>> {
        let class = with_host(|h| h.get_attr(&self.target, "__class__")).map_err(rs_err)?;
        with_host(|h| value_to_py(h, py, &class))
            .map(|b| b.unbind())
            .map_err(rs_err)
    }

    /// `obj.__reduce_ex__(protocol)` as the native object answers it — the
    /// class's own `__reduce_ex__`/`__reduce__`/`__getstate__` or `object`'s —
    /// so `pickle` and `copyreg` serialize the program's object, with its
    /// class crossing as the mirror `__class__` names.
    fn __reduce_ex__(&self, py: Python, protocol: Bound<PyAny>) -> PyResult<Py<PyAny>> {
        let protocol = with_host(|h| py_to_value(h, py, &protocol)).map_err(rs_err)?;
        let r = run_for_cpython(|| {
            crate::host::call_method(&self.target, "__reduce_ex__", vec![protocol], vec![])
        })?;
        with_host(|h| value_to_py(h, py, &r))
            .map(|b| b.unbind())
            .map_err(rs_err)
    }

    fn __reduce__(&self, py: Python) -> PyResult<Py<PyAny>> {
        let r = run_for_cpython(|| {
            crate::host::call_method(&self.target, "__reduce__", vec![], vec![])
        })?;
        with_host(|h| value_to_py(h, py, &r))
            .map(|b| b.unbind())
            .map_err(rs_err)
    }

    /// An attribute CPython code assigns lands on the native object.
    fn __setattr__(&self, py: Python, name: String, value: Bound<PyAny>) -> PyResult<()> {
        let v = with_host(|h| py_to_value(h, py, &value)).map_err(rs_err)?;
        let name_v = with_host(|h| h.new_str(name));
        run_for_cpython(|| {
            crate::builtins::call_builtin_function(
                "setattr",
                vec![self.target.clone(), name_v, v],
                vec![],
            )
        })
        .map(|_| ())
    }

    fn __delattr__(&self, name: String) -> PyResult<()> {
        let name_v = with_host(|h| h.new_str(name));
        run_for_cpython(|| {
            crate::builtins::call_builtin_function(
                "delattr",
                vec![self.target.clone(), name_v],
                vec![],
            )
        })
        .map(|_| ())
    }

    fn __getattr__(&self, py: Python, name: String) -> PyResult<Py<PyAny>> {
        match with_host(|h| h.get_attr(&self.target, &name)) {
            Ok(v) => with_host(|h| value_to_py(h, py, &v))
                .map(|b| b.unbind())
                .map_err(pyo3::exceptions::PyRuntimeError::new_err),
            Err(e) => {
                // The signature of an object with a `__call__` is that method's.
                if name == "__signature__" {
                    if let Ok(call) = with_host(|h| h.get_attr(&self.target, "__call__")) {
                        if let Some(sig) = native_signature(py, &call)? {
                            return Ok(sig);
                        }
                    }
                }
                Err(pyo3::exceptions::PyAttributeError::new_err(e))
            }
        }
    }

    fn __getitem__(&self, py: Python, key: Bound<PyAny>) -> PyResult<Py<PyAny>> {
        let to_pyerr = |e: String| pyo3::exceptions::PyRuntimeError::new_err(e);
        let key_v = with_host(|h| py_to_value(h, py, &key)).map_err(to_pyerr)?;
        let r = run_for_cpython(|| {
            crate::host::call_method(&self.target, "__getitem__", vec![key_v], vec![])
        })?;
        with_host(|h| value_to_py(h, py, &r))
            .map(|b| b.unbind())
            .map_err(to_pyerr)
    }

    /// `obj[k] = v` from CPython (`pickle`'s `SETITEMS` filling a dict
    /// subclass) runs the native `__setitem__`.
    fn __setitem__(&self, py: Python, key: Bound<PyAny>, value: Bound<PyAny>) -> PyResult<()> {
        let to_pyerr = |e: String| pyo3::exceptions::PyRuntimeError::new_err(e);
        let key_v = with_host(|h| py_to_value(h, py, &key)).map_err(to_pyerr)?;
        let val_v = with_host(|h| py_to_value(h, py, &value)).map_err(to_pyerr)?;
        run_for_cpython(|| {
            crate::host::call_method(&self.target, "__setitem__", vec![key_v, val_v], vec![])
        })
        .map(|_| ())
    }

    fn __delitem__(&self, py: Python, key: Bound<PyAny>) -> PyResult<()> {
        let to_pyerr = |e: String| pyo3::exceptions::PyRuntimeError::new_err(e);
        let key_v = with_host(|h| py_to_value(h, py, &key)).map_err(to_pyerr)?;
        run_for_cpython(|| {
            crate::host::call_method(&self.target, "__delitem__", vec![key_v], vec![])
        })
        .map(|_| ())
    }

    fn __richcmp__(
        &self,
        py: Python,
        other: Bound<PyAny>,
        op: pyo3::pyclass::CompareOp,
    ) -> PyResult<Py<PyAny>> {
        use fusevm::NumOp;
        let to_pyerr = |e: String| pyo3::exceptions::PyRuntimeError::new_err(e);
        let other_v = with_host(|h| py_to_value(h, py, &other)).map_err(to_pyerr)?;
        let numop = match op {
            pyo3::pyclass::CompareOp::Lt => NumOp::Lt,
            pyo3::pyclass::CompareOp::Le => NumOp::Le,
            pyo3::pyclass::CompareOp::Eq => NumOp::Eq,
            pyo3::pyclass::CompareOp::Ne => NumOp::Ne,
            pyo3::pyclass::CompareOp::Gt => NumOp::Gt,
            pyo3::pyclass::CompareOp::Ge => NumOp::Ge,
        };
        let r = run_for_cpython(|| crate::builtins::numeric_hook(numop, &self.target, &other_v))?;
        with_host(|h| value_to_py(h, py, &r))
            .map(|b| b.unbind())
            .map_err(to_pyerr)
    }

    fn __hash__(&self) -> PyResult<isize> {
        with_host(|h| h.to_key(&self.target))
            .map(|k| crate::builtins::hash_key(&k) as isize)
            .map_err(pyo3::exceptions::PyTypeError::new_err)
    }

    fn __repr__(&self) -> PyResult<String> {
        run_for_cpython(|| crate::builtins::py_repr(&self.target))
    }

    fn __str__(&self) -> PyResult<String> {
        run_for_cpython(|| crate::builtins::py_str(&self.target))
    }
}

// A [`PyrsInstance`] whose class defines `__call__`, so CPython code that takes
// a callable (`json.dumps(default=obj)`, `executor.submit(obj)`) can call it,
// and `callable()` answers no for every other instance.
#[pyclass(extends = PyrsInstance)]
struct PyrsCallInstance;

#[pymethods]
impl PyrsCallInstance {
    #[pyo3(signature = (*args, **kwargs))]
    fn __call__(
        slf: PyRef<Self>,
        py: Python,
        args: &Bound<PyTuple>,
        kwargs: Option<&Bound<PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let target = slf.as_super().target.clone();
        call_native(py, &target, args, kwargs)
    }
}

// Both slots: a class that defines `__index__` and `__call__`.
#[pyclass(extends = PyrsIndexInstance)]
struct PyrsIndexCallInstance;

#[pymethods]
impl PyrsIndexCallInstance {
    #[pyo3(signature = (*args, **kwargs))]
    fn __call__(
        slf: PyRef<Self>,
        py: Python,
        args: &Bound<PyTuple>,
        kwargs: Option<&Bound<PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let target = slf.as_super().as_super().target.clone();
        call_native(py, &target, args, kwargs)
    }
}

// A [`PyrsInstance`] whose class defines `__index__`: the one slot CPython
// reads to take an object as an integer. The method runs on the fusevm side
// and its result is checked as CPython's `PyNumber_Index` checks it.
#[pyclass(extends = PyrsInstance, subclass)]
struct PyrsIndexInstance;

#[pymethods]
impl PyrsIndexInstance {
    fn __index__(slf: PyRef<Self>, py: Python) -> PyResult<Py<PyAny>> {
        let target = slf.as_super().target.clone();
        let r = run_for_cpython(|| crate::builtins::index_dunder(&target))?
            // The class lost `__index__` after the object crossed.
            .ok_or_else(|| {
                let tn = with_host(|h| h.type_name(&target));
                pyo3::exceptions::PyTypeError::new_err(format!(
                    "'{tn}' object cannot be interpreted as an integer"
                ))
            })?;
        with_host(|h| value_to_py(h, py, &r))
            .map(|b| b.unbind())
            .map_err(rs_err)
    }
}

// A CPython file-like view of a pythonrs `open()` handle, so a native file can
// be handed to a stdlib call that reads or writes it (`json.dump(cfg, f)`,
// `csv.writer(f)`, `csv.DictReader(f)`, `shutil.copyfileobj`). Every method
// routes back to the same `file_method` the interpreter uses, with no host
// borrow held (CPython calls these outside the marshalling window). Plain `//`
// so the doc text doesn't become a leaking `__doc__`.
// The binary layer under the embedded interpreter's `sys.stdout`/`sys.stderr`
// (see `route_std_streams`): every byte its write-through `TextIOWrapper` hands
// down goes into pythonrs's own stream, so both interpreters share one buffer.
// It answers the probes `TextIOWrapper` and stream users make of a buffer
// (`readable`/`writable`/`seekable`/`closed`/`fileno`/`isatty`/`name`).
#[pyclass]
struct PyrsStdStream {
    stream: crate::stdio::Stream,
}

impl PyrsStdStream {
    fn fd(&self) -> i32 {
        match self.stream {
            crate::stdio::Stream::Stdout => 1,
            crate::stdio::Stream::Stderr => 2,
        }
    }
}

#[pymethods]
impl PyrsStdStream {
    fn write(&self, data: &[u8]) -> usize {
        crate::stdio::write_bytes(self.stream, data);
        data.len()
    }

    fn flush(&self) {
        crate::stdio::flush(self.stream);
    }

    fn close(&self) {
        self.flush();
    }

    fn fileno(&self) -> i32 {
        self.fd()
    }

    fn isatty(&self) -> bool {
        // SAFETY: `isatty` only queries the descriptor.
        unsafe { libc::isatty(self.fd()) == 1 }
    }

    fn readable(&self) -> bool {
        false
    }

    fn writable(&self) -> bool {
        true
    }

    fn seekable(&self) -> bool {
        false
    }

    #[getter]
    fn closed(&self) -> bool {
        false
    }

    #[getter]
    fn name(&self) -> &'static str {
        match self.stream {
            crate::stdio::Stream::Stdout => "<stdout>",
            crate::stdio::Stream::Stderr => "<stderr>",
        }
    }
}

// The embedded interpreter's `sys.stdout`/`sys.stderr` while pythonrs has it
// redirected to one of its own values (`redirect_stdout(writer)`,
// `sys.stdout = writer`): a text stream whose writes go to that value. It is
// bound to the host that owns the value — a write from another thread, after
// that host was reset, or while it is mid-borrow (CPython printing during a
// marshalling window) goes to the native stream instead of resolving the
// value against the wrong heap.
#[pyclass]
struct PyrsRedirectStream {
    target: Value,
    stderr: bool,
    thread: std::thread::ThreadId,
    generation: u64,
}

impl PyrsRedirectStream {
    fn usable(&self) -> bool {
        std::thread::current().id() == self.thread
            && crate::host::try_with_host(|h| h.generation == self.generation).unwrap_or(false)
    }

    fn native(&self) -> crate::stdio::Stream {
        if self.stderr {
            crate::stdio::Stream::Stderr
        } else {
            crate::stdio::Stream::Stdout
        }
    }
}

#[pymethods]
impl PyrsRedirectStream {
    fn write(&self, text: &str) -> PyResult<usize> {
        if self.usable() {
            run_for_cpython(|| crate::host::write_to_stream(&self.target, text))?;
        } else {
            crate::stdio::write_bytes(self.native(), text.as_bytes());
        }
        Ok(text.chars().count())
    }

    // A target with only `write` is a valid stream and has nothing to flush.
    fn flush(&self) -> PyResult<()> {
        if !self.usable() {
            crate::stdio::flush(self.native());
            return Ok(());
        }
        if with_host(|h| h.get_attr(&self.target, "flush")).is_ok() {
            run_for_cpython(|| crate::host::call_method(&self.target, "flush", vec![], vec![]))?;
        }
        Ok(())
    }

    // Everything else a stream user reads (`encoding`, `getvalue`, `isatty`)
    // is the target's own attribute.
    fn __getattr__(&self, py: Python, name: String) -> PyResult<Py<PyAny>> {
        if !self.usable() {
            return Err(pyo3::exceptions::PyAttributeError::new_err(name));
        }
        let v = with_host(|h| h.get_attr(&self.target, &name)).map_err(rs_err_typed)?;
        with_host(|h| value_to_py(h, py, &v))
            .map(|b| b.unbind())
            .map_err(rs_err)
    }
}

#[pyclass]
struct PyrsFile {
    target: Value,
}

impl PyrsFile {
    /// Call one file method on the wrapped handle and marshal the result back.
    fn call(&self, py: Python, name: &str, args: Vec<Value>) -> PyResult<Py<PyAny>> {
        let r = run_for_cpython(|| crate::host::call_method(&self.target, name, args, vec![]))?;
        with_host(|h| value_to_py(h, py, &r))
            .map(|b| b.unbind())
            .map_err(rs_err)
    }
}

#[pymethods]
impl PyrsFile {
    #[pyo3(signature = (size=None))]
    fn read(&self, py: Python, size: Option<i64>) -> PyResult<Py<PyAny>> {
        self.call(py, "read", vec![size.map_or(Value::Undef, Value::Int)])
    }

    fn readline(&self, py: Python) -> PyResult<Py<PyAny>> {
        self.call(py, "readline", vec![])
    }

    fn readlines(&self, py: Python) -> PyResult<Py<PyAny>> {
        self.call(py, "readlines", vec![])
    }

    fn write(&self, py: Python, data: Bound<PyAny>) -> PyResult<Py<PyAny>> {
        let v = with_host(|h| py_to_value(h, py, &data)).map_err(rs_err)?;
        self.call(py, "write", vec![v])
    }

    fn writelines(&self, py: Python, lines: Bound<PyAny>) -> PyResult<Py<PyAny>> {
        let v = with_host(|h| py_to_value(h, py, &lines)).map_err(rs_err)?;
        self.call(py, "writelines", vec![v])
    }

    fn flush(&self, py: Python) -> PyResult<Py<PyAny>> {
        self.call(py, "flush", vec![])
    }

    fn close(&self, py: Python) -> PyResult<Py<PyAny>> {
        self.call(py, "close", vec![])
    }

    fn tell(&self, py: Python) -> PyResult<Py<PyAny>> {
        self.call(py, "tell", vec![])
    }

    #[pyo3(signature = (offset, whence=0))]
    fn seek(&self, py: Python, offset: i64, whence: i64) -> PyResult<Py<PyAny>> {
        self.call(py, "seek", vec![Value::Int(offset), Value::Int(whence)])
    }

    fn fileno(&self, py: Python) -> PyResult<Py<PyAny>> {
        self.call(py, "fileno", vec![])
    }

    fn readable(&self, py: Python) -> PyResult<Py<PyAny>> {
        self.call(py, "readable", vec![])
    }

    fn writable(&self, py: Python) -> PyResult<Py<PyAny>> {
        self.call(py, "writable", vec![])
    }

    fn seekable(&self, py: Python) -> PyResult<Py<PyAny>> {
        self.call(py, "seekable", vec![])
    }

    fn isatty(&self, py: Python) -> PyResult<Py<PyAny>> {
        self.call(py, "isatty", vec![])
    }

    #[getter]
    fn name(&self, py: Python) -> PyResult<Py<PyAny>> {
        self.attr(py, "name")
    }

    #[getter]
    fn mode(&self, py: Python) -> PyResult<Py<PyAny>> {
        self.attr(py, "mode")
    }

    #[getter]
    fn closed(&self, py: Python) -> PyResult<Py<PyAny>> {
        self.attr(py, "closed")
    }

    #[getter]
    fn encoding(&self, py: Python) -> PyResult<Py<PyAny>> {
        self.attr(py, "encoding")
    }

    #[getter]
    fn newlines(&self, py: Python) -> PyResult<Py<PyAny>> {
        self.attr(py, "newlines")
    }

    fn __iter__(slf: PyRef<Self>) -> PyRef<Self> {
        slf
    }

    // Line iteration for `csv.reader(f)` / `csv.DictReader(f)`: an empty line
    // from `readline` is EOF, which pyo3 turns into `StopIteration`.
    fn __next__(&self, py: Python) -> PyResult<Option<Py<PyAny>>> {
        let line =
            crate::host::call_method(&self.target, "readline", vec![], vec![]).map_err(rs_err)?;
        let text = with_host(|h| h.str_of(&line));
        if text.is_empty() {
            return Ok(None);
        }
        with_host(|h| value_to_py(h, py, &line))
            .map(|b| Some(b.unbind()))
            .map_err(rs_err)
    }

    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    #[pyo3(signature = (*_args))]
    fn __exit__(&self, py: Python, _args: &Bound<PyTuple>) -> PyResult<bool> {
        self.call(py, "close", vec![])?;
        Ok(false)
    }

    fn __repr__(&self) -> PyResult<String> {
        crate::builtins::py_repr(&self.target).map_err(rs_err)
    }
}

impl PyrsFile {
    /// Read one data attribute (`name`/`mode`/`closed`/…) off the handle.
    fn attr(&self, py: Python, name: &str) -> PyResult<Py<PyAny>> {
        let v = with_host(|h| h.get_attr(&self.target, name)).map_err(rs_err)?;
        with_host(|h| value_to_py(h, py, &v))
            .map(|b| b.unbind())
            .map_err(rs_err)
    }
}

/// A pythonrs-side error string as the CPython exception a stdlib caller sees.
fn rs_err(e: String) -> pyo3::PyErr {
    pyo3::exceptions::PyRuntimeError::new_err(e)
}

/// Like [`rs_err`], but preserves the exception CLASS carried in pythonrs's terse
/// `"Class: message"` error string by reconstructing the real builtin exception.
///
/// The class is what the stdlib branches on: `contextlib`'s `__exit__` reads a
/// `StopIteration` out of `gen.throw` as "the body's exception was suppressed"
/// and anything else as "re-raise", so collapsing every pythonrs error to
/// `RuntimeError` (what [`rs_err`] does) turns a handled `with` block into an
/// unhandled `RuntimeError`. Falls back to `RuntimeError` for a class CPython
/// has no builtin for — a user-defined exception has no CPython counterpart to
/// rebuild, and inventing one would let `except SomeUserError` match on the
/// CPython side by name alone.
fn rs_err_typed(e: String) -> pyo3::PyErr {
    let (class, msg) = match e.split_once(": ") {
        Some((c, m)) => (c, m),
        None => (e.as_str(), ""),
    };
    // A class name is a bare identifier; anything else is a plain message.
    if class.is_empty() || !class.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return rs_err(e);
    }
    Python::attach(|py| {
        let Ok(ty) = py.import("builtins").and_then(|m| m.getattr(class)) else {
            return rs_err(e.clone());
        };
        let is_exc = ty
            .cast::<pyo3::types::PyType>()
            .ok()
            .map(|t| {
                t.is_subclass(&py.get_type::<pyo3::exceptions::PyBaseException>())
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if !is_exc {
            return rs_err(e.clone());
        }
        let built = if msg.is_empty() {
            ty.call0()
        } else {
            ty.call1((msg,))
        };
        match built {
            Ok(obj) => pyo3::PyErr::from_value(obj),
            Err(_) => rs_err(e.clone()),
        }
    })
}

/// `foreign[idx]`.
pub fn get_item(host: &mut PyHost, id: u32, idx: &Value) -> Result<Value, String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        let key = value_to_py(host, py, idx)?;
        let item = obj
            .get_item(key)
            .map_err(|e| pyerr_to_error_h(host, py, &e))?;
        reference_to_value(host, py, &item)
    })
}

/// [`get_item`] for the borrow-free path: the caller must NOT hold the host
/// borrow, so a `Foreign` object whose `__getitem__` is a pythonrs method can
/// re-enter. Key and result marshal under fresh short borrows.
pub fn get_item_cb(id: u32, idx: &Value) -> Result<Value, String> {
    Python::attach(|py| {
        let key = with_host(|h| value_to_py(h, py, idx))?;
        let obj = fetch(py, id)?;
        let item = obj.get_item(key).map_err(|e| pyerr_to_error(py, &e))?;
        with_host(|h| reference_to_value(h, py, &item))
    })
}

/// `foreign[idx] = value` — routed to CPython's own `__setitem__`, so a
/// mutable container held behind a handle (see [`get_attr`]) is assignable
/// through it and the mutation lands on the real object.
pub fn set_item(host: &mut PyHost, id: u32, idx: &Value, val: &Value) -> Result<(), String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        let key = value_to_py(host, py, idx)?;
        let v = value_to_py(host, py, val)?;
        obj.set_item(key, v)
            .map_err(|e| pyerr_to_error_h(host, py, &e))
    })
}

/// [`set_item`] and [`del_item`] with the host borrow released while CPython
/// runs the store: a CPython mapping built over a native one (a
/// `collections.abc.MutableMapping` subclass, `weakref.WeakValueDictionary`)
/// calls pythonrs methods back.
pub fn set_item_released(id: u32, idx: &Value, val: &Value) -> Result<(), String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        let (key, v) = with_host(|h| -> Result<_, String> {
            Ok((value_to_py(h, py, idx)?, value_to_py(h, py, val)?))
        })?;
        obj.set_item(key, v)
            .map_err(|e| with_host(|h| pyerr_to_error_h(h, py, &e)))
    })
}

pub fn del_item_released(id: u32, idx: &Value) -> Result<(), String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        let key = with_host(|h| value_to_py(h, py, idx))?;
        obj.del_item(key)
            .map_err(|e| with_host(|h| pyerr_to_error_h(h, py, &e)))
    })
}

/// `del foreign[idx]` — CPython's own `__delitem__`, the other half of
/// [`set_item`].
pub fn del_item(host: &mut PyHost, id: u32, idx: &Value) -> Result<(), String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        let key = value_to_py(host, py, idx)?;
        obj.del_item(key)
            .map_err(|e| pyerr_to_error_h(host, py, &e))
    })
}

/// `iter(foreign)` — returns a `Foreign` iterator handle.
pub fn make_iter(host: &mut PyHost, id: u32) -> Result<Value, String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        let it = obj.try_iter().map_err(|e| e.to_string())?;
        Ok(host.alloc(PyObj::Foreign(store(it.into_any().unbind()))))
    })
}

/// [`make_iter`] for the borrow-free path: the caller must NOT hold the host
/// borrow, so a `Foreign` object whose `__iter__` is a pythonrs method can
/// re-enter. `try_iter` (which runs `__iter__`) is called with no borrow held;
/// only the resulting handle is allocated under a fresh short borrow.
pub fn make_iter_cb(id: u32) -> Result<Value, String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        let it = obj.try_iter().map_err(|e| e.to_string())?;
        let handle = it.into_any().unbind();
        Ok(with_host(|h| h.alloc(PyObj::Foreign(store(handle)))))
    })
}

/// True if the foreign object is an iterator (CPython's `PyIter_Check`, i.e.
/// `type(obj).__next__` exists) — not merely iterable.
pub fn is_iterator(id: u32) -> bool {
    Python::attach(|py| fetch(py, id).is_ok_and(|obj| obj.hasattr("__next__").unwrap_or(false)))
}

/// `next(foreign)` — `None` on `StopIteration`. Caller holds the host borrow, so
/// only safe for iterators that never re-enter pythonrs during `next()` (a plain
/// CPython container). Callback-driving iterators must use [`iter_next_cb`].
pub fn iter_next(host: &mut PyHost, id: u32) -> Result<Option<Value>, String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        let mut it = obj.try_iter().map_err(|e| e.to_string())?;
        match it.next() {
            None => Ok(None),
            Some(Ok(item)) => Ok(Some(py_to_value(host, py, &item)?)),
            Some(Err(e)) => Err(e.to_string()),
        }
    })
}

/// `next(foreign)` for the borrow-free iteration path (`host::iter_step` /
/// `host::iter_vec`). The caller must NOT hold the host borrow: advancing a lazy
/// CPython iterator (`itertools.starmap`/`dropwhile`/`takewhile`/`filterfalse`
/// over a pythonrs callable) runs that callable, which re-enters the host. The
/// advance therefore happens with no borrow held; the result is marshaled under
/// a fresh short borrow, exactly like `invoke_bound`.
pub fn iter_next_cb(id: u32) -> Result<Option<Value>, String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        let mut it = obj.try_iter().map_err(|e| e.to_string())?;
        match it.next() {
            None => Ok(None),
            Some(Ok(item)) => Ok(Some(with_host(|h| py_to_value(h, py, &item))?)),
            Some(Err(e)) => Err(e.to_string()),
        }
    })
}

/// `item in foreign`.
pub fn contains(host: &mut PyHost, id: u32, item: &Value) -> Result<bool, String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        let needle = value_to_py(host, py, item)?;
        obj.contains(needle).map_err(|e| e.to_string())
    })
}

/// [`contains`] for the borrow-free path: the caller must NOT hold the host
/// borrow, so a `Foreign` object whose `__contains__` is a pythonrs method can
/// re-enter. The needle marshals under a fresh short borrow.
pub fn contains_cb(id: u32, item: &Value) -> Result<bool, String> {
    Python::attach(|py| {
        let needle = with_host(|h| value_to_py(h, py, item))?;
        let obj = fetch(py, id)?;
        obj.contains(needle).map_err(|e| e.to_string())
    })
}

/// A binary/comparison operator (`+ - * / // % ** @ & | ^ << >>`,
/// `== != < <= > >=`) where at least one operand is a `Foreign` CPython object.
///
/// `func` is the corresponding `operator`-module attribute (`add`, `truediv`,
/// `mod`, `and_`, `lshift`, `lt`, `eq`, …). Both operands are marshaled to CPython
/// (a native operand crosses by value via the in-marshaler; a `Foreign` passes its
/// underlying object straight through), the real CPython operation runs, and the
/// result marshals back — by value when representable, else a fresh `Foreign`
/// (so `date + timedelta` → a CPython `date`, `Decimal + Decimal` → an exact
/// `Decimal`, `datetime < datetime` → a `bool`). A `TypeError`/`NotImplemented`
/// from CPython surfaces as a pythonrs error string, never a bridge panic.
pub fn binary_op(host: &mut PyHost, func: &str, a: &Value, b: &Value) -> Result<Value, String> {
    Python::attach(|py| {
        let pa = value_to_py(host, py, a)?;
        let pb = value_to_py(host, py, b)?;
        let op = py
            .import("operator")
            .and_then(|m| m.getattr(func))
            .map_err(|e| e.to_string())?;
        let res = op.call1((pa, pb)).map_err(|e| e.to_string())?;
        py_to_value(host, py, &res)
    })
}

/// `pow(a, b, m)` where an operand is a CPython object.
pub fn ternary_pow(a: &Value, b: &Value, m: &Value) -> Result<Value, String> {
    Python::attach(|py| {
        let args = with_host(|h| {
            Ok::<_, String>((
                value_to_py(h, py, a)?,
                value_to_py(h, py, b)?,
                value_to_py(h, py, m)?,
            ))
        })?;
        let r = py
            .import("builtins")
            .and_then(|m| m.getattr("pow"))
            .and_then(|f| f.call1(args))
            .map_err(|e| pyerr_to_error(py, &e))?;
        with_host(|h| py_to_value(h, py, &r))
    })
}

/// `float(foreign)` — run CPython's own `float()` on the object so `__float__`
/// (`Fraction`, `Decimal`, `numpy` scalars, …) and `__index__` are honored. A
/// `TypeError` (no conversion) surfaces as a pythonrs error string.
pub fn to_float(id: u32) -> Result<f64, String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        let f = py
            .import("builtins")
            .and_then(|b| b.getattr("float"))
            .and_then(|f| f.call1((obj,)))
            .map_err(|e| e.to_string())?;
        f.extract::<f64>().map_err(|e| e.to_string())
    })
}

/// `isinstance(v, foreign_cls)` — the class is a CPython class/ABC
/// (`collections.abc.Sequence`, a `typing`/`enum` type). `v` is marshaled to its
/// CPython form (a native list crosses as a `list`, etc.) and CPython's
/// `isinstance` decides, so an ABC's structural `__instancecheck__` runs.
///
/// The host borrow is released before CPython is asked: an ABC's
/// `_abc_instancecheck` reads `obj.__class__` and `__mro__` back off the proxy
/// of a pythonrs instance or class, and those getters borrow the host, so a
/// borrow held across the call was a `RefCell already borrowed` panic for
/// `isinstance(C(), Base)` after `Base.register(C)`.
///
/// A native instance against an ABC is answered by `issubclass(obj.__class__,
/// abc)` — the class's mirror against the ABC. `ABCMeta.__instancecheck__`
/// asks that first and then, when it is false, asks the same of
/// `type(instance)`: here the proxy type, whose own `__hash__` made every
/// native object `Hashable`, a class with `__eq__` and no `__hash__` included.
/// The second question is about the proxy, not the program's object, so it is
/// not asked. A class with another metaclass (`typing.Protocol`, `enum`) keeps
/// CPython's full `isinstance`, whose hooks may look at the instance itself.
pub fn isinstance_foreign(v: &Value, cls_id: u32) -> Result<bool, String> {
    Python::attach(|py| {
        let obj = with_host(|h| value_to_py(h, py, v))?;
        let cls = fetch(py, cls_id)?;
        if obj.is_instance_of::<PyrsInstance>() && is_plain_abc(py, &cls) {
            let class = obj.getattr("__class__").map_err(|e| e.to_string())?;
            return class
                .cast::<pyo3::types::PyType>()
                .map_err(|e| e.to_string())?
                .is_subclass(&cls)
                .map_err(|e| e.to_string());
        }
        obj.is_instance(&cls).map_err(|e| e.to_string())
    })
}

/// Whether `cls`'s metaclass is `abc.ABCMeta` itself (not a subclass of it).
fn is_plain_abc(py: Python, cls: &Bound<PyAny>) -> bool {
    py.import("abc")
        .and_then(|m| m.getattr("ABCMeta"))
        .map(|meta| cls.get_type().is(&meta))
        .unwrap_or(false)
}

/// `issubclass(sub, cls)` where either side is a CPython object behind a handle
/// (a `collections.namedtuple` class, a `typing`/`abc` type): both cross the
/// bridge and CPython's own `issubclass` decides, its `TypeError`s included.
/// No host borrow is held across the call, for the reason [`isinstance_foreign`]
/// gives.
pub fn issubclass_values(sub: &Value, cls: &Value) -> Result<bool, String> {
    Python::attach(|py| {
        let (a, b) =
            with_host(|h| Ok::<_, String>((value_to_py(h, py, sub)?, value_to_py(h, py, cls)?)))?;
        py.import("builtins")
            .and_then(|m| m.getattr("issubclass"))
            .and_then(|f| f.call1((a, b)))
            .and_then(|r| r.is_truthy())
            .map_err(|e| e.to_string())
    })
}

/// A CPython class's name as pythonrs's `type_name` spells a native type: the
/// bare `__name__` for a class in `builtins` (`types.FunctionType` is
/// `builtins.function`, `types.GeneratorType` is `builtins.generator`), else
/// `module.qualname` (`typing.TypeAliasType`, `re.Pattern`). Lets
/// `isinstance(native_fn, types.FunctionType)` compare against pythonrs's own
/// type of the same name: the native value crosses the bridge as a proxy,
/// which CPython's check would never accept.
pub fn foreign_builtin_type_name(cls_id: u32) -> Option<String> {
    Python::attach(|py| {
        let cls = fetch(py, cls_id).ok()?;
        let module: String = cls.getattr("__module__").ok()?.extract().ok()?;
        if module == "builtins" {
            return cls.getattr("__name__").ok()?.extract().ok();
        }
        let qualname: String = cls.getattr("__qualname__").ok()?.extract().ok()?;
        Some(format!("{module}.{qualname}"))
    })
}

/// `isinstance(foreign_v, <builtin type>)` — the mirror case: the VALUE is a
/// CPython object behind a handle and the class is one of pythonrs's own builtin
/// type objects, named by `type_name` (`tuple`, `dict`, `int`, …). The handle's
/// type name is the CPython class (`collections.namedtuple('P', …)` instances
/// report `P`), so the native structural check cannot see the base chain —
/// resolve the same name out of CPython's `builtins` and let CPython answer.
/// `false` when the name is not a builtin (a dotted native dispatch name, a user
/// class), which leaves the native check to decide.
pub fn foreign_isinstance_of_builtin(fid: u32, type_name: &str) -> bool {
    Python::attach(|py| {
        let (Ok(obj), Ok(builtins)) = (fetch(py, fid), py.import("builtins")) else {
            return false;
        };
        match builtins.getattr(type_name) {
            Ok(ty) => obj.is_instance(&ty).unwrap_or(false),
            Err(_) => false,
        }
    })
}

/// `int(foreign)` — run CPython's own `int()` on the object so `__int__` /
/// `__index__` and an `IntEnum` member (an `int` subclass) convert. The result
/// crosses back by value (bignum-safe via `py_to_value`).
pub fn to_int(host: &mut PyHost, id: u32) -> Result<Value, String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        let i = py
            .import("builtins")
            .and_then(|b| b.getattr("int"))
            .and_then(|f| f.call1((obj,)))
            .map_err(|e| e.to_string())?;
        py_to_value(host, py, &i)
    })
}

/// `operator.index` of `Foreign` object `id`, `None` when it is no integer.
pub fn index_of(id: u32) -> Result<Option<Value>, String> {
    Python::attach(|py| {
        let o = fetch(py, id)?;
        // SAFETY: a live object, with the GIL held.
        if unsafe { pyo3::ffi::PyIndex_Check(o.as_ptr()) } == 0 {
            return Ok(None);
        }
        // SAFETY: as above; the result is a new reference or NULL with an error set.
        let n = unsafe { Bound::from_owned_ptr_or_err(py, pyo3::ffi::PyNumber_Index(o.as_ptr())) }
            .map_err(|e| pyerr_to_error(py, &e))?;
        // `PyNumber_Index` may hand back a subclass; the value is what counts.
        let plain = n
            .call_method0("__int__")
            .map_err(|e| pyerr_to_error(py, &e))?;
        with_host(|h| py_to_value(h, py, &plain)).map(Some)
    })
}

/// The value of `Foreign` object `id` when it is an `int` (an `IntEnum` member).
pub fn int_value(id: u32) -> Option<num_bigint::BigInt> {
    Python::attach(|py| {
        let o = fetch(py, id).ok()?;
        if !o.is_instance_of::<pyo3::types::PyInt>() {
            return None;
        }
        if let Ok(n) = o.extract::<i64>() {
            return Some(n.into());
        }
        // `int.__format__`, not the subclass's; hexadecimal has no digit limit.
        let hex = py
            .get_type::<pyo3::types::PyInt>()
            .call_method1("__format__", (o, "x"))
            .ok()?;
        num_bigint::BigInt::parse_bytes(hex.extract::<String>().ok()?.as_bytes(), 16)
    })
}

/// How `Foreign` object `id` reads as a `Py_ssize_t`, when it is an `int`.
pub fn int_index_fit(id: u32) -> crate::host::IndexFit {
    use crate::host::IndexFit;
    Python::attach(|py| {
        let Ok(o) = fetch(py, id) else {
            return IndexFit::NotInt;
        };
        if !o.is_instance_of::<pyo3::types::PyInt>() {
            return IndexFit::NotInt;
        }
        match o.extract::<i64>() {
            Ok(n) => IndexFit::Fits(n),
            Err(_) => IndexFit::TooLarge(o.lt(0).unwrap_or(false)),
        }
    })
}

/// [`to_int`] for the borrow-free path: the caller must NOT hold the host borrow,
/// so a `Foreign` object whose `__int__`/`__index__` is a pythonrs method can
/// re-enter. Only the result marshals back, under a fresh short borrow.
pub fn to_int_cb(id: u32) -> Result<Value, String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        let i = py
            .import("builtins")
            .and_then(|b| b.getattr("int"))
            .and_then(|f| f.call1((obj,)))
            .map_err(|e| e.to_string())?;
        with_host(|h| py_to_value(h, py, &i))
    })
}

/// [`binary_op`] for the borrow-free path (`numeric_hook`): the caller must NOT
/// hold the host borrow. The operator runs in CPython with no borrow held, so an
/// operand whose comparison/arithmetic calls back into pythonrs (a
/// `functools.cmp_to_key` wrapper's `__lt__` invoking the user cmp function) can
/// re-enter the host. Args and result are marshaled under fresh short borrows.
pub fn binary_op_cb(func: &str, a: &Value, b: &Value) -> Result<Value, String> {
    Python::attach(|py| {
        let (pa, pb) = with_host(|h| -> Result<_, String> {
            Ok((value_to_py(h, py, a)?, value_to_py(h, py, b)?))
        })?;
        let op = py
            .import("operator")
            .and_then(|m| m.getattr(func))
            .map_err(|e| e.to_string())?;
        let res = op.call1((pa, pb)).map_err(|e| pyerr_to_error(py, &e))?;
        with_host(|h| py_to_value(h, py, &res))
    })
}

/// A unary operator on a `Foreign` CPython object: negation (`-x` → `neg`), unary
/// plus (`+x` → `pos`), bitwise invert (`~x` → `invert`), or `abs(x)` (`abs`).
/// `func` is the `operator`-module attribute; the CPython result marshals back the
/// same way as [`binary_op`].
pub fn unary_op(host: &mut PyHost, func: &str, v: &Value) -> Result<Value, String> {
    Python::attach(|py| {
        let pv = value_to_py(host, py, v)?;
        let op = py
            .import("operator")
            .and_then(|m| m.getattr(func))
            .map_err(|e| e.to_string())?;
        let res = op.call1((pv,)).map_err(|e| e.to_string())?;
        py_to_value(host, py, &res)
    })
}

/// [`unary_op`] for the borrow-free path: the caller must NOT hold the host
/// borrow. The CPython operator runs with no borrow held, so an operand whose
/// `__neg__`/`__abs__`/… is a pythonrs method (a `@dataclass` with user dunders)
/// can re-enter the host. Arg and result marshal under fresh short borrows.
pub fn unary_op_cb(func: &str, v: &Value) -> Result<Value, String> {
    Python::attach(|py| {
        let pv = with_host(|h| value_to_py(h, py, v))?;
        let op = py
            .import("operator")
            .and_then(|m| m.getattr(func))
            .map_err(|e| e.to_string())?;
        let res = op.call1((pv,)).map_err(|e| e.to_string())?;
        with_host(|h| py_to_value(h, py, &res))
    })
}

/// `len(foreign)`.
pub fn len(id: u32) -> Result<usize, String> {
    Python::attach(|py| {
        let obj = fetch(py, id)?;
        obj.len().map_err(|e| e.to_string())
    })
}

/// `str(foreign)`.
pub fn str_of(id: u32) -> String {
    Python::attach(
        |py| match fetch(py, id).and_then(|o| o.str().map_err(|e| e.to_string())) {
            Ok(s) => s.to_string(),
            Err(e) => e,
        },
    )
}

/// `callable(foreign)`.
pub fn is_callable(id: u32) -> bool {
    Python::attach(|py| fetch(py, id).is_ok_and(|o| o.is_callable()))
}

/// `repr(foreign)`.
pub fn repr_of(id: u32) -> String {
    Python::attach(
        |py| match fetch(py, id).and_then(|o| o.repr().map_err(|e| e.to_string())) {
            Ok(s) => s.to_string(),
            Err(e) => e,
        },
    )
}

/// How a generic alias or a union names the argument `id`
/// (`_Py_typing_type_repr`): a class by its qualified name, a nested alias and
/// anything that is not a class by its `repr`.
pub fn type_repr(id: u32) -> String {
    Python::attach(|py| {
        let named = fetch(py, id).ok().and_then(|o| {
            if o.hasattr("__origin__").ok()? && o.hasattr("__args__").ok()? {
                return None;
            }
            let qualname = o.getattr("__qualname__").ok()?.str().ok()?.to_string();
            let module = o.getattr("__module__").ok().filter(|m| !m.is_none())?;
            Some(match module.str().ok()?.to_string().as_str() {
                "builtins" => qualname,
                module => format!("{module}.{qualname}"),
            })
        });
        named.unwrap_or_else(|| repr_of(id))
    })
}

/// `repr(module)` for a module whose `__spec__` is the CPython `ModuleSpec`
/// `spec`: `importlib._bootstrap._module_repr_from_spec`, which is what
/// `_module_repr` returns for any module carrying a spec
/// (`<module 'builtins' (built-in)>`). Reads only the bridge, never the host.
pub fn module_repr_from_spec(spec: u32) -> Option<String> {
    Python::attach(|py| {
        let spec = fetch(py, spec).ok()?;
        py.import("_frozen_importlib")
            .and_then(|m| m.getattr("_module_repr_from_spec"))
            .and_then(|f| f.call1((spec,)))
            .and_then(|r| r.extract::<String>())
            .ok()
    })
}

/// `bool(foreign)`.
pub fn truthy(id: u32) -> bool {
    Python::attach(|py| {
        fetch(py, id)
            .ok()
            .and_then(|o| o.is_truthy().ok())
            .unwrap_or(true)
    })
}

/// The CPython type name of a foreign object (`module`, `re.Pattern`, …).
/// The `__name__` of a foreign *class* object (`except json.JSONDecodeError` →
/// `"JSONDecodeError"`). `None` if the handle isn't a class / has no `__name__`.
pub fn class_name(id: u32) -> Option<String> {
    Python::attach(|py| {
        let obj = fetch(py, id).ok()?;
        obj.getattr("__name__")
            .ok()
            .and_then(|n| n.extract::<String>().ok())
    })
}

/// Whether foreign object `id` is an exception class.
pub fn is_exception_class(id: u32) -> bool {
    Python::attach(|py| fetch(py, id).is_ok_and(|t| is_exception_type(py, &t)))
}

/// A handle to the CPython *type object* of foreign object `id` — what `type(x)`
/// must return. [`type_name`] only yields the unqualified name (`date`), which
/// cannot be rebuilt into the class: pythonrs has no `datetime.date`, so
/// `type()` used to answer with a `Builtin("date")` that printed as
/// `<built-in function date>`. Handing back CPython's own type object makes
/// `repr`, `dir`, attribute access, and `==` against the class all correct.
pub fn type_of(id: u32) -> Option<u32> {
    Python::attach(|py| {
        let ty = fetch(py, id).ok()?.get_type();
        // Memoize by the type object's address so `type(x)` in a loop does not
        // allocate a side-table slot per call. Reuse of a freed address cannot
        // alias a stale entry: the table holds a strong reference forever, so a
        // cached type object is never deallocated.
        let key = ty.as_ptr() as usize;
        let mut cache = type_handles().lock().expect("ffi type cache poisoned");
        if let Some(existing) = cache.get(&key) {
            return Some(*existing);
        }
        let fid = store(ty.into_any().unbind());
        cache.insert(key, fid);
        Some(fid)
    })
}

pub fn type_name(id: u32) -> String {
    Python::attach(|py| match fetch(py, id) {
        Ok(obj) => obj
            .get_type()
            .name()
            .map(|s| s.to_string())
            .unwrap_or_else(|_| "object".into()),
        Err(_) => "object".into(),
    })
}

/// Whether `type(foreign)` defines `name` somewhere on its MRO — CPython's
/// `_PyType_Lookup`, the lookup `_PyObject_LookupSpecial` does for a special
/// method. The instance dict and the metatype are deliberately not consulted:
/// `with` checks the TYPE, so an `__exit__` stored on the instance does not
/// make it a context manager.
pub fn type_defines(id: u32, name: &str) -> bool {
    Python::attach(|py| {
        let Ok(obj) = fetch(py, id) else {
            return false;
        };
        let Ok(mro) = obj.get_type().getattr("__mro__") else {
            return false;
        };
        let Ok(classes) = mro.try_iter() else {
            return false;
        };
        classes.flatten().any(|cls| {
            cls.getattr("__dict__")
                .and_then(|d| d.contains(name))
                .unwrap_or(false)
        })
    })
}

/// `type(foreign)`'s fully qualified name — CPython's `%T` format,
/// `_PyType_GetFullyQualifiedName`: `module.qualname`, with the module left
/// off for `builtins` and `__main__`.
pub fn type_qualified_name(id: u32) -> String {
    Python::attach(|py| {
        let Ok(obj) = fetch(py, id) else {
            return "object".into();
        };
        let ty = obj.get_type();
        let qualname = ty
            .getattr("__qualname__")
            .and_then(|q| q.extract::<String>())
            .unwrap_or_else(|_| "object".into());
        match ty.getattr("__module__").and_then(|m| m.extract::<String>()) {
            Ok(m) if m != "builtins" && m != "__main__" => format!("{m}.{qualname}"),
            _ => qualname,
        }
    })
}

/// A CPython `contextvars.Context` an asyncio Task runs its steps in: CPython's
/// `Task.__init__` takes `contextvars.copy_context()` and every `__step` runs
/// as `self._context.run(self.__step)`, so a `ContextVar.set` in one task is
/// invisible to its siblings and to the code that created it.
pub struct TaskContext(Py<PyAny>);

// The `contextvars` C API (`Include/cpython/context.h`, public since 3.7).
// pyo3 leaves it out of the `abi3` bindings; libpython exports it in every
// build this crate links.
extern "C" {
    fn PyContext_CopyCurrent() -> *mut pyo3::ffi::PyObject;
    fn PyContext_Enter(ctx: *mut pyo3::ffi::PyObject) -> std::os::raw::c_int;
    fn PyContext_Exit(ctx: *mut pyo3::ffi::PyObject) -> std::os::raw::c_int;
}

impl TaskContext {
    /// A copy of the running CPython context, or `None` while the interpreter
    /// has not started (no `ContextVar` can exist yet).
    pub fn copy_current() -> Option<TaskContext> {
        if !INTERPRETER_STARTED.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        Python::attach(|py| {
            // SAFETY: the GIL is held; a NULL result is an error we drop.
            let ctx = unsafe { PyContext_CopyCurrent() };
            if ctx.is_null() {
                pyo3::PyErr::take(py);
                return None;
            }
            // SAFETY: `PyContext_CopyCurrent` returns a new reference.
            Some(TaskContext(
                unsafe { Bound::from_owned_ptr(py, ctx) }.unbind(),
            ))
        })
    }

    /// Run `f` with this context entered (`PyContext_Enter`/`PyContext_Exit`),
    /// as `Context.run` does. A context that cannot be entered (already
    /// entered) leaves `f` running in the current one.
    pub fn run<T>(&self, f: impl FnOnce() -> T) -> T {
        // SAFETY: the GIL is held for each call; the context is a live object.
        let entered = Python::attach(|py| {
            let ok = unsafe { PyContext_Enter(self.0.as_ptr()) } == 0;
            if !ok {
                pyo3::PyErr::take(py);
            }
            ok
        });
        let result = f();
        if entered {
            Python::attach(|py| {
                if unsafe { PyContext_Exit(self.0.as_ptr()) } != 0 {
                    pyo3::PyErr::take(py);
                }
            });
        }
        result
    }
}

/// Give the embedded interpreter pythonrs's `sys.get_int_max_str_digits()`, so
/// a conversion CPython performs (`json.loads`, `json.dumps`, `decimal`) is
/// bounded as one pythonrs performs is. Nothing to do before it starts; it
/// takes the limit then ([`init`]).
pub fn set_int_max_str_digits(n: usize) {
    if !INTERPRETER_STARTED.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    Python::attach(|py| {
        let _ = py
            .import("sys")
            .and_then(|sys| sys.call_method1("set_int_max_str_digits", (n,)));
    });
}

/// `builtins.<tp>.<meth>(*args)` run by CPython: an unbound builtin method
/// applied to a CPython receiver (`int.bit_length(E.A)` for an `IntEnum`
/// member) is CPython's own method on that object.
pub fn call_builtin_type_method(
    tp: &str,
    meth: &str,
    args: Vec<Value>,
    kwargs: Vec<(String, Value)>,
) -> Result<Value, String> {
    Python::attach(|py| {
        let method = py
            .import("builtins")
            .and_then(|b| b.getattr(tp))
            .and_then(|t| t.getattr(meth))
            .map_err(|e| pyerr_to_error(py, &e))?;
        invoke_bound(py, &method, &args, &kwargs)
    })
}
