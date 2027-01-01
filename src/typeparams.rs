//! PEP 695/696 type parameters: what `def f[T]`, `class C[T]` and
//! `type A[T] = …` create.
//!
//! A bound, a constraint tuple, a default and an alias's value are all lazy:
//! the compiler hands each over as a function of the whole parameter list
//! (`Compiler::emit_type_evaluator`), and it runs when the attribute is first
//! read, so it may name something defined later.
//!
//! When `typing` is CPython's own (the `stdlib-ffi` bridge), the parameters
//! and aliases are CPython's `TypeVar`, `TypeVarTuple`, `ParamSpec` and
//! `TypeAliasType`, because `typing` inspects them in C. Otherwise they are the
//! native [`PyObj::TypeVarLike`] and [`PyObj::TypeAlias`].

use crate::host::{self, with_host, PyHost, PyObj, TypeVarKind};
use fusevm::Value;

/// One parameter as the compiler describes it.
pub struct TypeParamSpec {
    pub kind: TypeVarKind,
    pub name: String,
    /// `bound` computes the constraint tuple rather than an upper bound.
    pub constrained: bool,
    /// The function computing the bound, or `None`.
    pub bound: Value,
    /// The function computing the default, or `None`.
    pub default: Value,
}

/// The attribute-map key a parameter's pending evaluator is kept under until
/// `attr` is read. Not an identifier, so no program can name it.
fn pending_key(attr: &str) -> String {
    format!(".{attr}")
}

/// Key of the parameter tuple a pending evaluator is called with.
const SIBLINGS: &str = ".params";

/// Read the flat `name, kind, bound, default` list `TYPE_PARAMS` receives.
/// Kinds: 0 `TypeVar`, 1 `TypeVarTuple`, 2 `ParamSpec`, 3 constrained `TypeVar`.
pub fn parse_specs(list: &Value) -> Vec<TypeParamSpec> {
    with_host(|h| {
        let Some(PyObj::List(flat)) = h.get(list) else {
            return Vec::new();
        };
        flat.chunks(4)
            .map(|p| TypeParamSpec {
                kind: match p[1] {
                    Value::Int(1) => TypeVarKind::TypeVarTuple,
                    Value::Int(2) => TypeVarKind::ParamSpec,
                    _ => TypeVarKind::TypeVar,
                },
                name: h.as_str(&p[0]).unwrap_or_else(|| p[0].to_str()),
                constrained: matches!(p[1], Value::Int(3)),
                bound: p[2].clone(),
                default: p[3].clone(),
            })
            .collect()
    })
}

/// `__name__` of the running module, which a parameter or alias records.
fn current_module(h: &mut PyHost) -> Value {
    h.read_global("__name__")
        .unwrap_or_else(|| h.new_str("__main__".to_string()))
}

/// The tuple of type parameters `specs` describe.
pub fn create(specs: Vec<TypeParamSpec>) -> Result<Value, String> {
    #[cfg(feature = "stdlib-ffi")]
    {
        let module = with_host(current_module);
        if let Some(params) = crate::ffi::type_params(&module, &specs)? {
            return Ok(params);
        }
    }
    Ok(native_params(specs))
}

fn native_params(specs: Vec<TypeParamSpec>) -> Value {
    with_host(|h| {
        let mut params = Vec::with_capacity(specs.len());
        let mut pending = Vec::new();
        for s in specs {
            let infer = vec![("infer_variance".to_string(), Value::Bool(true))];
            let param = h.make_type_var(s.kind, s.name, vec![], infer);
            let bound_attr = if s.constrained {
                "__constraints__"
            } else {
                "__bound__"
            };
            for (attr, f) in [(bound_attr, s.bound), ("__default__", s.default)] {
                if !matches!(f, Value::Undef) {
                    pending.push((param.clone(), attr, f));
                }
            }
            params.push(param);
        }
        let all = h.new_tuple(params);
        for (param, attr, f) in pending {
            h.type_param_attr_set(&param, &pending_key(attr), f);
            h.type_param_attr_set(&param, SIBLINGS, all.clone());
        }
        all
    })
}

/// Whether reading `param.attr` must first run an evaluator.
pub fn is_pending(h: &PyHost, param: &Value, attr: &str) -> bool {
    matches!(attr, "__bound__" | "__constraints__" | "__default__")
        && h.type_param_attr(param, &pending_key(attr))
            .is_some_and(|f| !matches!(f, Value::Undef))
}

/// `param.attr` on first read: run its evaluator and keep the result. An error
/// leaves it pending, so the next read tries again.
pub fn evaluate(param: &Value, attr: &str) -> Result<Value, String> {
    let key = pending_key(attr);
    let (f, siblings) = with_host(|h| {
        (
            h.type_param_attr(param, &key),
            h.type_param_attr(param, SIBLINGS),
        )
    });
    let siblings = siblings.map_or(Ok(vec![]), |t| host::iter_vec(&t))?;
    let value = host::invoke(&f.unwrap_or(Value::Undef), siblings, vec![])?;
    with_host(|h| {
        h.type_param_attr_set(param, attr, value.clone());
        h.type_param_attr_set(param, &key, Value::Undef);
    });
    Ok(value)
}

/// `type name[specs] = value`, `evaluate` computing the value from the
/// parameters and `qualname` naming the alias.
pub fn alias(
    qualname: String,
    evaluate: Value,
    specs: Vec<TypeParamSpec>,
) -> Result<Value, String> {
    let module = with_host(current_module);
    #[cfg(feature = "stdlib-ffi")]
    if let Some(alias) = crate::ffi::type_alias(&module, &qualname, &evaluate, &specs)? {
        return Ok(alias);
    }
    let params = native_params(specs);
    Ok(with_host(|h| {
        h.alloc(PyObj::TypeAlias {
            qualname,
            module,
            params,
            evaluate,
            value: Value::Undef,
        })
    }))
}

/// `Generic[params]`, the base `class C[T]` gets: `_Py_subscript_generic`,
/// which unpacks each `TypeVarTuple` (`Generic[*Ts]`; the native one has no
/// `Unpack` to become) and makes the alias with `typing._GenericAlias` itself.
pub fn generic_base(params: &Value) -> Result<Value, String> {
    let typing = host::import_module("typing")?;
    let generic = with_host(|h| h.get_attr(&typing, "Generic"))?;
    let mut args = Vec::new();
    for p in host::iter_vec(params)? {
        if with_host(|h| h.foreign_id(&p).is_some() && h.type_name(&p) == "TypeVarTuple") {
            args.extend(host::iter_vec(&p)?);
        } else {
            args.push(p);
        }
    }
    let (args, alias) = with_host(|h| {
        let args = h.new_tuple(args);
        (args, h.get_attr(&typing, "_GenericAlias"))
    });
    host::invoke(&alias?, vec![generic, args], vec![])
}
