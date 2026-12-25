//! ECDSA signature verification on NIST P-256 and P-384 (FIPS 186-4), for certificate chains and TLS CertificateVerify,
//! and the key agreement on them (SP 800-56A), for TLS servers that take no other.
//!
//! The arithmetic is plain variable-time Montgomery multiplication with Jacobian points. For verification every input is
//! public. The secret of a key agreement goes through a ladder that does the same steps for every bit; what is left of
//! timing is in single additions. Such a secret is for one connection: do not use this for keys that stay.

use crate::{Error, Result};
use alloc::vec::Vec;

const L: usize = 6;
type U = [u64; L];

/// The two supported curves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Curve {
    /// secp256r1 / prime256v1.
    P256,
    /// secp384r1.
    P384,
}

struct Params {
    k: usize,
    p: &'static str,
    b: &'static str,
    gx: &'static str,
    gy: &'static str,
    n: &'static str,
}

const P256: Params = Params {
    k: 4,
    p: "ffffffff00000001000000000000000000000000ffffffffffffffffffffffff",
    b: "5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604b",
    gx: "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296",
    gy: "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5",
    n: "ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551",
};

const P384: Params = Params {
    k: 6,
    p: "fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffeffffffff0000000000000000ffffffff",
    b: "b3312fa7e23ee7e4988e056be3f82d19181d9c6efe8141120314088f5013875ac656398d8a2ed19d2a85c8edd3ec2aef",
    gx: "aa87ca22be8b05378eb1c71ef320ad746e1d3b628ba79b9859f741e082542a385502f25dbf55296c3a545e3872760ab7",
    gy: "3617de4a96262c6f5d9e98bf9292dc29f8f41dbd289a147ce9da3113b5f0b8c00a60b1ce1d7e819d7a431d7c90ea0e5f",
    n: "ffffffffffffffffffffffffffffffffffffffffffffffffc7634d81f4372ddf581a0db248b0a77aecec196accc52973",
};

fn from_hex(s: &str) -> U {
    let mut out = [0u64; L];
    let bytes: Vec<u8> = (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap_or(0)).collect();
    let be = &bytes;
    for (i, b) in be.iter().rev().enumerate() {
        out[i / 8] |= u64::from(*b) << (8 * (i % 8));
    }
    out
}

fn from_be(b: &[u8]) -> Option<U> {
    if b.len() > L * 8 {
        return None;
    }
    let mut out = [0u64; L];
    for (i, x) in b.iter().rev().enumerate() {
        out[i / 8] |= u64::from(*x) << (8 * (i % 8));
    }
    Some(out)
}

fn cmp(a: &U, b: &U) -> core::cmp::Ordering {
    for i in (0..L).rev() {
        if a[i] != b[i] {
            return a[i].cmp(&b[i]);
        }
    }
    core::cmp::Ordering::Equal
}

fn is_zero(a: &U) -> bool {
    a.iter().all(|&x| x == 0)
}

/// a + b; returns the carry out.
fn add_raw(a: &U, b: &U) -> (U, bool) {
    let mut r = [0u64; L];
    let mut c = false;
    for i in 0..L {
        let (s1, c1) = a[i].overflowing_add(b[i]);
        let (s2, c2) = s1.overflowing_add(u64::from(c));
        r[i] = s2;
        c = c1 || c2;
    }
    (r, c)
}

fn sub_raw(a: &U, b: &U) -> (U, bool) {
    let mut r = [0u64; L];
    let mut br = false;
    for i in 0..L {
        let (s1, b1) = a[i].overflowing_sub(b[i]);
        let (s2, b2) = s1.overflowing_sub(u64::from(br));
        r[i] = s2;
        br = b1 || b2;
    }
    (r, br)
}

/// Arithmetic modulo an odd modulus in Montgomery form.
struct Mont {
    m: U,
    k: usize,
    n0: u64,
    r2: U,
    one: U,
}

impl Mont {
    fn new(m: U, k: usize) -> Mont {
        let mut inv = 1u64;
        for _ in 0..6 {
            inv = inv.wrapping_mul(2u64.wrapping_sub(m[0].wrapping_mul(inv)));
        }
        let mut z = Mont { m, k, n0: inv.wrapping_neg(), r2: [0; L], one: [0; L] };
        // R mod m by doubling 1 for 64k steps, then R^2 by another 64k.
        let mut r = [0u64; L];
        r[0] = 1;
        for _ in 0..64 * k {
            r = z.add(&r, &r);
        }
        z.one = r;
        for _ in 0..64 * k {
            r = z.add(&r, &r);
        }
        z.r2 = r;
        z
    }

