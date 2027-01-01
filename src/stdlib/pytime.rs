//! `time` — clocks, `sleep` and broken-down time, after `Modules/timemodule.c`.
//! Every clock is read through `clock_gettime`, so each one measures what its
//! name says: `process_time` counts CPU time and does not advance in `sleep`.

use crate::builtins::{check_arity, Arity};
use crate::host::{self, with_host, PyHost, PyObj};
use crate::stdlib::pyposix::{errno, os_error};
use fusevm::Value;
use libc::{c_int, clockid_t};
use std::ffi::{CStr, CString};
use std::time::Duration;

/// The module's functions and its one class.
const MEMBERS: &[&str] = &[
    "time",
    "time_ns",
    "monotonic",
    "monotonic_ns",
    "perf_counter",
    "perf_counter_ns",
    "process_time",
    "process_time_ns",
    "thread_time",
    "thread_time_ns",
    "clock_gettime",
    "clock_gettime_ns",
    "clock_settime",
    "clock_settime_ns",
    "clock_getres",
    "get_clock_info",
    "sleep",
    "gmtime",
    "localtime",
    "mktime",
    "strftime",
    "strptime",
    "struct_time",
    "asctime",
    "ctime",
    "tzset",
];

/// The `clk_id` constants of this platform.
const CLOCK_IDS: &[(&str, clockid_t)] = &[
    ("CLOCK_REALTIME", libc::CLOCK_REALTIME),
    ("CLOCK_MONOTONIC", libc::CLOCK_MONOTONIC),
    ("CLOCK_PROCESS_CPUTIME_ID", libc::CLOCK_PROCESS_CPUTIME_ID),
    ("CLOCK_THREAD_CPUTIME_ID", libc::CLOCK_THREAD_CPUTIME_ID),
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    ("CLOCK_MONOTONIC_RAW", libc::CLOCK_MONOTONIC_RAW),
    #[cfg(target_os = "macos")]
    (
        "CLOCK_MONOTONIC_RAW_APPROX",
        libc::CLOCK_MONOTONIC_RAW_APPROX,
    ),
    #[cfg(target_os = "macos")]
    ("CLOCK_UPTIME_RAW", libc::CLOCK_UPTIME_RAW),
    #[cfg(target_os = "macos")]
    ("CLOCK_UPTIME_RAW_APPROX", libc::CLOCK_UPTIME_RAW_APPROX),
    #[cfg(target_os = "linux")]
    ("CLOCK_BOOTTIME", libc::CLOCK_BOOTTIME),
    #[cfg(target_os = "linux")]
    ("CLOCK_TAI", libc::CLOCK_TAI),
];

/// The clock `PyTime_Monotonic` and `PyTime_PerfCounter` read: macOS counts
/// `mach_absolute_time()`, which is `CLOCK_UPTIME_RAW`.
#[cfg(target_os = "macos")]
const MONOTONIC: (clockid_t, &str) = (libc::CLOCK_UPTIME_RAW, "mach_absolute_time()");
#[cfg(not(target_os = "macos"))]
const MONOTONIC: (clockid_t, &str) = (libc::CLOCK_MONOTONIC, "clock_gettime(CLOCK_MONOTONIC)");

extern "C" {
    static timezone: libc::c_long;
    static daylight: c_int;
    static tzname: [*const libc::c_char; 2];
    fn tzset();
}

/// The `time` namespace.
pub fn entries(h: &mut PyHost) -> Vec<(&'static str, Value)> {
    let mut out: Vec<(&str, Value)> = MEMBERS
        .iter()
        .map(|f| (*f, h.alloc(PyObj::Builtin(format!("time.{f}")))))
        .collect();
    out.push(("_STRUCT_TM_ITEMS", Value::Int(11)));
    out.extend(CLOCK_IDS.iter().map(|(n, id)| (*n, Value::Int(*id as i64))));
    out.extend(timezone_entries(h));
    out
}

