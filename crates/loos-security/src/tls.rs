//! TLS client (sans-IO), 1.3: `TLS_AES_128_GCM_SHA256`, X25519 (P-256 or P-384 if the server asks for it), `rsa_pss_rsae_sha256`, `ecdsa_secp256r1_sha256`, `ecdsa_secp384r1_sha384`.
//! For servers that have nothing newer, 1.2: ECDHE with the same keys, `AES_128_GCM_SHA256`, and only with the extended
//! master secret; nothing that is known to be weak. A server that has 1.3 cannot be talked down to it.
//!
//! Server certificates are validated against a [`RootStore`] (chain, validity, hostname). The
//! state machine consumes bytes with [`TlsClient::feed`] and returns bytes to write to the socket;
//! no I/O, no clock and no randomness of its own (the caller supplies them), and nothing is sent
//! anywhere except the peer the caller connected to.

use crate::aes::Gcm;
use crate::ecc::{ecdh_public, ecdh_shared, Curve};
use crate::hash::{ct_eq, hkdf_expand, hkdf_extract, hmac, hmac_parts, sha256};
use crate::x25519::{public_key, x25519};
use crate::x509::{Cert, RootStore};
use crate::{Error, Result};
use alloc::string::String;
use alloc::vec::Vec;

const CT_CCS: u8 = 20;
const CT_ALERT: u8 = 21;
const CT_HANDSHAKE: u8 = 22;
const CT_APP: u8 = 23;
const HS_HELLO_REQUEST: u8 = 0;
const HS_CLIENT_HELLO: u8 = 1;
const HS_SERVER_HELLO: u8 = 2;
const HS_NEW_SESSION_TICKET: u8 = 4;
const HS_ENCRYPTED_EXTENSIONS: u8 = 8;
const HS_CERTIFICATE: u8 = 11;
const HS_SERVER_KEY: u8 = 12;
const HS_SERVER_DONE: u8 = 14;
const HS_CERT_VERIFY: u8 = 15;
const HS_CLIENT_KEY: u8 = 16;
const HS_FINISHED: u8 = 20;
const HS_MESSAGE_HASH: u8 = 254;
const X25519: u16 = 0x1d;
const SECP256R1: u16 = 0x17;
const SECP384R1: u16 = 0x18;
const MAX_RECORD: usize = 16384 + 256;

/// `HKDF-Expand-Label` (RFC 8446 §7.1).
pub fn expand_label(secret: &[u8], label: &str, ctx: &[u8], len: usize) -> Vec<u8> {
    let mut info = Vec::new();
    info.extend_from_slice(&(len as u16).to_be_bytes());
    info.push((6 + label.len()) as u8);
    info.extend_from_slice(b"tls13 ");
    info.extend_from_slice(label.as_bytes());
    info.push(ctx.len() as u8);
    info.extend_from_slice(ctx);
    let mut out = alloc::vec![0u8; len];
    hkdf_expand(secret, &info, &mut out);
    out
}

fn derive_secret(secret: &[u8], label: &str, transcript_hash: &[u8; 32]) -> [u8; 32] {
    expand_label(secret, label, transcript_hash, 32).try_into().unwrap()
}

/// TLS 1.2's `PRF` with SHA-256 (RFC 5246 §5).
fn prf(secret: &[u8], label: &str, seed: &[u8], len: usize) -> Vec<u8> {
    let seed = [label.as_bytes(), seed].concat();
    let (mut a, mut out) = (hmac(secret, &seed), Vec::new());
    while out.len() < len {
        out.extend(hmac_parts(secret, &[&a, &seed]));
        a = hmac(secret, &a);
    }
    out.truncate(len);
    out
}

/// AEAD state for one direction.
struct Dir {
    /// TLS 1.2: the type is outside, and part of the nonce goes along.
    old: bool,
    gcm: Gcm,
    iv: [u8; 12],
    seq: u64,
    secret: [u8; 32],
}

impl Dir {
    fn new(secret: [u8; 32]) -> Self {
        let key = expand_label(&secret, "key", &[], 16);
        let iv: [u8; 12] = expand_label(&secret, "iv", &[], 12).try_into().unwrap();
        Dir { old: false, gcm: Gcm::new(&key).unwrap(), iv, seq: 0, secret }
    }

    /// For TLS 1.2, with a 16-byte key and the 4 bytes of the nonce that stay.
    fn old(key: &[u8], salt: &[u8]) -> Result<Self> {
        let mut iv = [0; 12];
        iv[..4].copy_from_slice(salt);
        Ok(Dir { old: true, gcm: Gcm::new(key)?, iv, seq: 0, secret: [0; 32] })
    }

    /// What TLS 1.2 authenticates besides the text.
    fn old_aad(&self, t: u8, len: usize) -> [u8; 13] {
        let mut a = [0; 13];
        a[..8].copy_from_slice(&self.seq.to_be_bytes());
        a[8..].copy_from_slice(&[t, 3, 3, (len >> 8) as u8, len as u8]);
        a
    }

    fn nonce(&self) -> [u8; 12] {
        let mut n = self.iv;
        for (i, b) in self.seq.to_be_bytes().iter().enumerate() {
            n[4 + i] ^= b;
        }
        n
    }

    fn seal(&mut self, inner_type: u8, data: &[u8]) -> Vec<u8> {
        if self.old {
            let (mut text, nonce) = (data.to_vec(), self.nonce());
            let tag = self.gcm.seal(&nonce, &self.old_aad(inner_type, data.len()), &mut text);
            self.seq += 1;
            return [&[inner_type, 3, 3], &be16(data.len() as u16 + 24)[..], &nonce[4..], &text, &tag].concat();
        }
        let mut pt = data.to_vec();
        pt.push(inner_type);
        let len = (pt.len() + 16) as u16;
        let hdr = [CT_APP, 3, 3, (len >> 8) as u8, len as u8];
        let tag = self.gcm.seal(&self.nonce(), &hdr, &mut pt);
        self.seq += 1;
        let mut out = hdr.to_vec();
        out.extend_from_slice(&pt);
        out.extend_from_slice(&tag);
        out
    }

