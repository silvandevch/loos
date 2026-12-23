//! The modular kernel's acceptance tests, in QEMU:
//!
//! ```text
//! loos-boottest BUILD_DIR WORK_DIR [case...]     (boot/modules_test.sh builds and runs it)
//! ```
//! `BUILD_DIR` is what `boot/bios/build.sh` made. Each case boots its own images in `WORK_DIR`, at the same time as the
//! others, and leaves the console output there as `<case>*.log`.
mod machine;

use machine::{run, Machine, Result, PROMPT};
use loos_security::test_signing::{sign_test_image, sign_untrusted_test_image};
use std::path::{Path, PathBuf};
use std::process::Command;

struct Bench {
    build: PathBuf,
    work: PathBuf,
    root: PathBuf,
}

/// The data volume's UUID, for `loos.data=`.
const UUID: &str = "10057e57000000000000000000000001";
const READY: &str = "LoOS kernel: ready";

impl Bench {
    fn tool(&self, args: &[&str]) -> Result<()> {
        run(Command::new("bash").arg(self.root.join("boot/modtool.sh")).args(args))
    }
    fn module(&self, name: &str) -> PathBuf {
        self.build.join(format!("modules/{name}.lkm"))
    }
    fn path(&self, name: &str) -> PathBuf {
        self.work.join(name)
    }

    /// A BIOS boot image. `replace` swaps the file of a boot module; an empty path leaves it out.
    fn image(&self, name: &str, cmdline: &str, replace: &[(&str, &Path)]) -> Result<Vec<String>> {
        self.image_with(name, cmdline, replace, &[])
    }
    /// With more boot modules: name and file.
    fn image_with(&self, name: &str, cmdline: &str, replace: &[(&str, &Path)], more: &[(&str, &Path)]) -> Result<Vec<String>> {
        let list = std::fs::read_to_string(self.build.join("boot.modules")).map_err(|e| format!("boot.modules: {e}"))?;
        let mut modules = Vec::new();
        for l in list.lines() {
            let (n, path) = l.split_once('=').ok_or("boot.modules: a line without =")?;
            let path = replace.iter().find(|r| format!("{}.lkm", r.0) == n).map_or(PathBuf::from(path), |r| r.1.into());
            if !path.as_os_str().is_empty() {
                modules.push(format!("{n}={}", path.display()));
            }
        }
        modules.push(format!("root={}", self.build.join("root.img").display()));
        modules.extend(more.iter().map(|(n, file)| format!("{n}={}", file.display())));
        self.image_of(name, cmdline, "kernel.elf", &modules)
    }
    fn image_of(&self, name: &str, cmdline: &str, kernel: &str, modules: &[String]) -> Result<Vec<String>> {
        let file = self.path(&format!("{name}.img"));
        let mut c = Command::new("python3");
        c.arg(self.root.join("boot/tools/mkbios.py")).arg(&file).args(["mbr.bin", "stage2.bin", kernel].map(|n| self.build.join(n)));
        for m in modules {
            c.args(["--module", m]);
        }
        run(c.args(["--cmdline", &format!("console=ttyS0 {cmdline}")]))?;
        Ok(vec!["-drive".into(), format!("file={},format=raw,if=ide,index=0", file.display())])
    }

    /// An empty data volume on a SATA disk. The first start puts the system's modules on it.
    fn volume(&self, name: &str) -> Result<(PathBuf, Vec<String>)> {
        let file = self.path(&format!("{name}.vol"));
        let _ = std::fs::remove_file(&file);
        std::fs::File::create(&file).and_then(|f| f.set_len(1 << 30)).map_err(|e| format!("{}: {e}", file.display()))?;
        self.tool(&["mkfs", &file.to_string_lossy(), UUID])?;
        let drive = format!("file={},format=raw,if=none,id=vol,cache=unsafe", file.display());
        Ok((file, ["-device", "ich9-ahci,id=ahci", "-drive", &drive, "-device", "ide-hd,drive=vol,bus=ahci.0"].map(Into::into).into()))
    }

    fn boot(&self, log: &str, args: &[String]) -> Result<Machine> {
        Machine::start(&self.path(&format!("{log}.log")), false, args)
    }
}