/// `init_timezone`: what the C library makes of `TZ`.
fn timezone_entries(h: &mut PyHost) -> [(&'static str, Value); 4] {
    // SAFETY: `tzset` sets the three globals, and `tzname` holds two C strings.
    let (west, has_dst, names) = unsafe {
        tzset();
        let name = |i: usize| CStr::from_ptr(tzname[i]).to_string_lossy().into_owned();
        (timezone, daylight as i64, [name(0), name(1)])
    };
    let names = names.map(|n| h.new_str(n)).to_vec();
    [
        ("timezone", Value::Int(west)),
        ("altzone", Value::Int(west - 3600)),
        ("daylight", Value::Int(has_dst)),
        ("tzname", h.new_tuple(names)),
    ]
}

/// Call `time.<f>`.
pub fn call(f: &str, args: &[Value]) -> Result<Value, String> {
    if let Some(arity) = arity(f) {
        check_arity(f, &format!("time.{f}"), arity, args.len())?;
    }
    let (clock, ns) = match f.strip_suffix("_ns") {
        Some(clock) => (clock, true),
        None => (f, false),
    };
    if let Some((id, _)) = named_clock(clock) {
        return read_clock(id, ns);
    }
    Ok(match f {
        "clock_gettime" | "clock_gettime_ns" => read_clock(clock_id(&args[0])?, ns)?,
        "clock_getres" => Value::Float(resolution(c_int_arg(&args[0])? as clockid_t)?),
        "clock_settime" | "clock_settime_ns" => {
            let id = c_int_arg(&args[0])? as clockid_t;
            let at = if ns {
                c_integer(&args[1])?
            } else {
                seconds_as_ns(&args[1])?
            };
            let ts = libc::timespec {
                tv_sec: at.div_euclid(1_000_000_000) as libc::time_t,
                tv_nsec: at.rem_euclid(1_000_000_000) as libc::c_long,
            };
            // SAFETY: `ts` outlives the call.
            checked(unsafe { libc::clock_settime(id, &ts) })?;
            Value::Undef
        }
        "get_clock_info" => clock_info(&args[0])?,
        "sleep" => {
            let ns = seconds_as_ns(&args[0])?;
            let ns = u64::try_from(ns)
                .map_err(|_| "ValueError: sleep length must be non-negative".to_string())?;
            sleep(Duration::from_nanos(ns));
            Value::Undef
        }
        "gmtime" | "localtime" => {
            let (tm, zone) = broken_down(when(args.first())?, f == "gmtime")?;
            with_host(|h| struct_time(h, &tm, &zone))
        }
        "mktime" => Value::Float(mktime(&args[0])?),
        "strftime" => strftime(args)?,
        "strptime" => {
            let module = host::import_module("_strptime")?;
            host::call_method(&module, "_strptime_time", args.to_vec(), vec![])?
        }
        "struct_time" => new_struct_time(args.first().ok_or_else(|| {
            host::type_error("structseq() missing required argument 'sequence' (pos 1)")
        })?)?,
        "asctime" => {
            let tm = match args.first() {
                Some(t) => checked_tm(time_tuple(t, "asctime")?)?,
                None => broken_down(now(), false)?.0,
            };
            asctime(&tm)
        }
        "ctime" => asctime(&broken_down(when(args.first())?, false)?.0),
        "tzset" => {
            let module = host::import_module("time")?;
            for (name, v) in with_host(timezone_entries) {
                with_host(|h| h.set_attr(&module, name, v))?;
            }
            Value::Undef
        }
        _ => return Err(host::name_error(&format!("time.{f}"))),
    })
}

/// `None` leaves the count to the function itself.
fn arity(f: &str) -> Option<Arity> {
    Some(match f {
        "sleep" | "mktime" | "clock_gettime" | "clock_gettime_ns" => Arity::ExactlyOne,
        "gmtime" | "localtime" | "ctime" => Arity::Parsed(0, 1),
        "asctime" => Arity::VarRange(0, 1),
        "clock_settime" | "clock_settime_ns" => Arity::Parsed(2, 2),
        "get_clock_info" | "clock_getres" => Arity::Parsed(1, 1),
        "strftime" => Arity::Parsed(1, 2),
        "strptime" | "struct_time" => return None,
        _ => Arity::NoArgs,
    })
}

/// The clock behind `time`, `monotonic`, … and how it is read.
fn named_clock(name: &str) -> Option<(clockid_t, &'static str)> {
    Some(match name {
        "time" => (libc::CLOCK_REALTIME, "clock_gettime(CLOCK_REALTIME)"),
        "monotonic" | "perf_counter" => MONOTONIC,
        "process_time" => (
            libc::CLOCK_PROCESS_CPUTIME_ID,
            "clock_gettime(CLOCK_PROCESS_CPUTIME_ID)",
        ),
        "thread_time" => (
            libc::CLOCK_THREAD_CPUTIME_ID,
            "clock_gettime(CLOCK_THREAD_CPUTIME_ID)",
        ),
        _ => return None,
    })
}

fn checked(ret: c_int) -> Result<(), String> {
    if ret == 0 {
        Ok(())
    } else {
        Err(os_error(errno(), None, None))
    }
}

fn read_clock(id: clockid_t, ns: bool) -> Result<Value, String> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is writable.
    checked(unsafe { libc::clock_gettime(id, &mut ts) })?;
    Ok(if ns {
        Value::Int(ts.tv_sec * 1_000_000_000 + ts.tv_nsec)
    } else {
        Value::Float(seconds(&ts))
    })
}