    fn open(&mut self, hdr: &[u8; 5], body: &[u8]) -> Result<(u8, Vec<u8>)> {
        if self.old {
            let (head, tag) = body.split_at(body.len().checked_sub(16).filter(|n| *n >= 8).ok_or(Error::Parse)?);
            let mut nonce = self.iv;
            nonce[4..].copy_from_slice(&head[..8]);
            let mut text = head[8..].to_vec();
            self.gcm.open(&nonce, &self.old_aad(hdr[0], text.len()), &mut text, tag)?;
            self.seq += 1;
            return Ok((hdr[0], text));
        }
        if body.len() < 17 {
            return Err(Error::Parse);
        }
        let (ct, tag) = body.split_at(body.len() - 16);
        let mut pt = ct.to_vec();
        self.gcm.open(&self.nonce(), hdr, &mut pt, tag)?;
        self.seq += 1;
        while pt.last() == Some(&0) {
            pt.pop();
        }
        let t = pt.pop().ok_or(Error::Parse)?;
        Ok((t, pt))
    }
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
enum State {
    WaitServerHello,
    WaitEncryptedExtensions,
    WaitCertificate,
    WaitCertVerify,
    WaitFinished,
    /// TLS 1.2, which goes another way.
    OldCertificate,
    OldKey,
    OldDone,
    OldFinished,
    Connected,
    Closed,
}

/// A TLS client connection.
pub struct TlsClient<'a> {
    host: String,
    roots: &'a RootStore,
    now: i64,
    eph_priv: [u8; 32],
    random: [u8; 32],
    /// The kind of key the hello went out with, and whether that was the second one.
    group: u16,
    retried: bool,
    state: State,
    transcript: Vec<u8>,
    inbuf: Vec<u8>,
    hsbuf: Vec<u8>,
    hs_secret: [u8; 32],
    c_hs: Option<Dir>,
    /// TLS 1.2: the server's random number, what was agreed on, and what the server's records are read with once it says so.
    s_random: [u8; 32],
    premaster: Vec<u8>,
    master: Vec<u8>,
    s_next: Option<Dir>,
    s_in: Option<Dir>,
    c_out: Option<Dir>,
    leaf: Option<Cert>,
    chain: Vec<Vec<u8>>,
    app_in: Vec<u8>,
}

fn hs_msg(t: u8, body: &[u8]) -> Vec<u8> {
    let mut m = alloc::vec![t, (body.len() >> 16) as u8, (body.len() >> 8) as u8, body.len() as u8];
    m.extend_from_slice(body);
    m
}

fn be16(v: u16) -> [u8; 2] {
    v.to_be_bytes()
}

fn ext(out: &mut Vec<u8>, t: u16, body: &[u8]) {
    out.extend_from_slice(&be16(t));
    out.extend_from_slice(&be16(body.len() as u16));
    out.extend_from_slice(body);
}

impl<'a> TlsClient<'a> {
    /// New connection to `host`. `random` and `eph_priv` must come from a CSPRNG; `now` is Unix time.
    pub fn new(host: &str, roots: &'a RootStore, now: i64, random: [u8; 32], eph_priv: [u8; 32]) -> Self {
        TlsClient {
            host: host.into(),
            roots,
            now,
            eph_priv,
            random,
            group: X25519,
            retried: false,
            state: State::WaitServerHello,
            transcript: Vec::new(),
            inbuf: Vec::new(),
            hsbuf: Vec::new(),
            hs_secret: [0; 32],
            c_hs: None,
            s_random: [0; 32],
            premaster: Vec::new(),
            master: Vec::new(),
            s_next: None,
            s_in: None,
            c_out: None,
            leaf: None,
            chain: Vec::new(),
            app_in: Vec::new(),
        }
    }

    /// Build the ClientHello record to send first.
    pub fn start(&mut self) -> Vec<u8> {
        self.hello(&[])
    }

    /// The secret for a key agreement on `curve`, of its own but as good as `eph_priv`.
    fn secret(&self, curve: Curve) -> Vec<u8> {
        let (label, len) = if curve == Curve::P256 { ("p256 share", 32) } else { ("p384 share", 48) };
        expand_label(&self.eph_priv, label, &[], len)
    }

    /// This side's key of a kind.
    fn share(&self, group: u16) -> Vec<u8> {
        match group {
            // (The secret is not 0 but once in 2^256 times; an empty share then ends the handshake.)
            SECP256R1 => ecdh_public(Curve::P256, &self.secret(Curve::P256)).unwrap_or_default(),
            SECP384R1 => ecdh_public(Curve::P384, &self.secret(Curve::P384)).unwrap_or_default(),
            _ => public_key(&self.eph_priv).to_vec(),
        }
    }

    /// What it makes with the server's key.
    fn agree(&self, group: u16, share: &[u8]) -> Result<Vec<u8>> {
        let shared = match group {
            SECP256R1 => ecdh_shared(Curve::P256, &self.secret(Curve::P256), share)?,
            SECP384R1 => ecdh_shared(Curve::P384, &self.secret(Curve::P384), share)?,
            X25519 => x25519(&self.eph_priv, share.try_into().map_err(|_| Error::Parse)?).to_vec(),
            _ => return Err(Error::Unsupported),
        };
        if shared.iter().all(|b| *b == 0) { Err(Error::Denied) } else { Ok(shared) }
    }

