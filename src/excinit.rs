//! What a user exception class inherits from its builtin base: the `tp_new` and
//! `tp_init` slots of `Objects/exceptions.c` (`BaseException_new`,
//! `SystemExit_init`, `OSError_new`, …), run on an instance of the class. The
//! builtin types themselves are built by
//! `builtins::construct_builtin_exception`.

use crate::builtins;
use crate::excgroup;
use crate::excunicode;
use crate::host::{self, type_error, with_host, PyHost, PyObj};
use fusevm::Value;

type Kwargs = [(String, Value)];

/// The builtin types with an initializer of their own; any other inherits
/// `BaseException_init`.
const OWN_INIT: &[&str] = &[
    "SystemExit",
    "StopIteration",
    "ImportError",
    "AttributeError",
    "NameError",
    "OSError",
    "SyntaxError",
    "UnicodeEncodeError",
    "UnicodeDecodeError",
    "UnicodeTranslateError",
    "re.PatternError",
];

/// The builtin type whose `tp_init` the classes of `mro` inherit.
pub fn init_owner(mro: &[String]) -> &'static str {
    mro.iter()
        .find_map(|c| OWN_INIT.iter().find(|o| *o == c))
        .copied()
        .unwrap_or("BaseException")
}

/// Whether the initializer of `owner` takes keyword arguments of its own; every
/// other one refuses them.
pub fn parses_keywords(owner: &str) -> bool {
    matches!(
        owner,
        "ImportError" | "AttributeError" | "NameError" | "re.PatternError"
    )
}

/// Store exception member `name` (`args`, `errno`, …) of `e`: the field of the
/// C struct, whatever the class calls by that name.
pub fn set_member(h: &mut PyHost, e: &Value, name: &str, val: Value) {
    if name == "args" && matches!(h.get(e), Some(PyObj::Exception { .. })) {
        let _ = h.set_attr(e, name, val);
    } else if let Value::Obj(id) = e {
        h.func_attrs
            .entry(*id)
            .or_default()
            .insert(name.to_string(), val);
    }
}

pub fn no_keywords(class: &str, kwargs: &Kwargs) -> Result<(), String> {
    if kwargs.is_empty() {
        return Ok(());
    }
    let class = with_host(|h| h.class_display_name(class));
    Err(type_error(&format!("{class}() takes no keyword arguments")))
}

/// `oserror_use_init`: a class overriding `__init__` but not `__new__` has its
/// arguments parsed by `OSError.__init__`, every other one by `__new__`.
fn oserror_uses_init(h: &PyHost, class: &str) -> bool {
    h.class_lookup(class, "__init__").is_some() && h.class_lookup(class, "__new__").is_none()
}

/// `oserror_init`: the four fields (`None` when not given) and `args` cut to
/// `(errno, strerror)`.
fn bind_oserror(h: &mut PyHost, inst: &Value, class: &str, args: Vec<Value>) {
    let parts = host::oserror_parts(h, class, args);
    for name in ["errno", "strerror", "filename", "filename2"] {
        set_member(h, inst, name, Value::Undef);
    }
    for (name, val) in parts.attrs {
        set_member(h, inst, name, val);
    }
    let args = h.new_tuple(parts.args);
    set_member(h, inst, "args", args);
}

/// `tp_new` for user exception class `class`: the instance with its `args`.
pub fn new_instance(class: &str, args: &[Value], kwargs: &Kwargs) -> Result<Value, String> {
    let (group, oserror, parse_in_init) = with_host(|h| {
        (
            excgroup::class_is_group(h, class),
            h.mro_of(class).iter().any(|c| c == "OSError"),
            oserror_uses_init(h, class),
        )
    });
    if group {
        return with_host(|h| excgroup::construct(h, class, args));
    }
    if oserror && !parse_in_init {
        no_keywords(class, kwargs)?;
    }
    Ok(with_host(|h| {
        let inst = h.new_instance(class.to_string(), host::NameMap::default());
        if oserror {
            let args = if parse_in_init { &[] } else { args };
            bind_oserror(h, &inst, class, args.to_vec());
        } else {
            let args = h.new_tuple(args.to_vec());
            set_member(h, &inst, "args", args);
        }
        inst
    }))
}

/// `tp_init` of builtin exception type `owner` (see [`init_owner`]) on `inst`.
pub fn init(inst: &Value, owner: &str, args: Vec<Value>, kwargs: &Kwargs) -> Result<(), String> {
    let class = with_host(|h| match h.get(inst) {
        Some(PyObj::Instance(i)) => i.class.clone(),
        Some(PyObj::Exception { class, .. }) => class.clone(),
        _ => owner.to_string(),
    });
    if owner == "OSError" {
        if !with_host(|h| oserror_uses_init(h, &class)) {
            return Ok(());
        }
        no_keywords(&class, kwargs)?;
        with_host(|h| bind_oserror(h, inst, &class, args));
        return Ok(());
    }
    if !parses_keywords(owner) {
        no_keywords(&class, kwargs)?;
    }
    let tuple = with_host(|h| {
        let tuple = h.new_tuple(args.clone());
        set_member(h, inst, "args", tuple.clone());
        tuple
    });
    match owner {
        "SystemExit" if !args.is_empty() => {
            let code = if let [code] = args.as_slice() {
                code.clone()
            } else {
                tuple
            };
            with_host(|h| set_member(h, inst, "code", code));
        }
        "StopIteration" => {
            let value = args.first().cloned().unwrap_or(Value::Undef);
            with_host(|h| set_member(h, inst, "value", value));
        }
        "ImportError" => builtins::import_error_init(inst, &args, kwargs)?,
        "AttributeError" | "NameError" => builtins::name_error_init(inst, owner, kwargs)?,
        "SyntaxError" => builtins::syntax_error_init(inst, &args)?,
        "re.PatternError" => builtins::pattern_error_init(inst, &args, kwargs)?,
        _ if excunicode::is_unicode_error_class(owner) => excunicode::init(inst, owner, &args)?,
        _ => {}
    }
    Ok(())
}