    fn add(&self, a: &U, b: &U) -> U {
        let (s, c) = add_raw(a, b);
        if c || cmp(&s, &self.m) != core::cmp::Ordering::Less {
            sub_raw(&s, &self.m).0
        } else {
            s
        }
    }

    fn sub(&self, a: &U, b: &U) -> U {
        let (d, br) = sub_raw(a, b);
        if br {
            add_raw(&d, &self.m).0
        } else {
            d
        }
    }

    fn mul(&self, a: &U, b: &U) -> U {
        let k = self.k;
        let mut t = [0u64; L + 2];
        for i in 0..k {
            let mut c: u128 = 0;
            for j in 0..k {
                let v = u128::from(t[j]) + u128::from(a[j]) * u128::from(b[i]) + c;
                t[j] = v as u64;
                c = v >> 64;
            }
            let v = u128::from(t[k]) + c;
            t[k] = v as u64;
            t[k + 1] = (v >> 64) as u64;
            let q = t[0].wrapping_mul(self.n0);
            let v = u128::from(t[0]) + u128::from(q) * u128::from(self.m[0]);
            let mut c = v >> 64;
            for j in 1..k {
                let v = u128::from(t[j]) + u128::from(q) * u128::from(self.m[j]) + c;
                t[j - 1] = v as u64;
                c = v >> 64;
            }
            let v = u128::from(t[k]) + c;
            t[k - 1] = v as u64;
            t[k] = t[k + 1] + (v >> 64) as u64;
            t[k + 1] = 0;
        }
        let mut r = [0u64; L];
        r[..k].copy_from_slice(&t[..k]);
        if t[k] != 0 || cmp(&r, &self.m) != core::cmp::Ordering::Less {
            r = sub_raw(&r, &self.m).0;
            for x in r.iter_mut().skip(k) {
                *x = 0; // the subtraction may borrow out of the k live limbs
            }
        }
        r
    }

    fn to_m(&self, a: &U) -> U {
        self.mul(a, &self.r2)
    }

    fn from_m(&self, a: &U) -> U {
        let mut one = [0u64; L];
        one[0] = 1;
        self.mul(a, &one)
    }

    /// a^e where `a` is in Montgomery form and `e` a plain integer.
    fn pow(&self, a: &U, e: &U) -> U {
        let mut r = self.one;
        for i in (0..64 * L).rev() {
            r = self.mul(&r, &r);
            if (e[i / 64] >> (i % 64)) & 1 == 1 {
                r = self.mul(&r, a);
            }
        }
        r
    }

    fn inv(&self, a: &U) -> U {
        let mut e = self.m;
        let two = {
            let mut t = [0u64; L];
            t[0] = 2;
            t
        };
        e = sub_raw(&e, &two).0;
        self.pow(a, &e)
    }
}

#[derive(Clone, Copy)]
struct Pt {
    x: U,
    y: U,
    z: U,
}

struct Ctx {
    f: Mont,
    n: Mont,
    b: U,
    g: Pt,
    three: U,
}

impl Ctx {
    fn new(c: Curve) -> Ctx {
        let pr = if c == Curve::P256 { &P256 } else { &P384 };
        let f = Mont::new(from_hex(pr.p), pr.k);
        let n = Mont::new(from_hex(pr.n), pr.k);
        let b = f.to_m(&from_hex(pr.b));
        let g = Pt { x: f.to_m(&from_hex(pr.gx)), y: f.to_m(&from_hex(pr.gy)), z: f.one };
        let mut t = [0u64; L];
        t[0] = 3;
        let three = f.to_m(&t);
        Ctx { f, n, b, g, three }
    }

    fn inf(&self) -> Pt {
        Pt { x: self.f.one, y: self.f.one, z: [0; L] }
    }

    fn on_curve(&self, x: &U, y: &U) -> bool {
        let f = &self.f;
        let lhs = f.mul(y, y);
        let x2 = f.mul(x, x);
        let x3 = f.mul(&x2, x);
        let rhs = f.add(&f.sub(&x3, &f.mul(&self.three, x)), &self.b);
        lhs == rhs
    }

