//! POSIX regular expressions (`regcomp`/`regexec`/`regerror`/`regfree`) for Prism's libSystem.
//!
//! The compiled program lives in [`State::regexes`]; the 32-byte Darwin `regex_t` only carries a
//! magic word and an id, so callers can keep it on their stack as macOS expects. Matching is a
//! backtracking engine over bytes: leftmost start, longest end, with capture groups. It supports
//! ERE and BRE spellings, `* + ? {m,n}`, `.`, `^ $`, bracket expressions (including `[[:alpha:]]`),
//! alternation, groups, and the GNU `\w \W \s \S \d \D \b \B` escapes.

#[allow(unused_imports)]
use alloc::{boxed::Box, format, string::String, vec, vec::Vec};
use crate::libsys::{Act, Call, Func};

macro_rules! f {
    ($name:literal, |$c:ident| $body:expr) => {
        ($name, { fn h($c: &mut Call) -> Act { $body } h } as Func)
    };
}

/// `REG_EXTENDED`: use the ERE syntax.
pub const REG_EXTENDED: u64 = 1;
/// `REG_ICASE`: ASCII case-insensitive matching.
pub const REG_ICASE: u64 = 2;
/// `REG_NOSUB`: the caller does not want match offsets.
pub const REG_NOSUB: u64 = 4;
/// `REG_NEWLINE`: `^`/`$` match at newlines and `.` does not match one.
pub const REG_NEWLINE: u64 = 8;
/// `REG_NOTBOL`: the string does not begin a line for `^`.
pub const REG_NOTBOL: u64 = 1;
/// `REG_NOTEOL`: the string does not end a line for `$`.
pub const REG_NOTEOL: u64 = 2;

/// `REG_NOMATCH`: no match.
pub const REG_NOMATCH: u64 = 1;
/// `REG_BADPAT`: malformed pattern.
pub const REG_BADPAT: u64 = 2;
/// `REG_ESPACE`: out of memory.
pub const REG_ESPACE: u64 = 12;

const MAGIC: u32 = 0x5258_0001;

#[derive(Clone, Debug)]
enum Node {
    Empty,
    Lit(u8),
    Any,
    Class { bits: [u64; 4], neg: bool },
    Start,
    End,
    Word(bool),
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    Repeat { node: Box<Node>, min: usize, max: Option<usize> },
    Group { idx: usize, node: Box<Node> },
}

/// A compiled POSIX regular expression.
#[derive(Clone, Debug)]
pub struct Regex {
    root: Node,
    ngroups: usize,
    newline: bool,
    icase: bool,
}

fn word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

