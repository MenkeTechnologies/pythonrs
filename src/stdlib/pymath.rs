//! The parts of `math` that are more than one call into the C library, after
//! `Modules/mathmodule.c`.

use crate::builtins::{math_integer, math_real};
use crate::host::{self, with_host};
use fusevm::{NumOp, Value};
use num_bigint::{BigInt, Sign};
use num_traits::ToPrimitive;

/// `math.frexp`: `x == m * 2**e` with `0.5 <= abs(m) < 1`.
pub fn frexp(x: f64) -> (f64, i64) {
    if x == 0.0 || !x.is_finite() {
        return (x, 0);
    }
    const EXPONENT: u64 = 0x7ff << 52;
    // A subnormal is scaled up to a normal number first.
    let (bits, scale) = if x.is_subnormal() {
        ((x * (1u64 << 54) as f64).to_bits(), 54)
    } else {
        (x.to_bits(), 0)
    };
    let e = ((bits & EXPONENT) >> 52) as i64 - 1022 - scale;
    (f64::from_bits((bits & !EXPONENT) | (1022 << 52)), e)
}

/// `math.modf`: the fractional and integral parts, both with the sign of `x`.
pub fn modf(x: f64) -> (f64, f64) {
    if x.is_infinite() {
        return (0.0_f64.copysign(x), x);
    }
    ((x - x.trunc()).copysign(x), x.trunc())
}

/// `math.nextafter(x, y, steps=steps)`.
pub fn nextafter(x: f64, y: f64, steps: &Value) -> Result<f64, String> {
    let steps = match steps {
        Value::Undef => 1,
        steps => {
            let steps = math_integer(steps)?;
            if steps.sign() == Sign::Minus {
                return Err("ValueError: steps must be a non-negative integer".into());
            }
            steps.to_u64().unwrap_or(u64::MAX)
        }
    };
    Ok(step_towards(x, y, steps))
}

/// The float `steps` representable values after `x` towards `y`, never past it.
fn step_towards(x: f64, y: f64, steps: u64) -> f64 {
    const SIGN: u64 = 1 << 63;
    if steps == 0 || x.is_nan() {
        return x;
    }
    if y.is_nan() || x == y {
        return y;
    }
    let (ux, uy) = (x.to_bits(), y.to_bits());
    let (ax, ay) = (ux & !SIGN, uy & !SIGN);
    if (ux ^ uy) & SIGN != 0 {
        if ax + ay <= steps {
            y
        } else if ax < steps {
            f64::from_bits((uy & SIGN) | (steps - ax))
        } else {
            f64::from_bits(ux - steps)
        }
    } else if ax.abs_diff(ay) < steps {
        y
    } else if ax > ay {
        f64::from_bits(ux - steps)
    } else {
        f64::from_bits(ux + steps)
    }
}

/// `math.ulp`.
pub fn ulp(x: f64) -> f64 {
    let x = x.abs();
    if !x.is_finite() {
        return x;
    }
    let next = step_towards(x, f64::INFINITY, 1);
    if next.is_infinite() {
        x - step_towards(x, 0.0, 1)
    } else {
        next - x
    }
}

/// `math.fmax`: a NaN loses to a number and `-0.0` to `0.0`.
pub fn fmax(x: f64, y: f64) -> f64 {
    if x > y || y.is_nan() || (x == y && x.is_sign_positive()) {
        x
    } else {
        y
    }
}

/// `math.fma`.
pub fn fma(x: f64, y: f64, z: f64) -> Result<f64, String> {
    let r = x.mul_add(y, z);
    if r.is_nan() && !x.is_nan() && !y.is_nan() && !z.is_nan() {
        return Err("ValueError: invalid operation in fma".into());
    }
    if r.is_infinite() && x.is_finite() && y.is_finite() && z.is_finite() {
        return Err("OverflowError: overflow in fma".into());
    }
    Ok(r)
}

/// The coordinate differences `math.dist(p, q)` takes the norm of.
pub fn differences(p: &Value, q: &Value) -> Result<Vec<f64>, String> {
    let (p, q) = (host::iter_vec(p)?, host::iter_vec(q)?);
    if p.len() != q.len() {
        return Err("ValueError: both points must have the same number of dimensions".into());
    }
    p.iter()
        .zip(&q)
        .map(|(p, q)| Ok((math_real(p)? - math_real(q)?).abs()))
        .collect()
}

/// `loghelper`: `log` of a real number, or of an int of any size.
pub fn log(v: &Value, log: fn(f64) -> f64) -> Result<f64, String> {
    let int = with_host(|h| h.big_val(v));
    if int.as_ref().is_some_and(|n| n.sign() != Sign::Plus) {
        return Err("ValueError: expected a positive input".into());
    }
    match (math_real(v), int) {
        (Ok(x), _) if x.is_nan() || x > 0.0 => Ok(log(x)),
        (Ok(x), _) => Err(format!(
            "ValueError: expected a positive input, got {}",
            with_host(|h| h.repr_of(&Value::Float(x)))
        )),
        (Err(e), Some(n)) if e.starts_with("OverflowError") => {
            let (m, e) = frexp_int(&n);
            Ok(log(2.0).mul_add(e as f64, log(m)))
        }
        (Err(e), _) => Err(e),
    }
}

