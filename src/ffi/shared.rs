//! Mutable containers with a copy on each side of the bridge.
//!
//! A pythonrs `list`, `dict`, `set`, `bytearray` or `deque` crosses into CPython by
//! value, and so does a CPython one handed to a pythonrs callback. In CPython
//! there is one object, so a change either side makes has to reach the other
//! copy, and a callback given a container the program passed in has to get the
//! program's own (`executor.submit(worker, results)`, `partial(f, d)`).
//!
//! A [`Shared`] pairs the two copies with the contents both had when they last
//! agreed. Whichever side has changed since is copied to the other, element by
//! element, so an element that stayed keeps its identity on both sides. The
//! points where that happens are the ones where control changes sides: a
//! CPython call returning ([`settle`]), and a callback starting and ending
//! ([`Callback`]).
//!
//! The pairs of a call are dropped when it ends, except for a container CPython
//! still holds then (a queued work item, a `partial`), whose pair stays until
//! CPython lets go of it.

use super::*;
use rustc_hash::FxHashMap as HashMap;

/// The pairs in use, by the address of the CPython copy.
#[derive(Default)]
pub(super) struct SharedTable {
    pairs: HashMap<usize, Box<Shared>>,
    /// Twice the pairs that outlasted the last sweep: past it, the next is due.
    sweep_at: usize,
}

pub(super) struct Shared {
    py: Py<PyAny>,
    native: Value,
    /// The host the native copy lives in.
    generation: u64,
    agreed: Contents,
}

/// The elements of both copies of a container when they last agreed: a dict's
/// keys and values alternate. A set's CPython elements are in CPython's order,
/// not matched up with the native ones.
#[derive(Default)]
struct Contents {
    native: Vec<Value>,
    py: Vec<Py<PyAny>>,
    bytes: Vec<u8>,
}

/// The elements of native container `v`; `None` for any other value.
fn native_items(host: &PyHost, v: &Value) -> Option<(Vec<Value>, Vec<u8>)> {
    Some(match host.get(v)? {
        PyObj::List(l) => (l.clone(), Vec::new()),
        PyObj::Deque { items, .. } => (items.iter().cloned().collect(), Vec::new()),
        PyObj::Dict(d) => {
            let items = d.values().flat_map(|(k, v)| [k.clone(), v.clone()]);
            (items.collect(), Vec::new())
        }
        PyObj::Set(s) => (host.set_ordered_values(s), Vec::new()),
        PyObj::Bytearray(b) => (Vec::new(), b.clone()),
        _ => return None,
    })
}

/// Whether native container `v` still holds exactly what it did at `agreed`.
fn native_unchanged(host: &PyHost, v: &Value, agreed: &Contents) -> bool {
    let was = &agreed.native;
    match host.get(v) {
        Some(PyObj::List(l)) => l == was,
        Some(PyObj::Deque { items, .. }) => items == was,
        Some(PyObj::Dict(d)) => {
            let now = d.values().flat_map(|(k, v)| [k, v]);
            d.len() * 2 == was.len() && now.eq(was)
        }
        Some(PyObj::Set(s)) => s.len() == was.len() && host.set_ordered_values(s) == *was,
        Some(PyObj::Bytearray(b)) => *b == agreed.bytes,
        _ => true,
    }
}

/// Whether CPython container `obj` still holds the very objects it did at
/// `agreed`.
fn py_unchanged(obj: &Bound<PyAny>, agreed: &Contents) -> bool {
    let was = &agreed.py;
    if let Ok(list) = obj.cast_exact::<PyList>() {
        list.len() == was.len() && list.iter().zip(was).all(|(a, b)| a.is(b))
    } else if let Ok(dict) = obj.cast_exact::<PyDict>() {
        dict.len() * 2 == was.len()
            && dict
                .iter()
                .zip(was.chunks_exact(2))
                .all(|((k, v), was)| k.is(&was[0]) && v.is(&was[1]))
    } else if let Some((now, bytes)) = py_items(obj) {
        let mut pairs = now.iter().zip(was);
        now.len() == was.len() && bytes == agreed.bytes && pairs.all(|(a, b)| a.is(b))
    } else {
        true
    }
}