struct Parser<'a> {
    p: &'a [u8],
    i: usize,
    ere: bool,
    icase: bool,
    newline: bool,
    groups: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.p.get(self.i).copied()
    }
    fn bump(&mut self) -> Option<u8> {
        let c = self.peek()?;
        self.i += 1;
        Some(c)
    }
    fn literal(&mut self, b: u8) -> Node {
        Node::Lit(if self.icase { b.to_ascii_lowercase() } else { b })
    }

    fn parse(&mut self) -> Result<Node, u64> {
        let n = self.alt()?;
        if self.i < self.p.len() {
            return Err(REG_BADPAT);
        }
        Ok(n)
    }

    fn alt(&mut self) -> Result<Node, u64> {
        let mut branches = vec![self.concat()?];
        loop {
            let save = self.i;
            let sep = if self.ere { self.peek() == Some(b'|') } else { self.peek() == Some(b'\\') && self.p.get(self.i + 1) == Some(&b'|') };
            if !sep {
                break;
            }
            self.i += if self.ere { 1 } else { 2 };
            if self.i == save {
                break;
            }
            branches.push(self.concat()?);
        }
        Ok(if branches.len() == 1 { branches.pop().unwrap() } else { Node::Alt(branches) })
    }

    fn concat(&mut self) -> Result<Node, u64> {
        let mut items = Vec::new();
        while self.i < self.p.len() {
            let c = self.p[self.i];
            // Stop at alternation or this group's `)`.
            if self.ere {
                if c == b'|' || c == b')' {
                    break;
                }
            } else if c == b'\\' {
                if self.p.get(self.i + 1) == Some(&b'|') || self.p.get(self.i + 1) == Some(&b')') {
                    break;
                }
            }
            let atom = self.atom()?;
            items.push(self.repeat(atom)?);
        }
        Ok(match items.len() {
            0 => Node::Empty,
            1 => items.pop().unwrap(),
            _ => Node::Concat(items),
        })
    }

    fn repeat(&mut self, atom: Node) -> Result<Node, u64> {
        let mut node = atom;
        loop {
            let c = self.peek();
            let (min, max) = match c {
                Some(b'*') if self.ere || !self.ere => {
                    self.i += 1;
                    (0, None)
                }
                Some(b'+') if self.ere => {
                    self.i += 1;
                    (1, None)
                }
                Some(b'?') if self.ere => {
                    self.i += 1;
                    (0, Some(1))
                }
                Some(b'{') if self.ere => {
                    let save = self.i;
                    self.i += 1;
                    let (a, b) = self.interval()?;
                    if a.is_none() {
                        self.i = save;
                        break;
                    }
                    (a.unwrap(), b)
                }
                Some(b'\\') if !self.ere => {
                    match self.p.get(self.i + 1) {
                        Some(b'+') => {
                            self.i += 2;
                            (1, None)
                        }
                        Some(b'?') => {
                            self.i += 2;
                            (0, Some(1))
                        }
                        Some(b'{') => {
                            self.i += 2;
                            let (a, b) = self.interval()?;
                            (a.unwrap_or(0), b)
                        }
                        _ => break,
                    }
                }
                _ => break,
            };
            // A repeated empty atom would loop; reject it the way regcomp does.
            if matches!(node, Node::Empty | Node::Start | Node::End | Node::Word(_)) && max != Some(0) {
                return Err(REG_BADPAT);
            }
            node = Node::Repeat { node: Box::new(node), min, max };
        }
        Ok(node)
    }

    /// After `{`: parse `m`, `m,`, `m,n`, or `,n`; None when this is not an interval.
    fn interval(&mut self) -> Result<(Option<usize>, Option<usize>), u64> {
        let mut a = 0usize;
        let mut any = false;
        while let Some(c) = self.peek() {
            if !c.is_ascii_digit() {
                break;
            }
            any = true;
            a = a.saturating_mul(10).saturating_add((c - b'0') as usize);
            self.i += 1;
        }
        let first = any.then_some(a);
        let mut b = None;
        if self.peek() == Some(b',') {
            self.i += 1;
            let mut v = 0usize;
            let mut any2 = false;
            while let Some(c) = self.peek() {
                if !c.is_ascii_digit() {
                    break;
                }
                any2 = true;
                v = v.saturating_mul(10).saturating_add((c - b'0') as usize);
                self.i += 1;
            }
            if any2 {
                b = Some(v);
            }
        }
        if self.peek() != Some(b'}') {
            return Ok((None, None));
        }
        self.i += 1;
        if !any {
            return Ok((Some(0), b));
        }
        if let Some(n) = b {
            if n < a {
                return Err(REG_BADPAT);
            }
        }
        Ok((first, b))
    }

    fn atom(&mut self) -> Result<Node, u64> {
        let c = self.bump().ok_or(REG_BADPAT)?;
        match c {
            b'(' if self.ere => {
                let idx = self.groups;
                self.groups += 1;
                let inner = self.alt()?;
                if self.bump() != Some(b')') {
                    return Err(REG_BADPAT);
                }
                Ok(Node::Group { idx, node: Box::new(inner) })
            }
            b'\\' if !self.ere && self.peek() == Some(b'(') => {
                self.i += 1;
                let idx = self.groups;
                self.groups += 1;
                let inner = self.alt()?;
                if !(self.bump() == Some(b'\\') && self.bump() == Some(b')')) {
                    return Err(REG_BADPAT);
                }
                Ok(Node::Group { idx, node: Box::new(inner) })
            }
            b'.' => Ok(Node::Any),
            b'^' => Ok(Node::Start),
            b'$' => Ok(Node::End),
            b'[' => self.class(),
            b'\\' => self.escape(),
            _ => Ok(self.literal(c)),
        }
    }

    fn escape(&mut self) -> Result<Node, u64> {
        let c = self.bump().ok_or(REG_BADPAT)?;
        Ok(match c {
            b'n' => Node::Lit(b'\n'),
            b't' => Node::Lit(b'\t'),
            b'r' => Node::Lit(b'\r'),
            b'f' => Node::Lit(0x0c),
            b'v' => Node::Lit(0x0b),
            b'a' => Node::Lit(0x07),
            b'e' => Node::Lit(0x1b),
            b'w' => class_of(&[b'a', b'z', b'A', b'Z', b'0', b'9', b'_', b'_'], false),
            b'W' => class_of(&[b'a', b'z', b'A', b'Z', b'0', b'9', b'_', b'_'], true),
            b's' => class_of(&[b' ', b' ', b'\t', b'\t', b'\n', b'\n', b'\r', b'\r', 0x0b, 0x0c], false),
            b'S' => class_of(&[b' ', b' ', b'\t', b'\t', b'\n', b'\n', b'\r', b'\r', 0x0b, 0x0c], true),
            b'd' => class_of(&[b'0', b'9'], false),
            b'D' => class_of(&[b'0', b'9'], true),
            b'b' => Node::Word(true),
            b'B' => Node::Word(false),
            _ => self.literal(c),
        })
    }

    fn class(&mut self) -> Result<Node, u64> {
        let mut bits = [0u64; 4];
        let mut neg = false;
        if self.peek() == Some(b'^') {
            neg = true;
            self.i += 1;
        }
        let mut first = true;
        let mut prev: Option<u8> = None;
        loop {
            let c = self.peek().ok_or(REG_BADPAT)?;
            if c == b']' && !first {
                self.i += 1;
                break;
            }
            first = false;
            self.i += 1;
            if c == b'[' && self.peek() == Some(b':') {
                // [:alpha:]
                let start = self.i + 1;
                let mut j = start;
                while j + 1 < self.p.len() && !(self.p[j] == b':' && self.p[j + 1] == b']') {
                    j += 1;
                }
                if j + 1 >= self.p.len() {
                    return Err(REG_BADPAT);
                }
                let name = &self.p[start..j];
                self.i = j + 2;
                if !add_class(&mut bits, name) {
                    return Err(REG_BADPAT);
                }
                prev = None;
                continue;
            }
            let mut lo = c;
            if c == b'\\' {
                let e = self.bump().ok_or(REG_BADPAT)?;
                lo = match e {
                    b'n' => b'\n',
                    b't' => b'\t',
                    b'r' => b'\r',
                    b'f' => 0x0c,
                    b'v' => 0x0b,
                    b'a' => 0x07,
                    b'e' => 0x1b,
                    _ => e,
                };
            }
            if lo == b'-' && prev.is_none() {
                set(&mut bits, b'-');
                prev = Some(b'-');
                continue;
            }
            if self.peek() == Some(b'-') && self.p.get(self.i + 1).is_some_and(|&x| x != b']') {
                let dash = self.i;
                self.i += 1;
                let hi = if self.peek() == Some(b'\\') {
                    self.i += 1;
                    self.bump().ok_or(REG_BADPAT)?
                } else {
                    self.bump().ok_or(REG_BADPAT)?
                };
                let _ = dash;
                if lo > hi {
                    return Err(REG_BADPAT);
                }
                for v in lo..=hi {
                    set(&mut bits, if self.icase { v.to_ascii_lowercase() } else { v });
                    if self.icase {
                        set(&mut bits, v.to_ascii_uppercase());
                    }
                }
                prev = None;
                continue;
            }
            set(&mut bits, if self.icase { lo.to_ascii_lowercase() } else { lo });
            if self.icase {
                set(&mut bits, lo.to_ascii_uppercase());
            }
            prev = Some(lo);
        }
        Ok(Node::Class { bits, neg })
    }
}

