//! How fast AES-128-GCM is: MB/s for TLS-sized records.
fn main() {
    let g = loos_security::aes::Gcm::new(&[7; 16]).unwrap();
    let mut b = vec![5u8; 16384];
    let (t, mut n) = (std::time::Instant::now(), 0);
    while t.elapsed().as_millis() < 1500 {
        let tag = g.seal(&[1; 12], &[2; 13], &mut b);
        g.open(&[1; 12], &[2; 13], &mut b, &tag).unwrap();
        n += 2 * b.len();
    }
    println!("{} MB/s", n as f64 / 1e6 / t.elapsed().as_secs_f64());
}