/// Whether `obj` is a `collections.deque`.
fn is_deque(obj: &Bound<PyAny>) -> bool {
    static DEQUE: pyo3::sync::PyOnceLock<Py<PyAny>> = pyo3::sync::PyOnceLock::new();
    let py = obj.py();
    let deque = DEQUE.get_or_try_init(py, || {
        Ok::<_, PyErr>(py.import("collections")?.getattr("deque")?.unbind())
    });
    deque.is_ok_and(|d| obj.get_type().is(d.bind(py)))
}

/// The elements of CPython container `obj`; `None` for any other object.
fn py_items(obj: &Bound<PyAny>) -> Option<(Vec<Py<PyAny>>, Vec<u8>)> {
    Some(if obj.is_exact_instance_of::<PyList>() {
        let list = obj.cast::<PyList>().ok()?;
        (list.iter().map(Bound::unbind).collect(), Vec::new())
    } else if obj.is_exact_instance_of::<PyDict>() {
        let dict = obj.cast::<PyDict>().ok()?;
        let items = dict.iter().flat_map(|(k, v)| [k.unbind(), v.unbind()]);
        (items.collect(), Vec::new())
    } else if obj.is_exact_instance_of::<PySet>() {
        let set = obj.cast::<PySet>().ok()?;
        (set.iter().map(Bound::unbind).collect(), Vec::new())
    } else if obj.is_exact_instance_of::<PyByteArray>() {
        (Vec::new(), obj.cast::<PyByteArray>().ok()?.to_vec())
    } else if is_deque(obj) {
        let items = obj.try_iter().ok()?;
        (
            items
                .map(|i| i.ok().map(Bound::unbind))
                .collect::<Option<_>>()?,
            Vec::new(),
        )
    } else {
        return None;
    })
}

impl Shared {
    /// Pair `native` and `obj`, whose contents agree now. `None` when either is
    /// not one of the paired container types.
    fn new(host: &PyHost, native: &Value, obj: &Bound<PyAny>) -> Option<Shared> {
        Some(Shared {
            agreed: Contents::read(host, native, obj)?,
            py: obj.clone().unbind(),
            native: native.clone(),
            generation: host.generation,
        })
    }

    /// Bring the copies back into agreement: a change CPython made goes to the
    /// native copy, otherwise one pythonrs made goes to the CPython copy.
    fn reconcile(&mut self, host: &mut PyHost, py: Python) -> Result<(), String> {
        let obj = self.py.bind(py).clone();
        if !py_unchanged(&obj, &self.agreed) {
            let Some((now, bytes)) = py_items(&obj) else {
                return Ok(());
            };
            self.to_native(host, py, &now, bytes)?;
        } else if !native_unchanged(host, &self.native, &self.agreed) {
            let Some((now, bytes)) = native_items(host, &self.native) else {
                return Ok(());
            };
            self.to_py(host, py, &obj, &now, &bytes)?;
        } else {
            return Ok(());
        }
        if let Some(agreed) = Contents::read(host, &self.native, &obj) {
            self.agreed = agreed;
        }
        Ok(())
    }

    /// Give the native copy the contents the CPython one has now.
    fn to_native(
        &self,
        host: &mut PyHost,
        py: Python,
        now: &[Py<PyAny>],
        bytes: Vec<u8>,
    ) -> Result<(), String> {
        // The native value of each CPython element known when they agreed.
        let known: HashMap<usize, &Value> = match host.get(&self.native) {
            Some(PyObj::List(_) | PyObj::Dict(_) | PyObj::Deque { .. }) => {
                let ptrs = self.agreed.py.iter().map(|o| o.as_ptr() as usize);
                ptrs.zip(&self.agreed.native).collect()
            }
            _ => HashMap::default(),
        };
        let mut items = Vec::with_capacity(now.len());
        for obj in now {
            items.push(match known.get(&(obj.as_ptr() as usize)) {
                Some(v) => (*v).clone(),
                None => py_to_value(host, py, obj.bind(py))?,
            });
        }
        let new = match host.get(&self.native) {
            Some(PyObj::List(_)) => PyObj::List(items),
            Some(PyObj::Bytearray(_)) => PyObj::Bytearray(bytes),
            Some(PyObj::Deque { maxlen, .. }) => PyObj::Deque {
                maxlen: *maxlen,
                items: items.into(),
            },
            Some(PyObj::Dict(_)) => {
                let mut map = crate::host::DictMap::default();
                for pair in items.chunks_exact(2) {
                    map.insert(host.to_key(&pair[0])?, (pair[0].clone(), pair[1].clone()));
                }
                PyObj::Dict(map)
            }
            Some(PyObj::Set(old)) => {
                let mut map = crate::host::SetMap::default();
                for item in items {
                    let key = host.to_key(&item)?;
                    let item = old.get(&key).cloned().unwrap_or(item);
                    map.add(key, item);
                }
                PyObj::Set(map)
            }
            _ => return Ok(()),
        };
        if let Some(slot) = host.get_mut(&self.native) {
            *slot = new;
        }
        Ok(())
    }