    fn dbl(&self, p: &Pt) -> Pt {
        if is_zero(&p.z) {
            return *p;
        }
        let f = &self.f;
        let delta = f.mul(&p.z, &p.z);
        let gamma = f.mul(&p.y, &p.y);
        let beta = f.mul(&p.x, &gamma);
        let t = f.mul(&f.sub(&p.x, &delta), &f.add(&p.x, &delta));
        let alpha = f.add(&f.add(&t, &t), &t);
        let b4 = f.add(&f.add(&beta, &beta), &f.add(&beta, &beta));
        let b8 = f.add(&b4, &b4);
        let x3 = f.sub(&f.mul(&alpha, &alpha), &b8);
        let yz = f.add(&p.y, &p.z);
        let z3 = f.sub(&f.sub(&f.mul(&yz, &yz), &gamma), &delta);
        let g2 = f.mul(&gamma, &gamma);
        let g8 = {
            let a = f.add(&g2, &g2);
            let b = f.add(&a, &a);
            f.add(&b, &b)
        };
        let y3 = f.sub(&f.mul(&alpha, &f.sub(&b4, &x3)), &g8);
        Pt { x: x3, y: y3, z: z3 }
    }

    fn add(&self, p: &Pt, q: &Pt) -> Pt {
        if is_zero(&p.z) {
            return *q;
        }
        if is_zero(&q.z) {
            return *p;
        }
        let f = &self.f;
        let z1z1 = f.mul(&p.z, &p.z);
        let z2z2 = f.mul(&q.z, &q.z);
        let u1 = f.mul(&p.x, &z2z2);
        let u2 = f.mul(&q.x, &z1z1);
        let s1 = f.mul(&f.mul(&p.y, &q.z), &z2z2);
        let s2 = f.mul(&f.mul(&q.y, &p.z), &z1z1);
        if u1 == u2 {
            return if s1 == s2 { self.dbl(p) } else { self.inf() };
        }
        let h = f.sub(&u2, &u1);
        let h2 = f.add(&h, &h);
        let i = f.mul(&h2, &h2);
        let j = f.mul(&h, &i);
        let rr = f.sub(&s2, &s1);
        let r = f.add(&rr, &rr);
        let v = f.mul(&u1, &i);
        let x3 = f.sub(&f.sub(&f.mul(&r, &r), &j), &f.add(&v, &v));
        let s1j = f.mul(&s1, &j);
        let y3 = f.sub(&f.mul(&r, &f.sub(&v, &x3)), &f.add(&s1j, &s1j));
        let zs = f.add(&p.z, &q.z);
        let z3 = f.mul(&f.sub(&f.sub(&f.mul(&zs, &zs), &z1z1), &z2z2), &h);
        Pt { x: x3, y: y3, z: z3 }
    }
}

impl Ctx {
    /// `k * p`: for every bit one addition and one doubling.
    fn ladder(&self, k: &U, p: &Pt) -> Pt {
        let mut r = [self.inf(), *p];
        for i in (0..64 * self.f.k).rev() {
            let bit = (k[i / 64] >> (i % 64) & 1) as usize;
            r[1 - bit] = self.add(&r[0], &r[1]);
            r[bit] = self.dbl(&r[bit]);
        }
        r[0]
    }
    /// The coordinates, or `None` at infinity.
    fn affine(&self, p: &Pt) -> Option<(U, U)> {
        if is_zero(&p.z) {
            return None;
        }
        let f = &self.f;
        let zi = f.inv(&p.z);
        let zi2 = f.mul(&zi, &zi);
        Some((f.from_m(&f.mul(&p.x, &zi2)), f.from_m(&f.mul(&p.y, &f.mul(&zi2, &zi)))))
    }
    /// A secret number from random bytes: of the curve's length, and not 0.
    fn scalar(&self, secret: &[u8]) -> Result<U> {
        let mut d = from_be(secret).filter(|_| secret.len() == self.f.k * 8).ok_or(Error::Invalid)?;
        if cmp(&d, &self.n.m) != core::cmp::Ordering::Less {
            d = sub_raw(&d, &self.n.m).0;
        }
        if is_zero(&d) { Err(Error::Invalid) } else { Ok(d) }
    }
}
fn put_be(out: &mut Vec<u8>, v: &U, k: usize) {
    v[..k].iter().rev().for_each(|w| out.extend_from_slice(&w.to_be_bytes()));
}

