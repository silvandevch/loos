//! Minimal read-only SQLite 3 reader.
//!
//! The Winget source is an MSIX carrying `Public/index.db`, a plain SQLite database. Rather than
//! reimplement the Winget client, LoOS reads the same index. This reader supports what that
//! schema uses: table/interior b-trees, varints, records and the standard serial types. It does
//! not write, does not follow overflow chains larger than one page, and does not evaluate SQL.

use alloc::string::String;
use alloc::vec::Vec;

/// One SQLite record value.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// NULL.
    Null,
    /// Integer.
    Int(i64),
    /// UTF-8 text.
    Text(String),
    /// Blob.
    Blob(Vec<u8>),
}

impl Value {
    /// Text when this value is text.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Text(s) => Some(s),
            _ => None,
        }
    }
    /// Integer when this value is an integer.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(n) => Some(*n),
            _ => None,
        }
    }
}

/// A read-only database over a byte slice.
pub struct Db<'a> {
    data: &'a [u8],
    page_size: usize,
}

impl<'a> Db<'a> {
    /// Open an in-memory SQLite file. Returns `None` for anything that is not a SQLite 3 file.
    pub fn open(data: &'a [u8]) -> Option<Self> {
        if data.len() < 100 || &data[..16] != b"SQLite format 3\0" {
            return None;
        }
        let raw = u16(data, 16)? as usize;
        let page_size = if raw == 1 { 65_536 } else { raw };
        if page_size < 512 || !page_size.is_power_of_two() || data.len() < page_size {
            return None;
        }
        Some(Self { data, page_size })
    }

    fn page(&self, n: usize) -> Option<&'a [u8]> {
        let off = n.checked_sub(1)?.checked_mul(self.page_size)?;
        self.data.get(off..off + self.page_size)
    }

    /// Scan a named table, returning `(rowid, columns)`.
    pub fn table(&self, name: &str) -> Option<Vec<(i64, Vec<Value>)>> {
        let master = self.scan_page(1)?;
        for (_, row) in &master {
            let is_table = row.first().and_then(Value::as_str) == Some("table");
            let row_name = row.get(1).and_then(Value::as_str);
            if is_table && row_name == Some(name) {
                let root = row.get(3).and_then(Value::as_i64)? as usize;
                return self.scan_page(root);
            }
        }
        None
    }

    fn scan_page(&self, root: usize) -> Option<Vec<(i64, Vec<Value>)>> {
        let mut out = Vec::new();
        self.scan(root, &mut out)?;
        Some(out)
    }

    fn scan(&self, root: usize, out: &mut Vec<(i64, Vec<Value>)>) -> Option<()> {
        let pg = self.page(root)?;
        let hdr = if root == 1 { 100 } else { 0 };
        let kind = *pg.get(hdr)?;
        let cells = u16(pg, hdr + 3)? as usize;
        match kind {
            0x0d => {
                for i in 0..cells {
                    let ptr = u16(pg, hdr + 8 + i * 2)? as usize;
                    let (len, n1) = varint(pg, ptr)?;
                    let (rowid, n2) = varint(pg, ptr + n1)?;
                    let start = ptr + n1 + n2;
                    let payload = self.payload(pg, start, len as usize)?;
                    out.push((rowid as i64, record(&payload)?));
                }
            }
            0x05 => {
                for i in 0..cells {
                    let ptr = u16(pg, hdr + 12 + i * 2)? as usize;
                    self.scan(u32(pg, ptr)? as usize, out)?;
                }
                self.scan(u32(pg, hdr + 8)? as usize, out)?;
            }
            // Index b-trees are not used by this reader.
            _ => return None,
        }
        Some(())
    }

    fn payload(&self, pg: &[u8], start: usize, len: usize) -> Option<Vec<u8>> {
        // Fits on this page (the Winget schema only stores short strings).
        if start + len <= pg.len() {
            return Some(pg[start..start + len].to_vec());
        }
        // One overflow page: local part includes a 4-byte next-page pointer at the end.
        let max_local = self.page_size - 35;
        let local = len.min(max_local);
        let mut out = Vec::with_capacity(len);
        out.extend_from_slice(pg.get(start..start + local)?);
        let next_off = start + local;
        let mut next = u32(pg, next_off)? as usize;
        let mut left = len.saturating_sub(local);
        while left > 0 && next != 0 {
            let p = self.page(next)?;
            let take = left.min(self.page_size - 4);
            out.extend_from_slice(&p[..take]);
            left -= take;
            next = u32(p, self.page_size - 4)? as usize;
        }
        Some(out)
    }
}

