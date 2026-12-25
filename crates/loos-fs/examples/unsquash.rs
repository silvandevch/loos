//! Unpacks a squashfs image with LoOS's reader: `unsquash IMAGE FOLDER`.
use loos_fs::squashfs::{Sink, Squashfs};
use std::{io::Write, os::unix::fs::{symlink, OpenOptionsExt}, path::PathBuf};

struct To(PathBuf);
impl To {
    fn at(&self, p: &str) -> PathBuf {
        self.0.join(p.trim_start_matches('/'))
    }
}
impl Sink for To {
    fn mkdir(&mut self, p: &str, _: u16) -> loos_fs::Result<()> {
        std::fs::create_dir_all(self.at(p)).map_err(|_| loos_fs::FsError::Io)
    }
    fn file(&mut self, p: &str, mode: u16, data: &[u8]) -> loos_fs::Result<()> {
        let f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(u32::from(mode) & 0o777 | 0o600).open(self.at(p));
        f.and_then(|mut f| f.write_all(data)).map_err(|e| { println!("{p}: {e}"); loos_fs::FsError::Io })
    }
    fn symlink(&mut self, p: &str, target: &str) -> loos_fs::Result<()> {
        symlink(target, self.at(p)).map_err(|e| { println!("{p}: {e}"); loos_fs::FsError::Io })
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    std::fs::create_dir_all(&a[2]).unwrap();
    let mut fs = Squashfs::new(loos_fs::FileDev::open_ro(a[1].as_ref()).unwrap()).unwrap();
    println!("{:?}", fs.extract(&mut To(a[2].clone().into())));
}
