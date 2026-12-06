fn main() {
    let p = std::env::args().nth(1).unwrap();
    let d = std::fs::read(&p).unwrap();
    match loos_msix::zip::Archive::open(&d) {
        Ok(a) => { println!("entries {}", a.entries().len()); for e in a.entries().iter().take(3) { println!("  {}", e.name); } }
        Err(e) => println!("open err {e:?}"),
    }
}
