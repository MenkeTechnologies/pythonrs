//! `threading` on the bridged build: a program's threads are CPython's OS
//! threads, and the pythonrs functions they run share the program's heap under
//! the GIL (`src/host/threads.rs`).
//!
//! Each test runs the `python` binary, because only the binary shares its host
//! with the threads its program starts. Expected output was captured from
//! CPython 3.15.
#![cfg(feature = "stdlib-ffi")]

use std::process::{Command, Output};

fn python(src: &str) -> Output {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("prog.py");
    std::fs::write(&path, src).expect("write program");
    Command::new(env!("CARGO_BIN_EXE_python"))
        .arg(&path)
        .output()
        .expect("run python")
}

/// Stdout of a program that must succeed and stay silent on stderr.
fn stdout_of(src: &str) -> String {
    let out = python(src);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
    assert_eq!(err, "");
    String::from_utf8(out.stdout).expect("utf-8 stdout")
}

/// Targets of every callable shape write to the program's own objects.
#[test]
fn a_thread_runs_the_programs_functions_on_its_heap() {
    let out = stdout_of(
        r#"
import threading
res = []
def square(n):
    res.append(n * n)
class T(threading.Thread):
    def __init__(self):
        super().__init__(name="tt")
    def run(self):
        self.seen = threading.current_thread().name
ts = [threading.Thread(target=square, args=(i,)) for i in range(4)]
ts.append(threading.Thread(target=res.append, args=(100,)))
for t in ts: t.start()
for t in ts: t.join()
print(sorted(res))
t = T(); t.start(); t.join()
print(t.seen, threading.current_thread().name, threading.active_count())
"#,
    );
    assert_eq!(out, "[0, 1, 4, 9, 100]\ntt MainThread 1\n");
}

/// A pipeline over one-slot queues only finishes if the stages really
/// alternate, and each stage's generator, frames and handled exception must
/// survive every switch.
#[test]
fn threads_interleave_without_mixing_their_execution_state() {
    let out = stdout_of(
        r#"
import threading, queue
a, b, res = queue.Queue(1), queue.Queue(1), []
def items(q):
    while (v := q.get()) is not None:
        yield v
def stage1():
    for x in items(a):
        try:
            if x % 3 == 0:
                raise KeyError(x)
            b.put(x * 2)
        except KeyError as e:
            b.put(-1)
            assert e.args == (x,)
    b.put(None)
def stage2():
    for x in items(b):
        res.append(x)
ts = [threading.Thread(target=f) for f in (stage1, stage2)]
for t in ts: t.start()
for i in range(200): a.put(i)
a.put(None)
for t in ts: t.join()
print(res == [-1 if i % 3 == 0 else i * 2 for i in range(200)], len(res))
"#,
    );
    assert_eq!(out, "True 200\n");
}

#[test]
fn an_executor_runs_overlapping_work_and_carries_exceptions_back() {
    let out = stdout_of(
        r#"
import time
from concurrent.futures import ThreadPoolExecutor
def slow(i):
    time.sleep(0.3)
    return i
def bad():
    raise ValueError("in worker")
t0 = time.monotonic()
with ThreadPoolExecutor(6) as ex:
    print(list(ex.map(slow, range(6))))
print(time.monotonic() - t0 < 1.5)
with ThreadPoolExecutor() as ex:
    f = ex.submit(bad)
    try:
        f.result()
    except ValueError as e:
        print("caught", e)
"#,
    );
    assert_eq!(out, "[0, 1, 2, 3, 4, 5]\nTrue\ncaught in worker\n");
}

/// A worker gets the program's recursion limit and a stack that holds it.
#[test]
fn a_worker_recurses_to_the_programs_limit() {
    let out = stdout_of(
        r#"
import threading
def deep(n):
    return 0 if n == 0 else 1 + deep(n - 1)
def run():
    print(deep(800))
    try:
        deep(5000)
    except RecursionError as e:
        print(e)
t = threading.Thread(target=run); t.start(); t.join()
"#,
    );
    assert_eq!(out, "800\nmaximum recursion depth exceeded\n");
}

/// `Py_FinalizeEx` waits for non-daemon threads before `atexit` callbacks run,
/// and abandons daemon ones.
#[test]
fn exit_waits_for_non_daemon_threads_only() {
    let out = stdout_of(
        r#"
import atexit, threading, time
atexit.register(print, "atexit")
def late():
    time.sleep(0.1)
    print("late")
def forever():
    time.sleep(60)
threading.Thread(target=forever, daemon=True).start()
threading.Thread(target=late).start()
print("main done")
"#,
    );
    assert_eq!(out, "main done\nlate\natexit\n");
}

/// An exception that escapes a thread is reported with the pythonrs frames,
/// source lines and carets, and does not change the exit status.
#[test]
fn an_uncaught_exception_in_a_thread_is_reported() {
    let out = python(
        "import threading\ndef f(x):\n    return x / 0\n\
         t = threading.Thread(target=f, args=(1,), name='T1')\nt.start(); t.join()\nprint('on')",
    );
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "on\n");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.starts_with("Exception in thread T1:\nTraceback"),
        "{err}"
    );
    let tail = "line 3, in f\n    return x / 0\n           ~~^~~\n\
                ZeroDivisionError: division by zero\n";
    assert!(err.ends_with(tail), "{err}");
}
