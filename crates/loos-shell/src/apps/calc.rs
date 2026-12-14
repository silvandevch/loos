//! Calculator: decimal fixed-point expressions (+ - * / % parentheses, unary minus).
//! No floats (the kernel target is soft-float): values are i128 with 12 fractional digits.

use alloc::string::String;

const SCALE: i128 = 1_000_000_000_000;

/// Evaluation error.
#[derive(Debug, PartialEq, Eq)]
pub enum CalcError {
    /// Malformed expression.
    Syntax,
    /// Division by zero.
    DivZero,
    /// Value out of range.
    Overflow,
}


/// pi and e at 12 digits.
const PI: i128 = 3_141_592_653_590;
const E: i128 = 2_718_281_828_459;

fn mul(a: i128, b: i128) -> Result<i128, CalcError> {
    a.checked_mul(b).map(|x| x / SCALE).ok_or(CalcError::Overflow)
}

/// `base ^ exp` for an integer exponent up to 1000 (negative: the reciprocal).
fn pow(base: i128, exp: i128) -> Result<i128, CalcError> {
    if exp % SCALE != 0 || exp.abs() > 1000 * SCALE {
        return Err(CalcError::Syntax);
    }
    let (mut n, mut b, mut acc) = ((exp / SCALE).unsigned_abs(), base, SCALE);
    while n > 0 {
        if n & 1 == 1 {
            acc = mul(acc, b)?;
        }
        n >>= 1;
        if n > 0 {
            b = mul(b, b)?;
        }
    }
    if exp < 0 {
        if acc == 0 {
            return Err(CalcError::DivZero);
        }
        return SCALE.checked_mul(SCALE).map(|x| x / acc).ok_or(CalcError::Overflow);
    }
    Ok(acc)
}

/// `n!` for whole 0 <= n <= 25 (26! no longer fits).
fn factorial(v: i128) -> Result<i128, CalcError> {
    if v < 0 || v % SCALE != 0 {
        return Err(CalcError::Syntax);
    }
    let n = v / SCALE;
    if n > 25 {
        return Err(CalcError::Overflow);
    }
    Ok((1..=n).product::<i128>() * SCALE)
}

/// Square root by Newton's method on the scaled integer.
fn sqrt(v: i128) -> Result<i128, CalcError> {
    if v < 0 {
        return Err(CalcError::Syntax);
    }
    let n = v.checked_mul(SCALE).ok_or(CalcError::Overflow)?;
    if n < 2 {
        return Ok(n);
    }
    let mut x = n;
    let mut y = (x + 1) / 2;
    while y < x {
        x = y;
        y = (x + n / x) / 2;
    }
    Ok(x)
}

struct P<'a> {
    s: &'a [u8],
    i: usize,
    /// Value of the `ans` name (the last finished result).
    ans: i128,
}

