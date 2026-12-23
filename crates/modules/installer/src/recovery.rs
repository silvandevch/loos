//! The recovery screen's repairs: finds installed systems on the disks and fixes their boot partition through
//! [`loos_update`]. A kernel only works with its own modules, so whatever puts a kernel on the boot partition puts its
//! modules on the data partition too.
use crate::{default_boot_cfg, reboot, rebuild_boot_partition, with_volume};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use kernel::block::{self, Chunked, Part};
use kernel::tree::System;
use kernel::{conf, kprintln, tree};
use loos_fs::BlockDev;
use loos_shell::recovery::{Action, Install, RecoveryBackend};
use loos_update::{Esp, VERSION};

/// A disk with the installer's two partitions.
struct Found {
    boot: Part,
    data: Part,
}

fn found() -> Vec<Found> {
    let mut out = Vec::new();
    for (_, disk) in block::disks() {
        let mut head = vec![0; 34 * 512];
        if conf::is_boot_media(&mut { disk }) || Chunked(disk).read_at(0, &mut head).is_err() || &head[512..520] != b"EFI PART" {
            continue;
        }
        let le = |b: &[u8]| u64::from_le_bytes(b.try_into().unwrap_or_default());
        let part = |name: &str| {
            head[1024..].chunks_exact(128).find_map(|e| {
                let units = e[56..128].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0);
                let (first, last) = (le(&e[32..40]), le(&e[40..48]));
                (units.eq(name.encode_utf16()) && first >= 34 && last >= first).then(|| Part { disk, start: first * 512, len: (last - first + 1) * 512 })
            })
        };
        if let (Some(boot), Some(data)) = (part("EFI System"), part("LoOS data")) {
            out.push(Found { boot, data });
        }
    }
    out
}

fn mount(f: &Found) -> Result<Esp<Chunked>, String> {
    Esp::open(Chunked(f.boot.disk), f.boot.start).map_err(|_| "The boot partition cannot be read. Rebuild it.".to_string())
}

/// Puts `system` on the installation's volume and lets `kernel` install the kernel that belongs to it. As with an update,
/// the kernel on the disk and its modules fit together at every point in between: a power cut or an error leaves either
/// the old pair or the new one.
fn replace_system(f: &Found, system: &System, kernel: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    with_volume(f.data, |v| system.write(v, tree::NEXT)).map_err(|e| format!("The modules could not be written: {e}."))?;
    if let Err(e) = kernel() {
        let _ = with_volume(f.data, |v| tree::discard_system(v));
        return Err(e);
    }
    with_volume(f.data, |v| tree::commit_system(v)).map_err(|e| format!("The modules could not be put in place: {e}."))
}

fn installs() -> Vec<Install> {
    let line = |what: &str, state: &str| format!("{what}: {state}");
    found()
        .into_iter()
        .map(|f| {
            let status = match mount(&f) {
                Err(e) => vec![e],
                Ok(mut esp) => {
                    let h = esp.health();
                    let ok = |good: bool| if good { "in place" } else { "missing or damaged" };
                    let mut s = vec![
                        line("Boot loader", ok(h.loader)),
                        line("Kernel and desktop", ok(h.kernel)),
                        line("Previous version", if h.previous { "kept" } else { "none" }),
                        line("Boot options", ok(h.boot_cfg)),
                        line("Settings and accounts", ok(h.config)),
                    ];
                    if h.pending {
                        s.push("An update is waiting for a restart or did not start.".to_string());
                    }
                    s
                }
            };
            Install { name: format!("{} ({} GB)", f.boot.disk.name(), f.boot.disk.sectors() / (1 << 21)), status }
        })
        .collect()
}

fn run(which: usize, action: Action) -> Result<String, String> {
    let f = found().into_iter().nth(which).ok_or("That installation is gone.")?;
    let said = |e: loos_update::Error| e.message().to_string();
    let media = |name| conf::module(name).ok_or("This recovery media is incomplete.".to_string());
    let done = match action {
        Action::Rebuild => {
            replace_system(&f, &System::read(&mut tree::tree(), "")?, || rebuild_boot_partition(f.boot, f.data))?;
            "The boot partition was rebuilt. Sign in as user, with no password.".to_string()
        }
        Action::Loader => {
            mount(&f)?.install_loader(media("efi")?).map_err(said)?;
            "The boot loader was reinstalled.".to_string()
        }
        Action::KernelFromMedia => {
            let (mut esp, kernel) = (mount(&f)?, media("kernel.elf")?);
            let system = System::read(&mut tree::tree(), "")?;
            let modules = system.boot_modules()?;
            esp.adopt(media("efi")?, &modules, false).map_err(said)?;
            replace_system(&f, &system, || esp.install_kernel(kernel, &modules).map_err(said))?;
            format!("LoOS {VERSION} was installed.")
        }
        Action::KernelPrevious => {
            let mut esp = mount(&f)?;
            let old = esp.previous_kernel().map_err(|_| "There is no previous version to go back to.".to_string())?;
            let modules = esp.previous_modules().map_err(said)?;
            match modules.first() {
                // A version from before modules (up to 0.1.3) needs nothing else.
                None => esp.install_kernel(&old, &[]).map_err(said)?,
                Some((_, m)) => {
                    // The set for this kernel: normally the replaced one, the installed one after a repair.
                    let abi = kernel::modules::abi_of(m);
                    let system = with_volume(f.data, |v| {
                        let sets = [tree::PREVIOUS, ""].into_iter().filter_map(|p| System::read(v, p).ok());
                        sets.into_iter().find(|s| s.abi() == abi.as_deref()).ok_or_else(|| "The previous version's modules are not there.".into())
                    })?;
                    replace_system(&f, &system, || esp.install_kernel(&old, &modules).map_err(said))?;
                }
            }
            "The previous version is back.".to_string()
        }
        Action::KernelDownload => {
            let mut esp = mount(&f)?;
            let (new, servers) = lkm_gui::update::latest()?;
            let (kernel, loader) = lkm_gui::update::boot_files(&new, &servers)?;
            // What is right on the disk already is not downloaded.
            let system = with_volume(f.data, |v| lkm_gui::update::assemble(&new, &servers, v, "", |m| kprintln!("recovery: {m}")))?;
            let modules = system.boot_modules()?;
            esp.adopt(loader.as_deref().ok_or("The release has no boot loader.")?, &modules, false).map_err(said)?;
            replace_system(&f, &system, || esp.install_kernel(&kernel, &modules).map_err(said))?;
            format!("LoOS {} was downloaded and installed.", new.version)
        }
        Action::Settings => {
            mount(&f)?.reset_settings().map_err(said)?;
            "Settings are back to their defaults.".to_string()
        }
        Action::BootOptions => {
            let cfg = default_boot_cfg().ok_or("This recovery media is incomplete.")?;
            mount(&f)?.write_boot_cfg(&cfg).map_err(said)?;
            "Boot options were reset.".to_string()
        }
    };
    kprintln!("recovery: {done}");
    Ok(done)
}

pub(crate) static BACKEND: RecoveryBackend = RecoveryBackend { installs, run, reboot };