fn seconds(ts: &libc::timespec) -> f64 {
    ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9
}

fn resolution(id: clockid_t) -> Result<f64, String> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is writable.
    checked(unsafe { libc::clock_getres(id, &mut ts) })?;
    Ok(seconds(&ts))
}

fn clock_info(name: &Value) -> Result<Value, String> {
    let name = with_host(|h| h.as_str(name)).ok_or_else(|| {
        host::type_error(&format!(
            "get_clock_info() argument 1 must be str, not {}",
            type_name(name)
        ))
    })?;
    let (id, implementation) = named_clock(&name).ok_or("ValueError: unknown clock")?;
    let wall = name == "time";
    let resolution = if implementation == "mach_absolute_time()" {
        1e-9
    } else {
        resolution(id)?
    };
    Ok(with_host(|h| {
        let implementation = h.new_str(implementation);
        let attrs = [
            ("implementation", implementation),
            ("monotonic", Value::Bool(!wall)),
            ("adjustable", Value::Bool(wall)),
            ("resolution", Value::Float(resolution)),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        h.alloc(PyObj::Namespace { attrs })
    }))
}

fn type_name(v: &Value) -> String {
    with_host(|h| h.type_name(v))
}

/// `PyLong_AsLongLong`.
fn c_integer(v: &Value) -> Result<i64, String> {
    use num_traits::ToPrimitive;
    crate::builtins::math_integer(v)?
        .to_i64()
        .ok_or_else(|| "OverflowError: Python int too large to convert to C long".into())
}

/// The `i` argument format.
fn c_int_arg(v: &Value) -> Result<c_int, String> {
    let n = c_integer(v)?;
    c_int::try_from(n).map_err(|_| {
        format!(
            "OverflowError: signed integer is {} than {}",
            if n < 0 { "less" } else { "greater" },
            if n < 0 { "minimum" } else { "maximum" }
        )
    })
}

/// `time_clockid_converter`.
fn clock_id(v: &Value) -> Result<clockid_t, String> {
    c_int_arg(v)
        .map(|id| id as clockid_t)
        .map_err(|_| host::type_error(&format!("clk_id should be integer, not {}", type_name(v))))
}

/// `_PyTime_FromSecondsObject`: a real number of seconds as whole nanoseconds,
/// rounded away from zero (`_PyTime_ROUND_TIMEOUT`).
fn seconds_as_ns(v: &Value) -> Result<i64, String> {
    const TOO_LARGE: &str = "OverflowError: timestamp too large to convert to C PyTime_t";
    if let Value::Float(f) = v {
        if f.is_nan() {
            return Err("ValueError: Invalid value NaN (not a number)".into());
        }
        let ns = f * 1e9;
        let ns = if ns < 0.0 { ns.floor() } else { ns.ceil() };
        // 2**63 is the first double out of range.
        return if (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&ns) {
            Ok(ns as i64)
        } else {
            Err(TOO_LARGE.into())
        };
    }
    real_integer(v)?
        .checked_mul(1_000_000_000)
        .ok_or_else(|| TOO_LARGE.into())
}

/// An `int` argument of a function that takes a real number.
fn real_integer(v: &Value) -> Result<i64, String> {
    c_integer(v).map_err(|e| {
        if e.starts_with("TypeError: '") {
            host::type_error(&format!("must be real number, not {}", type_name(v)))
        } else if e.starts_with("OverflowError") {
            "OverflowError: timestamp out of range for platform time_t".into()
        } else {
            e
        }
    })
}

fn sleep(d: Duration) {
    #[cfg(feature = "stdlib-ffi")]
    crate::ffi::allow_threads(|| std::thread::sleep(d));
    #[cfg(not(feature = "stdlib-ffi"))]
    std::thread::sleep(d);
}

fn now() -> libc::time_t {
    // SAFETY: a null argument is allowed.
    unsafe { libc::time(std::ptr::null_mut()) }
}

/// `parse_time_t_args`: the optional seconds argument, now when it is missing or
/// `None`.
fn when(arg: Option<&Value>) -> Result<libc::time_t, String> {
    match arg {
        None | Some(Value::Undef) => Ok(now()),
        Some(Value::Float(f)) if f.is_nan() => {
            Err("ValueError: Invalid value NaN (not a number)".into())
        }
        Some(Value::Float(f)) if (i64::MIN as f64..i64::MAX as f64).contains(&f.floor()) => {
            Ok(f.floor() as libc::time_t)
        }
        Some(Value::Float(_)) => {
            Err("OverflowError: timestamp out of range for platform time_t".into())
        }
        Some(v) => real_integer(v).map(|t| t as libc::time_t),
    }
}

/// `_PyTime_gmtime` / `_PyTime_localtime`: the fields and the zone's name.
fn broken_down(t: libc::time_t, utc: bool) -> Result<(libc::tm, String), String> {
    // SAFETY: an all-zero `tm` is valid, and both functions fill it or fail.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        let filled = if utc {
            libc::gmtime_r(&t, &mut tm)
        } else {
            libc::localtime_r(&t, &mut tm)
        };
        if filled.is_null() {
            return Err(os_error(errno(), None, None));
        }
        let zone = if utc {
            "UTC".into()
        } else {
            CStr::from_ptr(tm.tm_zone).to_string_lossy().into_owned()
        };
        Ok((tm, zone))
    }
}