    /// The hello, with a key for `self.group` and what the server wants to have back.
    fn hello(&mut self, cookie: &[u8]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&[3, 3]);
        b.extend_from_slice(&self.random);
        b.push(0); // legacy_session_id
        b.extend_from_slice(&[0, 6, 0x13, 0x01, 0xc0, 0x2b, 0xc0, 0x2f]); // the last two are TLS 1.2: ECDHE with ECDSA or RSA
        b.extend_from_slice(&[1, 0]); // null compression
        let mut e = Vec::new();
        let mut sni = alloc::vec![0u8];
        sni.extend_from_slice(&be16(self.host.len() as u16));
        sni.extend_from_slice(self.host.as_bytes());
        let mut sni_list = be16(sni.len() as u16).to_vec();
        sni_list.extend_from_slice(&sni);
        ext(&mut e, 0, &sni_list);
        ext(&mut e, 43, &[4, 3, 4, 3, 3]);
        ext(&mut e, 11, &[1, 0]); // TLS 1.2: whole points,
        ext(&mut e, 23, &[]); // the extended master secret,
        ext(&mut e, 0xff01, &[0]); // and no renegotiation of old
        // Hardly any server wants another kind than the first, so only that key is made and sent unasked.
        ext(&mut e, 10, &[0, 6, 0, X25519 as u8, 0, SECP256R1 as u8, 0, SECP384R1 as u8]);
        ext(&mut e, 13, &[0, 8, 0x04, 0x03, 0x05, 0x03, 0x08, 0x04, 0x04, 0x01]); // ecdsa_p256_sha256, ecdsa_p384_sha384, rsa_pss_rsae_sha256, rsa_pkcs1_sha256
        let share = self.share(self.group);
        let mut ks = be16(share.len() as u16 + 4).to_vec();
        ks.extend_from_slice(&be16(self.group));
        ks.extend_from_slice(&be16(share.len() as u16));
        ks.extend_from_slice(&share);
        ext(&mut e, 51, &ks);
        if !cookie.is_empty() {
            ext(&mut e, 44, cookie);
        }
        b.extend_from_slice(&be16(e.len() as u16));
        b.extend_from_slice(&e);
        let m = hs_msg(HS_CLIENT_HELLO, &b);
        self.transcript.extend_from_slice(&m);
        let mut rec = alloc::vec![CT_HANDSHAKE, 3, 1];
        rec.extend_from_slice(&be16(m.len() as u16));
        rec.extend_from_slice(&m);
        rec
    }

    /// True once the handshake finished and application data may flow.
    pub fn is_established(&self) -> bool {
        self.state == State::Connected
    }

    /// Take decrypted application data received so far.
    pub fn take_app(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.app_in)
    }

    /// Encrypt application data into records (splits at 16 KiB).
    pub fn send_app(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        if self.state != State::Connected {
            return Err(Error::Invalid);
        }
        let d = self.c_out.as_mut().ok_or(Error::Invalid)?;
        Ok(data.chunks(16384).flat_map(|c| d.seal(CT_APP, c)).collect())
    }

    /// Server certificate chain DER as presented (leaf first), once received.
    pub fn peer_chain(&self) -> &[Vec<u8>] {
        &self.chain
    }

    /// Close notify record.
    pub fn close(&mut self) -> Vec<u8> {
        let out = match (&mut self.c_out, self.state) {
            (Some(d), State::Connected) => d.seal(CT_ALERT, &[1, 0]),
            _ => Vec::new(),
        };
        self.state = State::Closed;
        out
    }

    /// Feed bytes from the network; returns bytes to send back. Any error closes the connection.
    pub fn feed(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        if self.state == State::Closed {
            return Err(Error::Invalid);
        }
        self.inbuf.extend_from_slice(data);
        let mut out = Vec::new();
        let r = self.pump(&mut out);
        if r.is_err() {
            self.state = State::Closed;
        }
        r.map(|_| out)
    }

    fn pump(&mut self, out: &mut Vec<u8>) -> Result<()> {
        loop {
            if self.inbuf.len() < 5 {
                return Ok(());
            }
            let hdr: [u8; 5] = self.inbuf[..5].try_into().unwrap();
            let len = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
            if len > MAX_RECORD {
                return Err(Error::Parse);
            }
            if self.inbuf.len() < 5 + len {
                return Ok(());
            }
            let body: Vec<u8> = self.inbuf[5..5 + len].to_vec();
            self.inbuf.drain(..5 + len);
            match (hdr[0], self.state) {
                // TLS 1.2: from here on the server's records are encrypted. In 1.3 it means nothing.
                (CT_CCS, State::OldFinished) => {
                    if !self.hsbuf.is_empty() || self.s_next.is_none() {
                        return Err(Error::Parse);
                    }
                    self.s_in = self.s_next.take();
                }
                (CT_CCS, _) => {}
                (t, s) if self.s_in.as_ref().is_some_and(|d| d.old) => {
                    let text = self.s_in.as_mut().ok_or(Error::Parse)?.open(&hdr, &body)?.1;
                    match t {
                        CT_HANDSHAKE => {
                            self.hsbuf.extend_from_slice(&text);
                            self.process_handshake(out)?;
                        }
                        CT_APP if s == State::Connected => self.app_in.extend_from_slice(&text),
                        CT_ALERT if text == [1, 0] => {
                            self.state = State::Closed;
                            return Ok(());
                        }
                        CT_ALERT => return Err(Error::Denied),
                        _ => return Err(Error::Parse),
                    }
                }
                (CT_ALERT, _) => return Err(Error::Denied),
                (CT_HANDSHAKE, State::WaitServerHello | State::OldCertificate | State::OldKey | State::OldDone) => {
                    self.hsbuf.extend_from_slice(&body);
                    self.process_handshake(out)?;
                }
                (CT_APP, s) if s != State::WaitServerHello => {
                    let (t, pt) = self.s_in.as_mut().ok_or(Error::Parse)?.open(&hdr, &body)?;
                    match t {
                        CT_HANDSHAKE => {
                            self.hsbuf.extend_from_slice(&pt);
                            self.process_handshake(out)?;
                        }
                        CT_APP if s == State::Connected => self.app_in.extend_from_slice(&pt),
                        CT_ALERT => {
                            self.state = State::Closed;
                            return if pt.first() == Some(&1) && pt.get(1) == Some(&0) { Ok(()) } else { Err(Error::Denied) };
                        }
                        _ => return Err(Error::Parse),
                    }
                }
                _ => return Err(Error::Parse),
            }
        }
    }

    fn th(&self) -> [u8; 32] {
        sha256(&self.transcript)
    }

    fn process_handshake(&mut self, out: &mut Vec<u8>) -> Result<()> {
        loop {
            if self.hsbuf.len() < 4 {
                return Ok(());
            }
            let len = (self.hsbuf[1] as usize) << 16 | (self.hsbuf[2] as usize) << 8 | self.hsbuf[3] as usize;
            if self.hsbuf.len() < 4 + len {
                return Ok(());
            }
            let msg: Vec<u8> = self.hsbuf.drain(..4 + len).collect();
            self.handle(msg[0], &msg[4..], &msg, out)?;
            if self.state == State::Closed {
                return Ok(());
            }
        }
    }

    fn handle(&mut self, t: u8, body: &[u8], raw: &[u8], out: &mut Vec<u8>) -> Result<()> {
        match (self.state, t) {
            (State::WaitServerHello, HS_SERVER_HELLO) => {
                let share = match parse_server_hello(body)? {
                    ServerHello::Retry { group, cookie } => {
                        // Another kind of key, please: once, and not the kind it had.
                        if self.retried || group == self.group || ![SECP256R1, SECP384R1].contains(&group) {
                            return Err(Error::Denied);
                        }
                        (self.group, self.retried) = (group, true);
                        self.transcript = hs_msg(HS_MESSAGE_HASH, &self.th());
                        self.transcript.extend_from_slice(raw);
                        let again = self.hello(&cookie);
                        out.extend_from_slice(&again);
                        return Ok(());
                    }
                    ServerHello::Key { group, share } if group == self.group => share,
                    ServerHello::Key { .. } => return Err(Error::Denied),
                    ServerHello::Old { random } => {
                        // A server that has 1.3 says so here; then somebody on the way took it out of the hello.
                        if self.retried || random[24..31] == *b"DOWNGRD" {
                            return Err(Error::Denied);
                        }
                        self.transcript.extend_from_slice(raw);
                        self.s_random = random;
                        self.state = State::OldCertificate;
                        return Ok(());
                    }
                };
                self.transcript.extend_from_slice(raw);
                let shared = self.agree(self.group, &share)?;
                let early = hkdf_extract(&[], &[0u8; 32]);
                let derived = derive_secret(&early, "derived", &sha256(b""));
                self.hs_secret = hkdf_extract(&derived, &shared);
                let th = self.th();
                self.c_hs = Some(Dir::new(derive_secret(&self.hs_secret, "c hs traffic", &th)));
                self.s_in = Some(Dir::new(derive_secret(&self.hs_secret, "s hs traffic", &th)));
                self.state = State::WaitEncryptedExtensions;
            }
            (State::WaitEncryptedExtensions, HS_ENCRYPTED_EXTENSIONS) => {
                self.transcript.extend_from_slice(raw);
                self.state = State::WaitCertificate;
            }
            (State::WaitCertificate | State::OldCertificate, HS_CERTIFICATE) => {
                let old = self.state == State::OldCertificate;
                self.transcript.extend_from_slice(raw);
                self.chain = parse_certificates(body, old)?;
                let refs: Vec<&[u8]> = self.chain.iter().map(|c| c.as_slice()).collect();
                self.roots.verify_chain(&refs, Some(&self.host), self.now)?;
                self.leaf = Some(Cert::parse(&self.chain[0])?);
                self.state = if old { State::OldKey } else { State::WaitCertVerify };
            }
            (State::OldKey, HS_SERVER_KEY) => {
                // A named curve, the server's key on it, and its signature over that and both random numbers.
                let end = 4 + usize::from(*body.get(3).ok_or(Error::Parse)?);
                let (params, rest) = (body.get(..end).ok_or(Error::Parse)?, &body[end..]);
                if params[0] != 3 || rest.len() < 4 || rest.len() != 4 + usize::from(u16::from_be_bytes([rest[2], rest[3]])) {
                    return Err(Error::Parse);
                }
                let signed = [&self.random[..], &self.s_random, params].concat();
                self.leaf.as_ref().ok_or(Error::Invalid)?.verify_tls12(u16::from_be_bytes([rest[0], rest[1]]), &signed, &rest[4..])?;
                self.group = u16::from_be_bytes([params[1], params[2]]);
                self.premaster = self.agree(self.group, &params[4..])?;
                self.transcript.extend_from_slice(raw);
                self.state = State::OldDone;
            }
            (State::OldDone, HS_SERVER_DONE) if body.is_empty() => {
                self.transcript.extend_from_slice(raw);
                let share = self.share(self.group);
                let key = hs_msg(HS_CLIENT_KEY, &[&[share.len() as u8], &share[..]].concat());
                self.transcript.extend_from_slice(&key);
                self.master = prf(&core::mem::take(&mut self.premaster), "extended master secret", &self.th(), 48);
                let k = prf(&self.master, "key expansion", &[self.s_random, self.random].concat(), 40);
                let mut c = Dir::old(&k[..16], &k[32..36])?;
                self.s_next = Some(Dir::old(&k[16..32], &k[36..])?);
                let fin = hs_msg(HS_FINISHED, &prf(&self.master, "client finished", &self.th(), 12));
                self.transcript.extend_from_slice(&fin);
                out.extend([&[CT_HANDSHAKE, 3, 3], &be16(key.len() as u16)[..], &key, &[CT_CCS, 3, 3, 0, 1, 1], &c.seal(CT_HANDSHAKE, &fin)].concat());
                self.c_out = Some(c);
                self.state = State::OldFinished;
            }
            // (Only read once it is encrypted: `pump` takes no other.)
            (State::OldFinished, HS_FINISHED) => {
                if !ct_eq(&prf(&self.master, "server finished", &self.th(), 12), body) {
                    return Err(Error::BadSignature);
                }
                self.state = State::Connected;
            }
            // A server may ask to begin anew; it is not done.
            (State::Connected, HS_HELLO_REQUEST) if self.s_in.as_ref().is_some_and(|d| d.old) => {}
            (State::WaitCertVerify, HS_CERT_VERIFY) => {
                if body.len() < 4 {
                    return Err(Error::Parse);
                }
                let scheme = u16::from_be_bytes([body[0], body[1]]);
                let slen = u16::from_be_bytes([body[2], body[3]]) as usize;
                let sig = body.get(4..4 + slen).ok_or(Error::Parse)?;
                let mut content = alloc::vec![0x20u8; 64];
                content.extend_from_slice(b"TLS 1.3, server CertificateVerify\0");
                content.extend_from_slice(&self.th());
                self.leaf.as_ref().ok_or(Error::Invalid)?.verify_tls(scheme, &content, sig)?;
                self.transcript.extend_from_slice(raw);
                self.state = State::WaitFinished;
            }
            (State::WaitFinished, HS_FINISHED) => {
                let s_secret = self.s_in.as_ref().ok_or(Error::Invalid)?.secret;
                let fk = expand_label(&s_secret, "finished", &[], 32);
                if !ct_eq(&hmac(&fk, &self.th()), body) {
                    return Err(Error::BadSignature);
                }
                self.transcript.extend_from_slice(raw);
                let th_app = self.th();
                // client Finished under the client handshake key
                let c_secret = self.c_hs.as_ref().ok_or(Error::Invalid)?.secret;
                let cfk = expand_label(&c_secret, "finished", &[], 32);
                let fin = hs_msg(HS_FINISHED, &hmac(&cfk, &th_app));
                out.extend_from_slice(&self.c_hs.as_mut().unwrap().seal(CT_HANDSHAKE, &fin));
                let derived = derive_secret(&self.hs_secret, "derived", &sha256(b""));
                let master = hkdf_extract(&derived, &[0u8; 32]);
                self.c_out = Some(Dir::new(derive_secret(&master, "c ap traffic", &th_app)));
                self.s_in = Some(Dir::new(derive_secret(&master, "s ap traffic", &th_app)));
                self.c_hs = None;
                self.state = State::Connected;
            }
            (State::Connected, HS_NEW_SESSION_TICKET) => {} // tickets are not stored
            _ => return Err(Error::Parse),
        }
        Ok(())
    }
}