fn u16(b: &[u8], i: usize) -> Option<u16> {
    let s = b.get(i..i + 2)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

fn u32(b: &[u8], i: usize) -> Option<u32> {
    let s = b.get(i..i + 4)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

/// Big-endian base-128 varint.
fn varint(b: &[u8], start: usize) -> Option<(u64, usize)> {
    let mut v = 0u64;
    for k in 0..9 {
        let byte = *b.get(start + k)?;
        if k == 8 {
            v = (v << 8) | byte as u64;
            return Some((v, 9));
        }
        v = (v << 7) | (byte & 0x7f) as u64;
        if byte & 0x80 == 0 {
            return Some((v, k + 1));
        }
    }
    None
}

/// Decode one record (the payload of a table leaf cell).
pub fn record(p: &[u8]) -> Option<Vec<Value>> {
    let (hdr_len, mut i) = varint(p, 0)?;
    let hdr_len = hdr_len as usize;
    let mut types = Vec::new();
    while i < hdr_len {
        let (t, n) = varint(p, i)?;
        types.push(t);
        i += n;
    }
    let mut body = hdr_len;
    let mut out = Vec::with_capacity(types.len());
    for t in types {
        let (val, used) = value(p, body, t)?;
        out.push(val);
        body += used;
    }
    Some(out)
}

fn value(p: &[u8], off: usize, t: u64) -> Option<(Value, usize)> {
    let int = |n: usize| -> Option<(Value, usize)> {
        let b = p.get(off..off + n)?;
        let mut v: i64 = if b[0] & 0x80 != 0 { -1 } else { 0 };
        for &x in b {
            v = (v << 8) | x as i64;
        }
        Some((Value::Int(v), n))
    };
    match t {
        0 => Some((Value::Null, 0)),
        1 => int(1),
        2 => int(2),
        3 => int(3),
        4 => int(4),
        5 => int(5),
        6 => int(8),
        7 => Some((Value::Blob(p.get(off..off + 8)?.to_vec()), 8)), // float64 kept as bytes
        8 => Some((Value::Int(0), 0)),
        9 => Some((Value::Int(1), 0)),
        n if n >= 12 && n % 2 == 0 => {
            let len = ((n - 12) / 2) as usize;
            Some((Value::Blob(p.get(off..off + len)?.to_vec()), len))
        }
        n if n >= 13 => {
            let len = ((n - 13) / 2) as usize;
            let b = p.get(off..off + len)?;
            Some((Value::Text(core::str::from_utf8(b).ok()?.into()), len))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint_bytes(mut v: u64) -> Vec<u8> {
        let mut raw = [0u8; 9];
        let mut n = 0;
        loop {
            raw[n] = (v & 0x7f) as u8;
            v >>= 7;
            n += 1;
            if v == 0 {
                break;
            }
        }
        let mut out: Vec<u8> = raw[..n].iter().rev().cloned().collect();
        for b in out.iter_mut().take(n - 1) {
            *b |= 0x80;
        }
        out
    }

    #[test]
    fn varints_round_trip() {
        for v in [0u64, 1, 127, 128, 16_383, 16_384, 1 << 40] {
            let b = varint_bytes(v);
            assert_eq!(varint(&b, 0).unwrap().0, v);
        }
    }

    #[test]
    fn decodes_a_record() {
        // header: 3 bytes after the header varint: NULL, int 7, text "hi"
        let mut r = alloc::vec![4, 0, 1, 17];
        r.extend_from_slice(&[7, b'h', b'i']);
        let v = record(&r).unwrap();
        assert_eq!(v[0], Value::Null);
        assert_eq!(v[1], Value::Int(7));
        assert_eq!(v[2], Value::Text("hi".into()));
    }
}
