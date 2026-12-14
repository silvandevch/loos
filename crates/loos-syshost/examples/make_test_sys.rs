//! Generate the synthetic class-driver `.sys` used by the in-kernel boot
//! test (`boot/sys_test.sh`): creates `\Device\LoosEcho` and answers a
//! buffered IOCTL by incrementing each input byte.
//!
//! ```text
//! cargo run -p loos-syshost --features testdata --example make_test_sys -- /tmp/loos.sys
//! ```

fn main() {
    let path = std::env::args().nth(1).unwrap_or_else(|| "loos.sys".to_string());
    let (bytes, _) = loos_syshost::testdata::class_driver();
    std::fs::write(&path, &bytes).expect("write .sys");
    println!("wrote {path} ({} bytes)", bytes.len());
}