/// `_PyLong_Frexp` of an int too large for a `double`.
fn frexp_int(n: &BigInt) -> (f64, u64) {
    let bits = n.bits();
    let shift = bits - 64;
    let top: BigInt = n >> shift;
    // The bits shifted out decide only which way a tie rounds.
    let sticky = u64::from(n.trailing_zeros().is_some_and(|z| z < shift));
    let top = top.to_u64().unwrap_or(u64::MAX) | sticky;
    (top as f64 / 18_446_744_073_709_551_616.0, bits)
}

/// Shewchuk's exact running sum, which `fsum` and `sumprod` round once.
#[derive(Default)]
struct ExactSum {
    partials: Vec<f64>,
    special: f64,
    infinities: f64,
}

impl ExactSum {
    fn add(&mut self, value: f64) -> Result<(), String> {
        let mut x = value;
        let mut kept = 0;
        for j in 0..self.partials.len() {
            let mut y = self.partials[j];
            if x.abs() < y.abs() {
                std::mem::swap(&mut x, &mut y);
            }
            let hi = x + y;
            let lo = y - (hi - x);
            if lo != 0.0 {
                self.partials[kept] = lo;
                kept += 1;
            }
            x = hi;
        }
        self.partials.truncate(kept);
        if x == 0.0 {
            return Ok(());
        }
        if x.is_finite() {
            self.partials.push(x);
            return Ok(());
        }
        if value.is_finite() {
            return Err("OverflowError: intermediate overflow in fsum".into());
        }
        if value.is_infinite() {
            self.infinities += value;
        }
        self.special += value;
        self.partials.clear();
        Ok(())
    }

    fn total(mut self) -> Result<f64, String> {
        if self.special != 0.0 {
            return if self.infinities.is_nan() {
                Err("ValueError: -inf + inf in fsum".into())
            } else {
                Ok(self.special)
            };
        }
        let Some(mut hi) = self.partials.pop() else {
            return Ok(0.0);
        };
        let mut lo = 0.0;
        while let Some(y) = self.partials.pop() {
            let x = hi;
            hi = x + y;
            lo = y - (hi - x);
            if lo != 0.0 {
                break;
            }
        }
        // Round half to even across the partials left.
        if let Some(&next) = self.partials.last() {
            if (lo < 0.0 && next < 0.0) || (lo > 0.0 && next > 0.0) {
                let y = lo * 2.0;
                let x = hi + y;
                if y == x - hi {
                    hi = x;
                }
            }
        }
        Ok(hi)
    }
}

/// `math.fsum`.
pub fn fsum(iterable: &Value) -> Result<f64, String> {
    let it = host::make_iterator(iterable)?;
    let mut sum = ExactSum::default();
    while let Some(item) = host::iter_step(&it)? {
        sum.add(math_real(&item)?)?;
    }
    sum.total()
}

fn multiply(a: &Value, b: &Value) -> Result<Value, String> {
    crate::builtins::numeric_hook(NumOp::Mul, a, b)
}

fn add(a: &Value, b: &Value) -> Result<Value, String> {
    crate::builtins::numeric_hook(NumOp::Add, a, b)
}

/// `math.prod`.
pub fn prod(iterable: &Value, start: Value) -> Result<Value, String> {
    let it = host::make_iterator(iterable)?;
    let mut product = start;
    while let Some(item) = host::iter_step(&it)? {
        product = multiply(&product, &item)?;
    }
    Ok(product)
}

/// `math.sumprod`: exact while the terms are ints, correctly rounded while a
/// pair holds a float, and ordinary arithmetic from the first pair that is
/// neither.
pub fn sumprod(p: &Value, q: &Value) -> Result<Value, String> {
    let (p, q) = (host::make_iterator(p)?, host::make_iterator(q)?);
    let mut total = Value::Int(0);
    let mut floats = Some(ExactSum::default());
    let mut pending = false;
    loop {
        let pair = match (host::iter_step(&p)?, host::iter_step(&q)?) {
            (Some(a), Some(b)) => Some((a, b)),
            (None, None) => None,
            _ => return Err("ValueError: Inputs are not the same length".into()),
        };
        if let Some((a, b)) = &pair {
            if matches!((a, b), (Value::Int(_), Value::Int(_))) && !pending {
                total = add(&total, &multiply(a, b)?)?;
                continue;
            }
            if let (Some(sum), Some((x, y))) = (&mut floats, float_pair(a, b)) {
                let product = x * y;
                if product.is_finite() {
                    sum.add(product)?;
                    sum.add(x.mul_add(y, -product))?;
                    pending = true;
                    continue;
                }
            }
        }
        if let Some(sum) = floats.take() {
            if pending {
                total = add(&total, &Value::Float(sum.total()?))?;
                pending = false;
            }
        }
        match pair {
            Some((a, b)) => total = add(&total, &multiply(&a, &b)?)?,
            None => return Ok(total),
        }
    }
}

/// A pair with at least one float in it, the other a float, an int or a bool.
fn float_pair(a: &Value, b: &Value) -> Option<(f64, f64)> {
    let real = |v: &Value| match v {
        Value::Float(f) => Some(*f),
        Value::Int(n) => Some(*n as f64),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    };
    matches!((a, b), (Value::Float(_), _) | (_, Value::Float(_)))
        .then(|| Some((real(a)?, real(b)?)))
        .flatten()
}
