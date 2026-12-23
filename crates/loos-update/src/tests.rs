//! The FAT tests format with `mkfs.fat` (dosfstools) and check the result with `fsck.fat`.
use super::*;
use std::process::Command;

struct Ram(Vec<u8>);
impl BlockDev for Ram {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> loos_fs::Result<()> {
        let at = offset as usize;
        buf.copy_from_slice(self.0.get(at..at + buf.len()).ok_or(loos_fs::FsError::Io)?);
        Ok(())
    }
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> loos_fs::Result<()> {
        let at = offset as usize;
        self.0.get_mut(at..at + buf.len()).ok_or(loos_fs::FsError::Io)?.copy_from_slice(buf);
        Ok(())
    }
    fn flush(&mut self) -> loos_fs::Result<()> {
        Ok(())
    }
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
}

/// A throw-away key pair signs through openssl, exactly as the release script does.
fn signed(body: &str) -> (Vec<u8>, Vec<u8>) {
    let dir = std::env::temp_dir().join(format!("loos-update-{}-{:?}", std::process::id(), std::thread::current().id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (key, msg) = (dir.join("key.pem"), dir.join("body"));
    let run = |args: &[&str]| {
        let o = Command::new("openssl").args(args).output().expect("openssl");
        assert!(o.status.success(), "openssl {args:?}");
        o.stdout
    };
    let (key, msg_s) = (key.to_str().unwrap().to_string(), msg.to_str().unwrap().to_string());
    run(&["ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", &key]);
    let public = run(&["ec", "-in", &key, "-pubout", "-outform", "DER"]);
    std::fs::write(&msg, body).unwrap();
    let sig = run(&["dgst", "-sha256", "-sign", &key, &msg_s]);
    std::fs::remove_dir_all(&dir).unwrap();
    let hex: String = sig.iter().map(|b| format!("{b:02x}")).collect();
    (format!("{body}sig {hex}\n").into_bytes(), public[public.len() - 65..].to_vec())
}

fn hex(data: &[u8]) -> String {
    sha256(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// A list with these files on the volume; the release file comes last.
fn list(version: &str, kernel: &[u8], path: &str, files: &[(&str, &[u8])]) -> String {
    let mut out = format!("loos-modules 1\nversion {version}\nkernel {} {} {path}\nnotes hi there\n", kernel.len(), hex(kernel));
    for (path, data) in files.iter().chain(&[(RELEASE_FILE, &b"abi=1"[..])]) {
        out += &format!("file {} {} {path}\n", data.len(), hex(data));
    }
    out
}
fn body(version: &str, kernel: &[u8], path: &str) -> String {
    list(version, kernel, path, &[("/modules/gui.lkm", b"gui")])
}

#[test]
fn only_the_release_key_is_trusted() {
    let (m, key) = signed(&body("1.2.3", b"kernel", "1.2.3/kernel.elf"));
    let r = open(&m, &key).unwrap();
    assert_eq!((r.version.as_str(), r.notes.as_str(), r.kernel.size), ("1.2.3", "hi there", 6));
    r.kernel.check(b"kernel").unwrap();
    assert_eq!(r.kernel.check(b"kerneL"), Err(Error::Mismatch));
    assert_eq!((r.files[0].0.as_str(), r.files[0].1.path.clone()), ("/modules/gui.lkm", format!("files/{}", hex(b"gui"))));
    assert_eq!(open(&m, RELEASE_KEY), Err(Error::Signature), "someone else's key");
    let mut tampered = m.clone();
    let at = tampered.windows(5).position(|w| w == b"1.2.3").unwrap();
    tampered[at] = b'9';
    assert_eq!(open(&tampered, &key), Err(Error::Signature));
    assert_eq!(open(b"loos-modules 1\nversion 9.0.0\n", &key), Err(Error::Format), "unsigned");
    let (m, key) = signed(&body("1.2.3", b"k", "k").replace(RELEASE_FILE, "/modules/other.lkm"));
    assert_eq!(open(&m, &key), Err(Error::Format), "a set of files without its release file is not complete");
}

#[test]
fn versions_only_move_forward_and_paths_stay_inside() {
    let (m, key) = signed(&body("0.10.0", b"k", "a"));
    let r = open(&m, &key).unwrap();
    assert!(r.newer_than("0.9.9") && !r.newer_than("0.10.0") && !r.newer_than("1.0.0") && !r.newer_than("junk"));
    for bad in ["/etc/x", "../x", "http://evil/x"] {
        let (m, key) = signed(&body("1.0.0", b"k", bad));
        assert_eq!(open(&m, &key), Err(Error::Format), "{bad}");
    }
    for bad in ["/home/user/x", "/modules/../home/user/x", "/modules/", "/modules//x", "modules/x", "/system/files/./x", "/system/next/x", "/system/release/x"] {
        let (m, key) = signed(&list("1.0.0", b"k", "k", &[(bad, b"x")]));
        assert_eq!(open(&m, &key), Err(Error::Format), "{bad}");
    }
    let (m, key) = signed(&list("1.0.0", b"k", "k", &[("/system/files/home/user/A file.txt", b"x")]));
    assert_eq!(open(&m, &key).unwrap().files[0].0, "/system/files/home/user/A file.txt");
}

#[test]
fn only_what_differs_is_a_change() {
    let text = list("1.0.0", b"kernel", "k", &[("/drivers/nvme.lkm", b"nvme"), ("/modules/gui.lkm", b"gui")]);
    let extra = format!("bridge {}\nloader 6 {} l\nfile ", hex(b"bridge"), hex(b"loader"));
    let (m, key) = signed(&text.replacen("file ", &extra, 1));
    let r = open(&m, &key).unwrap();
    let state = |kernel: &[u8], loader: Option<&[u8]>, esp_nvme: &[u8], files: &[(&str, &[u8])]| Installed {
        kernel: Some(sha256(kernel)),
        loader: loader.map(sha256),
        boot: vec![("nvme".into(), sha256(esp_nvme))],
        files: files.iter().map(|(p, d)| (p.to_string(), sha256(d))).collect(),
    };
    let all: [(&str, &[u8]); 4] = [("/modules/gui.lkm", b"gui"), ("/drivers/nvme.lkm", b"nvme"), (RELEASE_FILE, b"abi=1"), ("/modules/mine.lkm", b"the user's own")];
    // The kernel of a system that came from before modules has another hash and is the same.
    for kernel in [&b"kernel"[..], b"bridge"] {
        assert!(r.compare(&state(kernel, Some(b"loader"), b"nvme", &all)).none());
    }
    assert!(r.compare(&state(b"kernel", None, b"nvme", &all)).none(), "another system's loader is left alone");
    let c = r.compare(&state(b"old", Some(b"old"), b"cut", &[all[1], all[2], ("/modules/gui.lkm", b"guj")]));
    assert_eq!(c, Changes { kernel: true, loader: true, files: vec![1], boot: vec!["nvme".into()] });
    assert_eq!(r.bytes(&c), 6 + 6 + 3);
    let c = r.compare(&Installed::default());
    assert_eq!((c.kernel, c.loader, c.files.len()), (true, false, 3), "a missing file differs");
}

/// The boot modules of the kernel whose bytes are `version`.
fn modules(version: u8) -> Vec<BootModule> {
    [("btrfs", 9000), ("nvme", 700)].map(|(n, len)| (n.into(), vec![version; len])).into()
}

fn esp_image() -> Vec<u8> {
    let file = std::env::temp_dir().join(format!("loos-esp-{}-{:?}.img", std::process::id(), std::thread::current().id()));
    std::fs::File::create(&file).unwrap().set_len(64 << 20).unwrap();
    assert!(Command::new("mkfs.fat").args(["-F", "32"]).arg(&file).output().expect("mkfs.fat").status.success());
    let mut fat = Fat::mount(Ram(std::fs::read(&file).unwrap()), 0).unwrap();
    std::fs::remove_file(&file).unwrap();
    fat.mkdir("LOOS").unwrap();
    fat.write_file(KERNEL, &vec![1u8; 3 << 20]).unwrap();
    for (n, m) in modules(1) {
        fat.write_file(&format!("LOOS/{}.LKM", n.to_uppercase()), &m).unwrap();
    }
    fat.sync().unwrap();
    fat.into_inner().0
}

fn fsck(image: &[u8]) {
    let file = std::env::temp_dir().join(format!("loos-fsck-{}-{:?}.img", std::process::id(), std::thread::current().id()));
    std::fs::write(&file, image).unwrap();
    let o = Command::new("fsck.fat").arg("-n").arg(&file).output().expect("fsck.fat");
    std::fs::remove_file(&file).unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
}

#[test]
fn stage_commit_and_rollback() {
    let new = vec![2u8; 4 << 20];
    let mut esp = Esp::mount(Ram(esp_image()), 0).unwrap();
    esp.stage(&new, None, &modules(2)).unwrap();
    assert!(esp.staged());
    assert!(!esp.discard_failed(), "not tried yet");
    // The loader deletes TRY, the kernel fails, the next start finds the leftover.
    esp.remove(TRY).unwrap();
    assert!(esp.discard_failed());
    assert_eq!(esp.0.read_all(KERNEL).unwrap(), vec![1u8; 3 << 20]);
    assert!(esp.0.stat("LOOS/BTRFS.NEW").is_err());
    // Twice in a row, so KERNEL.OLD gets replaced.
    for next in [new, vec![3u8; 2 << 20]] {
        esp.stage(&next, None, &modules(next[0])).unwrap();
        esp.remove(TRY).unwrap();
        esp.commit(true).unwrap();
        assert_eq!(esp.0.read_all(KERNEL).unwrap(), next);
        assert!(esp.0.stat(NEW).is_err() && esp.0.stat(OLD).is_ok());
        assert_eq!((esp.0.read_all("LOOS/BTRFS.LKM").unwrap()[0], esp.previous_modules().unwrap()), (next[0], modules(next[0] - 1)));
    }
    assert_eq!(esp.stage(&vec![0; 60 << 20], None, &[]), Err(Error::Space));
    assert_eq!(esp.0.read_all(KERNEL).unwrap(), vec![3u8; 2 << 20]);
    esp.0.sync().unwrap();
    fsck(&esp.0.into_inner().0);
}

#[test]
fn a_new_loader_goes_in_only_when_told_and_only_over_ours() {
    let ours = [&[b'M'; 5000][..], LOADER_MARK].concat();
    let next = [&[b'N'; 9000][..], LOADER_MARK].concat();
    let mut esp = Esp::mount(Ram(esp_image()), 0).unwrap();
    esp.0.mkdir("EFI").unwrap();
    esp.0.mkdir("EFI/BOOT").unwrap();
    esp.0.write_file(LOADER, b"another system's loader").unwrap();
    let hashed = |esp: &mut Esp<Ram>| {
        let mut i = Installed::default();
        esp.hash(&mut i).unwrap();
        i
    };
    assert_eq!(hashed(&mut esp).loader, None);
    assert_eq!(esp.adopt(&next, &modules(1), true), Err(Error::Loader));
    esp.0.write_file(LOADER, &ours).unwrap();
    let now = hashed(&mut esp);
    assert_eq!((now.loader, now.kernel, now.boot.len()), (Some(sha256(&ours)), Some(sha256(&vec![1; 3 << 20])), 2));
    for (go, want) in [(false, &ours), (true, &next)] {
        esp.stage(&[2; 100], Some(&next), &[]).unwrap();
        esp.remove(TRY).unwrap();
        esp.commit(go).unwrap();
        assert_eq!(&esp.0.read_all(LOADER).unwrap(), want);
        assert!(esp.0.stat(LOADER_NEW).is_err());
    }
    esp.stage(&[3; 100], Some(&ours), &[]).unwrap();
    esp.remove(TRY).unwrap();
    assert!(esp.discard_failed() && esp.0.stat(LOADER_NEW).is_err());
    assert_eq!(esp.0.read_all(LOADER).unwrap(), next);
    esp.0.sync().unwrap();
    fsck(&esp.0.into_inner().0);
}

/// A disk that loses power after `left` more sectors have been written (the write then tears between sectors).
struct Cut {
    data: Vec<u8>,
    left: usize,
}
impl BlockDev for Cut {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> loos_fs::Result<()> {
        buf.copy_from_slice(&self.data[offset as usize..][..buf.len()]);
        Ok(())
    }
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> loos_fs::Result<()> {
        for (i, sector) in buf.chunks(512).enumerate() {
            if self.left == 0 {
                return Err(loos_fs::FsError::Io);
            }
            self.left -= 1;
            self.data[offset as usize + i * 512..][..sector.len()].copy_from_slice(sector);
        }
        Ok(())
    }
    fn flush(&mut self) -> loos_fs::Result<()> {
        Ok(())
    }
    fn len(&self) -> u64 {
        self.data.len() as u64
    }
}

/// A volume small enough to try every power cut on.
fn small_image(fill: impl FnOnce(&mut Fat<Ram>)) -> Vec<u8> {
    let file = std::env::temp_dir().join(format!("loos-cut-{}-{:?}.img", std::process::id(), std::thread::current().id()));
    std::fs::File::create(&file).unwrap().set_len(9 << 20).unwrap();
    assert!(Command::new("mkfs.fat").args(["-F", "16", "-s", "4"]).arg(&file).output().expect("mkfs.fat").status.success());
    let mut fat = Fat::mount(Ram(std::fs::read(&file).unwrap()), 0).unwrap();
    std::fs::remove_file(&file).unwrap();
    for d in ["LOOS", "EFI", "EFI/BOOT"] {
        fat.mkdir(d).unwrap();
    }
    fill(&mut fat);
    fat.sync().unwrap();
    fat.into_inner().0
}

/// Power fails after every single sector an update writes: the loader is always the old or the new one, a kernel it
/// would boot is always whole, and the next update still works.
#[test]
fn a_power_cut_at_any_write_leaves_a_bootable_system() {
    let loader = |b: u8| [&vec![b; 9000][..], LOADER_MARK].concat();
    let (old_k, new_k, old_l, new_l) = (vec![1u8; 70_000], vec![2u8; 90_000], loader(b'M'), loader(b'N'));
    let start = small_image(|fat| {
        fat.write_file(KERNEL, &old_k).unwrap();
        for (n, m) in modules(1) {
            fat.write_file(&format!("LOOS/{}.LKM", n.to_uppercase()), &m).unwrap();
        }
        fat.write_file(LOADER, &old_l).unwrap();
    });
    for left in 0.. {
        let mut esp = Esp::mount(Cut { data: start.clone(), left }, 0).unwrap();
        let done = esp.stage(&new_k, Some(&new_l), &modules(2)).and_then(|()| esp.remove(TRY)).and_then(|()| esp.commit(true)).is_ok();
        let data = esp.0.into_inner().data;
        let mut fat = Fat::mount(Ram(data.clone()), 0).unwrap();
        let l = fat.read_all(LOADER).unwrap();
        assert!(l == old_l || l == new_l, "loader broken after {left} sectors");
        let k = fat.read_all(KERNEL).or_else(|_| fat.read_all(OLD)).unwrap();
        assert!(k == old_k || k == new_k, "kernel broken after {left} sectors");
        for (n, m) in modules(k[0]) {
            let any = ["LKM", "NEW", "OLD"].iter().any(|e| fat.read_all(&format!("LOOS/{}.{e}", n.to_uppercase())).is_ok_and(|f| f == m));
            assert!(any, "kernel {} has no {n} after {left} sectors", k[0]);
        }
        let mut esp = Esp::mount(Ram(data), 0).unwrap();
        esp.stage(&new_k, Some(&new_l), &modules(2)).unwrap_or_else(|e| panic!("no further update after {left} sectors: {e:?}"));
        esp.remove(TRY).unwrap();
        esp.commit(true).unwrap();
        assert!(esp.0.read_all(KERNEL).unwrap() == new_k && esp.0.read_all(LOADER).unwrap() == new_l);
        assert!(k == esp.0.read_all(OLD).unwrap() || esp.0.read_all(OLD).unwrap() == new_k, "shared clusters after {left} sectors");
        if done {
            break;
        }
    }
}

/// A boot partition from before modules becomes one with them. Power fails after every single sector: what the loader
/// would do next always works, and the next start finishes the job.
#[test]
fn an_old_boot_partition_gets_modules_and_survives_power_cuts() {
    let loader = |b: u8| [&vec![b; 9000][..], LOADER_MARK].concat();
    let (old_l, new_l) = (loader(b'M'), loader(b'N'));
    let old_cfg = "kernel=\\LOOS\\KERNEL.ELF\nmodule=config:\\LOOS\\CONFIG.BIN\ncmdline=video=1280x720\n";
    let new_cfg = format!("{old_cfg}module=btrfs.lkm:\\LOOS\\BTRFS.LKM\nmodule=nvme.lkm:\\LOOS\\NVME.LKM\n");
    let start = small_image(|fat| {
        fat.write_file(LOADER, &old_l).unwrap();
        fat.write_file(BOOT_CFG, old_cfg.as_bytes()).unwrap();
        fat.write_file(KERNEL, &[2; 5000]).unwrap();
        fat.write_file(OLD, &[1; 5000]).unwrap();
    });
    for left in 0.. {
        let mut esp = Esp::mount(Cut { data: start.clone(), left }, 0).unwrap();
        let done = esp.adopt(&new_l, &modules(2), true);
        let data = esp.0.into_inner().data;
        let mut fat = Fat::mount(Ram(data.clone()), 0).unwrap();
        let (l, cfg) = (fat.read_all(LOADER).unwrap(), fat.read_all(BOOT_CFG).unwrap());
        assert!(l == old_l || l == new_l, "loader broken after {left} sectors");
        if cfg != old_cfg.as_bytes() {
            assert!(cfg == new_cfg.as_bytes() && l == new_l, "BOOT.CFG broken after {left} sectors");
            for (n, m) in modules(2) {
                assert_eq!(fat.read_all(&format!("LOOS/{}.LKM", n.to_uppercase())).unwrap(), m);
            }
        }
        assert_eq!((fat.read_all(KERNEL).unwrap(), fat.read_all(OLD).unwrap()), (vec![2; 5000], vec![1; 5000]));
        let mut esp = Esp::mount(Ram(data), 0).unwrap();
        esp.adopt(&new_l, &modules(2), true).unwrap();
        assert!(esp.0.read_all(BOOT_CFG).unwrap() == new_cfg.as_bytes() && esp.0.read_all(LOADER).unwrap() == new_l);
        assert_eq!(esp.adopt(&new_l, &modules(2), true), Ok(false), "nothing is left to do");
        // Later the loader is only replaced by an update that tried it.
        assert_eq!(esp.adopt(&old_l, &modules(3), false), Ok(false));
        assert_eq!((esp.0.read_all(LOADER).unwrap(), esp.0.read_all("LOOS/NVME.LKM").unwrap()[0]), (new_l.clone(), 2));
        if done.is_ok() {
            assert_eq!(done, Ok(true));
            fsck(&esp.0.into_inner().0);
            break;
        }
    }
    // Resetting the boot options of a partition without modules does not ask the loader for them.
    let mut esp = Esp::mount(Ram(start), 0).unwrap();
    esp.0.write_file(CONFIG, &[0; CONFIG_BYTES]).unwrap();
    esp.write_boot_cfg(new_cfg.as_bytes()).unwrap();
    assert_eq!(esp.0.read_all(BOOT_CFG).unwrap(), old_cfg.as_bytes());
}

#[test]
fn recovery_repairs_what_is_broken() {
    let kernel = |b: u8| [b"\x7fELF".to_vec(), vec![b; 1000]].concat();
    let mut esp = Esp::open(Ram(esp_image()), 0).unwrap();
    esp.0.write_file(KERNEL, b"cut off").unwrap();
    esp.0.write_file(OLD, &kernel(1)).unwrap();
    esp.0.write_file(TRY, b"1").unwrap();
    esp.0.write_file(NEW, b"half").unwrap();
    let h = esp.health();
    assert!(!h.kernel && h.previous && !h.loader && h.pending);
    // A broken kernel is not kept in place of the good previous one.
    esp.install_kernel(&kernel(2), &modules(2)).unwrap();
    assert_eq!(esp.previous_kernel().unwrap(), kernel(1));
    assert!(esp.health().kernel && !esp.health().pending);
    let old = esp.previous_kernel().unwrap();
    esp.install_kernel(&old, &modules(1)).unwrap();
    assert_eq!((esp.0.read_all(KERNEL).unwrap(), esp.previous_kernel().unwrap()), (kernel(1), kernel(2)));
    for loader in [b"MZ first".as_slice(), b"MZ second"] {
        esp.install_loader(loader).unwrap();
        assert_eq!(esp.0.read_all(LOADER).unwrap(), loader);
    }
    esp.0.write_file(CONFIG, &[7; CONFIG_BYTES]).unwrap();
    esp.reset_settings().unwrap();
    let c = esp.0.read_all(CONFIG).unwrap();
    assert!(c[..2048] == [7; 2048] && c[2048..] == [0; 2048]);
    esp.write_boot_cfg(b"kernel=x\n").unwrap();
    assert!(esp.health().boot_cfg);
    esp.0.sync().unwrap();
    fsck(&esp.0.into_inner().0);
}
