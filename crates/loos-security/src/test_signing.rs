//! Host-test signing helper: signs arbitrary images with the committed LoOS
//! *test* key (never trusted by a production kernel; host builds pin the test
//! roots, the `target_os = "none"` kernel pins only the release root).

use crate::codesign::sign_image;
use crate::testcerts::{INT, LEAF, LEAF_D, ROOT};
use alloc::vec::Vec;

fn hex(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    (0..b.len() / 2)
        .map(|i| {
            let nib = |c: u8| match c {
                b'0'..=b'9' => c - b'0',
                b'a'..=b'f' => c - b'a' + 10,
                b'A'..=b'F' => c - b'A' + 10,
                _ => 0,
            };
            (nib(b[2 * i]) << 4) | nib(b[2 * i + 1])
        })
        .collect()
}

/// Sign `image` with the test leaf key and its chain to the test root.
pub fn sign_test_image(image: &[u8]) -> Vec<u8> {
    let leaf = hex(LEAF);
    let int = hex(INT);
    let key = crate::x509::Cert::parse(&leaf).expect("test leaf certificate");
    let (n, _) = key.rsa_key();
    let d = hex(LEAF_D);
    sign_image(image, &[&leaf, &int], n, &d, 1_700_000_000)
}

/// Sign `image` with the test leaf key but omit the intermediate from the
/// chain: a valid self-consistent signature that does not reach any pinned root.
pub fn sign_untrusted_test_image(image: &[u8]) -> Vec<u8> {
    let leaf = hex(LEAF);
    let key = crate::x509::Cert::parse(&leaf).expect("test leaf certificate");
    let (n, _) = key.rsa_key();
    let d = hex(LEAF_D);
    sign_image(image, &[&leaf], n, &d, 1_700_000_000)
}

/// The test trust anchor's DER (for assertions and custom `Policy` tests).
pub fn test_root_der() -> Vec<u8> {
    hex(ROOT)
}
