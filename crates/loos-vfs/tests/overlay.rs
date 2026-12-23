//! The overlay against a plain RAM tree: after any sequence of operations both show the same files.
use loos_fs::{FileKind, FsError};
use loos_vfs::overlay::{Overlay, UpperFs};
use loos_vfs::{ops, records, FileSystem, RamFs, Vfs, VfsError};

fn image() -> RamFs {
    let mut fs = RamFs::with_first_inode(1 << 40);
    for (p, d) in [("/a/x", "ax"), ("/a/b/y", "aby"), ("/a/b/z", "abz"), ("/c/x", "cx"), ("/top", "top")] {
        fs.add_file(p, d.as_bytes(), 0o640);
    }
    fs.add_symlink("/a/link", "x");
    fs.add_dir("/empty");
    fs
}

/// Everything in a tree, as text.
fn dump(fs: &mut dyn FileSystem) -> Vec<String> {
    let (mut out, mut todo) = (Vec::new(), vec![String::from("/")]);
    while let Some(d) = todo.pop() {
        for e in fs.read_dir(&d).unwrap() {
            let p = format!("{}/{}", d.trim_end_matches('/'), e.name);
            let st = fs.stat(&p).unwrap();
            assert_eq!((st.kind, st.size, st.id), (e.kind, e.size, e.id), "stat and list agree on {p}");
            let mut data = vec![0; if e.kind == FileKind::File { e.size as usize } else { 0 }];
            assert_eq!(if data.is_empty() { 0 } else { fs.read(&p, 0, &mut data).unwrap() }, data.len());
            out.push(format!("{p} {:?} {:o} {:?} {}", e.kind, e.mode, e.target, String::from_utf8_lossy(&data)));
            if e.kind == FileKind::Dir {
                todo.push(p);
            }
        }
    }
    out.sort();
    out
}

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

#[test]
fn random_operations_match_a_plain_tree() {
    let names = ["a", "b", "c", "x", "y", "top", "link", "empty"];
    for seed in 1..400u64 {
        let mut r = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut plain = image();
        let mut over = Overlay::new(image(), RamFs::new());
        for step in 0..60 {
            let mut path = || (0..1 + r.below(3)).map(|_| format!("/{}", names[r.below(names.len())])).collect::<String>();
            let (p, q) = (path(), path());
            let op = r.below(9);
            let run = |fs: &mut dyn FileSystem| -> Result<(), VfsError> {
                match op {
                    0 => fs.create_file(&p),
                    1 => fs.write(&p, step % 5, format!("w{step}").as_bytes()),
                    2 => fs.truncate(&p, step % 7),
                    3 => fs.mkdir(&p, 0o700),
                    4 => fs.remove(&p, step % 2 == 0),
                    5 => fs.rename(&p, &q),
                    6 => fs.symlink(&q, &p),
                    7 => fs.chmod(&p, 0o600),
                    _ => ops::remove_tree(fs, &p),
                }
            };
            let (a, b) = (run(&mut plain), run(&mut over));
            assert_eq!(a.is_ok(), b.is_ok(), "seed {seed} step {step} op {op} {p} {q}: {a:?} {b:?}");
            assert_eq!(dump(&mut plain), dump(&mut over), "seed {seed} step {step} op {op} {p} {q}");
        }
    }
}

#[test]
fn layers_keep_apart_what_must_not_mix() {
    let mut o = Overlay::new(image(), RamFs::new());
    ops::remove_tree(&mut o, "/a").unwrap();
    assert_eq!(o.upper().whiteouts("/").unwrap(), ["a"], "one whiteout stands for the whole tree");
    o.mkdir("/a", 0o755).unwrap();
    assert!(o.read_dir("/a").unwrap().is_empty(), "the old contents do not come back");
    o.chmod("/c/x", 0o777).unwrap();
    assert!(o.stat("/c/x").unwrap().id < 1 << 40, "copied up");
    assert!(o.stat("/top").unwrap().id >= 1 << 40, "untouched");
    assert_eq!(o.remove("/", true), Err(VfsError::Busy));
}

#[test]
fn an_old_snapshot_is_applied() {
    let record = |kind: u8, path: &str, data: &str| {
        let mut r = vec![kind];
        r.extend_from_slice(&0o600u32.to_le_bytes());
        r.extend_from_slice(&77u64.to_le_bytes());
        r.extend_from_slice(&(path.len() as u32).to_le_bytes());
        r.extend_from_slice(&(data.len() as u64).to_le_bytes());
        r.extend_from_slice(path.as_bytes());
        r.extend_from_slice(data.as_bytes());
        r
    };
    let stream = [record(1, "/a/x", "new"), record(2, "/old", ""), record(1, "/old/deep/f", "f"), record(3, "/a/b", "x"), record(4, "/top", "")].concat();
    let mut fs = Overlay::new(image(), RamFs::new());
    assert_eq!(records::import(&mut fs, &stream, &|p| p.replace("/old", "/moved")), Ok(5));
    let all = dump(&mut fs).join("\n");
    for want in ["/a/x File 600 None new", "/moved/deep/f File 600 None f", "/a/b Symlink 777 Some(\"x\")", "/c/x File 640 None cx"] {
        assert!(all.contains(want), "{want} in {all}");
    }
    assert!(!all.contains("/top") && !all.contains("/old") && !all.contains("/a/b/y"));
    assert_eq!(fs.stat("/a/x").unwrap().mtime, 77);
}

#[test]
fn a_malformed_snapshot_is_refused() {
    for bad in [&b"\x01short"[..], &[9; 40], &[0; 25]] {
        assert_eq!(records::import(&mut RamFs::new(), bad, &|p| p.into()), Err(VfsError::InvalidPath));
    }
}

#[test]
fn moves_between_volumes_copy_and_links_resolve() {
    let mut root = image();
    let tmp = root.split_off("/a", 1 << 41);
    let mut v = Vfs::with_root(root);
    {
        let mut m = v.manager();
        let id = loos_vfs::VolumeId::new([1; 16]);
        m.register_volume(id, tmp).unwrap();
        m.mount(id, "/a", &[], false).unwrap();
    }
    assert_eq!(v.rename("/a/b", "/c/b"), Err(VfsError::CrossDevice));
    ops::move_tree(&mut v, "/a/b", "/c/b").unwrap();
    assert_eq!(v.stat("/a/b"), Err(VfsError::Fs(FsError::NotFound)));
    let mut buf = [0; 3];
    assert_eq!((v.read("/c/b/y", 0, &mut buf), &buf), (Ok(3), b"aby"));
    v.symlink("/a", "/s").unwrap();
    assert_eq!(ops::resolve(&mut v, "/s/link", true).unwrap(), "/a/x");
    assert_eq!(ops::resolve(&mut v, "/s/link", false).unwrap(), "/a/link");
    assert_eq!((v.mount_of("/a/x"), v.mount_of("/ab")), ("/a".into(), "/".into()));
    v.create_file("/c/back\\slash").unwrap();
    assert!(v.read_dir("/c").unwrap().iter().any(|e| e.name == "back\\slash"));
    assert!(ops::copy_tree(&mut v, "/c", "/c/b/inside").is_err());
}