/// Drivers and the desktop come from the btrfs volume and can be loaded and unloaded at runtime.
fn runtime(b: &Bench) -> Result<()> {
    let mut m = b.boot("runtime", &b.image("runtime", "", &[])?)?;
    let start = m.expect("desktop: running")?;
    let at = |s: &str| start.find(s).ok_or_else(|| format!("no {s:?} during the start"));
    let mounted = at("vfs: system volume mounted (btrfs on ram0)")?;
    if at("module: btrfs")? > mounted || at("module: gui")? < mounted || at("module: e1000")? < mounted {
        return Err("only what is needed to reach the volume may load before it is mounted".into());
    }
    // The console only prompts once somebody types there.
    m.send("")?;
    let list = m.command("loos module list")?;
    for (name, state) in [("gui", "running"), ("btrfs", "loaded"), ("e1000", "loaded"), ("nvme", "-"), ("linux", "-")] {
        if !list.lines().any(|l| l.split_whitespace().next() == Some(name) && l.split_whitespace().nth(2) == Some(state)) {
            return Err(format!("{name} is not {state:?} in:\n{list}"));
        }
    }
    // A driver goes and comes back without a restart.
    m.check("loos driver unload e1000", "e1000 unloaded")?;
    m.check("loos driver unload e1000", "is not loaded")?;
    m.check("loos driver load e1000", "e1000 loaded")?;
    // What is in use stays, and says why.
    m.check("loos module unload net", "unload gui")?;
    m.check("loos module unload btrfs", "the root volume is mounted with it")?;
    m.check("loos module load nothing", "there is no such module")?;
    // The desktop: twice, because the second start must not depend on the first.
    for _ in 0..2 {
        m.send("loos module unload gui")?;
        m.expect("module: gui unloaded")?;
        m.expect(PROMPT)?;
        m.check("loos module info gui", "not loaded")?;
        m.send("loos gui")?;
        m.expect("desktop: running")?;
        m.send("")?;
    }
    m.check("loos signing", "Modules must be signed")?;
    Ok(())
}

/// A module without a signature loads only after the start, only when asked for, and only until the next start.
fn unsigned(b: &Bench) -> Result<()> {
    let (volume, disk) = b.volume("unsigned")?;
    let args = [b.image("unsigned", &format!("loos.cli loos.data={UUID}"), &[])?, disk].concat();
    let mut m = b.boot("unsigned-1", &args)?;
    m.expect("system files on sata0 brought up to date")?;
    m.expect(PROMPT)?;
    m.send("loos off")?;
    m.expect("shutting down")?;
    drop(m);
    // The sample asks to be loaded at every start (`load=auto`).
    b.tool(&["put", &volume.to_string_lossy(), "/modules/hello.lkm", &b.module("hello").to_string_lossy()])?;
    let refused = "hello: REFUSED: it is not signed; the system is still starting";
    let mut m = b.boot("unsigned-2", &args)?;
    m.expect(refused)?;
    m.expect(PROMPT)?;
    m.check("loos module load hello", "hello: REFUSED: it is not signed")?;
    m.check("loos module load --unsigned hello", "loaded without a signature")?;
    m.check("loos signing", "Loaded without a signature: hello")?;
    m.check("loos module unload hello", "hello unloaded")?;
    m.check("loos module load hello", "REFUSED")?; // `--unsigned` was for that one load
    m.check("loos signing disable", "WARNING")?;
    m.check("loos signing", "SIGNING IS OFF")?;
    m.check("loos module load hello", "without a signature")?;
    m.check("loos module list", "[UNSIGNED]")?;
    m.check("loos signing enable", "Loaded without a signature: hello")?;
    m.check("loos module unload hello", "hello unloaded")?;
    m.check("loos module load hello", "REFUSED")?;
    m.check("loos signing disable", "WARNING")?;
    m.send("loos off")?;
    m.expect("shutting down")?;
    drop(m);
    // The next start enforces signatures again.
    let mut m = b.boot("unsigned-3", &args)?;
    m.expect(refused)?;
    m.expect(PROMPT)?;
    m.check("loos signing", "Modules must be signed")?;
    m.check("loos module load hello", "REFUSED")?;
    Ok(())
}

