//! libm for Prism's libSystem. `loos-prism` is `no_std`, so the transcendental functions are
//! implemented here with the usual range reductions and series. Accuracy is a few ulps for the
//! ranges tools use (formatting, calculators, unit conversion); extremely large arguments lose
//! precision exactly as a fast libm does.

use crate::libsys::{Act, Call, Func};

macro_rules! f {
    ($name:literal, |$c:ident| $body:expr) => {
        ($name, { fn h($c: &mut Call) -> Act { $body } h } as Func)
    };
}

const LN2: f64 = 0.693147180559945309417232121458;
const LN2_HI: f64 = 6.93147180369123816490e-01;
const LN2_LO: f64 = 1.90821492927058770002e-10;
const INV_LN2: f64 = 1.44269504088896338700;
const LN10: f64 = 2.30258509299404568402;
const PI: f64 = 3.14159265358979323846;
const PI_2: f64 = 1.57079632679489661923;
const PI_2_HI: f64 = 1.57079632673412561417e+00;
const PI_2_LO: f64 = 6.07710050650619224932e-11;
const PI_4: f64 = 0.785398163397448309616;

fn trunc(x: f64) -> f64 {
    if !x.is_finite() || x.abs() >= 9.223_372_036_854_776e18 {
        return x;
    }
    (x as i64) as f64
}

fn floor(x: f64) -> f64 {
    if !x.is_finite() || x.abs() >= 9.223_372_036_854_776e18 {
        return x;
    }
    let t = trunc(x);
    if t > x {
        t - 1.0
    } else {
        t
    }
}

fn ceil(x: f64) -> f64 {
    if !x.is_finite() || x.abs() >= 9.223_372_036_854_776e18 {
        return x;
    }
    let t = trunc(x);
    if t < x {
        t + 1.0
    } else {
        t
    }
}

/// Round half away from zero (the C `round`, and what `rint` does without a current rounding mode).
fn round(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    if x >= 0.0 {
        floor(x + 0.5)
    } else {
        ceil(x - 0.5)
    }
}

fn fabs(x: f64) -> f64 {
    f64::from_bits(x.to_bits() & 0x7fff_ffff_ffff_ffff)
}

fn scalbn(x: f64, mut n: i32) -> f64 {
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    let mut y = x;
    while n > 1023 {
        y *= 8.988_465_674_311_58e307;
        n -= 1023;
    }
    while n < -1022 {
        y *= 2.225_073_858_507_201_4e-308;
        n += 1022;
    }
    let scale = f64::from_bits(((n + 1023) as u64) << 52);
    y * scale
}

fn exp(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x > 709.782_712_893_384 {
        return f64::INFINITY;
    }
    if x < -745.133_219_101_941_1 {
        return 0.0;
    }
    let k = round(x * INV_LN2);
    let r = x - k * LN2_HI - k * LN2_LO;
    let mut term = 1.0;
    let mut sum = 1.0;
    for i in 1..=13 {
        term *= r / i as f64;
        sum += term;
    }
    scalbn(sum, k as i32)
}

fn exp2(x: f64) -> f64 {
    exp(x * LN2)
}

fn expm1(x: f64) -> f64 {    if x.abs() < 0.35 {
        let mut term = x;
        let mut sum = x;
        for i in 2..=16 {
            term *= x / i as f64;
            sum += term;
        }
        sum
    } else {
        exp(x) - 1.0
    }
}

