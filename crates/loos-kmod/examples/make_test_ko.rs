//! Generate the synthetic misc-char `.ko` used by tests and the QEMU boot
//! test (`boot/ko_test.sh`).
//!
//! ```text
//! cargo run -p loos-kmod --features testdata --example make_test_ko -- /tmp/loos_test.ko
//! ```

fn main() {
    let path = std::env::args().nth(1).unwrap_or_else(|| "loos_test.ko".to_string());
    let bytes = loos_kmod::testdata::misc_driver();
    std::fs::write(&path, &bytes).expect("write .ko");
    println!("wrote {path} ({} bytes)", bytes.len());
}
