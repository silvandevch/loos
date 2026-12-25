//! Asks real servers with LoOS's own TLS client: `cargo run -p loos-security --example tls_get -- host...`. The
//! certificate authorities are the PEM bundle of this machine.
use loos_security::{tls::TlsClient, x509::RootStore};
use std::{io::{Read, Write}, net::TcpStream, time::{Duration, SystemTime}};

fn base64(s: &str) -> Vec<u8> {
    let v = |c: u8| match c { b'A'..=b'Z' => c - b'A', b'a'..=b'z' => c - b'a' + 26, b'0'..=b'9' => c - b'0' + 52, b'+' => 62, b'/' => 63, _ => 64 };
    let (mut out, mut acc, mut bits) = (Vec::new(), 0u32, 0);
    for c in s.bytes().map(v).filter(|c| *c < 64) {
        acc = acc << 6 | u32::from(c);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

fn random() -> [u8; 32] {
    let mut b = [0; 32];
    std::fs::File::open("/dev/urandom").unwrap().read_exact(&mut b).unwrap();
    b
}

fn main() {
    let pem = std::fs::read_to_string("/etc/pki/tls/certs/ca-bundle.crt").or_else(|_| std::fs::read_to_string("/etc/ssl/certs/ca-certificates.crt")).expect("a CA bundle");
    let mut roots = RootStore::new();
    let n = pem.split("-----BEGIN CERTIFICATE-----").skip(1).filter(|c| roots.add_root(&base64(c.split("-----END").next().unwrap())).is_ok()).count();
    println!("{n} authorities");
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() as i64;
    let mut bad = 0;
    for host in std::env::args().skip(1) {
        let r = (|| -> Result<String, String> {
            let mut s = TcpStream::connect((host.as_str(), 443)).map_err(|e| e.to_string())?;
            s.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
            let mut t = TlsClient::new(&host, &roots, now, random(), random());
            s.write_all(&t.start()).map_err(|e| e.to_string())?;
            let (mut buf, mut asked, mut got) = ([0u8; 16384], false, Vec::new());
            loop {
                let n = s.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 { return Err("closed".into()) }
                let reply = t.feed(&buf[..n]).map_err(|e| format!("{e:?}, record {:02x?}, {} certificates", &buf[..n.min(12)], t.peer_chain().len()))?;
                s.write_all(&reply).map_err(|e| e.to_string())?;
                if t.is_established() && !asked {
                    asked = true;
                    let q = t.send_app(format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes()).map_err(|e| format!("{e:?}"))?;
                    s.write_all(&q).map_err(|e| e.to_string())?;
                }
                got.extend(t.take_app());
                if got.len() > 20 { return Ok(String::from_utf8_lossy(&got).lines().next().unwrap_or("").into()) }
            }
        })();
        bad += i32::from(r.is_err());
        println!("{} {host}: {}", if r.is_ok() { "ok  " } else { "FAIL" }, r.unwrap_or_else(|e| e));
    }
    std::process::exit(bad);
}
