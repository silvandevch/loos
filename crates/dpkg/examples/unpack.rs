//! Unpacks a `.deb` into a folder: `cargo run -p loos-dpkg --example unpack -- x.deb folder`
use loos_dpkg::archive::{unpack, Sink};
use std::{fs, os::unix::fs::{symlink, PermissionsExt}, path::PathBuf};

struct Dir(PathBuf);
impl Sink for Dir {
    fn mkdir(&mut self, p: &str, _m: u32) -> Result<(), ()> {
        fs::create_dir_all(self.0.join(p)).map_err(|_| ())
    }
    fn file(&mut self, p: &str, m: u32, d: &[u8]) -> Result<(), ()> {
        let to = self.0.join(p);
        fs::create_dir_all(to.parent().ok_or(())?).map_err(|_| ())?;
        fs::write(&to, d).map_err(|_| ())?;
        fs::set_permissions(&to, fs::Permissions::from_mode(m & 0o755)).map_err(|_| ())
    }
    fn again(&mut self, p: &str, _m: u32, first: &str) -> Result<(), ()> {
        fs::copy(self.0.join(first), self.0.join(p)).map(|_| ()).map_err(|_| ())
    }
    fn symlink(&mut self, p: &str, t: &str) -> Result<(), ()> {
        symlink(t, self.0.join(p)).map_err(|_| ())
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    println!("{:?}", unpack(&fs::read(&a[1]).expect("a package"), &mut Dir(a[2].clone().into())));
}
