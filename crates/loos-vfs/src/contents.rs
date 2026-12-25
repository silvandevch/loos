//! The contents of a file in memory. What nobody has written takes no room: programs make files of many gigabytes that stay
//! nearly empty (JavaScript engines, databases).
use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

const CHUNK: usize = 64 << 10;

/// `len` bytes: a solid beginning, chunks behind it where something was written, zeros everywhere else.
#[derive(Clone, Default)]
pub(crate) struct Contents {
    /// Owned, or borrowed from the boot image (copied on the first write).
    head: Cow<'static, [u8]>,
    /// By number; each is behind the chunk that `head` ends in.
    chunks: BTreeMap<usize, Box<[u8]>>,
    len: usize,
}

impl From<Cow<'static, [u8]>> for Contents {
    fn from(head: Cow<'static, [u8]>) -> Self {
        Contents { len: head.len(), head, chunks: BTreeMap::new() }
    }
}

impl Contents {
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// All of it, if it is in one piece.
    pub(crate) fn solid(&self) -> Option<&[u8]> {
        (self.head.len() == self.len).then_some(&self.head)
    }

    /// Where chunks begin: `head` may grow up to here.
    fn edge(&self) -> usize {
        self.head.len().next_multiple_of(CHUNK).max(CHUNK)
    }

    /// Reads from `at` on; how many bytes there were.
    pub(crate) fn read(&self, at: usize, buf: &mut [u8]) -> usize {
        let at = at.min(self.len);
        let n = buf.len().min(self.len - at);
        let buf = &mut buf[..n];
        let solid = self.head.len().saturating_sub(at).min(n);
        buf[..solid].copy_from_slice(&self.head[at.min(self.head.len())..][..solid]);
        let mut done = solid;
        while done < n {
            let (c, from) = ((at + done) / CHUNK, (at + done) % CHUNK);
            let part = (CHUNK - from).min(n - done);
            match self.chunks.get(&c) {
                Some(b) => buf[done..done + part].copy_from_slice(&b[from..from + part]),
                None => buf[done..done + part].fill(0),
            }
            done += part;
        }
        n
    }

    /// Writes at `at`; false when memory is full.
    pub(crate) fn write(&mut self, at: usize, data: &[u8]) -> bool {
        let end = at + data.len();
        let edge = self.edge();
        let solid = edge.saturating_sub(at).min(data.len());
        if solid > 0 {
            let head = self.head.to_mut();
            if head.len() < at + solid {
                if head.try_reserve(at + solid - head.len()).is_err() {
                    return false;
                }
                head.resize(at + solid, 0);
            }
            head[at..at + solid].copy_from_slice(&data[..solid]);
        }
        let mut done = solid;
        while done < data.len() {
            let (c, from) = ((at + done) / CHUNK, (at + done) % CHUNK);
            let part = (CHUNK - from).min(data.len() - done);
            if !self.chunks.contains_key(&c) {
                let mut b = Vec::new();
                if b.try_reserve_exact(CHUNK).is_err() {
                    return false;
                }
                b.resize(CHUNK, 0);
                self.chunks.insert(c, b.into_boxed_slice());
            }
            if let Some(b) = self.chunks.get_mut(&c) {
                b[from..from + part].copy_from_slice(&data[done..done + part]);
            }
            done += part;
        }
        self.len = self.len.max(end);
        true
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        if len < self.head.len() {
            match &mut self.head {
                Cow::Borrowed(b) => *b = &b[..len],
                Cow::Owned(v) => v.truncate(len),
            }
        }
        if len < self.len {
            drop(self.chunks.split_off(&len.div_ceil(CHUNK)));
            // What is cut off reads as zeros if the file grows again.
            if let Some(b) = self.chunks.get_mut(&(len / CHUNK)) {
                b[len % CHUNK..].fill(0);
            }
        }
        self.len = len;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(c: &Contents) -> Vec<u8> {
        let mut v = alloc::vec![9; c.len()];
        assert_eq!(c.read(0, &mut v), c.len());
        v
    }

    #[test]
    fn it_reads_like_a_plain_vector() {
        // The same operations on both, at places around the borders of chunks.
        let (mut c, mut v) = (Contents::from(Cow::Borrowed(&b"from the image"[..])), b"from the image".to_vec());
        let mut r = 12345u32;
        let mut next = |n: usize| {
            r = r.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (r >> 8) as usize % n
        };
        for i in 0..600 {
            let at = [0, CHUNK, 3 * CHUNK][next(3)] + next(300) + if i % 7 == 0 { CHUNK - 150 } else { 0 };
            if i % 5 == 4 {
                c.truncate(at);
                v.resize(at, 0);
            } else {
                let data = alloc::vec![i as u8; next(400)];
                assert!(c.write(at, &data));
                v.resize(v.len().max(at + data.len()), 0);
                v[at..at + data.len()].copy_from_slice(&data);
            }
            assert_eq!(c.len(), v.len(), "step {i}");
            assert!(all(&c) == v, "step {i}");
        }
    }

    #[test]
    fn holes_cost_nothing() {
        let mut c = Contents::default();
        c.truncate(16 << 30);
        assert!(c.write(8 << 30, b"far"));
        assert_eq!((c.len(), c.chunks.len(), c.head.len()), (16 << 30, 1, 0));
        let mut b = [1; 5];
        assert_eq!(c.read((8 << 30) - 1, &mut b), 5);
        assert_eq!(&b, b"\0far\0");
        assert!(c.solid().is_none());
    }
}
