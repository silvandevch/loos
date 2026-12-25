//! Tiny JSON reader for Snap Store metadata (objects, arrays, strings, integers, booleans).

use alloc::string::String;
use alloc::vec::Vec;

/// JSON value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// null.
    Null,
    /// Boolean.
    Bool(bool),
    /// Integer (fractions/exponents are truncated).
    Num(i64),
    /// String.
    Str(String),
    /// Array.
    Arr(Vec<Value>),
    /// Object (ordered).
    Obj(Vec<(String, Value)>),
}

impl Value {
    /// Object member.
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Obj(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    /// String value.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
    /// Integer value.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Num(n) => Some(*n),
            _ => None,
        }
    }
    /// Array value.
    pub fn as_arr(&self) -> Option<&[Value]> {
        match self {
            Value::Arr(a) => Some(a),
            _ => None,
        }
    }
}

/// Parse a complete JSON document.
pub fn parse(text: &str) -> Option<Value> {
    let mut p = Parser { b: text.as_bytes(), i: 0 };
    p.ws();
    let v = p.value()?;
    p.ws();
    (p.i == p.b.len()).then_some(v)
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\r' | b'\n') {
            self.i += 1;
        }
    }
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }
    fn take(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn value(&mut self) -> Option<Value> {
        self.ws();
        match self.peek()? {
            b'{' => self.object(),
            b'[' => self.array(),
            b'"' => Some(Value::Str(self.string()?)),
            b't' => self.word("true").then_some(Value::Bool(true)),
            b'f' => self.word("false").then_some(Value::Bool(false)),
            b'n' => self.word("null").then_some(Value::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => None,
        }
    }
    fn word(&mut self, w: &str) -> bool {
        if self.b[self.i..].starts_with(w.as_bytes()) {
            self.i += w.len();
            true
        } else {
            false
        }
    }
    fn object(&mut self) -> Option<Value> {
        self.take(b'{');
        let mut m = Vec::new();
        self.ws();
        if self.take(b'}') {
            return Some(Value::Obj(m));
        }
        loop {
            self.ws();
            let k = self.string()?;
            self.ws();
            if !self.take(b':') {
                return None;
            }
            let v = self.value()?;
            m.push((k, v));
            self.ws();
            if self.take(b'}') {
                return Some(Value::Obj(m));
            }
            if !self.take(b',') {
                return None;
            }
        }
    }
    fn array(&mut self) -> Option<Value> {
        self.take(b'[');
        let mut a = Vec::new();
        self.ws();
        if self.take(b']') {
            return Some(Value::Arr(a));
        }
        loop {
            a.push(self.value()?);
            self.ws();
            if self.take(b']') {
                return Some(Value::Arr(a));
            }
            if !self.take(b',') {
                return None;
            }
        }
    }
    fn string(&mut self) -> Option<String> {
        if !self.take(b'"') {
            return None;
        }
        let mut s = String::new();
        loop {
            let c = *self.b.get(self.i)?;
            self.i += 1;
            match c {
                b'"' => return Some(s),
                b'\\' => {
                    let e = *self.b.get(self.i)?;
                    self.i += 1;
                    match e {
                        b'"' => s.push('"'),
                        b'\\' => s.push('\\'),
                        b'/' => s.push('/'),
                        b'b' => s.push('\u{8}'),
                        b'f' => s.push('\u{c}'),
                        b'n' => s.push('\n'),
                        b'r' => s.push('\r'),
                        b't' => s.push('\t'),
                        b'u' => {
                            let mut n = self.hex4()?;
                            // What does not fit in 16 bits (emoji) comes as two halves; one alone means nothing.
                            if (0xd800..0xdc00).contains(&n) && self.b[self.i..].starts_with(b"\\u") {
                                let at = self.i;
                                self.i += 2;
                                match self.hex4()? {
                                    low @ 0xdc00..=0xdfff => n = 0x10000 + ((n - 0xd800) << 10) + (low - 0xdc00),
                                    _ => self.i = at,
                                }
                            }
                            s.push(char::from_u32(n).unwrap_or(char::REPLACEMENT_CHARACTER));
                        }
                        _ => return None,
                    }
                }
                c if c < 0x20 => return None,
                _ => {
                    // The text up to the next character that means something, as it is.
                    let from = self.i - 1;
                    while self.b.get(self.i).is_some_and(|c| !matches!(c, b'"' | b'\\' | 0..=0x1f)) {
                        self.i += 1;
                    }
                    s.push_str(core::str::from_utf8(&self.b[from..self.i]).ok()?);
                }
            }
        }
    }
    fn hex4(&mut self) -> Option<u32> {
        let h = self.b.get(self.i..self.i + 4).filter(|h| h.iter().all(u8::is_ascii_hexdigit))?;
        self.i += 4;
        u32::from_str_radix(core::str::from_utf8(h).ok()?, 16).ok()
    }
    fn number(&mut self) -> Option<Value> {
        let start = self.i;
        self.take(b'-');
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.i += 1;
        }
        let int_end = self.i;
        if self.take(b'.') {
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
        }
        let s = core::str::from_utf8(&self.b[start..int_end]).ok()?;
        s.parse().ok().map(Value::Num)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_snap_info_shape() {
        let v = parse(r#"{"channel-map":[{"channel":{"architecture":"amd64","name":"stable"},"download":{"sha3-384":"abc","size":20480,"url":"https://x/y.snap"},"revision":29,"version":"6.4"}]}"#).unwrap();
        let first = &v.get("channel-map").unwrap().as_arr().unwrap()[0];
        assert_eq!(first.get("channel").unwrap().get("architecture").unwrap().as_str(), Some("amd64"));
        assert_eq!(first.get("download").unwrap().get("size").unwrap().as_i64(), Some(20480));
        assert_eq!(first.get("download").unwrap().get("url").unwrap().as_str(), Some("https://x/y.snap"));
    }

    #[test]
    fn escapes_and_nested_arrays() {
        let v = parse(r#"{"a":["x\n",true,null,{"b":-3}]}"#).unwrap();
        assert_eq!(v.get("a").unwrap().as_arr().unwrap()[0].as_str(), Some("x\n"));
        assert_eq!(v.get("a").unwrap().as_arr().unwrap()[3].get("b").unwrap().as_i64(), Some(-3));
    }

    #[test]
    fn text_in_any_language() {
        let v = parse(r#"["you’re Zürich 日本 \u00fc", "\ud83d\ude80 go", "half \ud83d \ud83dx \udc00", "a\\u0041"]"#).unwrap();
        let t: Vec<&str> = v.as_arr().unwrap().iter().filter_map(Value::as_str).collect();
        assert_eq!(t, ["you’re Zürich 日本 ü", "🚀 go", "half \u{fffd} \u{fffd}x \u{fffd}", "a\\u0041"]);
        assert_eq!((parse(r#""\u12"#), parse("\"a\nb\"")), (None, None));
    }
}