/// Changed, self-signed and unsigned modules are refused in every mode and in every place they can come from.
fn tampered(b: &Bench) -> Result<()> {
    let good = std::fs::read(b.module("hda")).map_err(|e| e.to_string())?;
    let mut bad = good.clone();
    let middle = bad.len() / 3;
    bad[middle] ^= 1;
    let changed = b.path("changed.lkm");
    std::fs::write(&changed, bad).map_err(|e| e.to_string())?;
    // Signed correctly, by somebody whose root this kernel does not have; and by nobody's root at all.
    let hello = std::fs::read(b.module("hello")).map_err(|e| e.to_string())?;
    let (foreign, own) = (b.path("foreign.lkm"), b.path("self-signed.lkm"));
    std::fs::write(&foreign, sign_test_image(&hello)).map_err(|e| e.to_string())?;
    std::fs::write(&own, sign_untrusted_test_image(&hello)).map_err(|e| e.to_string())?;

    let (volume, disk) = b.volume("tampered")?;
    let args = [b.image("tampered", &format!("loos.cli loos.data={UUID}"), &[])?, disk].concat();
    let mut m = b.boot("tampered-1", &args)?;
    m.expect(PROMPT)?;
    m.send("loos off")?;
    m.expect("shutting down")?;
    drop(m);
    let v = volume.to_string_lossy();
    b.tool(&["put", &v, "/drivers/hda.lkm", &changed.to_string_lossy()])?;
    for (i, file) in [&foreign, &own].into_iter().enumerate() {
        b.tool(&["put", &v, "/modules/hello.lkm", &file.to_string_lossy()])?;
        let mut m = b.boot(&format!("tampered-{}", i + 2), &args)?;
        m.expect("hello: REFUSED: its signer is not trusted")?;
        m.expect(PROMPT)?;
        m.check("loos signing disable", "WARNING")?;
        m.check("loos module load hello", "its signer is not trusted")?;
        m.check("loos module load --unsigned hello", "its signer is not trusted")?;
        m.check("loos driver load hda", "it was changed after it was signed")?;
        m.send("loos off")?;
        m.expect("shutting down")?;
    }
    Ok(())
}

/// Without a usable file system module there is no volume, and the console says so.
fn no_root(b: &Bench) -> Result<()> {
    let mut bad = std::fs::read(b.module("btrfs")).map_err(|e| e.to_string())?;
    let middle = bad.len() / 2;
    bad[middle] ^= 1;
    let changed = b.path("btrfs-changed.lkm");
    std::fs::write(&changed, bad).map_err(|e| e.to_string())?;
    for (name, file, why) in [("no-root-changed", changed.as_path(), "btrfs: REFUSED: it was changed after it was signed"), ("no-root-missing", Path::new(""), "NO ROOT VOLUME")] {
        let mut m = b.boot(name, &b.image(name, "", &[("btrfs", file)])?)?;
        m.expect(why)?;
        m.expect(PROMPT)?;
        m.check("loos status", "NOT MOUNTED: no file system module is loaded")?;
        m.check("loos gui", "gui: there is no such module")?;
    }
    // The volume that is asked for is not there.
    let mut m = b.boot("no-root-volume", &b.image("no-root-volume", &format!("loos.data={UUID}"), &[])?)?;
    m.expect("NO ROOT VOLUME: it was not found on")?;
    drop(m);
    // The first start of an update goes back by itself: without keyboard drivers nobody could tell it to.
    let mut m = b.boot("no-root-update", &b.image("no-root-update", "loos.trial=1", &[("btrfs", Path::new(""))])?)?;
    m.expect("Going back to the version before it")?;
    m.expect("power: restarting")?;
    Ok(())
}

/// The kernel that systems from before modules update to brings everything itself: nothing but the kernel is passed.
fn bridge(b: &Bench) -> Result<()> {
    let (_, disk) = b.volume("bridge")?;
    let boot = |n: &str, words: &str| b.boot(n, &[b.image_of(n, &format!("loos.cli loos.data={UUID} {words}"), "kernel-bridge.elf", &[])?, disk.clone()].concat());
    let mut m = boot("bridge-1", "loos.trial=1")?;
    m.expect("this kernel's modules were put on the system volume")?;
    m.expect(READY)?;
    m.expect(PROMPT)?;
    m.check("loos module load installer", "installer loaded")?;
    m.send("loos off")?;
    m.expect("shutting down")?;
    drop(m);
    // Power was lost before the update became permanent: the staged set serves, and is not written again.
    let mut m = boot("bridge-2", "")?;
    m.expect(READY)?;
    m.expect(PROMPT)?;
    m.check("loos module load installer", "installer loaded")?;
    if m.command("loos log")?.contains("were put on the system volume") {
        return Err("the modules were written a second time".into());
    }
    Ok(())
}