    /// Give the CPython copy the contents the native one has now, in as few
    /// changes as it takes: CPython may be iterating over it.
    fn to_py(
        &self,
        host: &PyHost,
        py: Python,
        obj: &Bound<PyAny>,
        now: &[Value],
        bytes: &[u8],
    ) -> Result<(), String> {
        // The CPython object of each heap value known when they agreed.
        let known: HashMap<u32, &Py<PyAny>> = if obj.is_exact_instance_of::<PySet>() {
            HashMap::default()
        } else {
            let pairs = self.agreed.native.iter().zip(&self.agreed.py);
            pairs
                .filter_map(|(v, o)| match v {
                    Value::Obj(id) => Some((*id, o)),
                    _ => None,
                })
                .collect()
        };
        let _scope = MemoScope::enter(&TO_PY_MEMO);
        remember_to_py(&self.native, obj);
        let mut items = Vec::with_capacity(now.len());
        for v in now {
            items.push(match v {
                Value::Obj(id) if known.contains_key(id) => known[id].bind(py).clone(),
                _ => value_to_py(host, py, v)?,
            });
        }
        let changed = || -> PyResult<()> {
            if let Ok(list) = obj.cast::<PyList>() {
                let kept = list.iter().zip(&items).take_while(|(a, b)| a.is(*b));
                let from = kept.count();
                return list.set_slice(from, list.len(), PyList::new(py, &items[from..])?.as_any());
            }
            if let Ok(dict) = obj.cast::<PyDict>() {
                let new = PyDict::new(py);
                for pair in items.chunks_exact(2) {
                    new.set_item(&pair[0], &pair[1])?;
                }
                for key in dict.keys() {
                    if !new.contains(&key)? {
                        dict.del_item(&key)?;
                    }
                }
                dict.update(new.as_mapping())?;
                // A key deleted and set again moved to the end.
                if !dict.keys().eq(new.keys())? {
                    dict.clear();
                    dict.update(new.as_mapping())?;
                }
                return Ok(());
            }
            if let Ok(set) = obj.cast::<PySet>() {
                let new = PySet::new(py, &items)?;
                set.call_method1("intersection_update", (&new,))?;
                set.call_method1("update", (&new,))?;
                return Ok(());
            }
            if is_deque(obj) {
                obj.call_method0("clear")?;
                obj.call_method1("extend", (PyList::new(py, &items)?,))?;
                return Ok(());
            }
            let slice = pyo3::types::PySlice::full(py);
            obj.set_item(slice, PyBytes::new(py, bytes))
        };
        changed().map_err(|e| e.to_string())
    }
}

impl Contents {
    fn read(host: &PyHost, native: &Value, obj: &Bound<PyAny>) -> Option<Contents> {
        let (native, _) = native_items(host, native)?;
        let (py, bytes) = py_items(obj)?;
        Some(Contents { native, py, bytes })
    }
}

/// Pair every container the marshal in progress has made a CPython copy of.
/// Returns their addresses, for [`settle`] and [`release`].
pub(super) fn begin_call(host: &PyHost, py: Python) -> Vec<usize> {
    let copies: Vec<(u32, Py<PyAny>)> = TO_PY_MEMO.with(|m| {
        let m = m.borrow();
        m.seen
            .iter()
            .map(|(id, o)| (*id, o.clone_ref(py)))
            .collect()
    });
    let mut call = Vec::new();
    for (id, obj) in copies {
        let obj = obj.into_bound(py);
        let Some(pair) = Shared::new(host, &Value::Obj(id), &obj) else {
            continue;
        };
        let addr = obj.as_ptr() as usize;
        with_identity(|m| m.borrow_mut().shared.pairs.insert(addr, Box::new(pair)));
        call.push(addr);
    }
    call
}