const TYPE_NAME: &str = "time.struct_time";
const ITEMS: [&str; 9] = [
    "tm_year", "tm_mon", "tm_mday", "tm_hour", "tm_min", "tm_sec", "tm_wday", "tm_yday", "tm_isdst",
];
const ATTRIBUTES: [&str; 2] = ["tm_zone", "tm_gmtoff"];

fn struct_time(h: &mut PyHost, tm: &libc::tm, zone: &str) -> Value {
    let mut fields: Vec<Value> = [
        tm.tm_year as i64 + 1900,
        tm.tm_mon as i64 + 1,
        tm.tm_mday as i64,
        tm.tm_hour as i64,
        tm.tm_min as i64,
        tm.tm_sec as i64,
        // C counts from Sunday, Python from Monday.
        (tm.tm_wday as i64 + 6) % 7,
        tm.tm_yday as i64 + 1,
        tm.tm_isdst as i64,
    ]
    .map(Value::Int)
    .to_vec();
    fields.push(h.new_str(zone));
    fields.push(Value::Int(tm.tm_gmtoff));
    struct_time_of(h, fields)
}

/// A `struct_time` of the nine items and the two fields that are attributes only.
fn struct_time_of(h: &mut PyHost, mut fields: Vec<Value>) -> Value {
    let extra = fields.split_off(ITEMS.len());
    let t = host::struct_seq(h, TYPE_NAME, ITEMS.into_iter().zip(fields).collect());
    if let Some(meta) = h.struct_seq_meta(&t, TYPE_NAME) {
        meta.extra = ATTRIBUTES
            .map(str::to_string)
            .into_iter()
            .zip(extra)
            .collect();
    }
    t
}

