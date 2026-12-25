//! OpenPGP clearsigned verification for apt `InRelease` files (RSA + SHA-256/384/512).
//!
//! Scope is deliberately narrow: v4 signatures, RSA keys, and the clearsigned text mode apt uses.
//! DSA/EdDSA keys are rejected rather than ignored. The keyring is trusted because the caller
//! supplies it (the shell bundles Ubuntu's archive keyring); nothing is fetched to verify.

use crate::Error;
use alloc::string::String;
use alloc::vec::Vec;
use loos_security::x509::{rsa_pkcs1_verify, Hash};

/// One RSA public key from a keyring.
#[derive(Clone, Debug)]
pub struct Key {
    /// 8-byte issuer key id.
    pub id: [u8; 8],
    /// RSA modulus (big-endian, minimal).
    pub n: Vec<u8>,
    /// RSA public exponent (big-endian, minimal).
    pub e: Vec<u8>,
}

/// A parsed OpenPGP keyring.
#[derive(Clone, Debug, Default)]
pub struct Keyring {
    keys: Vec<Key>,
}

impl Keyring {
    /// Parses a binary keyring (`gpg --export`).
    pub fn parse(data: &[u8]) -> Result<Keyring, Error> {
        let mut keys: Vec<Key> = Vec::new();
        let mut cur: Option<usize> = None;
        for p in packets(data)? {
            match p.tag {
                6 => {
                    keys.push(parse_public(p.body)?);
                    cur = Some(keys.len() - 1);
                }
                14 => cur = None, // subkey; its binding signature belongs to the primary
                2 => {
                    if let Some(i) = cur {
                        if keys[i].id == [0; 8] {
                            if let Some(id) = signature_issuer(p.body)? {
                                keys[i].id = id;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if keys.is_empty() || keys.iter().any(|k| k.id == [0; 8]) {
            return Err(Error::Signature("keyring has no usable self-signed RSA key"));
        }
        Ok(Keyring { keys })
    }

    /// The Ubuntu archive keyring compiled into the package service.
    pub fn ubuntu_archive() -> Keyring {
        // A malformed embedded keyring is a build error in practice; fall back to an empty ring
        // so the service refuses installs instead of trusting anything.
        Keyring::parse(include_bytes!("../keys/ubuntu-archive-keyring.gpg")).unwrap_or_default()
    }

    /// The Wine project's key, D43F 6401 4536 9C51 D786 DDEA 76F1 A20F F987 672F.
    pub fn winehq() -> Keyring {
        Keyring::parse(include_bytes!("../keys/winehq.gpg")).unwrap_or_default()
    }

    /// Finds a key by issuer id.
    pub fn find(&self, id: &[u8; 8]) -> Option<&Key> {
        self.keys.iter().find(|k| &k.id == id)
    }

    /// Number of keys.
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// True when no key is present.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
}

struct Packet<'a> {
    tag: u8,
    body: &'a [u8],
}

fn packets(data: &[u8]) -> Result<Vec<Packet<'_>>, Error> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        if b & 0x80 == 0 {
            return Err(Error::Signature("bad packet header"));
        }
        let (tag, len, hdr) = if b & 0x40 != 0 {
            let tag = b & 0x3f;
            let l0 = *data.get(i + 1).ok_or(Error::Signature("truncated packet"))? as usize;
            let (len, h) = if l0 < 192 {
                (l0, 2)
            } else if l0 < 224 {
                (((l0 - 192) << 8) + *data.get(i + 2).ok_or(Error::Signature("truncated packet"))? as usize + 192, 2)
            } else if l0 == 255 {
                let v = u32::from_be_bytes([
                    *data.get(i + 2).ok_or(Error::Signature("truncated packet"))?,
                    *data.get(i + 3).ok_or(Error::Signature("truncated packet"))?,
                    *data.get(i + 4).ok_or(Error::Signature("truncated packet"))?,
                    *data.get(i + 5).ok_or(Error::Signature("truncated packet"))?,
                ]) as usize;
                (v, 6)
            } else {
                return Err(Error::Signature("partial packet lengths are not supported"));
            };
            (tag, len, h)
        } else {
            let tag = (b >> 2) & 0x0f;
            let lt = b & 3;
            let (len, h) = match lt {
                0 => (*data.get(i + 1).ok_or(Error::Signature("truncated packet"))? as usize, 2),
                1 => (
                    u16::from_be_bytes([*data.get(i + 1).ok_or(Error::Signature("truncated packet"))?, *data.get(i + 2).ok_or(Error::Signature("truncated packet"))?]) as usize,
                    3,
                ),
                2 => (
                    u32::from_be_bytes([
                        *data.get(i + 1).ok_or(Error::Signature("truncated packet"))?,
                        *data.get(i + 2).ok_or(Error::Signature("truncated packet"))?,
                        *data.get(i + 3).ok_or(Error::Signature("truncated packet"))?,
                        *data.get(i + 4).ok_or(Error::Signature("truncated packet"))?,
                    ]) as usize,
                    5,
                ),
                _ => (data.len() - i - 1, 1),
            };
            (tag, len, h)
        };
        let start = i + hdr;
        let end = start.checked_add(len).ok_or(Error::Signature("packet overflow"))?;
        let body = data.get(start..end).ok_or(Error::Signature("truncated packet body"))?;
        out.push(Packet { tag, body });
        i = end;
    }
    Ok(out)
}

fn be16(b: &[u8], o: usize) -> Result<usize, Error> {
    Ok(u16::from_be_bytes([*b.get(o).ok_or(Error::Signature("truncated"))?, *b.get(o + 1).ok_or(Error::Signature("truncated"))?]) as usize)
}

fn mpi<'a>(b: &'a [u8], off: &mut usize) -> Result<&'a [u8], Error> {
    let bits = be16(b, *off)?;
    *off += 2;
    let n = bits.div_ceil(8);
    let v = b.get(*off..*off + n).ok_or(Error::Signature("truncated MPI"))?;
    *off += n;
    Ok(v)
}