/// Whether `obj` is the CPython copy of a container of the program's.
pub(super) fn is_paired(obj: &Bound<PyAny>) -> bool {
    with_identity(|m| {
        m.borrow()
            .shared
            .pairs
            .contains_key(&(obj.as_ptr() as usize))
    })
}

/// Run `f` on the pair at `addr`, which is out of the table meanwhile: `f` can
/// convert elements, and that reads the table.
fn with_pair<R>(addr: usize, f: impl FnOnce(&mut Shared) -> R) -> Option<R> {
    let mut pair = with_identity(|m| m.borrow_mut().shared.pairs.remove(&addr))?;
    let r = f(&mut pair);
    with_identity(|m| m.borrow_mut().shared.pairs.insert(addr, pair));
    Some(r)
}

/// The call that made the pairs `call` has returned: take over the changes
/// CPython made to its copies. In the caller's marshal scope each copy stands
/// for its original from here on, so one container put into another, or
/// returned, is the original.
pub(super) fn settle(host: &mut PyHost, py: Python, call: &[usize]) {
    with_identity(|m| {
        let pairs = &m.borrow().shared.pairs;
        for pair in call.iter().filter_map(|addr| pairs.get(addr)) {
            remember_from_py(pair.py.bind(py), &pair.native);
        }
    });
    for addr in call {
        // A change that cannot cross leaves the original as it was.
        with_pair(*addr, |p| p.reconcile(host, py).ok());
    }
}

/// Drop the pairs of the call `call` that CPython does not still hold, and now
/// and then those it has let go of since. Runs outside the host borrow, as
/// releasing an object can run code.
pub(super) fn release(call: Vec<usize>) {
    if call.is_empty() {
        return;
    }
    let mut ended: Vec<Box<Shared>> = with_identity(|m| {
        let shared = &mut m.borrow_mut().shared;
        if shared.pairs.len() - call.len().min(shared.pairs.len()) > shared.sweep_at.max(64) {
            let all: Vec<_> = std::mem::take(&mut shared.pairs).into_values().collect();
            shared.sweep_at = 0;
            return all;
        }
        call.iter().filter_map(|a| shared.pairs.remove(a)).collect()
    });
    // A container inside another is held by that one's pair, too, until it goes.
    loop {
        let before = ended.len();
        ended.retain(|pair| unsafe { pyo3::ffi::Py_REFCNT(pair.py.as_ptr()) } > 1);
        if ended.len() == before {
            break;
        }
    }
    with_identity(|m| {
        let shared = &mut m.borrow_mut().shared;
        let kept = ended.into_iter().map(|p| (p.py.as_ptr() as usize, p));
        shared.pairs.extend(kept);
        if shared.sweep_at == 0 {
            shared.sweep_at = shared.pairs.len() * 2;
        }
    });
}

/// The native copy of `obj`, up to date, if it is a container the program
/// handed to CPython.
fn native_of(host: &mut PyHost, obj: &Bound<PyAny>) -> Option<Value> {
    with_pair(obj.as_ptr() as usize, |pair| {
        let _ = pair.reconcile(host, obj.py());
        (pair.generation == host.generation).then(|| pair.native.clone())
    })?
}

/// The containers CPython passed to a pythonrs callback.
#[derive(Default)]
pub(super) struct Callback {
    /// Pairs already in the table: the program's own containers.
    known: Vec<usize>,
    /// CPython's containers, paired for the length of the callback.
    made: Vec<Shared>,
}

impl Callback {
    /// Argument `obj` as the callback gets it.
    pub(super) fn argument(
        &mut self,
        host: &mut PyHost,
        py: Python,
        obj: &Bound<PyAny>,
    ) -> Result<Value, String> {
        if let Some(native) = native_of(host, obj) {
            self.known.push(obj.as_ptr() as usize);
            return Ok(native);
        }
        let v = py_to_value(host, py, obj)?;
        self.made.extend(Shared::new(host, &v, obj));
        Ok(v)
    }

    /// The callback is over: CPython's copies take over its changes. A result
    /// that is one of the containers is that container.
    pub(super) fn end(&mut self, host: &mut PyHost, py: Python, result: Option<&Value>) {
        let mut finish = |pair: &mut Shared| {
            let _ = pair.reconcile(host, py);
            if result == Some(&pair.native) {
                remember_to_py(&pair.native, pair.py.bind(py));
            }
        };
        for addr in &self.known {
            with_pair(*addr, &mut finish);
        }
        self.made.iter_mut().for_each(finish);
    }
}
