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

fn body(version: &str, kernel: &[u8], path: &str) -> String {
    let hex: String = sha256(kernel).iter().map(|b| format!("{b:02x}")).collect();
    format!("loos-update 1\nversion {version}\nkernel {} {hex} {path}\nnotes hi there\n", kernel.len())
}

#[test]
fn only_the_release_key_is_trusted() {
    let (m, key) = signed(&body("1.2.3", b"kernel", "1.2.3/kernel.elf"));
    let r = open(&m, &key).unwrap();
    assert_eq!((r.version.as_str(), r.notes.as_str(), r.size), ("1.2.3", "hi there", 6));
    r.check(b"kernel").unwrap();
    assert_eq!(r.check(b"kerneL"), Err(Error::Mismatch));
    assert_eq!(open(&m, RELEASE_KEY), Err(Error::Signature), "someone else's key");
    let mut tampered = m.clone();
    let at = tampered.windows(5).position(|w| w == b"1.2.3").unwrap();
    tampered[at] = b'9';
    assert_eq!(open(&tampered, &key), Err(Error::Signature));
    assert_eq!(open(b"loos-update 1\nversion 9.0.0\n", &key), Err(Error::Format), "unsigned");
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
}

fn esp_image() -> Vec<u8> {
    let file = std::env::temp_dir().join(format!("loos-esp-{}-{:?}.img", std::process::id(), std::thread::current().id()));
    std::fs::File::create(&file).unwrap().set_len(64 << 20).unwrap();
    assert!(Command::new("mkfs.fat").args(["-F", "32"]).arg(&file).output().expect("mkfs.fat").status.success());
    let mut fat = Fat::mount(Ram(std::fs::read(&file).unwrap()), 0).unwrap();
    std::fs::remove_file(&file).unwrap();
    fat.mkdir("LOOS").unwrap();
    fat.write_file(KERNEL, &vec![1u8; 3 << 20]).unwrap();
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
    esp.stage(&new).unwrap();
    assert!(esp.staged());
    assert!(!esp.discard_failed(), "not tried yet");
    // The loader deletes TRY, the kernel fails, the next start finds the leftover.
    esp.remove(TRY).unwrap();
    assert!(esp.discard_failed());
    assert_eq!(esp.0.read_all(KERNEL).unwrap(), vec![1u8; 3 << 20]);
    // Twice in a row, so KERNEL.OLD gets replaced.
    for next in [new, vec![3u8; 2 << 20]] {
        esp.stage(&next).unwrap();
        esp.remove(TRY).unwrap();
        esp.commit().unwrap();
        assert_eq!(esp.0.read_all(KERNEL).unwrap(), next);
        assert!(esp.0.stat(NEW).is_err() && esp.0.stat(OLD).is_ok());
    }
    assert_eq!(esp.stage(&vec![0; 60 << 20]), Err(Error::Space));
    assert_eq!(esp.0.read_all(KERNEL).unwrap(), vec![3u8; 2 << 20]);
    esp.0.sync().unwrap();
    fsck(&esp.0.into_inner().0);
}