impl P<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i] == b' ' {
            self.i += 1;
        }
    }
    fn peek(&mut self) -> Option<u8> {
        self.ws();
        self.s.get(self.i).copied()
    }
    fn expr(&mut self) -> Result<i128, CalcError> {
        let mut v = self.term()?;
        while let Some(op @ (b'+' | b'-')) = self.peek() {
            self.i += 1;
            let r = self.term()?;
            v = if op == b'+' { v.checked_add(r) } else { v.checked_sub(r) }.ok_or(CalcError::Overflow)?;
        }
        Ok(v)
    }
    fn term(&mut self) -> Result<i128, CalcError> {
        let mut v = self.unary()?;
        while let Some(op @ (b'*' | b'/' | b'%')) = self.peek() {
            self.i += 1;
            let r = self.unary()?;
            v = match op {
                b'*' => v.checked_mul(r).map(|x| x / SCALE),
                b'/' if r == 0 => return Err(CalcError::DivZero),
                b'/' => v.checked_mul(SCALE).map(|x| x / r),
                _ if r == 0 => return Err(CalcError::DivZero),
                _ => Some(v % r),
            }
            .ok_or(CalcError::Overflow)?;
        }
        Ok(v)
    }
    fn unary(&mut self) -> Result<i128, CalcError> {
        match self.peek() {
            Some(b'-') => {
                self.i += 1;
                Ok(-self.unary()?)
            }
            Some(b'+') => {
                self.i += 1;
                self.unary()
            }
            _ => self.power(),
        }
    }
    /// `a ^ b` (right associative, binds tighter than unary minus: -2^2 = -4).
    fn power(&mut self) -> Result<i128, CalcError> {
        let base = self.postfix()?;
        if self.peek() == Some(b'^') {
            self.i += 1;
            let e = self.unary()?;
            return pow(base, e);
        }
        Ok(base)
    }
    /// `n!` (repeatable).
    fn postfix(&mut self) -> Result<i128, CalcError> {
        let mut v = self.atom()?;
        while self.peek() == Some(b'!') {
            self.i += 1;
            v = factorial(v)?;
        }
        Ok(v)
    }
    fn atom(&mut self) -> Result<i128, CalcError> {
        match self.peek() {
            Some(b'(') => {
                self.i += 1;
                let v = self.expr()?;
                if self.peek() != Some(b')') {
                    return Err(CalcError::Syntax);
                }
                self.i += 1;
                Ok(v)
            }
            Some(c) if c.is_ascii_alphabetic() => self.name(),
            _ => self.number(),
        }
    }
    /// A constant (`pi`, `e`, `ans`) or a function call (`sqrt(..)`, `min(a, b)`).
    fn name(&mut self) -> Result<i128, CalcError> {
        let start = self.i;
        while self.s.get(self.i).is_some_and(|c| c.is_ascii_alphabetic()) {
            self.i += 1;
        }
        let name = core::str::from_utf8(&self.s[start..self.i]).map_err(|_| CalcError::Syntax)?;
        match name {
            "pi" => return Ok(PI),
            "e" => return Ok(E),
            "ans" => return Ok(self.ans),
            _ => {}
        }
        if self.peek() != Some(b'(') {
            return Err(CalcError::Syntax);
        }
        self.i += 1;
        let mut args = alloc::vec::Vec::new();
        loop {
            args.push(self.expr()?);
            match self.peek() {
                Some(b';') => self.i += 1,
                Some(b')') => {
                    self.i += 1;
                    break;
                }
                _ => return Err(CalcError::Syntax),
            }
        }
        match (name, args.as_slice()) {
            ("sqrt", &[v]) => sqrt(v),
            ("abs", &[v]) => Ok(v.abs()),
            ("floor", &[v]) => Ok(v.div_euclid(SCALE) * SCALE),
            ("ceil", &[v]) => Ok(-(-v).div_euclid(SCALE) * SCALE),
            ("round", &[v]) => Ok(v.checked_add(SCALE / 2).ok_or(CalcError::Overflow)?.div_euclid(SCALE) * SCALE),
            ("min", &[a, b]) => Ok(a.min(b)),
            ("max", &[a, b]) => Ok(a.max(b)),
            _ => Err(CalcError::Syntax),
        }
    }
    fn number(&mut self) -> Result<i128, CalcError> {
        self.ws();
        let (mut int, mut frac, mut fdig, mut any, mut dot) = (0i128, 0i128, 0u32, false, false);
        while let Some(&c) = self.s.get(self.i) {
            match c {
                b'0'..=b'9' if !dot => int = int.checked_mul(10).and_then(|x| x.checked_add((c - b'0') as i128)).ok_or(CalcError::Overflow)?,
                b'0'..=b'9' if fdig < 12 => { frac = frac * 10 + (c - b'0') as i128; fdig += 1; }
                b'0'..=b'9' => {}
                b'.' if !dot => dot = true,
                _ => break,
            }
            any |= c != b'.';
            self.i += 1;
        }
        if !any {
            return Err(CalcError::Syntax);
        }
        let frac = frac * 10i128.pow(12 - fdig);
        int.checked_mul(SCALE).and_then(|x| x.checked_add(frac)).ok_or(CalcError::Overflow)
    }
}

/// Evaluates `expr` (`x` and `×`/`÷` accepted for * and /). Functions take `;` between arguments.
pub fn eval(expr: &str) -> Result<i128, CalcError> {
    eval_with(expr, 0)
}

/// Like [`eval`], with `ans` naming the last result.
pub fn eval_with(expr: &str, ans: i128) -> Result<i128, CalcError> {
    let cs: alloc::vec::Vec<char> = expr.chars().collect();
    let norm: String = cs
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            // "3 x 4" is a product, but the x of "max(" is a letter
            let letter = |k: Option<&char>| k.is_some_and(|c| c.is_ascii_alphabetic());
            match c {
                'x' | 'X' if !letter(i.checked_sub(1).and_then(|k| cs.get(k))) && !letter(cs.get(i + 1)) => '*',
                '×' => '*',
                '÷' => '/',
                ',' => '.',
                c => c,
            }
        })
        .collect();
    let mut p = P { s: norm.as_bytes(), i: 0, ans };
    let v = p.expr()?;
    if p.peek().is_some() {
        return Err(CalcError::Syntax);
    }
    Ok(v)
}