/// `loos.modules=` chooses what loads by itself.
fn choice(b: &Bench) -> Result<()> {
    let mut m = b.boot("choice-none", &b.image("choice-none", "loos.modules=none", &[])?)?;
    m.expect(READY)?;
    m.expect(PROMPT)?;
    let list = m.command("loos driver list")?;
    if list.lines().any(|l| l.contains(" loaded ") && !l.starts_with("ata ")) {
        return Err(format!("loos.modules=none loaded more than the disk needs:\n{list}"));
    }
    drop(m);
    let mut m = b.boot("choice-some", &b.image("choice-some", "loos.modules=e1000", &[])?)?;
    m.expect(PROMPT)?;
    m.check("loos module info e1000", "state:      loaded")?;
    m.check("loos module info net", "state:      loaded")?; // it needs it
    m.check("loos module info ps2", "not loaded")?;
    m.check("loos module info gui", "not loaded")?;
    Ok(())
}

/// Linux `.ko` and Windows `.sys` drivers follow the same rules as modules.
fn foreign(b: &Bench) -> Result<()> {
    for (kind, file, entry) in [("ko", "crates/loos-kmod/tests/fixtures/loos_test.ko", "init_module"), ("sys", "crates/loos-syshost/tests/fixtures/class_driver.sys", "DriverEntry")] {
        let unsigned = b.root.join(file);
        let raw = std::fs::read(&unsigned).map_err(|e| format!("{file}: {e}"))?;
        let own = |name: &str| b.path(&format!("{name}.{kind}"));
        b.tool(&["sign", &unsigned.to_string_lossy(), &own("signed").to_string_lossy()])?;
        let mut changed = std::fs::read(own("signed")).map_err(|e| e.to_string())?;
        changed[0x100] ^= 0x55;
        std::fs::write(own("changed"), changed).map_err(|e| e.to_string())?;
        std::fs::write(own("untrusted"), sign_untrusted_test_image(&raw)).map_err(|e| e.to_string())?;
        let words = format!("loos.cli loos.{kind}=driver loos.{kind}test=1");
        let echo = format!("{kind}: echo IOCTL ok");
        for (name, file, why) in [
            ("signed", own("signed"), None),
            ("unsigned", unsigned.clone(), Some("only signed modules load now")),
            ("changed", own("changed"), Some("it was changed after it was signed")),
            ("untrusted", own("untrusted"), Some("its signer is not trusted")),
        ] {
            let log = format!("foreign-{kind}-{name}");
            let mut m = b.boot(&log, &b.image_with(&log, &words, &[], &[("driver", &file)])?)?;
            m.expect(&format!("{kind}: {entry} -> "))?;
            match why {
                None => drop(m.expect(&echo)?),
                Some(why) => drop(m.expect(why)?),
            }
            m.expect(PROMPT)?;
            if name == "unsigned" {
                m.check("loos signing disable", "WARNING")?;
                m.send("loos run driver-compat boot")?;
                m.expect(&echo)?;
            }
        }
    }
    Ok(())
}

type Case = (&'static str, fn(&Bench) -> Result<()>);
const CASES: [Case; 7] = [("bridge", bridge), ("runtime", runtime), ("foreign", foreign), ("unsigned", unsigned), ("tampered", tampered), ("no-root", no_root), ("choice", choice)];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [build, work, wanted @ ..] = &args[..] else {
        eprintln!("usage: loos-boottest BUILD_DIR WORK_DIR [case...]");
        std::process::exit(2);
    };
    let absolute = |p: &str| std::path::absolute(p).expect("a usable path");
    let bench = Bench { build: absolute(build), work: absolute(work), root: Path::new(env!("CARGO_MANIFEST_DIR")).join("../..") };
    std::fs::create_dir_all(&bench.work).expect("the work directory");
    let cases: Vec<&Case> = CASES.iter().filter(|c| wanted.is_empty() || wanted.iter().any(|w| w == c.0)).collect();
    let results: Vec<_> = std::thread::scope(|s| {
        let running: Vec<_> = cases.iter().map(|c| s.spawn(|| (c.1)(&bench))).collect();
        running.into_iter().map(|r| r.join().unwrap_or_else(|_| Err("the test itself failed".into()))).collect()
    });
    let mut failed = cases.is_empty();
    for (c, r) in cases.iter().zip(&results) {
        match r {
            Ok(()) => println!("ok   {}", c.0),
            Err(e) => {
                failed = true;
                println!("FAIL {}: {e}  (see {}/{}*.log)", c.0, bench.work.display(), c.0);
            }
        }
    }
    std::process::exit(failed.into());
}