/// The public point (`04 || X || Y`) for a secret of 32 (P-256) or 48 random bytes (P-384).
pub fn ecdh_public(curve: Curve, secret: &[u8]) -> Result<Vec<u8>> {
    let c = Ctx::new(curve);
    let (x, y) = c.affine(&c.ladder(&c.scalar(secret)?, &c.g)).ok_or(Error::Invalid)?;
    let mut out = alloc::vec![4];
    put_be(&mut out, &x, c.f.k);
    put_be(&mut out, &y, c.f.k);
    Ok(out)
}

/// What both sides know: the X coordinate of the secret times the other side's public point.
pub fn ecdh_shared(curve: Curve, secret: &[u8], peer: &[u8]) -> Result<Vec<u8>> {
    let c = Ctx::new(curve);
    let len = c.f.k * 8;
    if peer.len() != 1 + 2 * len || peer[0] != 4 {
        return Err(Error::Parse);
    }
    let (x, y) = (from_be(&peer[1..1 + len]).ok_or(Error::Parse)?, from_be(&peer[1 + len..]).ok_or(Error::Parse)?);
    if [x, y].iter().any(|v| cmp(v, &c.f.m) != core::cmp::Ordering::Less) {
        return Err(Error::Parse);
    }
    let (x, y) = (c.f.to_m(&x), c.f.to_m(&y));
    // A point of another curve would give the secret away.
    if !c.on_curve(&x, &y) {
        return Err(Error::Denied);
    }
    let (x, _) = c.affine(&c.ladder(&c.scalar(secret)?, &Pt { x, y, z: c.f.one })).ok_or(Error::Denied)?;
    let mut out = Vec::new();
    put_be(&mut out, &x, c.f.k);
    Ok(out)
}

fn der_int(b: &[u8]) -> Result<(&[u8], &[u8])> {
    if b.len() < 2 || b[0] != 0x02 {
        return Err(Error::Parse);
    }
    let l = usize::from(b[1]);
    if l == 0 || l > 0x7f || b.len() < 2 + l {
        return Err(Error::Parse);
    }
    Ok((&b[2..2 + l], &b[2 + l..]))
}