/// [`format`] with `,` between thousands of the whole part ("1,234,567.5").
pub fn format_grouped(v: i128) -> String {
    let s = format(v);
    let (sign, rest) = s.strip_prefix('-').map_or(("", s.as_str()), |r| ("-", r));
    let (int, frac) = rest.split_once('.').map_or((rest, ""), |(a, b)| (a, b));
    let mut out = String::from(sign);
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if !frac.is_empty() {
        out.push('.');
        out.push_str(frac);
    }
    out
}

/// A whole value in hex, binary and octal ("0xFF  0b11111111  0o377"); `None` for fractions and negatives.
pub fn radix(v: i128) -> Option<String> {
    (v >= 0 && v % SCALE == 0).then(|| {
        let n = (v / SCALE) as u128;
        alloc::format!("0x{n:X}  0b{n:b}  0o{n:o}")
    })
}

/// Formats a fixed-point value, trimming trailing zeros ("2.5", "-3", "0.333333333333").
pub fn format(v: i128) -> String {
    let neg = v < 0;
    let a = v.unsigned_abs();
    let (int, frac) = (a / SCALE as u128, a % SCALE as u128);
    let mut s = alloc::format!("{}{}", if neg { "-" } else { "" }, int);
    if frac != 0 {
        let f = alloc::format!("{:012}", frac);
        s.push('.');
        s.push_str(f.trim_end_matches('0'));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates() {
        let f = |e| format(eval(e).unwrap());
        assert_eq!(f("1+2*3"), "7");
        assert_eq!(f("(1+2)*3"), "9");
        assert_eq!(f("10/4"), "2.5");
        assert_eq!(f("-2.5 x 2"), "-5");
        assert_eq!(f("1/3"), "0.333333333333");
        assert_eq!(f("7 % 3"), "1");
        assert_eq!(eval("1/0"), Err(CalcError::DivZero));
        assert_eq!(eval("2+"), Err(CalcError::Syntax));
        assert_eq!(eval("(1"), Err(CalcError::Syntax));
    }

    #[test]
    fn functions_powers_and_constants() {
        let f = |e| format(eval(e).unwrap());
        assert_eq!(f("sqrt(16)"), "4");
        assert_eq!(f("sqrt(2)"), "1.414213562373");
        assert_eq!(f("2^10"), "1024");
        assert_eq!(f("2^-2"), "0.25");
        assert_eq!(f("-2^2"), "-4");
        assert_eq!(f("2^3^2"), "512");
        assert_eq!(f("5!"), "120");
        assert_eq!(f("3!!"), "720");
        assert_eq!(f("abs(-3.5)"), "3.5");
        assert_eq!(f("floor(-2.5) + ceil(2.1)"), "0");
        assert_eq!(f("round(2.5)"), "3");
        assert_eq!(f("max(3; 9) + min(3; 9)"), "12");
        assert_eq!(f("pi"), "3.14159265359");
        assert_eq!(f("2 x 3"), "6");
        assert_eq!(f("max(2;3) x 2"), "6");
        assert_eq!(eval_with("ans*2", 21 * SCALE).map(format), Ok("42".into()));
        assert_eq!(eval("sqrt(-1)"), Err(CalcError::Syntax));
        assert_eq!(eval("26!"), Err(CalcError::Overflow));
        assert_eq!(eval("0^-1"), Err(CalcError::DivZero));
        assert_eq!(eval("2^0.5"), Err(CalcError::Syntax));
        assert_eq!(eval("frob(1)"), Err(CalcError::Syntax));
    }

    #[test]
    fn grouping_and_radix() {
        assert_eq!(format_grouped(1234567 * SCALE + SCALE / 2), "1,234,567.5");
        assert_eq!(format_grouped(-999 * SCALE), "-999");
        assert_eq!(format_grouped(1000 * SCALE), "1,000");
        assert_eq!(radix(255 * SCALE).as_deref(), Some("0xFF  0b11111111  0o377"));
        assert_eq!(radix(SCALE / 2), None);
        assert_eq!(radix(-SCALE), None);
    }
}
