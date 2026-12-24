//! One host, several OS threads: how a program's `threading` threads run
//! pythonrs code.
//!
//! The host is a `thread_local`, which suits an embedder (and the test suite):
//! each thread that evaluates Python has a heap of its own. A program run by
//! the `python` binary over the CPython bridge is the other case. There
//! `threading` is CPython's, a thread it starts is a real OS thread, and the
//! target that thread calls lives in the program's heap.
//!
//! The binary therefore registers its thread as the program thread
//! ([`register_program_thread`]), and any other thread that reaches
//! [`super::with_host`] adopts that thread's host instead of making one. What
//! keeps two of them from running at once is what keeps CPython's threads from
//! it: the GIL. The program thread holds it from the moment the interpreter
//! starts, a worker holds it because CPython called into pythonrs from there,
//! and either lets go only inside a CPython call that blocks or yields (a lock,
//! a queue, a socket) or an explicit `ffi::allow_threads`.
//!
//! The heap is shared; the execution registers are not. The frame stack, the
//! exception in flight or being handled, the traceback being collected and the
//! collector's record of running VMs belong to one thread, and a switch can
//! happen under any bridged call. Every host borrow names the borrowing thread,
//! and the first borrow after a switch parks the other thread's registers and
//! installs its own ([`PyHost::switch_thread`]). A program that starts no
//! thread pays one integer comparison per borrow.

use super::{
    gc, ForeignExc, Frame, GenContext, HashMap, KwSpreadError, PyHost, Span, SuggestCtx, TbEntry,
    HOST, INT_MAX_STR_DIGITS, POSITIONS, RECURSION_LIMIT,
};
use std::cell::{Cell, RefCell, RefMut};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::OnceLock;

type Positions = RefCell<HashMap<u64, Vec<Span>>>;

/// The host's own thread.
const OWNER: u32 = 0;
/// No thread's registers are installed: the last one to run has returned to
/// CPython for good.
const NOBODY: u32 = u32::MAX;

/// The program thread's thread-locals that its workers share, as addresses.
/// They stay valid while a worker can run: the program thread never gives up
/// the GIL outside a bridged call, so once it starts tearing its thread-locals
/// down no worker gets to run again.
struct Program {
    host: usize,
    positions: usize,
    #[cfg(feature = "stdlib-ffi")]
    identity: usize,
}

static PROGRAM: OnceLock<Program> = OnceLock::new();
/// The digit and recursion limits the program last set (`usize::MAX`: never),
/// which a new worker starts from.
static LIMITS: [AtomicUsize; 2] = [const { AtomicUsize::new(usize::MAX) }; 2];
/// The thread holding the host's registers, readable while the host is borrowed.
static CURRENT: AtomicU32 = AtomicU32::new(OWNER);
/// The number the next adopted thread gets.
static NEXT: AtomicU32 = AtomicU32::new(OWNER + 1);

thread_local! {
    /// Which thread this is to the program host: `None` until decided.
    static ME: Cell<Option<u32>> = const { Cell::new(None) };
    /// How many [`Entry`]s are live on this thread.
    static DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// Make this thread's host the one the threads its program starts will share.
pub fn register_program_thread() {
    let program = Program {
        host: HOST.with(|h| h as *const _ as usize),
        positions: POSITIONS.with(|p| p as *const _ as usize),
        #[cfg(feature = "stdlib-ffi")]
        identity: crate::ffi::identity_ptr() as usize,
    };
    // Decided first: the moment `PROGRAM` is set, an undecided thread is a
    // worker.
    ME.set(Some(OWNER));
    if PROGRAM.set(program).is_err() {
        ME.set(None);
    }
}

/// Whether this is the thread [`register_program_thread`] ran on.
pub fn is_program_thread() -> bool {
    PROGRAM.get().is_some() && ME.get() == Some(OWNER)
}

/// Whether this thread runs code for a program whose threads are CPython's.
pub fn bridged() -> bool {
    cfg!(feature = "stdlib-ffi") && PROGRAM.get().is_some() && ME.get().is_some()
}

/// The program this thread is a worker of.
#[inline]
fn adopted() -> Option<&'static Program> {
    if ME.get() == Some(OWNER) {
        return None;
    }
    let program = PROGRAM.get()?;
    if ME.get().is_none() {
        adopt();
    }
    Some(program)
}

/// Number this thread as a worker and give it the program's limits.
#[cold]
fn adopt() {
    ME.set(Some(NEXT.fetch_add(1, Ordering::Relaxed)));
    let limit = |i: usize| Some(LIMITS[i].load(Ordering::Relaxed)).filter(|n| *n != usize::MAX);
    if let Some(n) = limit(0) {
        INT_MAX_STR_DIGITS.with(|c| c.set(n));
    }
    if let Some(n) = limit(1) {
        RECURSION_LIMIT.set(n);
    }
}

/// Record the limits a thread the program starts begins with.
pub(super) fn note_limits() {
    if is_program_thread() {
        LIMITS[0].store(INT_MAX_STR_DIGITS.with(Cell::get), Ordering::Relaxed);
        LIMITS[1].store(RECURSION_LIMIT.get(), Ordering::Relaxed);
    }
}

/// Run `f` on the host this thread runs code for, with this thread's number.
#[inline]
pub(super) fn with_host_cell<R>(f: impl FnOnce(&RefCell<PyHost>, u32) -> R) -> R {
    match adopted() {
        // SAFETY: `Program`'s addresses outlive every worker's use of them.
        Some(p) => f(
            unsafe { &*(p.host as *const RefCell<PyHost>) },
            ME.get().unwrap_or(OWNER),
        ),
        None => HOST.with(|h| f(h, OWNER)),
    }
}