fn set(bits: &mut [u64; 4], b: u8) {
    bits[(b >> 6) as usize] |= 1u64 << (b & 63);
}
fn has(bits: &[u64; 4], b: u8) -> bool {
    bits[(b >> 6) as usize] & (1u64 << (b & 63)) != 0
}

fn class_of(pairs: &[u8], neg: bool) -> Node {
    let mut bits = [0u64; 4];
    let mut i = 0;
    while i + 1 < pairs.len() {
        for v in pairs[i]..=pairs[i + 1] {
            set(&mut bits, v);
        }
        i += 2;
    }
    Node::Class { bits, neg }
}

fn add_class(bits: &mut [u64; 4], name: &[u8]) -> bool {
    let pairs: &[(u8, u8)] = match name {
        b"alpha" => &[(b'a', b'z'), (b'A', b'Z')],
        b"digit" => &[(b'0', b'9')],
        b"alnum" => &[(b'a', b'z'), (b'A', b'Z'), (b'0', b'9')],
        b"upper" => &[(b'A', b'Z')],
        b"lower" => &[(b'a', b'z')],
        b"space" => &[(b' ', b' '), (b'\t', b'\t'), (b'\n', b'\n'), (b'\r', b'\r'), (0x0b, 0x0c)],
        b"blank" => &[(b' ', b' '), (b'\t', b'\t')],
        b"punct" => &[(b'!', b'/'), (b':', b'@'), (b'[', b'`'), (b'{', b'~')],
        b"print" => &[(b' ', b'~')],
        b"graph" => &[(b'!', b'~')],
        b"cntrl" => &[(0, 0x1f), (0x7f, 0x7f)],
        b"xdigit" => &[(b'0', b'9'), (b'a', b'f'), (b'A', b'F')],
        _ => return false,
    };
    for &(a, b) in pairs {
        for v in a..=b {
            set(bits, v);
        }
    }
    true
}

