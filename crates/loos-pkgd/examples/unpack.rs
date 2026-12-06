use std::fs;
struct S;
impl loos_dpkg::archive::Sink for S {
    fn mkdir(&mut self, _p: &str, _m: u32) -> Result<(), ()> { Ok(()) }
    fn file(&mut self, _p: &str, _m: u32, _d: &[u8]) -> Result<(), ()> { Ok(()) }
    fn symlink(&mut self, _p: &str, _t: &str) -> Result<(), ()> { Ok(()) }
}
fn main() {
    let p = std::env::args().nth(1).unwrap();
    let d = fs::read(p).unwrap();
    match loos_dpkg::archive::unpack(&d, &mut S) {
        Ok(n) => println!("ok {n}"),
        Err(e) => println!("err {e:?}"),
    }
}