fn log(x: f64) -> f64 {
    if x.is_nan() || x < 0.0 {
        return f64::NAN;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x == f64::INFINITY {
        return x;
    }
    let bits = x.to_bits();
    let mut e = ((bits >> 52) & 0x7ff) as i32 - 1023;
    let mut m = f64::from_bits((bits & 0x000f_ffff_ffff_ffff) | 0x3ff0_0000_0000_0000);
    if m > 1.414_213_562_373_095_1 {
        m *= 0.5;
        e += 1;
    }
    let t = (m - 1.0) / (m + 1.0);
    let t2 = t * t;
    let mut p = t;
    let mut sum = 0.0;
    let mut n = 1;
    for _ in 0..20 {
        sum += p / n as f64;
        p *= t2;
        n += 2;
    }
    2.0 * sum + e as f64 * LN2
}

fn log2(x: f64) -> f64 {
    log(x) / LN2
}

fn log10(x: f64) -> f64 {
    log(x) / LN10
}

fn log1p(x: f64) -> f64 {
    if x.abs() < 0.25 {
        let mut term = x;
        let mut sum = x;
        for i in 2..=20 {
            term *= -x;
            sum += term / i as f64;
        }
        sum
    } else {
        log(1.0 + x)
    }
}

fn sqrt(x: f64) -> f64 {
    if x.is_nan() || x < 0.0 {
        return f64::NAN;
    }
    if x == 0.0 || x == f64::INFINITY {
        return x;
    }
    // Exponential/logarithm start, then Newton converges in two more steps.
    let mut y = exp(0.5 * log(x));
    for _ in 0..3 {
        y = 0.5 * (y + x / y);
    }
    y
}

fn sin_cos(x: f64) -> (f64, f64) {
    if !x.is_finite() {
        return (f64::NAN, f64::NAN);
    }
    let k = round(x / PI_2);
    let r = x - k * PI_2_HI - k * PI_2_LO;
    let r2 = r * r;
    let mut s = r;
    let mut st = r;
    for n in 1..=10 {
        st *= -r2 / (((2 * n) * (2 * n + 1)) as f64);
        s += st;
    }
    let mut c = 1.0;
    let mut ct = 1.0;
    for n in 1..=10 {
        ct *= -r2 / (((2 * n - 1) * (2 * n)) as f64);
        c += ct;
    }
    match (k as i64) & 3 {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    }
}

fn sin(x: f64) -> f64 {
    sin_cos(x).0
}
fn cos(x: f64) -> f64 {
    sin_cos(x).1
}
fn tan(x: f64) -> f64 {
    let (s, c) = sin_cos(x);
    s / c
}

fn atan(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x == f64::INFINITY {
        return PI_2;
    }
    if x == f64::NEG_INFINITY {
        return -PI_2;
    }
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let mut a = fabs(x);
    let mut invert = false;
    if a > 1.0 {
        a = 1.0 / a;
        invert = true;
    }
    let mut add = 0.0;
    if a > 0.414_213_562_373_095_1 {
        a = (a - 1.0) / (a + 1.0);
        add = PI_4;
    }
    let a2 = a * a;
    let mut term = a;
    let mut sum = a;
    for n in 1..=24 {
        term *= -a2;
        sum += term / (2 * n + 1) as f64;
    }
    let core = add + sum;
    sign * if invert { PI_2 - core } else { core }
}

fn atan2(y: f64, x: f64) -> f64 {
    if x > 0.0 {
        atan(y / x)
    } else if x < 0.0 {
        if y >= 0.0 {
            atan(y / x) + PI
        } else {
            atan(y / x) - PI
        }
    } else if y > 0.0 {
        PI_2
    } else if y < 0.0 {
        -PI_2
    } else {
        0.0
    }
}

fn asin(x: f64) -> f64 {
    if x > 1.0 || x < -1.0 || x.is_nan() {
        return f64::NAN;
    }
    if x == 1.0 {
        return PI_2;
    }
    if x == -1.0 {
        return -PI_2;
    }
    atan(x / sqrt(1.0 - x * x))
}

fn acos(x: f64) -> f64 {
    PI_2 - asin(x)
}

fn pow(x: f64, y: f64) -> f64 {
    if y == 0.0 {
        return 1.0;
    }
    if x == 1.0 {
        return 1.0;
    }
    if x == 0.0 {
        return if y < 0.0 { f64::INFINITY } else { 0.0 };
    }
    if x < 0.0 {
        if y != trunc(y) {
            return f64::NAN;
        }
        let r = exp(y * log(-x));
        return if (y as i64) & 1 != 0 { -r } else { r };
    }
    exp(y * log(x))
}

impl Call<'_> {
    fn f1(&mut self, f: fn(f64) -> f64) -> Act {
        let x = self.abi.float(self.mem);
        let r = f(x);
        self.abi.ret_f64(r);
        Act::Done
    }
    fn f2(&mut self, f: fn(f64, f64) -> f64) -> Act {
        let x = self.abi.float(self.mem);
        let y = self.abi.float(self.mem);
        let r = f(x, y);
        self.abi.ret_f64(r);
        Act::Done
    }
    fn i1f(&mut self, f: fn(f64, i32) -> f64) -> Act {
        let x = self.abi.float(self.mem);
        let n = self.abi.int(self.mem) as i32;
        let r = f(x, n);
        self.abi.ret_f64(r);
        Act::Done
    }
}