enum ServerHello {
    /// Its key, and of which kind.
    Key { group: u16, share: Vec<u8> },
    /// It wants another hello, with a key of this kind.
    Retry { group: u16, cookie: Vec<u8> },
    /// It speaks TLS 1.2 only; its random number.
    Old { random: [u8; 32] },
}

fn parse_server_hello(b: &[u8]) -> Result<ServerHello> {
    // version(2) random(32) sid_len sid suite(2) comp(1) ext_len exts
    let sid = *b.get(34).ok_or(Error::Parse)? as usize;
    let p = 35 + sid;
    let tail = b.get(p..p + 5).ok_or(Error::Parse)?;
    let old = [[0xc0, 0x2b], [0xc0, 0x2f]].contains(&[tail[0], tail[1]]);
    if tail[..2] != [0x13, 0x01] && !old || tail[2] != 0 {
        return Err(Error::Unsupported);
    }
    let retry = b[2..34] == HELLO_RETRY_RANDOM;
    let elen = u16::from_be_bytes([tail[3], tail[4]]) as usize;
    let mut e = b.get(p + 5..p + 5 + elen).ok_or(Error::Parse)?;
    let (mut share, mut ver, mut extended, mut cookie) = (None, false, false, Vec::new());
    while !e.is_empty() {
        let t = u16::from_be_bytes([*e.first().ok_or(Error::Parse)?, *e.get(1).ok_or(Error::Parse)?]);
        let l = u16::from_be_bytes([*e.get(2).ok_or(Error::Parse)?, *e.get(3).ok_or(Error::Parse)?]) as usize;
        let d = e.get(4..4 + l).ok_or(Error::Parse)?;
        e = &e[4 + l..];
        match t {
            43 => ver = d == [3, 4],
            23 => extended = true,
            44 => cookie = d.to_vec(),
            51 if retry && d.len() == 2 => share = Some((u16::from_be_bytes([d[0], d[1]]), Vec::new())),
            51 if !retry && d.len() > 4 && usize::from(u16::from_be_bytes([d[2], d[3]])) == d.len() - 4 => share = Some((u16::from_be_bytes([d[0], d[1]]), d[4..].to_vec())),
            _ => {}
        }
    }
    if old && !ver && !retry && extended && b[..2] == [3, 3] {
        return Ok(ServerHello::Old { random: b[2..34].try_into().map_err(|_| Error::Parse)? });
    }
    if !ver || old {
        return Err(Error::Unsupported);
    }
    let (group, share) = share.ok_or(Error::Parse)?;
    Ok(if retry { ServerHello::Retry { group, cookie } } else { ServerHello::Key { group, share } })
}