/// `time.struct_time(sequence)`: the nine fields, then `tm_zone` and
/// `tm_gmtoff` when the sequence holds them.
fn new_struct_time(arg: &Value) -> Result<Value, String> {
    if with_host(|h| h.struct_seq_meta(arg, TYPE_NAME).is_some()) {
        return Ok(arg.clone());
    }
    let mut fields =
        host::iter_vec(arg).map_err(|_| host::type_error("constructor requires a sequence"))?;
    let bound = match fields.len() {
        0..=8 => "at least 9",
        9..=11 => "",
        _ => "at most 11",
    };
    if !bound.is_empty() {
        return Err(host::type_error(&format!(
            "time.struct_time() takes an {bound}-sequence ({}-sequence given)",
            fields.len()
        )));
    }
    fields.resize(11, Value::Undef);
    Ok(with_host(|h| struct_time_of(h, fields)))
}

/// `gettmarg`: a time tuple as a C `tm`. The zone name of a `struct_time` is
/// returned beside it, for the caller to keep alive.
fn time_tuple(v: &Value, function: &str) -> Result<(libc::tm, Option<CString>), String> {
    let fields = with_host(|h| {
        let mut fields = match h.get(v) {
            Some(PyObj::Tuple(items)) => items.to_vec(),
            _ => return None,
        };
        if let Some(meta) = h.struct_seq_meta(v, TYPE_NAME) {
            fields.extend(meta.extra.iter().map(|(_, v)| v.clone()));
        }
        Some(fields)
    })
    .ok_or_else(|| host::type_error("Tuple or struct_time argument required"))?;
    if !matches!(fields.len(), 9 | 11) {
        return Err(host::type_error(&format!(
            "{function}(): illegal time tuple argument"
        )));
    }
    let mut n = [0 as c_int; 9];
    for (slot, field) in n.iter_mut().zip(&fields) {
        *slot = c_int_arg(field)?;
    }
    // SAFETY: an all-zero `tm` is valid.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = n[0]
        .checked_sub(1900)
        .ok_or("OverflowError: year out of range")?;
    tm.tm_mon = n[1].wrapping_sub(1);
    tm.tm_mday = n[2];
    tm.tm_hour = n[3];
    tm.tm_min = n[4];
    tm.tm_sec = n[5];
    tm.tm_wday = n[6].wrapping_add(1) % 7;
    tm.tm_yday = n[7].wrapping_sub(1);
    tm.tm_isdst = n[8];
    let zone = fields
        .get(9)
        .and_then(|z| with_host(|h| h.as_str(z)))
        .and_then(|z| CString::new(z).ok());
    if let Some(offset) = fields.get(10).filter(|o| !matches!(o, Value::Undef)) {
        tm.tm_gmtoff = c_integer(offset)? as libc::c_long;
    }
    Ok((tm, zone))
}

