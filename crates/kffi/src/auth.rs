//! The installed system's local accounts, for signing in on the console. The GUI has its own sign-in screen on the same
//! stored accounts (`crates/loos-shell/src/session.rs` writes the format).
use crate::conf;
use alloc::string::String;
use alloc::vec::Vec;
use loos_security::hash::{ct_eq, pbkdf2};

struct Account {
    name: String,
    iterations: u32,
    admin: bool,
    has_password: bool,
    salt: Vec<u8>,
    hash: Vec<u8>,
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let d: Vec<u8> = s.chars().map(|c| c.to_digit(16).map(|d| d as u8)).collect::<Option<_>>()?;
    Some(d.chunks_exact(2).map(|p| p[0] << 4 | p[1]).collect())
}

fn accounts() -> Vec<Account> {
    let text = conf::accounts().unwrap_or_default();
    let parse = |l: &str| {
        let mut w = l.strip_prefix("account ")?.split(' ');
        let name = w.next()?.into();
        let iterations = w.next()?.parse().ok().filter(|n| (1..=10_000_000).contains(n))?;
        let (admin, has_password) = (w.next()? != "0", w.next()? != "0");
        let (salt, hash) = (unhex(w.next()?)?, unhex(w.next()?)?);
        (salt.len() == 16 && hash.len() == 32).then_some(Account { name, iterations, admin, has_password, salt, hash })
    };
    text.lines().filter_map(parse).collect()
}

/// Whether this system asks who is there: an installed one does, a live one has no accounts.
pub fn required() -> bool {
    conf::accounts().is_some()
}

/// Whether the password is right. An unknown name takes as long as a known one.
pub fn check(name: &str, password: &str) -> bool {
    let all = accounts();
    let known = all.iter().find(|a| a.name == name);
    let Some(a) = known.or(all.first()) else { return false };
    let mut h = [0; 32];
    pbkdf2(password.as_bytes(), &a.salt, a.iterations, &mut h);
    let ok = if a.has_password { ct_eq(&h, &a.hash) } else { password.is_empty() };
    ok && known.is_some()
}

/// Whether `name` may change modules, signing and power.
pub fn is_admin(name: &str) -> bool {
    accounts().iter().any(|a| a.name == name && a.admin)
}