fn parse_public(body: &[u8]) -> Result<Key, Error> {
    if body.len() < 6 || body[0] != 4 {
        return Err(Error::Signature("only v4 public keys are supported"));
    }
    let algo = body[5];
    if !matches!(algo, 1 | 2 | 3) {
        return Err(Error::Signature("only RSA OpenPGP keys are supported"));
    }
    let mut o = 6;
    let n = mpi(body, &mut o)?.to_vec();
    let e = mpi(body, &mut o)?.to_vec();
    if n.len() < 64 || e.is_empty() {
        return Err(Error::Signature("weak RSA key"));
    }
    Ok(Key { id: [0; 8], n, e })
}

fn sub_len(b: &[u8], i: usize) -> Result<(usize, usize), Error> {
    let l0 = *b.get(i).ok_or(Error::Signature("truncated subpacket"))? as usize;
    Ok(if l0 < 192 {
        (l0, 1)
    } else if l0 < 255 {
        (((l0 - 192) << 8) + *b.get(i + 1).ok_or(Error::Signature("truncated subpacket"))? as usize + 192, 2)
    } else {
        (
            u32::from_be_bytes([
                *b.get(i + 1).ok_or(Error::Signature("truncated subpacket"))?,
                *b.get(i + 2).ok_or(Error::Signature("truncated subpacket"))?,
                *b.get(i + 3).ok_or(Error::Signature("truncated subpacket"))?,
                *b.get(i + 4).ok_or(Error::Signature("truncated subpacket"))?,
            ]) as usize,
            5,
        )
    })
}