const HELLO_RETRY_RANDOM: [u8; 32] = [
    0xcf, 0x21, 0xad, 0x74, 0xe5, 0x9a, 0x61, 0x11, 0xbe, 0x1d, 0x8c, 0x02, 0x1e, 0x65, 0xb8, 0x91, 0xc2, 0xa2, 0x11, 0x16, 0x7a, 0xbb, 0x8c, 0x5e,
    0x07, 0x9e, 0x09, 0xe2, 0xc8, 0xa8, 0x33, 0x9c,
];

/// The certificates of a message; in TLS 1.2 (`old`) without a context and extensions.
fn parse_certificates(b: &[u8], old: bool) -> Result<Vec<Vec<u8>>> {
    let at = if old { 0 } else { 1 + *b.first().ok_or(Error::Parse)? as usize };
    let l = b.get(at..at + 3).ok_or(Error::Parse)?;
    let total = (l[0] as usize) << 16 | (l[1] as usize) << 8 | l[2] as usize;
    let mut list = b.get(at + 3..at + 3 + total).ok_or(Error::Parse)?;
    let mut out = Vec::new();
    while !list.is_empty() {
        let n = (*list.first().ok_or(Error::Parse)? as usize) << 16 | (*list.get(1).ok_or(Error::Parse)? as usize) << 8 | *list.get(2).ok_or(Error::Parse)? as usize;
        out.push(list.get(3..3 + n).ok_or(Error::Parse)?.to_vec());
        list = &list[3 + n..];
        if !old {
            let el = u16::from_be_bytes([*list.first().ok_or(Error::Parse)?, *list.get(1).ok_or(Error::Parse)?]) as usize;
            list = list.get(2 + el..).ok_or(Error::Parse)?;
        }
    }
    if out.is_empty() {
        return Err(Error::Parse);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bignum::Uint;
    use crate::hash::hex;
    use crate::testcerts::*;

    const NOW: i64 = 1_800_000_000;

    #[test]
    fn rfc8448_key_schedule_prefix() {
        let early = hkdf_extract(&[], &[0u8; 32]);
        assert_eq!(early.to_vec(), hex("33ad0a1c607ec03b09e6cd9893680ce210adf300aa1f2660e1b22e10f170f92a"));
        assert_eq!(
            derive_secret(&early, "derived", &sha256(b"")).to_vec(),
            hex("6f2615a108c702c5678f54fc9dbab69716c076189c48250cebeac3576c3611ba")
        );
    }

    // ----- a minimal TLS 1.3 server used only to exercise the client end-to-end -----

    fn mgf1(seed: &[u8], len: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let mut c = 0u32;
        while out.len() < len {
            let mut v = seed.to_vec();
            v.extend_from_slice(&c.to_be_bytes());
            out.extend_from_slice(&sha256(&v));
            c += 1;
        }
        out.truncate(len);
        out
    }

    fn pss_sign(n: &[u8], d: &[u8], msg: &[u8]) -> Vec<u8> {
        let k = n.len();
        let em_bits = k * 8 - n[0].leading_zeros() as usize - 1;
        let em_len = (em_bits + 7) / 8;
        let salt = [0x5au8; 32];
        let mut mp = alloc::vec![0u8; 8];
        mp.extend_from_slice(&sha256(msg));
        mp.extend_from_slice(&salt);
        let h = sha256(&mp);
        let mut db = alloc::vec![0u8; em_len - 33];
        let l = db.len();
        db[l - 33] = 1;
        db[l - 32..].copy_from_slice(&salt);
        let mut masked: Vec<u8> = db.iter().zip(mgf1(&h, db.len())).map(|(a, b)| a ^ b).collect();
        masked[0] &= 0xff >> (8 * em_len - em_bits);
        let mut em = masked;
        em.extend_from_slice(&h);
        em.push(0xbc);
        Uint::from_be(&em).modpow(&Uint::from_be(d), &Uint::from_be(n)).to_be(k)
    }

    struct Server {
        hs: Dir,
        ap_out: Dir,
        c_hs_secret: [u8; 32],
        c_ap_secret: [u8; 32],
        th_app: [u8; 32],
        c_in: Option<Dir>,
        s_hs_dir: Dir,
    }

    /// Returns (bytes for client, server state).
    fn server_flight(ch_record: &[u8], tamper: bool) -> (Vec<u8>, Server) {
        let ch = &ch_record[5..];
        // pull the client's key_share out of the ClientHello
        let pos = ch.windows(4).position(|w| w == [0, 0x1d, 0, 32]).unwrap();
        let cshare: [u8; 32] = ch[pos + 4..pos + 36].try_into().unwrap();
        let sk = [0x77u8; 32];
        let shared = x25519(&sk, &cshare);
        let mut tr = ch.to_vec();
        let mut sh = alloc::vec![3, 3];
        sh.extend_from_slice(&[0x42; 32]);
        sh.push(0);
        sh.extend_from_slice(&[0x13, 0x01, 0]);
        let mut e = Vec::new();
        ext(&mut e, 43, &[3, 4]);
        let mut ks = alloc::vec![0, 0x1d, 0, 32];
        ks.extend_from_slice(&public_key(&sk));
        ext(&mut e, 51, &ks);
        sh.extend_from_slice(&be16(e.len() as u16));
        sh.extend_from_slice(&e);
        let shm = hs_msg(HS_SERVER_HELLO, &sh);
        tr.extend_from_slice(&shm);
        let mut out = alloc::vec![CT_HANDSHAKE, 3, 3];
        out.extend_from_slice(&be16(shm.len() as u16));
        out.extend_from_slice(&shm);

        let early = hkdf_extract(&[], &[0u8; 32]);
        let derived = derive_secret(&early, "derived", &sha256(b""));
        let hs = hkdf_extract(&derived, &shared);
        let th = sha256(&tr);
        let c_hs_secret = derive_secret(&hs, "c hs traffic", &th);
        let s_hs_secret = derive_secret(&hs, "s hs traffic", &th);
        let mut s_hs = Dir::new(s_hs_secret);

        let ee = hs_msg(HS_ENCRYPTED_EXTENSIONS, &[0, 0]);
        let mut cert_body = alloc::vec![0u8];
        let mut list = Vec::new();
        for c in [hex(LEAF), hex(INT)] {
            list.extend_from_slice(&[(c.len() >> 16) as u8, (c.len() >> 8) as u8, c.len() as u8]);
            list.extend_from_slice(&c);
            list.extend_from_slice(&[0, 0]);
        }
        cert_body.extend_from_slice(&[(list.len() >> 16) as u8, (list.len() >> 8) as u8, list.len() as u8]);
        cert_body.extend_from_slice(&list);
        let cert = hs_msg(HS_CERTIFICATE, &cert_body);
        tr.extend_from_slice(&ee);
        tr.extend_from_slice(&cert);

        let leaf = Cert::parse(&hex(LEAF)).unwrap();
        let (n, _) = leaf.rsa_key();
        let mut content = alloc::vec![0x20u8; 64];
        content.extend_from_slice(b"TLS 1.3, server CertificateVerify\0");
        content.extend_from_slice(&sha256(&tr));
        let mut sig = pss_sign(n, &hex(LEAF_D), &content);
        if tamper {
            sig[10] ^= 1;
        }
        let mut cv_body = alloc::vec![0x08, 0x04];
        cv_body.extend_from_slice(&be16(sig.len() as u16));
        cv_body.extend_from_slice(&sig);
        let cv = hs_msg(HS_CERT_VERIFY, &cv_body);
        tr.extend_from_slice(&cv);
        let fk = expand_label(&s_hs_secret, "finished", &[], 32);
        let fin = hs_msg(HS_FINISHED, &hmac(&fk, &sha256(&tr)));
        tr.extend_from_slice(&fin);

        // coalesce EE..Finished into a single encrypted record, plus a stray CCS first
        out.extend_from_slice(&[CT_CCS, 3, 3, 0, 1, 1]);
        let flight: Vec<u8> = [ee, cert, cv, fin].concat();
        out.extend_from_slice(&s_hs.seal(CT_HANDSHAKE, &flight));

        let th_app = sha256(&tr);
        let derived2 = derive_secret(&hs, "derived", &sha256(b""));
        let master = hkdf_extract(&derived2, &[0u8; 32]);
        let c_ap_secret = derive_secret(&master, "c ap traffic", &th_app);
        let ap_out = Dir::new(derive_secret(&master, "s ap traffic", &th_app));
        (out, Server { hs: Dir::new(c_hs_secret), ap_out, c_hs_secret, c_ap_secret, th_app, c_in: None, s_hs_dir: s_hs })
    }

    fn roots() -> RootStore {
        let mut s = RootStore::new();
        s.add_root(&hex(ROOT)).unwrap();
        s
    }

    fn client<'a>(r: &'a RootStore, host: &str) -> TlsClient<'a> {
        TlsClient::new(host, r, NOW, [9; 32], [0x33; 32])
    }

    #[test]
    fn full_handshake_and_data() {
        let r = roots();
        let mut c = client(&r, "example.test");
        let ch = c.start();
        let (flight, mut srv) = server_flight(&ch, false);
        // deliver byte-by-byte-ish in two chunks to exercise buffering
        let mid = flight.len() / 3;
        assert!(c.feed(&flight[..mid]).unwrap().is_empty());
        let reply = c.feed(&flight[mid..]).unwrap();
        assert!(c.is_established());
        // server verifies the client Finished
        let hdr: [u8; 5] = reply[..5].try_into().unwrap();
        let (t, pt) = srv.hs.open(&hdr, &reply[5..]).unwrap();
        assert_eq!(t, CT_HANDSHAKE);
        let cfk = expand_label(&srv.c_hs_secret, "finished", &[], 32);
        assert_eq!(pt, hs_msg(HS_FINISHED, &hmac(&cfk, &srv.th_app)));
        assert_eq!(c.peer_chain().len(), 2);

        // client -> server application data
        let rec = c.send_app(b"GET / HTTP/1.1\r\n\r\n").unwrap();
        let mut cin = Dir::new(srv.c_ap_secret);
        let h: [u8; 5] = rec[..5].try_into().unwrap();
        assert_eq!(cin.open(&h, &rec[5..]).unwrap(), (CT_APP, b"GET / HTTP/1.1\r\n\r\n".to_vec()));
        srv.c_in = Some(cin);
        // server -> client, plus a NewSessionTicket first
        let tk = srv.ap_out.seal(CT_HANDSHAKE, &hs_msg(HS_NEW_SESSION_TICKET, &[0; 20]));
        c.feed(&tk).unwrap();
        let resp = srv.ap_out.seal(CT_APP, b"HTTP/1.1 200 OK");
        c.feed(&resp).unwrap();
        assert_eq!(c.take_app(), b"HTTP/1.1 200 OK");
        // tampered record is rejected and closes
        let mut bad = srv.ap_out.seal(CT_APP, b"x");
        let l = bad.len();
        bad[l - 1] ^= 1;
        assert_eq!(c.feed(&bad), Err(Error::BadSignature));
        assert!(c.send_app(b"y").is_err());
        let _ = &srv.s_hs_dir;
    }

    #[test]
    fn rejects_wrong_host_bad_cv_and_untrusted_root() {
        let r = roots();
        let mut c = client(&r, "evil.test");
        let ch = c.start();
        let (flight, _) = server_flight(&ch, false);
        assert_eq!(c.feed(&flight), Err(Error::Untrusted));

        let mut c = client(&r, "example.test");
        let ch = c.start();
        let (flight, _) = server_flight(&ch, true);
        assert_eq!(c.feed(&flight), Err(Error::BadSignature));

        let empty = RootStore::new();
        let mut c = client(&empty, "example.test");
        let ch = c.start();
        let (flight, _) = server_flight(&ch, false);
        assert_eq!(c.feed(&flight), Err(Error::Untrusted));
    }

    #[test]
    fn a_server_may_ask_for_another_key_once() {
        let r = roots();
        let retry = |group: u16| {
            let mut e = Vec::new();
            ext(&mut e, 43, &[3, 4]);
            ext(&mut e, 44, &[0, 3, 7, 8, 9]);
            ext(&mut e, 51, &be16(group));
            let mut b = alloc::vec![3, 3];
            b.extend_from_slice(&HELLO_RETRY_RANDOM);
            b.extend_from_slice(&[0, 0x13, 0x01, 0]);
            b.extend_from_slice(&be16(e.len() as u16));
            b.extend_from_slice(&e);
            let m = hs_msg(HS_SERVER_HELLO, &b);
            [alloc::vec![CT_HANDSHAKE, 3, 3], be16(m.len() as u16).to_vec(), m].concat()
        };
        for (group, len) in [(SECP384R1, 97usize), (SECP256R1, 65)] {
            let mut c = client(&r, "example.test");
            let first = c.start();
            let second = c.feed(&retry(group)).unwrap();
            assert_eq!(second[..2], [CT_HANDSHAKE, 3]);
            let share = [be16(group), be16(len as u16)].concat();
            assert!(second.windows(4).any(|w| w == share) && !first.windows(4).any(|w| w == share));
            assert!(second.windows(5).any(|w| w == [0, 3, 7, 8, 9]), "the cookie goes back");
            assert_eq!(c.transcript[..4], [HS_MESSAGE_HASH, 0, 0, 32]);
            assert_eq!(c.transcript[4..36], sha256(&first[5..]));
            assert_eq!(c.feed(&retry(SECP256R1)), Err(Error::Denied), "only once");
        }
        for group in [X25519, 0x19, 0x11ec] {
            let mut c = client(&r, "example.test");
            c.start();
            assert_eq!(c.feed(&retry(group)), Err(Error::Denied), "{group:#x} makes no sense");
        }
    }

    /// A server that speaks 1.2 only, with what the client said to it so far.
    struct Old {
        tr: Vec<u8>,
        random: [u8; 32],
        master: Vec<u8>,
        c_in: Option<Dir>,
        s_out: Option<Dir>,
    }
    fn plain(m: &[u8]) -> Vec<u8> {
        [&[CT_HANDSHAKE, 3, 3], &be16(m.len() as u16)[..], m].concat()
    }
    /// ServerHello to ServerHelloDone. `spoil`: 1 the signature, 2 no extended master secret, 3 it has 1.3 really.
    fn old_flight(hello: &[u8], spoil: u8) -> (Vec<u8>, Old) {
        let mut random = [0x42; 32];
        if spoil == 3 {
            random[24..].copy_from_slice(b"DOWNGRD\x01");
        }
        let mut e = Vec::new();
        ext(&mut e, 0xff01, &[0]);
        if spoil != 2 {
            ext(&mut e, 23, &[]);
        }
        let sh = [&[3, 3], &random[..], &[0, 0xc0, 0x2f, 0], &be16(e.len() as u16), &e].concat();
        let list: Vec<u8> = [hex(LEAF), hex(INT)].iter().flat_map(|c| [&[0, (c.len() >> 8) as u8, c.len() as u8], &c[..]].concat()).collect();
        let certs = [&[0, (list.len() >> 8) as u8, list.len() as u8], &list[..]].concat();
        let params = [&[3, 0, 0x1d, 32], &public_key(&[0x77; 32])[..]].concat();
        let leaf = Cert::parse(&hex(LEAF)).unwrap();
        let mut sig = pss_sign(leaf.rsa_key().0, &hex(LEAF_D), &[&[9; 32], &random[..], &params].concat());
        sig[7] ^= u8::from(spoil == 1);
        let key = [&params[..], &[8, 4], &be16(sig.len() as u16), &sig].concat();
        let all = [hs_msg(HS_SERVER_HELLO, &sh), hs_msg(HS_CERTIFICATE, &certs), hs_msg(HS_SERVER_KEY, &key), hs_msg(HS_SERVER_DONE, &[])].concat();
        // In two records that end in the middle of a message.
        let out = all.chunks(700).flat_map(plain).collect();
        (out, Old { tr: [&hello[5..], &all].concat(), random, master: Vec::new(), c_in: None, s_out: None })
    }
    impl Old {
        /// Takes the client's answer, checks it, and ends the handshake.
        fn finish(&mut self, reply: &[u8]) -> Vec<u8> {
            let n = 5 + usize::from(u16::from_be_bytes([reply[3], reply[4]]));
            self.tr.extend(&reply[5..n]);
            assert_eq!(reply[5..10], [HS_CLIENT_KEY, 0, 0, 33, 32]);
            let shared = x25519(&[0x77; 32], reply[10..42].try_into().unwrap());
            self.master = prf(&shared, "extended master secret", &sha256(&self.tr), 48);
            let k = prf(&self.master, "key expansion", &[self.random, [9; 32]].concat(), 40);
            let (mut c, mut s) = (Dir::old(&k[..16], &k[32..36]).unwrap(), Dir::old(&k[16..32], &k[36..]).unwrap());
            assert_eq!(reply[n..n + 6], [CT_CCS, 3, 3, 0, 1, 1]);
            let (t, fin) = c.open(reply[n + 6..n + 11].try_into().unwrap(), &reply[n + 11..]).unwrap();
            assert_eq!((t, &fin), (CT_HANDSHAKE, &hs_msg(HS_FINISHED, &prf(&self.master, "client finished", &sha256(&self.tr), 12))));
            self.tr.extend(&fin);
            let fin = hs_msg(HS_FINISHED, &prf(&self.master, "server finished", &sha256(&self.tr), 12));
            let out = [&[CT_CCS, 3, 3, 0, 1, 1], &s.seal(CT_HANDSHAKE, &fin)[..]].concat();
            (self.c_in, self.s_out) = (Some(c), Some(s));
            out
        }
    }

    #[test]
    fn an_old_server_is_talked_to_in_its_way() {
        let r = roots();
        let mut c = client(&r, "example.test");
        let (flight, mut s) = old_flight(&c.start(), 0);
        let reply = c.feed(&flight).unwrap();
        assert!(!c.is_established() && c.send_app(b"early").is_err());
        let end = s.finish(&reply);
        assert!(c.feed(&end).unwrap().is_empty() && c.is_established());
        let q = c.send_app(b"GET /").unwrap();
        assert_eq!(s.c_in.as_mut().unwrap().open(q[..5].try_into().unwrap(), &q[5..]).unwrap(), (CT_APP, b"GET /".to_vec()));
        let out = s.s_out.as_mut().unwrap();
        let answer = [out.seal(CT_HANDSHAKE, &hs_msg(HS_HELLO_REQUEST, &[])), out.seal(CT_APP, b"200 "), out.seal(CT_APP, b"OK"), out.seal(CT_ALERT, &[1, 0])].concat();
        c.feed(&answer).unwrap();
        assert_eq!(c.take_app(), b"200 OK");
        assert!(c.send_app(b"x").is_err(), "it said goodbye");
    }

    #[test]
    fn an_old_server_gets_away_with_nothing() {
        let r = roots();
        let run = |host: &str, spoil: u8| {
            let mut c = client(&r, host);
            let f = old_flight(&c.start(), spoil).0;
            c.feed(&f)
        };
        assert_eq!(run("example.test", 1), Err(Error::BadSignature));
        assert_eq!(run("example.test", 2), Err(Error::Unsupported));
        assert_eq!(run("example.test", 3), Err(Error::Denied), "talked down from 1.3");
        assert_eq!(run("evil.test", 0), Err(Error::Untrusted));
        // The end of the handshake has to be encrypted, right, and come once.
        let begun = |r| {
            let mut c = client(r, "example.test");
            let (f, mut s) = old_flight(&c.start(), 0);
            let reply = c.feed(&f).unwrap();
            let end = s.finish(&reply);
            (c, s, end)
        };
        let (mut c, s, _) = begun(&r);
        let fin = hs_msg(HS_FINISHED, &prf(&s.master, "server finished", &sha256(&s.tr), 12));
        assert_eq!(c.feed(&plain(&fin)), Err(Error::Parse));
        let (mut c, mut s, _) = begun(&r);
        let wrong = s.s_out.as_mut().unwrap();
        wrong.seq = 0;
        let wrong = wrong.seal(CT_HANDSHAKE, &hs_msg(HS_FINISHED, &[0; 12]));
        assert_eq!(c.feed(&[&[CT_CCS, 3, 3, 0, 1, 1], &wrong[..]].concat()), Err(Error::BadSignature));
        let (mut c, mut s, end) = begun(&r);
        c.feed(&end).unwrap();
        let once = s.s_out.as_mut().unwrap().seal(CT_APP, b"x");
        c.feed(&once).unwrap();
        assert_eq!(c.feed(&once), Err(Error::BadSignature), "a record again");
        let (mut c, _, end) = begun(&r);
        c.feed(&end).unwrap();
        assert!(c.feed(&[CT_APP, 3, 3, 0, 2, b'h', b'i']).is_err(), "not encrypted");
    }

    /// A vector from the IETF's TLS list for this function (P_SHA256).
    #[test]
    fn prf_vector() {
        let out = prf(&hex("9bbe436ba940f017b17652849a71db35"), "test label", &hex("a0ba9f936cda311827a6f796ffd5198c"), 100);
        assert_eq!(out[..16], hex("e3f229ba727be17b8d122620557cd453"));
        assert_eq!(out[96..], hex("87347b66"));
    }

    #[test]
    fn alert_and_garbage() {
        let r = roots();
        let mut c = client(&r, "example.test");
        c.start();
        assert_eq!(c.feed(&[CT_ALERT, 3, 3, 0, 2, 2, 40]), Err(Error::Denied));
        let mut c = client(&r, "example.test");
        c.start();
        assert_eq!(c.feed(&[CT_APP, 3, 3, 0xff, 0xff]), Err(Error::Parse));
        let mut c = client(&r, "example.test");
        assert!(c.send_app(b"x").is_err());
    }
}