/// Verifies an ASN.1-DER ECDSA signature `sig` over the digest `hash` with the uncompressed public point `q` (`04 || X || Y`).
pub fn ecdsa_verify(curve: Curve, q: &[u8], hash: &[u8], sig: &[u8]) -> Result<()> {
    let ctx = Ctx::new(curve);
    let k = ctx.f.k;
    let cl = k * 8;
    if q.len() != 1 + 2 * cl || q[0] != 4 {
        return Err(Error::Unsupported);
    }
    if sig.len() < 8 || sig[0] != 0x30 {
        return Err(Error::Parse);
    }
    let (body, tail) = match sig[1] {
        l if l < 0x80 => (sig.get(2..2 + usize::from(l)).ok_or(Error::Parse)?, &sig[(2 + usize::from(l)).min(sig.len())..]),
        0x81 => {
            let l = usize::from(*sig.get(2).ok_or(Error::Parse)?);
            (sig.get(3..3 + l).ok_or(Error::Parse)?, &sig[(3 + l).min(sig.len())..])
        }
        _ => return Err(Error::Parse),
    };
    if !tail.is_empty() {
        return Err(Error::Parse);
    }
    let (rb, rest) = der_int(body)?;
    let (sb, rest) = der_int(rest)?;
    if !rest.is_empty() {
        return Err(Error::Parse);
    }
    let strip = |v: &[u8]| -> Vec<u8> { v.iter().skip_while(|&&x| x == 0).copied().collect() };
    let (r, s) = (from_be(&strip(rb)).ok_or(Error::BadSignature)?, from_be(&strip(sb)).ok_or(Error::BadSignature)?);
    let nmod = ctx.n.m;
    if is_zero(&r) || is_zero(&s) || cmp(&r, &nmod) != core::cmp::Ordering::Less || cmp(&s, &nmod) != core::cmp::Ordering::Less {
        return Err(Error::BadSignature);
    }
    let qx = from_be(&q[1..1 + cl]).ok_or(Error::Parse)?;
    let qy = from_be(&q[1 + cl..]).ok_or(Error::Parse)?;
    if cmp(&qx, &ctx.f.m) != core::cmp::Ordering::Less || cmp(&qy, &ctx.f.m) != core::cmp::Ordering::Less {
        return Err(Error::Parse);
    }
    let (qxm, qym) = (ctx.f.to_m(&qx), ctx.f.to_m(&qy));
    if !ctx.on_curve(&qxm, &qym) {
        return Err(Error::Parse);
    }
    // e: leftmost bits of the digest (at most the group order's length), reduced mod n.
    let eb = &hash[..hash.len().min(cl)];
    let mut e = from_be(eb).ok_or(Error::Invalid)?;
    if cmp(&e, &nmod) != core::cmp::Ordering::Less {
        e = sub_raw(&e, &nmod).0;
    }
    let n = &ctx.n;
    let w = n.inv(&n.to_m(&s));
    let u1 = n.from_m(&n.mul(&n.to_m(&e), &w));
    let u2 = n.from_m(&n.mul(&n.to_m(&r), &w));
    // R = u1*G + u2*Q (Shamir's trick).
    let qp = Pt { x: qxm, y: qym, z: ctx.f.one };
    let gq = ctx.add(&ctx.g, &qp);
    let mut acc = ctx.inf();
    for i in (0..cl * 8).rev() {
        acc = ctx.dbl(&acc);
        let (b1, b2) = ((u1[i / 64] >> (i % 64)) & 1, (u2[i / 64] >> (i % 64)) & 1);
        match (b1, b2) {
            (1, 0) => acc = ctx.add(&acc, &ctx.g),
            (0, 1) => acc = ctx.add(&acc, &qp),
            (1, 1) => acc = ctx.add(&acc, &gq),
            _ => {}
        }
    }
    if is_zero(&acc.z) {
        return Err(Error::BadSignature);
    }
    let f = &ctx.f;
    let zi = f.inv(&acc.z);
    let x = f.from_m(&f.mul(&acc.x, &f.mul(&zi, &zi)));
    let mut xr = x;
    if cmp(&xr, &nmod) != core::cmp::Ordering::Less {
        xr = sub_raw(&xr, &nmod).0;
    }
    if xr == r {
        Ok(())
    } else {
        Err(Error::BadSignature)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::hex;

    const VECTORS: &[(&str, &str, &str, &str, &str)] = &[
        ("p256", "sha256", "042db811d1dfc0a2b23bcac442edfbabfe83dc9ac2777cd0c2f286d49cd1adfa75136e1e39ee9c4b875269db36e643d95e3d4575a97f7c71e5e68da62f57839f9a", "2af9e066b33335862f8f38dfe6fa4fd9a862985115b0ca002aab472202f7491e", "3045022005a1fbd7a0a4cae72e3ce2a1aad5b466d49ce53a57c2f8e0a79b9b2e02ad83130221008fa8ba366ea02bc186b6125fc87b1447f76b0fb293ac4cb1965fae52cfaefd8b"),
        ("p256", "sha384", "042db811d1dfc0a2b23bcac442edfbabfe83dc9ac2777cd0c2f286d49cd1adfa75136e1e39ee9c4b875269db36e643d95e3d4575a97f7c71e5e68da62f57839f9a", "0757aa64ccda42fbfe7eacce7afb6e6193fc9e6e2735c5bf2b72ed68889efb0a8940fa37a4264378bcb726e64884ccb4", "3044022068a14d4dd5a481c543a3f146ffddfccc0156c96f602b74111b32847e9372a7a0022064bbb324f6e780d734d9ae06bae7de8390f5d92501bcaaf6130f7542f65c5a88"),
        ("p384", "sha256", "0483232f69c89f65570798d7412c999524cb13b4a75e38a33d2be5d2d4727806447a9cb491acfb43337a0152e68b91291529baf18610d72d2274f8ed8b358a0fb9f0ac31ed7c436f10def5180884fde973656e8b4f0f3d1efb1dbbc91bc560f5a4", "b73e987f16f97186f31b66977fba4379251886742ec0bcfd5e8209002ec74d29", "30640230555b5f553ab1c697e64b3db02272544020c218d9d70f9748e47c1cea799be1e5b1a5e3d83a3033ce37f2d6373d61e142023026465fba781faf703430824d51065387376369078b6752a8f3aa1e1fd2bdcfa86b831d06a3cbb481404b87c4d4d204e4"),
        ("p384", "sha384", "0483232f69c89f65570798d7412c999524cb13b4a75e38a33d2be5d2d4727806447a9cb491acfb43337a0152e68b91291529baf18610d72d2274f8ed8b358a0fb9f0ac31ed7c436f10def5180884fde973656e8b4f0f3d1efb1dbbc91bc560f5a4", "4ee6a8dfe2a31cdb68c08beeb36104b95530c4e1e73b84c6bbb238657e9b48890dea59599a3ca3019c7fe48effd8ca73", "3065023009f7f11f5f0588a3327f0d34011855f4a65671d0093045d4c67cce7ea6314133253d5624ab66037c4fec32cb7856257b023100c8650f2afb293907ddcd8be8ead1d7361cd4bdf17a333821c40a80ddf099e7d9695c9f7e9f558529facfd848787714ac"),
    ];

    /// RFC 5903, section 8.
    #[test]
    fn key_agreement_vectors() {
        let h = crate::hash::hex;
        for (curve, i, gix, giy, r, grx, gry, shared) in [
            (Curve::P256, "c88f01f510d9ac3f70a292daa2316de544e9aab8afe84049c62a9c57862d1433",
             "dad0b65394221cf9b051e1feca5787d098dfe637fc90b9ef945d0c3772581180", "5271a0461cdb8252d61f1c456fa3e59ab1f45b33accf5f58389e0577b8990bb3",
             "c6ef9c5d78ae012a011164acb397ce2088685d8f06bf9be0b283ab46476bee53",
             "d12dfb5289c8d4f81208b70270398c342296970a0bccb74c736fc7554494bf63", "56fbf3ca366cc23e8157854c13c58d6aac23f046ada30f8353e74f33039872ab",
             "d6840f6b42f6edafd13116e0e12565202fef8e9ece7dce03812464d04b9442de"),
            (Curve::P384, "099f3c7034d4a2c699884d73a375a67f7624ef7c6b3c0f160647b67414dce655e35b538041e649ee3faef896783ab194",
             "667842d7d180ac2cde6f74f37551f55755c7645c20ef73e31634fe72b4c55ee6de3ac808acb4bdb4c88732aee95f41aa", "9482ed1fc0eeb9cafc4984625ccfc23f65032149e0e144ada024181535a0f38eeb9fcff3c2c947dae69b4c634573a81c",
             "41cb0779b4bdb85d47846725fbec3c9430fab46cc8dc5060855cc9bda0aa2942e0308312916b8ed2960e4bd55a7448fc",
             "e558dbef53eecde3d3fccfc1aea08a89a987475d12fd950d83cfa41732bc509d0d1ac43a0336def96fda41d0774a3571", "dcfbec7aacf3196472169e838430367f66eebe3c6e70c416dd5f0c68759dd1fff83fa40142209dff5eaad96db9e6386c",
             "11187331c279962d93d604243fd592cb9d0a926f422e47187521287e7156c5c4d603135569b9e9d09cf5d4a270f59746"),
        ] {
            let point = |x: &str, y: &str| [alloc::vec![4], h(x), h(y)].concat();
            assert_eq!(ecdh_public(curve, &h(i)).unwrap(), point(gix, giy));
            assert_eq!(ecdh_public(curve, &h(r)).unwrap(), point(grx, gry));
            assert_eq!(ecdh_shared(curve, &h(i), &point(grx, gry)).unwrap(), h(shared));
            assert_eq!(ecdh_shared(curve, &h(r), &point(gix, giy)).unwrap(), h(shared));
            // Not on the curve, cut, and no secret at all.
            let mut bad = point(gix, giy);
            *bad.last_mut().unwrap() ^= 1;
            assert_eq!(ecdh_shared(curve, &h(i), &bad), Err(Error::Denied));
            assert!(ecdh_shared(curve, &h(i), &bad[..40]).is_err());
            assert!(ecdh_public(curve, &alloc::vec![0; h(i).len()]).is_err());
        }
    }

    #[test]
    fn openssl_signatures_verify_and_tampering_fails() {
        for (c, _h, q, d, sig) in VECTORS {
            let curve = if *c == "p256" { Curve::P256 } else { Curve::P384 };
            let (q, d, sig) = (hex(q), hex(d), hex(sig));
            ecdsa_verify(curve, &q, &d, &sig).unwrap();
            let mut bad = d.clone();
            bad[3] ^= 1;
            assert!(ecdsa_verify(curve, &q, &bad, &sig).is_err());
            let mut bq = q.clone();
            bq[40] ^= 1;
            assert!(ecdsa_verify(curve, &bq, &d, &sig).is_err(), "point off the curve");
            let wrong = if curve == Curve::P256 { Curve::P384 } else { Curve::P256 };
            assert!(ecdsa_verify(wrong, &q, &d, &sig).is_err());
        }
    }
}
