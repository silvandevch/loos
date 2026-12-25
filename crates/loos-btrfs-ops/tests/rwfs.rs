//! The writable file system against a plain RAM tree, against `btrfs check`, and against power cuts.
mod common;
use common::*;
use loos_btrfs_ops::dev::{Dev, DevError, FileDev};
use loos_btrfs_ops::mkfs;
use loos_btrfs_ops::rwfs::BtrfsFs;
use loos_fs::{FileKind, FsError};
use loos_vfs::overlay::{Overlay, UpperFs};
use loos_vfs::{ops, FileSystem, RamFs, VfsError};
use std::sync::{Arc, Mutex};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

const MB: u64 = 1 << 20;

struct Dir(PathBuf);
impl Dir {
    /// In memory where possible: the tests write many images.
    fn new(name: &str) -> Dir {
        let base = if Path::new("/dev/shm").is_dir() { "/dev/shm".into() } else { std::env::temp_dir() };
        let d = base.join(format!("loos-rwfs-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const ID: [u8; 16] = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef];
fn format(img: &Path, time: u64) {
    let ids = [0x11, 0x22, 0x44].map(|x| ID.map(|b| b ^ x));
    let p = mkfs::Params { label: "LoOS", fsid: ID, device: ids[0], chunk_tree: ids[1], subvolume: ids[2], time };
    mkfs::format(&mut FileDev::open_rw(img).unwrap(), &p).unwrap();
}

/// An empty volume as the LoOS installer makes it.
fn loos_image(dir: &Dir, mb: u64) -> PathBuf {
    let img = dir.file("img");
    blank(&img, mb * MB);
    format(&img, 1_700_000_000);
    img
}

/// The formatter was C first (`src/fs/btrfs/mkfs.c`); both must make the same volume.
#[test]
fn formats_like_the_c_formatter() {
    let dir = Dir::new("mkfs");
    let fs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src/fs/btrfs");
    let path = |p: &str| fs.join(p).to_str().unwrap().to_owned();
    let tool = dir.file("mkfs");
    must("cc", &["-D_GNU_SOURCE", "-I", &path(""), &path("tools/mkfs_main.c"), &path("mkfs.c"), "-o", tool.to_str().unwrap()]);
    for mb in [128, 131, 300] {
        let (c, rust) = (dir.file("c"), dir.file("rust"));
        blank(&c, mb * MB + 512);
        blank(&rust, mb * MB + 512);
        must(tool.to_str().unwrap(), &[c.to_str().unwrap(), "0123456789abcdef0123456789abcdef"]);
        let c = std::fs::read(c).unwrap();
        // The C tool uses the clock: the time is in the root directory's inode, the first item of the file tree.
        let at = 0x50_0000 + 3 * 16384 - 160 + 112;
        format(&rust, u64::from_le_bytes(c[at..at + 8].try_into().unwrap()));
        assert!(std::fs::read(rust).unwrap() == c, "{mb} MiB");
    }
}

fn open(img: &Path) -> BtrfsFs<FileDev> {
    let fs = BtrfsFs::open(FileDev::open_rw(img).unwrap()).unwrap();
    assert_eq!(fs.why_read_only(), None);
    fs
}
fn check(img: &Path) -> (bool, String) {
    run("btrfs", &["check", "--check-data-csum", img.to_str().unwrap()])
}
fn assert_clean(img: &Path, what: &str) {
    let (ok, text) = check(img);
    assert!(ok, "{what}: {text}");
}

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
}

/// Everything in a tree, as text; file contents as length and hash.
fn dump(fs: &mut dyn FileSystem) -> Vec<String> {
    let (mut out, mut todo) = (Vec::new(), vec![String::from("/")]);
    while let Some(d) = todo.pop() {
        for e in fs.read_dir(&d).unwrap() {
            let p = format!("{}/{}", d.trim_end_matches('/'), e.name);
            let mut data = vec![0; if e.kind == FileKind::File { e.size as usize } else { 0 }];
            if !data.is_empty() {
                assert_eq!(fs.read(&p, 0, &mut data), Ok(data.len()), "{p}");
            }
            // The RAM tree does not count a new entry as a change to its directory.
            let mtime = if e.kind == FileKind::Dir { 0 } else { e.mtime };
            out.push(format!("{p} {:?} {:o} {} {:?} {mtime} {:x}", e.kind, e.mode, e.size, e.target, loos_btrfs::crc32c(&data)));
            if e.kind == FileKind::Dir {
                todo.push(p);
            }
        }
    }
    out.sort();
    out
}

/// One random operation, the same on every file system given.
fn step(r: &mut Rng, all: &mut [&mut dyn FileSystem], big: u64) -> String {
    let names = ["a", "b", "c", "dir", "e with space", "ä"];
    let mut path = || (0..1 + r.below(3)).map(|_| format!("/{}", names[r.below(names.len() as u64) as usize])).collect::<String>();
    let (p, q) = (path(), path());
    let (op, at, len, seed) = (r.below(14), r.below(big), r.below(big), r.below(1 << 30));
    let what = format!("op {op} {p} {q} at {at} len {len}");
    let mut results = Vec::new();
    for fs in all.iter_mut() {
        results.push(match op {
            0 | 1 => fs.create_file(&p),
            2..=4 => fs.write(&p, at, &payload(seed, len as usize)),
            5 => fs.write(&p, at / 4096 * 4096, &payload(seed, (len / 4096 * 4096) as usize)),
            6 => fs.truncate(&p, at),
            7 | 8 => fs.mkdir(&p, 0o750),
            9 => fs.remove(&p, seed % 2 == 0),
            10 | 11 => fs.rename(&p, &q),
            12 => fs.symlink(&q, &p),
            _ => fs.chmod(&p, 0o600).and_then(|()| fs.set_mtime(&p, seed)),
        });
    }
    assert!(results.iter().all(|x| x.is_ok() == results[0].is_ok()), "{what}: {results:?}");
    what
}

#[test]
fn random_operations_match_a_ram_tree() {
    std::thread::scope(|s| {
        for seed in 0..6u64 {
            s.spawn(move || {
                let dir = Dir::new(&format!("random{seed}"));
                let img = loos_image(&dir, 200);
                let mut r = Rng::new(seed + 1);
                let (mut ram, mut fs) = (RamFs::new(), open(&img));
                for round in 0..12 {
                    for i in 0..60 {
                        let now = 1_700_000_000 + round * 100 + i;
                        ram.set_now(now);
                        fs.set_now(now);
                        let what = step(&mut r, &mut [&mut ram, &mut fs], 300_000);
                        if i % 10 == 0 {
                            assert_eq!(dump(&mut ram), dump(&mut fs), "seed {seed} round {round} step {i} {what}");
                        }
                    }
                    fs.flush().unwrap();
                    assert_eq!(fs.why_read_only(), None);
                    assert_clean(&img, &format!("seed {seed} round {round}"));
                    if round % 3 == 0 {
                        fs = open(&img);
                    }
                    assert_eq!(dump(&mut ram), dump(&mut fs), "seed {seed} round {round}");
                }
            });
        }
    });
}

#[test]
fn many_files_and_a_large_one() {
    let dir = Dir::new("many");
    let img = loos_image(&dir, 1000);
    let mut fs = open(&img);
    for d in 0..20 {
        fs.mkdir(&format!("/d{d}"), 0o755).unwrap();
        for f in 0..400 {
            let p = format!("/d{d}/a file with a name of some length {f}");
            fs.create_file(&p).unwrap();
            fs.write(&p, 0, p.as_bytes()).unwrap();
        }
    }
    // More than the first data chunk holds.
    let data = payload(7, 5_000_001);
    fs.create_file("/large").unwrap();
    for i in 0..60 {
        fs.write("/large", i * data.len() as u64, &data).unwrap();
    }
    fs.flush().unwrap();
    assert_clean(&img, "filled");
    let mut fs = open(&img);
    let mut got = vec![0; data.len()];
    for i in [0, 31, 59] {
        fs.read("/large", i * data.len() as u64, &mut got).unwrap();
        assert!(got == data, "part {i}");
    }
    for d in 0..20 {
        assert_eq!(fs.read_dir(&format!("/d{d}")).unwrap().len(), 400);
        if d % 2 == 0 {
            ops::remove_tree(&mut fs, &format!("/d{d}")).unwrap();
        }
    }
    let before = fs.space().unwrap().free;
    fs.remove("/large", false).unwrap();
    fs.flush().unwrap();
    assert!(fs.space().unwrap().free >= before + 300_000_000);
    assert_clean(&img, "emptied");
    // An independent reader finds the same bytes.
    let out = dir.file("restored");
    std::fs::create_dir(&out).unwrap();
    must("btrfs", &["restore", img.to_str().unwrap(), out.to_str().unwrap()]);
    for f in 0..400 {
        let p = format!("/d1/a file with a name of some length {f}");
        assert_eq!(std::fs::read_to_string(out.join(&p[1..])).unwrap(), p);
    }
}

#[test]
fn a_full_volume_says_so_and_recovers() {
    let dir = Dir::new("full");
    let img = loos_image(&dir, 160);
    let mut fs = open(&img);
    let data = payload(3, 1 << 20);
    for round in 0..3 {
        let mut n = 0;
        let e = loop {
            let p = format!("/f{n}");
            match fs.create_file(&p).and_then(|()| fs.write(&p, 0, &data)) {
                Ok(()) => n += 1,
                Err(e) => break e,
            }
        };
        assert_eq!((e, fs.why_read_only()), (VfsError::Fs(FsError::NoSpace), None));
        assert!(n >= 60, "{n} MiB fitted");
        // Small files until those do not fit either.
        let mut small = 0;
        while fs.create_file(&format!("/s{small}")).and_then(|()| fs.write(&format!("/s{small}"), 0, b"x")).is_ok() {
            small += 1;
        }
        fs.flush().unwrap();
        assert_clean(&img, "full");
        for i in 0..n {
            let mut b = vec![0; data.len()];
            fs.read(&format!("/f{i}"), 0, &mut b).unwrap();
            assert!(b == data, "round {round} file {i}");
        }
        for e in fs.read_dir("/").unwrap() {
            fs.remove(&format!("/{}", e.name), false).unwrap();
        }
        fs.flush().unwrap();
        assert_clean(&img, "emptied");
    }
    assert_eq!(fs.why_read_only(), None);
}

#[test]
fn links_whiteouts_and_marks() {
    let dir = Dir::new("marks");
    let img = loos_image(&dir, 200);
    let mut fs = open(&img);
    fs.create_file("/a").unwrap();
    fs.link("/a", "/b").unwrap();
    fs.write("/b", 0, b"both").unwrap();
    fs.remove("/a", false).unwrap();
    let mut b = [0; 4];
    assert_eq!((fs.read("/b", 0, &mut b), &b), (Ok(4), b"both"));
    fs.link("/b", "/a").unwrap();
    fs.rename("/a", "/b").unwrap(); // two names of one file: nothing happens
    assert!(fs.stat("/a").is_ok());
    // Names that share a hash bucket or a parent, up to where the record is full.
    let more = (0..400).take_while(|i| fs.link("/b", &format!("/link number {i}")).is_ok()).count();
    assert!(more > 100);
    fs.mkdir("/d", 0o755).unwrap();
    fs.set_whiteout("/d/gone", true).unwrap();
    assert!(fs.stat("/d/gone").is_err() && fs.read_dir("/d").unwrap().is_empty());
    fs.set_opaque("/d").unwrap();
    fs.flush().unwrap();
    let mut fs = open(&img);
    assert_eq!(fs.whiteouts("/d").unwrap(), ["gone"]);
    assert!(fs.is_opaque("/d").unwrap() && !fs.is_opaque("/").unwrap());
    fs.set_whiteout("/d/gone", false).unwrap();
    assert!(!fs.is_whiteout("/d/gone").unwrap());
    fs.flush().unwrap();
    assert_clean(&img, "marks");
}

#[test]
fn an_overlay_on_disk_keeps_its_state() {
    let image = || {
        let mut fs = RamFs::with_first_inode(1 << 40);
        for p in ["/a/b", "/a/c/dir", "/dir/a", "/b"] {
            fs.add_file(p, p.as_bytes(), 0o640);
        }
        fs
    };
    let dir = Dir::new("overlay");
    let img = loos_image(&dir, 200);
    let mut r = Rng::new(99);
    let mut plain = image();
    let mut over = Overlay::new(image(), open(&img));
    for i in 0..600 {
        let now = 1_700_000_000 + i;
        plain.set_now(now);
        over.set_now(now);
        let what = step(&mut r, &mut [&mut plain, &mut over], 9000);
        if i % 20 == 0 {
            over.flush().unwrap();
            assert_clean(&img, &what);
            over = Overlay::new(image(), open(&img));
        }
        let strip = |v: Vec<String>| v.into_iter().map(|l| l.rsplitn(3, ' ').skip(2).collect::<String>() + l.rsplit(' ').next().unwrap()).collect::<Vec<_>>();
        assert_eq!(strip(dump(&mut plain)), strip(dump(&mut over)), "step {i} {what}");
    }
}

#[test]
fn volumes_made_by_linux() {
    let dir = Dir::new("linux");
    let src = dir.file("src");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("small"), b"inline data").unwrap();
    std::fs::write(src.join("text"), "the same line again\n".repeat(30_000)).unwrap();
    std::fs::write(src.join("sub/random"), payload(5, 700_000)).unwrap();
    std::os::unix::fs::symlink("sub/random", src.join("link")).unwrap();
    let img = dir.file("img");
    for (features, compress) in [("^free-space-tree,^block-group-tree", "no"), ("^free-space-tree,^block-group-tree,^no-holes", "zlib")] {
        mkfs_btrfs(&img, 400, Some(&src), &["-d", "single", "-m", "single", "-O", features, "--compress", compress]);
        let mut fs = open(&img);
        let mut ram = RamFs::new();
        for p in ["/small", "/text", "/sub/random"] {
            let mut b = vec![0; fs.stat(p).unwrap().size as usize];
            fs.read(p, 0, &mut b).unwrap();
            assert!(b == std::fs::read(src.join(&p[1..])).unwrap(), "{p}");
            ram.add_file(p, &b, 0o644);
        }
        ram.add_symlink("/link", "sub/random");
        let mut r = Rng::new(5);
        for (p, at) in [("/small", 5), ("/text", 100_000), ("/text", 300_001), ("/sub/random", 4096), ("/small", 9000)] {
            for f in [&mut fs as &mut dyn FileSystem, &mut ram] {
                f.write(p, at, b"changed").unwrap();
            }
        }
        for f in [&mut fs as &mut dyn FileSystem, &mut ram] {
            f.truncate("/sub/random", 123_456).unwrap();
        }
        for _ in 0..200 {
            step(&mut r, &mut [&mut fs, &mut ram], 50_000);
        }
        fs.flush().unwrap();
        assert_clean(&img, features);
        let names = |v: Vec<String>| v.into_iter().map(|l| l.rsplit(' ').next().unwrap().to_owned() + l.split(' ').next().unwrap()).collect::<Vec<_>>();
        assert_eq!(names(dump(&mut open(&img))), names(dump(&mut ram)));
    }
    // Data that cannot be read (there is no zstd decoder) does not cost the rest.
    mkfs_btrfs(&img, 400, Some(&src), &["-d", "single", "-m", "single", "-O", "^free-space-tree,^block-group-tree", "--compress", "zstd"]);
    let mut fs = open(&img);
    assert_eq!(fs.write("/text", 5, b"x"), Err(VfsError::Unsupported));
    fs.truncate("/text", 0).unwrap();
    fs.write("/text", 5, b"x").unwrap();
    fs.flush().unwrap();
    assert_eq!((fs.why_read_only(), fs.stat("/text").unwrap().size), (None, 6));
    assert_clean(&img, "over zstd");
    // What the writer does not know is only read.
    for extra in [&["-d", "single", "-m", "dup"][..], &["-O", "free-space-tree", "-m", "single"]] {
        mkfs_btrfs(&img, 400, Some(&src), extra);
        let before = std::fs::read(&img).unwrap();
        let mut fs = BtrfsFs::open(FileDev::open_rw(&img).unwrap()).unwrap();
        assert!(fs.why_read_only().is_some());
        let mut b = [0; 11];
        assert_eq!((fs.read("/small", 0, &mut b), &b), (Ok(11), b"inline data"));
        assert_eq!(fs.write("/small", 0, b"x"), Err(VfsError::Fs(FsError::ReadOnly)));
        fs.flush().unwrap();
        drop(fs);
        assert!(before == std::fs::read(&img).unwrap(), "untouched");
    }
}

// ------------------------------------------------------------------------------------------------------ power cuts

enum Event {
    Write(u64, Vec<u8>),
    Flush,
}
/// Passes everything on and keeps a record.
struct Record {
    dev: FileDev,
    log: Vec<Event>,
    /// Fails every write from this one on.
    fail_at: usize,
}
struct Recorder {
    record: Arc<Mutex<Record>>,
    /// Commits may be written beside other work.
    beside: bool,
}
impl Recorder {
    fn new(img: &Path, beside: bool) -> Self {
        Recorder { record: Arc::new(Mutex::new(Record { dev: FileDev::open_rw(img).unwrap(), log: Vec::new(), fail_at: usize::MAX })), beside }
    }
}
impl Dev for Recorder {
    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> Result<(), DevError> {
        self.record.lock().unwrap().dev.read_at(at, buf)
    }
    fn write_at(&mut self, at: u64, buf: &[u8]) -> Result<(), DevError> {
        let mut r = self.record.lock().unwrap();
        if r.log.len() >= r.fail_at {
            return Err(DevError::Io);
        }
        r.log.push(Event::Write(at, buf.to_vec()));
        r.dev.write_at(at, buf)
    }
    fn flush(&mut self) -> Result<(), DevError> {
        self.record.lock().unwrap().log.push(Event::Flush);
        Ok(())
    }
    fn len(&self) -> u64 {
        self.record.lock().unwrap().dev.len()
    }
    fn handle(&self) -> Option<Box<dyn Dev + Send>> {
        self.beside.then(|| Box::new(Recorder { record: self.record.clone(), beside: true }) as _)
    }
}

#[test]
fn a_second_flush_waits_for_the_first_and_writes_nobody_ran_have_failed() {
    let dir = Dir::new("second");
    let img = loos_image(&dir, 200);
    let mut fs = BtrfsFs::open(Recorder::new(&img, true)).unwrap();
    fs.create_file("/a").unwrap();
    let first = fs.flush_begin().unwrap().unwrap();
    fs.create_file("/b").unwrap();
    let wait = fs.flush_begin().unwrap().unwrap();
    assert!(!wait.last, "it only waits");
    std::thread::scope(|s| {
        let waiting = s.spawn(move || (wait.run)());
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(!waiting.is_finished());
        (first.run)();
    });
    let second = fs.flush_begin().unwrap().unwrap();
    assert!(second.last);
    (second.run)();
    fs.flush_end().unwrap();
    assert!(fs.flush_begin().unwrap().is_none(), "nothing is left");
    assert_clean(&img, "two commits");
    assert!(open(&img).stat("/b").is_ok());
    fs.create_file("/c").unwrap();
    drop(fs.flush_begin().unwrap());
    assert!(fs.flush_end().is_err() && fs.why_read_only().is_some());
}

/// Does random work with commits. Returns the record and, for each commit, the record's length and the files. With
/// `beside`, the work goes on between the parts of a commit, and a tree in memory says what must be there.
fn worked(img: &Path, seed: u64, commits: usize, beside: bool) -> (Vec<Event>, Vec<(usize, Vec<String>)>) {
    let dev = Recorder::new(img, beside);
    let record = dev.record.clone();
    let mut fs = BtrfsFs::open(dev).unwrap();
    let mut ram = RamFs::new();
    let mut r = Rng::new(seed);
    let mut states = vec![(0, dump(&mut fs))];
    for c in 0..commits {
        let mut work = |fs: &mut BtrfsFs<Recorder>, r: &mut Rng, most: u64| {
            for i in 0..1 + r.below(most) {
                let now = 1_700_000_000 + 100 * c as u64 + i;
                fs.set_now(now);
                ram.set_now(now);
                step(r, &mut [&mut ram, fs], 120_000);
            }
            dump(fs) == dump(&mut ram)
        };
        assert!(work(&mut fs, &mut r, 12));
        if beside {
            let state = dump(&mut fs);
            if let Some(f) = fs.flush_begin().unwrap() {
                assert!(f.last);
                assert!(work(&mut fs, &mut r, 8), "commit {c}: with nothing of it on the disk yet");
                (f.run)();
                assert!(work(&mut fs, &mut r, 4), "commit {c}: written, not taken in");
                states.push((record.lock().unwrap().log.len(), state));
                fs.flush_end().unwrap();
                assert!(work(&mut fs, &mut r, 4), "commit {c}: after it");
            }
        } else {
            fs.flush().unwrap();
            let state = dump(&mut fs);
            states.push((record.lock().unwrap().log.len(), state));
        }
        assert_eq!(fs.why_read_only(), None);
    }
    drop(fs);
    let log = std::mem::take(&mut record.lock().unwrap().log);
    (log, states)
}

const CUTS: u64 = 1000;
const THREADS: u64 = 6;

#[test]
fn power_cuts_leave_a_committed_state() {
    cut_power("cuts", false);
}
#[test]
fn power_cuts_leave_a_committed_state_with_work_beside_the_commits() {
    cut_power("cuts-beside", true);
}

fn cut_power(name: &str, beside: bool) {
    let dir = Dir::new(name);
    let base = loos_image(&dir, 200);
    let work = dir.file("work");
    must("cp", &["--sparse=always", base.to_str().unwrap(), work.to_str().unwrap()]);
    let (log, states) = worked(&work, 77, 150, beside);
    let (dir, log, states) = (&dir, &log, &states);
    let mut mid_commit = 0;
    std::thread::scope(|s| {
        let threads: Vec<_> = (0..THREADS)
            .map(|t| {
                let img = dir.file(&format!("cut{t}"));
                must("cp", &["--sparse=always", dir.file("img").to_str().unwrap(), img.to_str().unwrap()]);
                s.spawn(move || {
                    let mut r = Rng::new(1000 + t);
                    let disk = std::fs::OpenOptions::new().read(true).write(true).open(&img).unwrap();
                    let (mut done, mut newer) = (0, 0);
                    for c in (t..CUTS).step_by(THREADS as usize) {
                        let cut = (log.len() as u64 * c / CUTS + r.below(log.len() as u64 / CUTS + 1)).min(log.len() as u64) as usize;
                        // What was flushed is on the disk.
                        let flushed = log[..cut].iter().rposition(|e| matches!(e, Event::Flush)).map_or(0, |i| i + 1);
                        for e in &log[done.min(flushed)..flushed] {
                            if let Event::Write(at, d) = e {
                                disk.write_all_at(d, *at).unwrap();
                            }
                        }
                        done = done.max(flushed);
                        // Of the rest any part may be, in any order. In one case of four single 512-byte sectors.
                        let torn = c % 4 == 3;
                        let unit = if torn { 512 } else { 4096 };
                        let share = r.below(5);
                        let mut late: Vec<(u64, &[u8])> = Vec::new();
                        for e in &log[done..cut.max(done)] {
                            if let Event::Write(at, d) = e {
                                late.extend(d.chunks(unit).enumerate().map(|(i, b)| (at + (i * unit) as u64, b)));
                            }
                        }
                        late.retain(|_| r.below(4) < share);
                        for i in (1..late.len()).rev() {
                            late.swap(i, r.below(i as u64 + 1) as usize);
                        }
                        let mut undo = Vec::new();
                        for (at, d) in &late {
                            let mut old = vec![0; d.len()];
                            disk.read_exact_at(&mut old, *at).unwrap();
                            undo.push((*at, old));
                            disk.write_all_at(d, *at).unwrap();
                        }
                        let what = format!("cut {cut} of {}, flushed {flushed}, {} late, torn {torn}", log.len(), late.len());
                        if !torn {
                            assert_clean(&img, &what);
                        }
                        let last = states.iter().rposition(|s| s.0 <= cut).unwrap();
                        let state = dump(&mut open(&img));
                        let next = states.get(last + 1);
                        if state != states[last].1 {
                            assert!(next.is_some_and(|n| n.1 == state), "{what}: neither the last state nor the next");
                            newer += 1;
                        }
                        if c % 10 == 3 {
                            // And it can go on from there.
                            let copy = dir.file(&format!("on{t}"));
                            must("cp", &["--sparse=always", img.to_str().unwrap(), copy.to_str().unwrap()]);
                            let mut fs = open(&copy);
                            for _ in 0..5 {
                                step(&mut r, &mut [&mut fs], 60_000);
                            }
                            fs.create_file("/went on").unwrap();
                            fs.flush().unwrap();
                            assert_clean(&copy, &what);
                        }
                        for (at, old) in undo.into_iter().rev() {
                            disk.write_all_at(&old, at).unwrap();
                        }
                    }
                    newer
                })
            })
            .collect();
        for t in threads {
            mid_commit += t.join().unwrap();
        }
    });
    println!("{} writes and flushes, {} commits, {CUTS} cuts, {mid_commit} with the new state before its commit returned", log.len(), states.len() - 1);
}

#[test]
fn a_failing_disk_makes_it_read_only() {
    let dir = Dir::new("failing");
    let img = loos_image(&dir, 200);
    for (fail_at, beside) in [0, 1, 2, 3, 5, 8].into_iter().flat_map(|n| [(n, false), (n, true)]) {
        let dev = Recorder::new(&img, beside);
        let record = dev.record.clone();
        let mut fs = BtrfsFs::open(dev).unwrap();
        let _ = fs.create_file("/kept");
        fs.flush().unwrap();
        let before = dump(&mut fs);
        {
            let mut r = record.lock().unwrap();
            r.fail_at = r.log.len() + fail_at;
        }
        fs.write("/kept", 0, &payload(1, 100_000)).unwrap();
        let failed = if beside {
            let f = fs.flush_begin().unwrap().unwrap();
            fs.create_file("/meanwhile").unwrap();
            (f.run)();
            fs.flush_end().is_err()
        } else {
            fs.flush().is_err()
        };
        assert_eq!(failed, fs.why_read_only().is_some());
        assert_eq!(fs.create_file("/more").is_err(), failed);
        if failed {
            assert!(dump(&mut fs) == before, "what is on the disk can still be read");
        }
        drop(fs);
        assert_clean(&img, "after an I/O error");
        let mut fs = open(&img);
        let now = dump(&mut fs);
        assert!(now == before || fs.stat("/kept").unwrap().size == 100_000);
        fs.truncate("/kept", 0).unwrap();
        let _ = fs.remove("/more", false);
        fs.flush().unwrap();
    }
}

/// What Flatpak does to a disk: tens of thousands of files written under a passing name, given their size first, renamed into
/// place, some linked from a second place, while commits are written beside.
#[test]
fn a_repository_of_many_objects() {
    let dir = Dir::new("objects");
    let img = loos_image(&dir, 6000);
    let objects: usize = std::env::var("OBJECTS").ok().and_then(|n| n.parse().ok()).unwrap_or(4000);
    let mut fs = BtrfsFs::open(FileDev::open_rw(&img).unwrap()).unwrap();
    fs.on_trouble = Some(|why| eprintln!("trouble: {why}"));
    let mut r = Rng::new(std::env::var("SEED").ok().and_then(|n| n.parse().ok()).unwrap_or(7));
    for d in ["/t", "/o", "/c"] {
        fs.mkdir(d, 0o755).unwrap();
    }
    for i in 0..256 {
        fs.mkdir(&format!("/o/{i:02x}"), 0o755).unwrap();
    }
    let mut writing: Vec<std::thread::JoinHandle<()>> = Vec::new();
    let mut made: Vec<(String, usize, u64)> = Vec::new();
    for i in 0..objects {
        let size = match r.below(10) {
            0..=4 => r.below(3000),
            5..=7 => r.below(60_000),
            8 => r.below(400_000),
            _ => r.below(3_000_000),
        } as usize;
        let (tmp, name) = (format!("/t/{i}"), format!("/o/{:02x}/{:062x}.file", r.below(256), i));
        let data = payload(i as u64, size);
        let at = |what: &str, e: VfsError| -> ! { panic!("object {i} ({size} bytes): {what}: {e:?}") };
        fs.create_file(&tmp).unwrap_or_else(|e| at("create", e));
        if r.below(3) > 0 {
            fs.truncate(&tmp, size as u64).unwrap_or_else(|e| at("size", e));
        }
        for (n, c) in data.chunks(32 << 10).enumerate() {
            fs.write(&tmp, (n << 15) as u64, c).unwrap_or_else(|e| at("write", e));
        }
        fs.chmod(&tmp, 0o644).unwrap_or_else(|e| at("chmod", e));
        fs.set_mtime(&tmp, 0).unwrap_or_else(|e| at("time", e));
        fs.rename(&tmp, &name).unwrap_or_else(|e| at("rename", e));
        if r.below(4) == 0 {
            fs.link(&name, &format!("/c/{i}")).unwrap_or_else(|e| at("link", e));
        }
        made.push((name, size, i as u64));
        if r.below(40) == 0 && made.len() > 10 {
            let (gone, ..) = made.swap_remove(r.below(made.len() as u64) as usize);
            fs.remove(&gone, false).unwrap_or_else(|e| at("remove", e));
        }
        if r.below(100) == 0 {
            match fs.flush_begin().unwrap_or_else(|e| at("begin", e)) {
                Some(f) if f.last => writing.push(std::thread::spawn(f.run)),
                Some(f) => (f.run)(),
                None => {}
            }
        }
        if r.below(300) == 0 {
            writing.drain(..).for_each(|t| t.join().unwrap());
            fs.flush_end().unwrap_or_else(|e| at("end", e));
        }
    }
    writing.drain(..).for_each(|t| t.join().unwrap());
    fs.commit().unwrap();
    assert_eq!(fs.why_read_only(), None);
    for (name, size, seed) in made.iter().step_by(7) {
        let mut b = vec![0; *size];
        assert_eq!(fs.read(name, 0, &mut b).unwrap(), *size, "{name}");
        assert!(b == payload(*seed, *size), "{name}");
    }
    drop(fs);
    assert_clean(&img, "after the objects");
}