fn cbrt(x: f64) -> f64 {
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    let s = if x < 0.0 { -1.0 } else { 1.0 };
    let mut y = exp(log(fabs(x)) / 3.0);
    for _ in 0..3 {
        y -= (y * y * y - fabs(x)) / (3.0 * y * y);
    }
    s * y
}

fn hypot(x: f64, y: f64) -> f64 {
    let a = fabs(x);
    let b = fabs(y);
    let m = if a > b { a } else { b };
    if m == 0.0 || !m.is_finite() {
        return m;
    }
    let (p, q) = (a / m, b / m);
    m * sqrt(p * p + q * q)
}

fn remainder(x: f64, y: f64) -> f64 {
    x - round(x / y) * y
}

fn fmax(x: f64, y: f64) -> f64 {
    if x.is_nan() { y } else if y.is_nan() { x } else if x > y { x } else { y }
}
fn fmin(x: f64, y: f64) -> f64 {
    if x.is_nan() { y } else if y.is_nan() { x } else if x < y { x } else { y }
}

/// Everything math-related this module adds to Prism's libSystem.
pub static FUNCS: &[(&str, Func)] = &[
    f!("_exp", |c| c.f1(exp)),
    f!("_exp2", |c| c.f1(exp2)),
    f!("_expm1", |c| c.f1(expm1)),
    f!("_log", |c| c.f1(log)),
    f!("_log1p", |c| c.f1(log1p)),
    f!("_log2", |c| c.f1(log2)),
    f!("_log10", |c| c.f1(log10)),
    f!("_pow", |c| c.f2(pow)),
    f!("_sqrt", |c| c.f1(sqrt)),
    f!("_cbrt", |c| c.f1(cbrt)),
    f!("_sin", |c| c.f1(sin)),
    f!("_cos", |c| c.f1(cos)),
    f!("_tan", |c| c.f1(tan)),
    f!("_asin", |c| c.f1(asin)),
    f!("_acos", |c| c.f1(acos)),
    f!("_atan", |c| c.f1(atan)),
    f!("_atan2", |c| c.f2(atan2)),
    f!("_sinh", |c| c.f1(|x| (exp(x) - exp(-x)) * 0.5)),
    f!("_cosh", |c| c.f1(|x| (exp(x) + exp(-x)) * 0.5)),
    f!("_tanh", |c| c.f1(|x| {
        if x > 20.0 { 1.0 } else if x < -20.0 { -1.0 } else { let e = exp(2.0 * x); (e - 1.0) / (e + 1.0) }
    })),
    f!("_asinh", |c| c.f1(|x| log(x + sqrt(x * x + 1.0)))),
    f!("_acosh", |c| c.f1(|x| log(x + sqrt(x * x - 1.0)))),
    f!("_atanh", |c| c.f1(|x| 0.5 * log((1.0 + x) / (1.0 - x)))),
    f!("_hypot", |c| c.f2(hypot)),
    f!("_remainder", |c| c.f2(remainder)),
    f!("_fmax", |c| c.f2(fmax)),
    f!("_fmin", |c| c.f2(fmin)),
    f!("_fdim", |c| c.f2(|x, y| if x > y { x - y } else { 0.0 })),
    f!("_fabs", |c| c.f1(fabs)),
    f!("_floor", |c| c.f1(floor)),
    f!("_ceil", |c| c.f1(ceil)),
    f!("_trunc", |c| c.f1(trunc)),
    f!("_round", |c| c.f1(round)),
    f!("_rint", |c| c.f1(round)),
    f!("_nearbyint", |c| c.f1(round)),
    f!("_copysign", |c| c.f2(|x, y| f64::from_bits((x.to_bits() & !(1u64 << 63)) | (y.to_bits() & (1u64 << 63))))),
    f!("_scalbn", |c| c.i1f(scalbn)),
    f!("_ldexp", |c| c.i1f(scalbn)),
    f!("_logb", |c| c.f1(|x| {
        if x == 0.0 { f64::NEG_INFINITY } else if !x.is_finite() { x } else { (((x.to_bits() >> 52) & 0x7ff) as i32 - 1023) as f64 }
    })),
    f!("_ilogb", |c| {
        let x = c.abi.float(c.mem);
        let v = if x == 0.0 { -0x8000_0000i64 } else if !x.is_finite() { 0x7fff_ffff } else { ((x.to_bits() >> 52) & 0x7ff) as i64 - 1023 };
        c.abi.ret(v as u64);
        Act::Done
    }),
    f!("_frexp", |c| {
        let x = c.abi.float(c.mem);
        let p = c.arg();
        let (m, e) = if x == 0.0 || !x.is_finite() {
            (x, 0)
        } else {
            let bits = x.to_bits();
            let e = ((bits >> 52) & 0x7ff) as i32 - 1022;
            let m = f64::from_bits((bits & 0x800f_ffff_ffff_ffff) | 0x3fe0_0000_0000_0000);
            (m, e)
        };
        if p != 0 { let _ = c.mem.write_u32(p, e as u32); }
        c.abi.ret_f64(m);
        Act::Done
    }),
    f!("_modf", |c| {
        let x = c.abi.float(c.mem);
        let p = c.arg();
        let t = trunc(x);
        if p != 0 { let _ = c.mem.write_u64(p, t.to_bits()); }
        c.abi.ret_f64(x - t);
        Act::Done
    }),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64, tol: f64) -> bool {
        (a - b).abs() <= tol * (1.0 + b.abs())
    }

    #[test]
    fn exp_log_pow() {
        assert!(close(exp(1.0), core::f64::consts::E, 1e-14));
        assert!(close(log(core::f64::consts::E), 1.0, 1e-14));
        assert!(close(log10(1000.0), 3.0, 1e-13));
        assert!(close(exp2(10.0), 1024.0, 1e-13));
        assert!(close(pow(2.0, 10.0), 1024.0, 1e-13));
        assert!(close(pow(-2.0, 3.0), -8.0, 1e-13));
        assert!(close(log(1e-300), -690.7755278982137, 1e-12));
        assert!(close(exp(-700.0), 9.85967654375977e-305, 1e-11));
    }

    #[test]
    fn trig() {
        assert!(close(sin(0.0), 0.0, 1e-15));
        assert!(close(cos(0.0), 1.0, 1e-15));
        assert!(close(sin(core::f64::consts::PI / 2.0), 1.0, 1e-14));
        assert!(close(cos(core::f64::consts::PI), -1.0, 1e-14));
        assert!(close(tan(1.0), 1.5574077246549023, 1e-13));
        assert!(close(atan(1.0), core::f64::consts::PI / 4.0, 1e-14));
        assert!(close(atan2(1.0, -1.0), 3.0 * core::f64::consts::PI / 4.0, 1e-14));
        assert!(close(asin(0.5), core::f64::consts::PI / 6.0, 1e-14));
        assert!(close(acos(0.5), core::f64::consts::PI / 3.0, 1e-14));
    }

    #[test]
    fn rounding_and_hypot() {
        assert_eq!(floor(-1.2), -2.0);
        assert_eq!(ceil(-1.2), -1.0);
        assert_eq!(round(-1.5), -2.0);
        assert_eq!(trunc(-1.7), -1.0);
        assert!(close(sqrt(2.0), core::f64::consts::SQRT_2, 1e-14));
        assert!(close(hypot(3.0, 4.0), 5.0, 1e-14));
        assert!(close(cbrt(27.0), 3.0, 1e-13));
        assert!(close(remainder(7.0, 3.0), 1.0, 1e-14));
    }
}
