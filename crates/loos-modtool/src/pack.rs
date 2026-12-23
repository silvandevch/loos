//! The volume a system is installed from, and live media run from: the modules in their folders, `/system/release`, and
//! the standard files under `/system/files`.
use crate::{read, write, Result};
use loos_btrfs_ops::dev::FileDev;
use loos_btrfs_ops::mkfs::{self, Params};
use loos_btrfs_ops::rwfs::BtrfsFs;
use loos_security::hash::sha256;
use loos_vfs::{ops, FileSystem, RamFs};
use std::fs::File;
use std::path::Path;

/// Size of the live volume. Only what it holds is in the image.
const BYTES: u64 = 1 << 30;
const PAGE: usize = 4096;

fn put(fs: &mut dyn FileSystem, path: &str, data: &[u8]) -> Result<()> {
    let dir = path.rsplit_once('/').map_or("", |p| p.0);
    let r = ops::make_dirs(fs, if dir.is_empty() { "/" } else { dir }).and_then(|()| fs.create_file(path)).and_then(|()| fs.write(path, 0, data));
    r.map_err(|e| format!("{path}: {e}"))
}

pub fn pack(out: &Path) -> Result<()> {
    let list = String::from_utf8(read(&out.join("modules.txt"))?).map_err(|e| e.to_string())?;
    let abi = String::from_utf8(read(&out.join("abi.txt"))?).map_err(|e| e.to_string())?;
    let mut files = Vec::new();
    for l in list.lines() {
        let mut w = l.split(' ');
        let (Some(name), Some(kind)) = (w.next(), w.next()) else { continue };
        if kind == "sample" {
            continue;
        }
        let dir = if kind == "driver" { "drivers" } else { "modules" };
        files.push((format!("/{dir}/{name}.lkm"), read(&out.join(format!("modules/{name}.lkm")))?));
    }
    let mut skel = RamFs::new();
    loos_shell::desktop::standard_files(&mut skel);
    files.extend(skel.files().map(|(p, d)| (format!("/system/files{p}"), d.to_vec())));
    // Identifies this set: a volume with another one is brought up to date from live media.
    let all: Vec<u8> = files.iter().flat_map(|(p, d)| [sha256(p.as_bytes()), sha256(d)].concat()).collect();
    let build: String = sha256(&all)[..8].iter().map(|b| format!("{b:02x}")).collect();
    let version = std::env::var("LOOS_VERSION").unwrap_or_else(|_| env!("CARGO_PKG_VERSION").into());
    let own: String = files.iter().map(|(p, _)| format!("file={p}\n")).collect();
    files.push(("/system/release".into(), format!("version={version}\nabi={abi}\nbuild={build}\n{own}").into_bytes()));

    // For the release's signed list (server/release.py): size, hash and place of every file, and the files by their hash.
    let by_hash = out.join("files");
    let _ = std::fs::remove_dir_all(&by_hash);
    std::fs::create_dir_all(&by_hash).map_err(|e| format!("{}: {e}", by_hash.display()))?;
    let mut list = String::new();
    for (path, data) in &files {
        let hash: String = sha256(data).iter().map(|b| format!("{b:02x}")).collect();
        list += &format!("{} {hash} {path}\n", data.len());
        write(&by_hash.join(hash), data)?;
    }
    write(&out.join("files.txt"), list.as_bytes())?;

    let image = out.join("root.btrfs");
    let _ = std::fs::remove_file(&image);
    File::create(&image).and_then(|f| f.set_len(BYTES)).map_err(|e| format!("{}: {e}", image.display()))?;
    // The volume is the same for the same contents.
    let id: [u8; 16] = sha256(&all)[16..].try_into().map_err(|_| "digest")?;
    mkfs(&image, &id.iter().map(|b| format!("{b:02x}")).collect::<String>())?;
    let mut fs = BtrfsFs::open(FileDev::open_rw(&image).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    for (path, data) in &files {
        put(&mut fs, path, data)?;
    }
    fs.flush().map_err(|e| e.to_string())?;
    drop(fs);
    write(&out.join("root.img"), &sparse(&read(&image)?))?;
    std::fs::remove_file(&image).map_err(|e| e.to_string())
}

/// What a bridge kernel carries (`boot/build-bridge.sh`): the kernel modules for reaching the root volume, the volume's
/// image and the boot loader. Read by `crates/kffi/src/conf.rs`: for each file its name (16 bytes), size, packed size
/// (u64), then the zlib data, padded to 8 bytes.
pub fn bridge(out: &Path, loader: &Path) -> Result<()> {
    let boot = String::from_utf8(read(&out.join("boot.modules"))?).map_err(|e| e.to_string())?;
    let mut files: Vec<(&str, Vec<u8>)> = boot.lines().filter_map(|l| l.split_once('=')).map(|(name, path)| Ok((name, read(Path::new(path))?))).collect::<Result<_>>()?;
    files.push(("root", read(&out.join("root.img"))?));
    files.push(("efi", read(loader)?));
    let mut all = Vec::new();
    for (name, data) in &files {
        let packed = miniz_oxide::deflate::compress_to_vec_zlib(data, 9);
        let mut head = [0; 32];
        head.get_mut(..name.len()).filter(|_| name.len() < 16).ok_or("the name is too long")?.copy_from_slice(name.as_bytes());
        head[16..24].copy_from_slice(&(data.len() as u64).to_le_bytes());
        head[24..].copy_from_slice(&(packed.len() as u64).to_le_bytes());
        all.extend(head);
        all.extend(&packed);
        all.resize(all.len().next_multiple_of(8), 0);
    }
    write(&out.join("bridge.bin"), &all)
}

/// Puts a file on the btrfs volume in `image` (tests).
pub fn put_file(image: &Path, path: &str, from: &Path) -> Result<()> {
    let mut fs = BtrfsFs::open(FileDev::open_rw(image).map_err(|e| e.to_string())?).map_err(|e| format!("{}: {e}", image.display()))?;
    put(&mut fs, path, &read(from)?)?;
    fs.flush().map_err(|e| e.to_string())
}

/// The format of `crates/kffi/src/ramdisk.rs`.
fn sparse(volume: &[u8]) -> Vec<u8> {
    let zero = [0; PAGE];
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (i, _) in volume.chunks_exact(PAGE).enumerate().filter(|(_, p)| **p != zero) {
        match runs.last_mut() {
            Some((at, n)) if *at + *n == i * PAGE => *n += PAGE,
            _ => runs.push((i * PAGE, PAGE)),
        }
    }
    let mut out = b"LOOSROOT".to_vec();
    let numbers = [volume.len(), runs.len()].into_iter().chain(runs.iter().flat_map(|r| [r.0, r.1]));
    numbers.for_each(|n| out.extend((n as u64).to_le_bytes()));
    runs.iter().for_each(|&(at, n)| out.extend(&volume[at..at + n]));
    out
}

/// Formats an existing file; the other ids only have to differ from the volume's.
pub fn mkfs(image: &Path, uuid: &str) -> Result<()> {
    let digits: Vec<u8> = uuid.chars().filter_map(|c| c.to_digit(16)).map(|d| d as u8).collect();
    let fsid: [u8; 16] = digits.chunks_exact(2).map(|d| d[0] << 4 | d[1]).collect::<Vec<_>>().try_into().map_err(|_| "a UUID has 32 hex digits")?;
    let other = |x: u8| fsid.map(|b| b ^ x);
    let mut dev = FileDev::open_rw(image).map_err(|e| format!("{}: {e}", image.display()))?;
    let time = 1_700_000_000;
    mkfs::format(&mut dev, &Params { label: "LoOS", fsid, device: other(0x11), chunk_tree: other(0x22), subvolume: other(0x44), time }).map_err(|e| format!("{}: {e}", image.display()))
}
