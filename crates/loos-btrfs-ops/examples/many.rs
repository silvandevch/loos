//! How long many small files take on an image: `many IMAGE [files]`. The image is changed.
use loos_btrfs_ops::{dev::FileDev, rwfs::BtrfsFs};
use loos_vfs::FileSystem;
use std::time::Instant;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let n: usize = a.get(2).map_or(3000, |s| s.parse().unwrap());
    let mut fs = BtrfsFs::open(FileDev::open_rw(std::path::Path::new(&a[1])).unwrap()).unwrap();
    println!("read only: {:?}", fs.why_read_only());
    let dir = format!("/many-{}", std::process::id());
    fs.mkdir(&dir, 0o755).unwrap();
    for i in 0..40 {
        fs.mkdir(&format!("{dir}/{i}"), 0o755).unwrap();
    }
    let t = Instant::now();
    let mut worst = 0;
    for i in 0..n {
        let s = Instant::now();
        let p = format!("{dir}/{}/file-{i}", i % 40);
        assert!(fs.stat(&p).is_err());
        fs.create_file(&p).unwrap();
        fs.write(&p, 0, &vec![i as u8; 1500]).unwrap();
        worst = worst.max(s.elapsed().as_micros());
    }
    println!("{n} files: {} ms, longest {worst} us", t.elapsed().as_millis());
    let t = Instant::now();
    for i in 0..n / 3 {
        fs.symlink(&format!("../{}/file-{i}", i % 40), &format!("{dir}/{}/link-{i}", i % 40)).unwrap();
    }
    println!("{} links: {} ms", n / 3, t.elapsed().as_millis());
    let t = Instant::now();
    fs.commit().unwrap();
    println!("commit {} ms", t.elapsed().as_millis());
}