/// `checktm`: refuse a field `strftime` and `asctime` would index by blindly.
fn checked_tm((mut tm, _zone): (libc::tm, Option<CString>)) -> Result<libc::tm, String> {
    if tm.tm_mon == -1 {
        tm.tm_mon = 0;
    }
    if tm.tm_mday == 0 {
        tm.tm_mday = 1;
    }
    if tm.tm_yday == -1 {
        tm.tm_yday = 0;
    }
    let bad = [
        ((0..=11).contains(&tm.tm_mon), "month"),
        ((1..=31).contains(&tm.tm_mday), "day of month"),
        ((0..=23).contains(&tm.tm_hour), "hour"),
        ((0..=59).contains(&tm.tm_min), "minute"),
        ((0..=61).contains(&tm.tm_sec), "seconds"),
        (tm.tm_wday >= 0, "day of week"),
        ((0..=365).contains(&tm.tm_yday), "day of year"),
    ]
    .into_iter()
    .find(|(ok, _)| !ok);
    match bad {
        Some((_, field)) => Err(format!("ValueError: {field} out of range")),
        None => Ok(tm),
    }
}

fn mktime(v: &Value) -> Result<f64, String> {
    let (mut tm, _zone) = time_tuple(v, "mktime")?;
    // A successful call always sets the day of the week.
    tm.tm_wday = -1;
    // SAFETY: `tm` is writable and `mktime` does not read its zone name.
    let t = unsafe { libc::mktime(&mut tm) };
    if t == -1 && tm.tm_wday == -1 {
        return Err("OverflowError: mktime argument out of range".into());
    }
    Ok(t as f64)
}

fn asctime(tm: &libc::tm) -> Value {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let text = format!(
        "{} {}{:3} {:02}:{:02}:{:02} {}",
        DAYS[tm.tm_wday as usize],
        MONTHS[tm.tm_mon as usize],
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        1900 + tm.tm_year as i64
    );
    with_host(|h| h.new_str(text))
}

fn strftime(args: &[Value]) -> Result<Value, String> {
    let format = with_host(|h| h.as_str(&args[0])).ok_or_else(|| {
        host::type_error(&format!(
            "strftime() argument 1 must be str, not {}",
            type_name(&args[0])
        ))
    })?;
    // `zone` must outlive every use of `tm`, which points into it.
    let zone;
    let mut tm = match args.get(1) {
        Some(t) => {
            let (fields, name) = time_tuple(t, "strftime")?;
            zone = name;
            let mut tm = checked_tm((fields, None))?;
            if let Some(name) = &zone {
                tm.tm_zone = name.as_ptr() as _;
            }
            tm
        }
        None => broken_down(now(), false)?.0,
    };
    tm.tm_isdst = tm.tm_isdst.clamp(-1, 1);
    // Only runs of ASCII text go through the C library; anything else is copied
    // up to the next directive.
    let mut out = String::new();
    let mut rest = format.as_str();
    while !rest.is_empty() {
        let ascii = rest
            .find(|c: char| c == '\0' || !c.is_ascii())
            .unwrap_or(rest.len());
        out.push_str(&strftime_ascii(&rest[..ascii], &tm));
        rest = &rest[ascii..];
        let literal = rest.find('%').unwrap_or(rest.len());
        out.push_str(&rest[..literal]);
        rest = &rest[literal..];
    }
    Ok(with_host(|h| h.new_str(out)))
}

/// `time_strftime1`: grow the buffer until the text fits. An empty result is
/// believed once the buffer is 256 times the size of the format.
fn strftime_ascii(format: &str, tm: &libc::tm) -> String {
    if format.is_empty() {
        return String::new();
    }
    let c_format = CString::new(format).expect("the caller splits at NUL");
    let mut buf = vec![0u8; 1024];
    loop {
        // SAFETY: `buf.len()` bytes are writable, and `tm` is fully initialized.
        let n = unsafe { libc::strftime(buf.as_mut_ptr() as _, buf.len(), c_format.as_ptr(), tm) };
        if n > 0 || buf.len() >= 256 * format.len() {
            buf.truncate(n);
            return String::from_utf8_lossy(&buf).into_owned();
        }
        buf.resize(buf.len() * 2, 0);
    }
}