fn issuer_in(b: &[u8]) -> Result<Option<[u8; 8]>, Error> {
    let mut i = 0;
    while i < b.len() {
        let (len, h) = sub_len(b, i)?;
        i += h;
        if len == 0 {
            break;
        }
        let data = b.get(i..i + len).ok_or(Error::Signature("truncated subpacket body"))?;
        i += len;
        let ty = data[0] & 0x7f;
        if ty == 16 && data.len() >= 9 {
            let mut id = [0u8; 8];
            id.copy_from_slice(&data[1..9]);
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn signature_issuer(body: &[u8]) -> Result<Option<[u8; 8]>, Error> {
    if body.len() < 6 || body[0] != 4 {
        return Ok(None);
    }
    let hl = be16(body, 4)?;
    let hashed = body.get(6..6 + hl).ok_or(Error::Signature("truncated hashed subpackets"))?;
    if let Some(id) = issuer_in(hashed)? {
        return Ok(Some(id));
    }
    let ul = be16(body, 6 + hl)?;
    let unhashed = body.get(8 + hl..8 + hl + ul).ok_or(Error::Signature("truncated unhashed subpackets"))?;
    issuer_in(unhashed)
}

struct Sig {
    sig_type: u8,
    hash_algo: u8,
    hashed: Vec<u8>,
    issuer: [u8; 8],
    sig: Vec<u8>,
}

fn parse_sig(body: &[u8]) -> Result<Sig, Error> {
    if body.len() < 6 || body[0] != 4 {
        return Err(Error::Signature("only v4 signatures are supported"));
    }
    let sig_type = body[1];
    let hash_algo = body[3];
    let hl = be16(body, 4)?;
    let hashed = body.get(..6 + hl).ok_or(Error::Signature("truncated signature"))?.to_vec();
    let ul = be16(body, 6 + hl)?;
    let unhashed = body.get(8 + hl..8 + hl + ul).ok_or(Error::Signature("truncated signature"))?;
    let issuer = issuer_in(&body[6..6 + hl])?.or(issuer_in(unhashed)?).ok_or(Error::Signature("signature has no issuer key id"))?;
    let mut o = 8 + hl + ul + 2; // skip left16
    let sig = mpi(body, &mut o)?.to_vec();
    Ok(Sig { sig_type, hash_algo, hashed, issuer, sig })
}

fn b64val(c: u8) -> Option<u8> {
    Some(match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    })
}

fn base64(s: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let mut acc = 0u32;
    let mut n = 0;
    let mut pad = 0;
    for &c in s {
        if c.is_ascii_whitespace() {
            continue;
        }
        if c == b'=' {
            pad += 1;
            continue;
        }
        let v = b64val(c).ok_or(Error::Signature("bad base64 in signature armor"))? as u32;
        acc = (acc << 6) | v;
        n += 1;
        if n == 4 {
            out.push((acc >> 16) as u8);
            out.push((acc >> 8) as u8);
            out.push(acc as u8);
            acc = 0;
            n = 0;
        }
    }
    if n == 2 {
        out.push((acc >> 4) as u8);
    } else if n == 3 {
        out.push((acc >> 10) as u8);
        out.push((acc >> 2) as u8);
    } else if n != 0 {
        return Err(Error::Signature("bad base64 length"));
    }
    match pad {
        0 | 1 | 2 => Ok(out),
        _ => Err(Error::Signature("bad base64 padding")),
    }
}

/// Decodes an armored signature block into the packets that follow.
fn signature_packets(armor: &str) -> Result<Vec<u8>, Error> {
    let mut started = false;
    let mut b64 = String::new();
    for line in armor.lines() {
        let l = line.trim();
        if !started {
            if l == "-----BEGIN PGP SIGNATURE-----" {
                started = true;
            }
            continue;
        }
        if l == "-----END PGP SIGNATURE-----" {
            break;
        }
        if l.is_empty() || l.starts_with('=') {
            continue;
        }
        if l.starts_with("-----") {
            break;
        }
        b64.push_str(l);
    }
    if !started {
        return Err(Error::Signature("no PGP signature block"));
    }
    base64(b64.as_bytes())
}

/// Verifies a clearsigned document and returns the signed text with LF line endings.
///
/// The text is dash-unescaped and trailing whitespace is removed, exactly as OpenPGP canonical
/// text mode requires.
pub fn verify_clearsigned(data: &[u8], ring: &Keyring) -> Result<Vec<u8>, Error> {
    let text = core::str::from_utf8(data).map_err(|_| Error::Parse)?;
    let mut state = 0u8; // 0 before header, 1 headers, 2 text, 3 signature
    let mut lines: Vec<&str> = Vec::new();
    for line in text.split_inclusive('\n') {
        let raw = line.strip_suffix('\n').unwrap_or(line);
        let l = raw.strip_suffix('\r').unwrap_or(raw);
        match state {
            0 => {
                if l == "-----BEGIN PGP SIGNED MESSAGE-----" {
                    state = 1;
                }
            }
            1 => {
                if l.is_empty() {
                    state = 2;
                }
            }
            2 => {
                if l == "-----BEGIN PGP SIGNATURE-----" {
                    state = 3;
                } else {
                    let l = l.strip_prefix("- ").unwrap_or(l);
                    lines.push(l.trim_end_matches([' ', '\t']));
                }
            }
            _ => {}
        }
    }
    if state != 3 {
        return Err(Error::Signature("clearsigned message has no signature"));
    }
    if lines.is_empty() {
        return Err(Error::Signature("clearsigned message has no text"));
    }
    // OpenPGP hashes the text as CRLF-separated lines; there is no trailing CRLF after the last
    // line. Getting this wrong is the classic reason a valid InRelease appears invalid.
    let signed_lf = lines.join("\n");
    let canonical = signed_lf.replace('\n', "\r\n");
    let sig_block = &text[text.find("-----BEGIN PGP SIGNATURE-----").ok_or(Error::Signature("no signature block"))?..];
    let armored = signature_packets(sig_block)?;
    let sig_packets = packets(&armored)?;
    let sig_packet = sig_packets.iter().find(|p| p.tag == 2).ok_or(Error::Signature("no signature packet"))?;
    let sig = parse_sig(sig_packet.body)?;
    if sig.sig_type != 0x01 {
        return Err(Error::Signature("not a canonical-text signature"));
    }
    let key = ring.find(&sig.issuer).ok_or(Error::NoKey)?;
    let hash = match sig.hash_algo {
        8 => Hash::Sha256,
        9 => Hash::Sha384,
        10 => Hash::Sha512,
        _ => return Err(Error::Signature("unsupported signature hash")),
    };
    let mut message = Vec::with_capacity(canonical.len() + sig.hashed.len() + 10);
    message.extend_from_slice(canonical.as_bytes());
    message.extend_from_slice(&sig.hashed);
    message.extend_from_slice(&[4, 0xff]);
    message.extend_from_slice(&(sig.hashed.len() as u32).to_be_bytes());
    let mut rsig = sig.sig;
    if rsig.len() < key.n.len() {
        let mut p = alloc::vec![0u8; key.n.len() - rsig.len()];
        p.extend_from_slice(&rsig);
        rsig = p;
    }
    if rsig.len() != key.n.len() {
        return Err(Error::Signature("signature and key sizes differ"));
    }
    rsa_pkcs1_verify(&key.n, &key.e, hash, &message, &rsig).map_err(|_| Error::Signature("OpenPGP signature does not verify"))?;
    Ok(signed_lf.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trip_shape() {
        assert_eq!(base64(b"TWFu").unwrap(), b"Man");
        assert_eq!(base64(b"TWE=").unwrap(), b"Ma");
        assert_eq!(base64(b"TQ==").unwrap(), b"M");
    }

    #[test]
    fn verifies_a_generated_clearsigned_message() {
        let ring = Keyring::parse(include_bytes!("../keys/test-signer.gpg")).unwrap();
        let text = verify_clearsigned(include_bytes!("../keys/test-clearsigned.asc"), &ring).unwrap();
        assert_eq!(text, b"Package: test\nVersion: 1\n");
    }

    #[test]
    fn rejects_a_tampered_message() {
        let ring = Keyring::parse(include_bytes!("../keys/test-signer.gpg")).unwrap();
        let mut text = include_bytes!("../keys/test-clearsigned.asc").to_vec();
        let i = text.windows(6).position(|w| w == b"test\nV").unwrap();
        text[i] = b'X';
        assert!(matches!(verify_clearsigned(&text, &ring), Err(Error::Signature(_))));
    }

    #[test]
    fn embedded_ubuntu_keyring_parses() {
        let k = Keyring::ubuntu_archive();
        assert!(k.len() >= 2);
        assert!(k.find(&hex("871920D1991BC93C")).is_some(), "the 2018 archive key is present");
    }

    fn hex(s: &str) -> [u8; 8] {
        let mut out = [0u8; 8];
        for (i, b) in out.iter_mut().enumerate() {
            *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap();
        }
        out
    }
}
