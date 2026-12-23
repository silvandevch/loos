//! Selects the pinned driver-signing root certificate for this build.
//!
//! * `LOOS_ROOT_DER=<path>` overrides it (boot tests build a test-root kernel this way).
//! * Host builds (`cargo test`, tools) pin the public LoOS test roots.
//! * The kernel target (`target_os = "none"`) pins `certs/loos-release-root.der`.
//!
//! Only public certificates belong in the tree; private signing keys never do.

use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=LOOS_ROOT_DER");
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let root = manifest.join("../..");
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let override_path = env::var("LOOS_ROOT_DER").ok().filter(|p| !p.is_empty());

    let (primary, kind, extra) = if let Some(p) = override_path {
        (PathBuf::from(p), "override", None)
    } else if target_os != "none" {
        (
            manifest.join("testdata/loos-test-root.der"),
            "test",
            Some(manifest.join("testdata/testcerts-root.der")),
        )
    } else {
        (root.join("certs/loos-release-root.der"), "production", None)
    };

    for p in std::iter::once(&primary).chain(extra.iter()) {
        println!("cargo:rerun-if-changed={}", p.display());
        if !p.is_file() {
            panic!("pinned signing root not found: {} (set LOOS_ROOT_DER to override)", p.display());
        }
    }
    fs::copy(&primary, out.join("pinned_root.der")).expect("copy pinned root");
    let extra_bytes = match extra {
        Some(p) => fs::read(&p).expect("read extra test root"),
        None => Vec::new(),
    };
    fs::write(out.join("pinned_root2.der"), extra_bytes).expect("write extra test root");
    fs::write(out.join("pinned_kind.txt"), format!("{kind}\n")).expect("write root kind");
}