// ------------------------------------------------------------------ matching

struct M {
    end: usize,
    caps: Vec<Option<(usize, usize)>>,
}

const RESULT_CAP: usize = 20_000;

struct Matcher<'a> {
    s: &'a [u8],
    icase: bool,
    newline: bool,
    steps: usize,
}

impl<'a> Matcher<'a> {
    fn step(&mut self) -> Result<(), ()> {
        self.steps += 1;
        if self.steps > 20_000_000 {
            Err(())
        } else {
            Ok(())
        }
    }
    fn at_start(&self, pos: usize) -> bool {
        pos == 0 || (self.newline && self.s[pos - 1] == b'\n')
    }
    fn at_end(&self, pos: usize) -> bool {
        pos == self.s.len() || (self.newline && self.s.get(pos) == Some(&b'\n'))
    }

    /// Every way `node` can match at `pos`, with its captures. The caller picks leftmost-longest.
    fn all(&mut self, node: &Node, pos: usize, caps: &[Option<(usize, usize)>], out: &mut Vec<M>) -> Result<(), ()> {
        self.step()?;
        if out.len() > RESULT_CAP {
            return Ok(());
        }
        match node {
            Node::Empty => out.push(M { end: pos, caps: caps.to_vec() }),
            Node::Lit(c) => {
                if let Some(&b) = self.s.get(pos) {
                    let b = if self.icase { b.to_ascii_lowercase() } else { b };
                    if b == *c {
                        out.push(M { end: pos + 1, caps: caps.to_vec() });
                    }
                }
            }
            Node::Any => {
                if let Some(&b) = self.s.get(pos) {
                    if !(self.newline && b == b'\n') {
                        out.push(M { end: pos + 1, caps: caps.to_vec() });
                    }
                }
            }
            Node::Class { bits, neg } => {
                if let Some(&b) = self.s.get(pos) {
                    let l = if self.icase { b.to_ascii_lowercase() } else { b };
                    let m = has(bits, l) || (self.icase && has(bits, b.to_ascii_uppercase()));
                    if m != *neg {
                        out.push(M { end: pos + 1, caps: caps.to_vec() });
                    }
                }
            }
            Node::Start => {
                if self.at_start(pos) {
                    out.push(M { end: pos, caps: caps.to_vec() });
                }
            }
            Node::End => {
                if self.at_end(pos) {
                    out.push(M { end: pos, caps: caps.to_vec() });
                }
            }
            Node::Word(want) => {
                let before = pos > 0 && word(self.s[pos - 1]);
                let after = self.s.get(pos).is_some_and(|&b| word(b));
                if (before != after) == *want {
                    out.push(M { end: pos, caps: caps.to_vec() });
                }
            }
            Node::Concat(items) => {
                let mut cur = vec![M { end: pos, caps: caps.to_vec() }];
                for item in items {
                    let mut next = Vec::new();
                    for m in &cur {
                        self.all(item, m.end, &m.caps, &mut next)?;
                    }
                    if next.len() > RESULT_CAP {
                        next.truncate(RESULT_CAP);
                    }
                    cur = next;
                    if cur.is_empty() {
                        break;
                    }
                }
                out.extend(cur);
            }
            Node::Alt(branches) => {
                for b in branches {
                    self.all(b, pos, caps, out)?;
                }
            }
            Node::Repeat { node, min, max } => self.rep_all(node, *min, *max, 0, pos, caps, out)?,
            Node::Group { idx, node } => {
                let mut inner = Vec::new();
                self.all(node, pos, caps, &mut inner)?;
                for mut m in inner {
                    m.caps[*idx] = Some((pos, m.end));
                    out.push(m);
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn rep_all(&mut self, node: &Node, min: usize, max: Option<usize>, count: usize, pos: usize, caps: &[Option<(usize, usize)>], out: &mut Vec<M>) -> Result<(), ()> {
        self.step()?;
        if count >= min {
            out.push(M { end: pos, caps: caps.to_vec() });
        }
        if max.is_none_or(|m| count < m) {
            let mut next = Vec::new();
            self.all(node, pos, caps, &mut next)?;
            for m in next {
                if m.end > pos {
                    self.rep_all(node, min, max, count + 1, m.end, &m.caps, out)?;
                }
            }
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ libSystem entry points

/// Compile `pattern` for `cflags`, returning the error code on failure.
pub fn compile(pattern: &[u8], cflags: u64) -> Result<Regex, u64> {
    let mut p = Parser { p: pattern, i: 0, ere: cflags & REG_EXTENDED != 0, icase: cflags & REG_ICASE != 0, newline: cflags & REG_NEWLINE != 0, groups: 1 };
    let root = p.parse()?;
    Ok(Regex { root, ngroups: p.groups, newline: p.newline, icase: p.icase })
}

impl Regex {
    /// `regexec`: `Some(groups)` for the leftmost-longest match, `None` when there is none.
    pub fn exec(&self, s: &[u8], notbol: bool, noteol: bool) -> Option<Vec<Option<(usize, usize)>>> {
        let mut m = Matcher { s, icase: self.icase, newline: self.newline, steps: 0 };
        for start in 0..=s.len() {
            if notbol && start == 0 {
                continue;
            }
            let caps = vec![None; self.ngroups + 1];
            let mut found = Vec::new();
            let _ = m.all(&self.root, start, &caps, &mut found);
            let mut best: Option<M> = None;
            for f in found {
                if noteol && f.end == s.len() {
                    continue;
                }
                if best.as_ref().is_none_or(|b| f.end > b.end) {
                    best = Some(f);
                }
            }
            if let Some(mut b) = best {
                b.caps[0] = Some((start, b.end));
                return Some(b.caps);
            }
        }
        None
    }
}

fn preg_id(c: &mut Call, preg: u64) -> Option<u64> {
    if preg == 0 {
        return None;
    }
    let magic = c.mem.read_u32(preg).ok()?;
    (magic == MAGIC).then(|| c.mem.read_u64(preg + 8).ok()).flatten()
}

fn regcomp(c: &mut Call) -> Act {
    let (preg, pattern, cflags) = (c.arg(), c.arg(), c.arg());
    if preg == 0 {
        return c.ret(REG_BADPAT);
    }
    let pat = c.cstr(pattern);
    match compile(&pat, cflags) {
        Ok(re) => {
            let id = c.st.next_regex;
            c.st.next_regex += 1;
            c.st.regexes.insert(id, re);
            let _ = c.mem.write_u32(preg, MAGIC);
            let _ = c.mem.write_u64(preg + 8, id);
            c.ret(0)
        }
        Err(e) => {
            let _ = c.mem.write_u32(preg, 0);
            c.ret(e)
        }
    }
}

fn regexec(c: &mut Call) -> Act {
    let (preg, string, nmatch, pmatch, eflags) = (c.arg(), c.arg(), c.arg() as usize, c.arg(), c.arg());
    let Some(id) = preg_id(c, preg) else { return c.ret(REG_BADPAT) };
    let Some(re) = c.st.regexes.get(&id).cloned() else { return c.ret(REG_BADPAT) };
    let s = c.cstr(string);
    match re.exec(&s, eflags & REG_NOTBOL != 0, eflags & REG_NOTEOL != 0) {
        Some(caps) => {
            if nmatch > 0 && pmatch != 0 {
                for k in 0..nmatch {
                    let (so, eo) = if k < caps.len() {
                        match caps[k] {
                            Some((a, b)) => (a as i64, b as i64),
                            None => (-1, -1),
                        }
                    } else {
                        (-1, -1)
                    };
                    let _ = c.mem.write_u64(pmatch + k as u64 * 16, so as u64);
                    let _ = c.mem.write_u64(pmatch + k as u64 * 16 + 8, eo as u64);
                }
            }
            c.ret(0)
        }
        None => c.ret(REG_NOMATCH),
    }
}

fn regerror(c: &mut Call) -> Act {
    let (code, _preg, buf, size) = (c.arg(), c.arg(), c.arg(), c.arg() as usize);
    let msg = match code {
        0 => "no error",
        REG_NOMATCH => "no match",
        REG_BADPAT => "invalid regular expression",
        REG_ESPACE => "out of memory",
        3 => "invalid collating element",
        4 => "invalid character class",
        5 => "trailing backslash",
        6 => "invalid back reference",
        7 => "unmatched [ or [^",
        8 => "unmatched ( or \\(",
        9 => "unmatched \\{",
        10 => "invalid content of \\{\\}",
        11 => "regular expression too big",
        _ => "unknown regex error",
    };
    let bytes = msg.as_bytes();
    if buf != 0 && size > 0 {
        let n = bytes.len().min(size - 1);
        let _ = c.mem.write(buf, &bytes[..n]);
        let _ = c.mem.write(buf + n as u64, &[0]);
    }
    c.ret(bytes.len() as u64 + 1)
}

fn regfree(c: &mut Call) -> Act {
    let preg = c.arg();
    if let Some(id) = preg_id(c, preg) {
        c.st.regexes.remove(&id);
        let _ = c.mem.write_u32(preg, 0);
    }
    c.ret(0)
}

/// Everything this module adds to Prism's libSystem.
pub static FUNCS: &[(&str, Func)] = &[
    f!("_regcomp", |c| regcomp(c)),
    f!("_regexec", |c| regexec(c)),
    f!("_regerror", |c| regerror(c)),
    f!("_regfree", |c| regfree(c)),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn find(pat: &str, text: &str, flags: u64) -> Option<(usize, usize)> {
        let re = compile(pat.as_bytes(), flags).unwrap();
        re.exec(text.as_bytes(), false, false).map(|c| c[0].unwrap())
    }

    #[test]
    fn basics() {
        assert_eq!(find("a+", "baaac", REG_EXTENDED), Some((1, 4)));
        // In BRE `+` is a literal; GNU's \+ is the one-or-more operator.
        assert_eq!(find("a+", "baaac", 0), None);
        assert_eq!(find("a\\+", "baaac", 0), Some((1, 4)));
        assert_eq!(find("[a-c]+x", "zzabccxz", REG_EXTENDED), Some((2, 7)));
        assert_eq!(find("(ab|cd)+e", "xxabcdabcde", REG_EXTENDED), Some((2, 11)));
        assert_eq!(find("^x.*z$", "x123z", REG_EXTENDED), Some((0, 5)));
        assert_eq!(find("a{2,3}", "aaaa", REG_EXTENDED), Some((0, 3)));
        assert_eq!(find("[[:digit:]]+", "ab123c", REG_EXTENDED), Some((2, 5)));
        assert_eq!(find("a.c", "a\nc", REG_EXTENDED).is_some(), true);
        assert_eq!(find("a.c", "a\nc", REG_EXTENDED | REG_NEWLINE), None);
    }

    #[test]
    fn leftmost_longest_and_groups() {
        let re = compile(b"(a|ab)(c|bcd)", REG_EXTENDED).unwrap();
        let caps = re.exec(b"abcd", false, false).unwrap();
        assert_eq!(caps[0], Some((0, 4)));
        assert_eq!(caps[1], Some((0, 1)));
        assert_eq!(caps[2], Some((1, 4)));
    }

    #[test]
    fn bre_groups() {
        assert_eq!(find("\\(ab\\)*c", "ababc", 0), Some((0, 5)));
    }
}


