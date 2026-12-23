//! DNS over UDP: one question for an IPv4 address, and its answer.
use alloc::vec::Vec;

fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

pub fn dns_query(name: &str, id: u16) -> Vec<u8> {
    let mut q = Vec::new();
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        q.push(label.len().min(63) as u8);
        q.extend_from_slice(&label.as_bytes()[..label.len().min(63)]);
    }
    q.extend_from_slice(&[0, 0, 1, 0, 1]);
    q
}

/// First A record of a DNS response, or `Err(())` for a failure code.
pub fn dns_answer(r: &[u8], id: u16) -> Result<Option<[u8; 4]>, ()> {
    if r.len() < 12 || be16(&r[0..2]) != id {
        return Ok(None);
    }
    if r[3] & 15 != 0 {
        return Err(());
    }
    let (qd, an) = (be16(&r[4..6]), be16(&r[6..8]));
    let skip_name = |mut i: usize| -> Option<usize> {
        loop {
            let l = *r.get(i)? as usize;
            if l == 0 {
                return Some(i + 1);
            }
            if l & 0xc0 == 0xc0 {
                return Some(i + 2);
            }
            i += 1 + l;
        }
    };
    let mut i = 12;
    for _ in 0..qd {
        i = skip_name(i).ok_or(())? + 4;
    }
    for _ in 0..an {
        i = skip_name(i).ok_or(())?;
        let (ty, rdlen) = (be16(r.get(i..i + 2).ok_or(())?), be16(r.get(i + 8..i + 10).ok_or(())?) as usize);
        let data = r.get(i + 10..i + 10 + rdlen).ok_or(())?;
        if ty == 1 && rdlen == 4 {
            return Ok(Some([data[0], data[1], data[2], data[3]]));
        }
        i += 10 + rdlen;
    }
    Err(())
}