/// [`with_host_cell`], doing nothing when this thread's own host is already
/// destroyed.
pub(super) fn with_live_host_cell(f: impl FnOnce(&RefCell<PyHost>, u32)) {
    match adopted() {
        // SAFETY: as in `with_host_cell`.
        Some(p) => f(
            unsafe { &*(p.host as *const RefCell<PyHost>) },
            ME.get().unwrap_or(OWNER),
        ),
        None => {
            let _ = HOST.try_with(|h| f(h, OWNER));
        }
    }
}

/// Run `f` on the program's chunk position tables.
pub(super) fn with_positions<R>(f: impl FnOnce(&Positions) -> R) -> R {
    match adopted() {
        // SAFETY: as in `with_host_cell`.
        Some(p) => f(unsafe { &*(p.positions as *const Positions) }),
        None => POSITIONS.with(f),
    }
}

/// The program thread's bridge identity tables, on a worker.
#[cfg(feature = "stdlib-ffi")]
pub(crate) fn shared_identity() -> Option<*const ()> {
    adopted().map(|p| p.identity as *const ())
}

/// Borrow the host for thread `me`, installing its registers. `None` when this
/// very thread already holds the borrow.
#[inline]
pub(super) fn borrow(cell: &RefCell<PyHost>, me: u32) -> Option<RefMut<'_, PyHost>> {
    let mut host = match cell.try_borrow_mut() {
        Ok(h) => h,
        Err(_) => wait_for_host(cell, me)?,
    };
    if host.threads.current != me {
        host.switch_thread(me);
    }
    Some(host)
}

/// The host is borrowed. By this thread, that is a nested borrow (`None`). By
/// another, it lost the GIL to this one inside a bridged call made under its
/// borrow, and gets it back to finish.
#[cold]
fn wait_for_host(cell: &RefCell<PyHost>, me: u32) -> Option<RefMut<'_, PyHost>> {
    loop {
        if PROGRAM.get().is_none() || CURRENT.load(Ordering::Relaxed) == me {
            return None;
        }
        #[cfg(feature = "stdlib-ffi")]
        crate::ffi::allow_threads(|| std::thread::sleep(std::time::Duration::from_micros(50)));
        if let Ok(h) = cell.try_borrow_mut() {
            return Some(h);
        }
    }
}

/// Which thread's registers the host holds, and the parked ones.
#[derive(Default)]
pub(super) struct ThreadStates {
    current: u32,
    parked: HashMap<u32, Registers>,
}

/// The execution registers of a thread that is not running.
struct Registers {
    ctx: GenContext,
    traceback: Vec<TbEntry>,
    tb_skip_frame: Option<usize>,
    pending_kw_dup: Option<KwSpreadError>,
    suggest: Option<SuggestCtx>,
    foreign_exc: Option<ForeignExc>,
    gc: gc::GcContext,
}

impl Registers {
    /// Those of a thread that has run nothing: a module-level frame to call
    /// from, as the program thread starts with.
    fn fresh() -> Registers {
        Registers {
            ctx: GenContext {
                frames: vec![Frame::module(0)],
                ..GenContext::default()
            },
            traceback: Vec::new(),
            tb_skip_frame: None,
            pending_kw_dup: None,
            suggest: None,
            foreign_exc: None,
            gc: gc::GcContext::default(),
        }
    }
}

impl PyHost {
    /// Exchange the installed registers for `r`.
    fn install_registers(&mut self, r: Registers) -> Registers {
        use std::mem::replace;
        Registers {
            ctx: self.install_gen_ctx(r.ctx),
            traceback: replace(&mut self.traceback, r.traceback),
            tb_skip_frame: replace(&mut self.tb_skip_frame, r.tb_skip_frame),
            pending_kw_dup: replace(&mut self.pending_kw_dup, r.pending_kw_dup),
            suggest: replace(&mut self.suggest, r.suggest),
            foreign_exc: replace(&mut self.foreign_exc, r.foreign_exc),
            gc: replace(&mut self.gc.main, r.gc),
        }
    }

    /// Park the registers of the thread that ran last and install `me`'s.
    #[cold]
    fn switch_thread(&mut self, me: u32) {
        let last = self.threads.current;
        let mine = self.threads.parked.remove(&me);
        let theirs = self.install_registers(mine.unwrap_or_else(Registers::fresh));
        if last != NOBODY {
            self.threads.parked.insert(last, theirs);
        }
        self.set_current_thread(me);
    }

    fn set_current_thread(&mut self, me: u32) {
        self.threads.current = me;
        CURRENT.store(me, Ordering::Relaxed);
    }
}

/// A CPython-to-pythonrs call on this thread. When a worker's outermost one
/// ends, the thread may be about to exit: its registers are dropped, and so is
/// its VM pool, whose chunks are reference-counted with the program's and must
/// not be released by the thread's own teardown, which runs without the GIL.
#[cfg(feature = "stdlib-ffi")]
pub(crate) struct Entry(());

#[cfg(feature = "stdlib-ffi")]
impl Entry {
    pub(crate) fn new() -> Entry {
        DEPTH.set(DEPTH.get() + 1);
        Entry(())
    }
}

#[cfg(feature = "stdlib-ffi")]
impl Drop for Entry {
    fn drop(&mut self) {
        DEPTH.set(DEPTH.get() - 1);
        if DEPTH.get() == 0 && adopted().is_some() {
            super::VM_POOL.with(|p| p.borrow_mut().clear());
            super::with_host(|h| {
                h.install_registers(Registers::fresh());
                h.set_current_thread(NOBODY);
            });
        }
    }
}
