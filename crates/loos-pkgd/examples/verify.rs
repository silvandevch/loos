//! Verify a clearsigned apt InRelease file against a keyring.
//!
//! ```bash
//! cargo run -p loos-pkgd --example verify -- /path/to/InRelease
//! cargo run -p loos-pkgd --example verify -- /path/to/InRelease /path/to/keyring.gpg
//! ```
//!
//! With one argument the embedded Ubuntu archive keyring is used.

use loos_pkgd::openpgp::{verify_clearsigned, Keyring};

fn main() {
    let mut args = std::env::args().skip(1);
    let file = args.next().unwrap_or_else(|| {
        eprintln!("usage: verify <InRelease> [keyring.gpg]");
        std::process::exit(2);
    });
    let data = std::fs::read(&file).unwrap_or_else(|e| {
        eprintln!("read {file}: {e}");
        std::process::exit(2);
    });
    let ring = match args.next() {
        Some(k) => Keyring::parse(&std::fs::read(k).unwrap()).unwrap(),
        None => Keyring::ubuntu_archive(),
    };
    match verify_clearsigned(&data, &ring) {
        Ok(text) => {
            println!("verified: {} bytes of signed text", text.len());
            println!("first line: {}", String::from_utf8_lossy(&text).lines().next().unwrap_or(""));
            println!("keys in ring: {}", ring.len());
        }
        Err(e) => {
            eprintln!("verification failed: {e:?}");
            std::process::exit(1);
        }
    }
}
