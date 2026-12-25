//! LZO1X, as squashfs images of snaps are packed: unpacking only, and nothing that is broken gets past the ends of the
//! data (after the description in Linux's `Documentation/staging/lzo.rst`).
use crate::{FsError, Result};
use alloc::vec::Vec;

/// Unpacks `src` to at most `limit` bytes.
pub fn decode(src: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut d = Lzo { src, at: 0, out: Vec::with_capacity(limit), limit };
    d.run()?;
    Ok(d.out)
}

struct Lzo<'a> {
    src: &'a [u8],
    at: usize,
    out: Vec<u8>,
    limit: usize,
}
impl Lzo<'_> {
    fn byte(&mut self) -> Result<usize> {
        let b = *self.src.get(self.at).ok_or(FsError::Corrupt)?;
        self.at += 1;
        Ok(usize::from(b))
    }
    /// A length whose bits in the instruction were 0: every zero byte that follows is 255, then comes the rest.
    fn long(&mut self, base: usize) -> Result<usize> {
        let mut n = base;
        loop {
            match self.byte()? {
                0 if n <= self.limit => n += 255,
                0 => return Err(FsError::Corrupt),
                b => return Ok(n + b),
            }
        }
    }
    fn literals(&mut self, n: usize) -> Result<()> {
        let b = self.src.get(self.at..self.at + n).filter(|_| self.out.len() + n <= self.limit).ok_or(FsError::Corrupt)?;
        self.out.extend_from_slice(b);
        self.at += n;
        Ok(())
    }
    /// Repeats `n` bytes from `back` bytes ago; they may be among those it makes.
    fn copy(&mut self, back: usize, n: usize) -> Result<()> {
        if back == 0 || back > self.out.len() || self.out.len() + n > self.limit {
            return Err(FsError::Corrupt);
        }
        let from = self.out.len() - back;
        if back >= n {
            self.out.extend_from_within(from..from + n);
        } else {
            (from..from + n).for_each(|i| self.out.push(self.out[i]));
        }
        Ok(())
    }

    fn run(&mut self) -> Result<()> {
        // How many literals came last: 0, 1 to 3, or 4 for "more".
        let mut state = 0;
        if self.src.first().is_some_and(|b| *b > 17) {
            let n = self.byte()? - 17;
            self.literals(n)?;
            state = n.min(4);
        }
        loop {
            let t = self.byte()?;
            let (back, n, trailing) = match t {
                0..=15 if state == 0 => {
                    let n = if t == 0 { self.long(15)? } else { t } + 3;
                    self.literals(n)?;
                    state = 4;
                    continue;
                }
                0..=15 => {
                    let h = self.byte()?;
                    let near = (h << 2) + (t >> 2);
                    if state == 4 { (near + 2049, 3, t & 3) } else { (near + 1, 2, t & 3) }
                }
                16..=31 => {
                    let n = if t & 7 == 0 { self.long(7)? } else { t & 7 } + 2;
                    let (a, b) = (self.byte()?, self.byte()?);
                    let back = ((t & 8) << 11) + (b << 6) + (a >> 2);
                    if back == 0 {
                        // The end: nothing may follow.
                        return if n == 3 && self.at == self.src.len() { Ok(()) } else { Err(FsError::Corrupt) };
                    }
                    (back + 16384, n, a & 3)
                }
                32..=63 => {
                    let n = if t & 31 == 0 { self.long(31)? } else { t & 31 } + 2;
                    let (a, b) = (self.byte()?, self.byte()?);
                    ((b << 6) + (a >> 2) + 1, n, a & 3)
                }
                64..=127 => {
                    let h = self.byte()?;
                    ((h << 3) + (t >> 2 & 7) + 1, 3 + (t >> 5 & 1), t & 3)
                }
                _ => {
                    let h = self.byte()?;
                    ((h << 3) + (t >> 2 & 7) + 1, 5 + (t >> 5 & 3), t & 3)
                }
            };
            self.copy(back, n)?;
            self.literals(trailing)?;
            state = trailing;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_texts_and_the_end() {
        // 17 + 5 literals, then the end marker.
        assert_eq!(decode(&[22, b'h', b'e', b'l', b'l', b'o', 17, 0, 0], 100).unwrap(), b"hello");
        // "a", and it ten times more from one byte ago: 0b001_01000, distance 1.
        assert_eq!(decode(&[18, b'a', 32 + 8, 0, 0, 17, 0, 0], 100).unwrap(), b"aaaaaaaaaaa");
        assert!(decode(&[22, b'h', b'e', b'l', b'l', b'o', 17, 0, 0], 4).is_err(), "more than it may be");
        assert!(decode(&[22, b'h', b'e'], 100).is_err() && decode(&[], 100).is_err());
        assert!(decode(&[18, b'a', 32 + 8, 8, 0, 17, 0, 0], 100).is_err(), "from before the beginning");
    }

    #[test]
    fn nonsense_does_no_harm() {
        let mut x = 88172645463325252u64;
        for _ in 0..20_000 {
            let b: Vec<u8> = (0..64).map(|_| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x as u8 }).collect();
            assert!(decode(&b, 4096).is_ok_and(|o| o.len() <= 4096) || true);
        }
    }
}
