//! The crash dump area on disk: the 1 MiB before the LoOS data partition, marked by the installer. Sector 0 is
//! `LOOSDUMP-AREA`, u8 version @16, u32 sectors @20, u32 length @24, u32 stop code @28; the dump starts at sector 1.
use crate::block::{self, Disk};
use crate::console::loos_stop_screen;
use crate::kprintln;
use alloc::string::String;
use core::cell::UnsafeCell;
use loos_fs::BlockDev;
use loos_vfs::parts;

/// `DUMP_AREA_SECTORS` of the installer.
pub const SECTORS: u64 = 2048;
pub const MARK: &[u8] = b"LOOSDUMP-AREA";

struct Area(UnsafeCell<Option<(Disk, u64)>>);
// SAFETY: the boot CPU only; the crash path runs with everything else stopped.
unsafe impl Sync for Area {}
static AREA: Area = Area(UnsafeCell::new(None));

fn area() -> &'static mut Option<(Disk, u64)> {
    // SAFETY: see the Sync impl.
    unsafe { &mut *AREA.0.get() }
}

pub(crate) fn forget(disk: i32) {
    if area().is_some_and(|(d, _)| d.number() == disk) {
        *area() = None;
    }
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    parts::le32(b, at)
}

/// Finds the area, and tells about the dump the last crash left there (once). Returns its stop code.
pub(crate) fn boot_report() -> Option<u32> {
    *area() = block::disks().find_map(|(_, mut d)| {
        parts::list(&mut d).into_iter().find_map(|p| {
            let lba = p.first.checked_sub(SECTORS).filter(|l| *l > 0)?;
            let head = parts::sector(&mut d, lba)?;
            (head.starts_with(MARK) && head[16] == 1).then_some((d, lba))
        })
    });
    let Some((mut d, lba)) = *area() else {
        kprintln!("crashdump: no dump area (live media)");
        return None;
    };
    kprintln!("crashdump: area on {} at {lba}", d.name());
    let mut head = parts::sector(&mut d, lba)?;
    let (len, code) = (u32_at(&head, 24), u32_at(&head, 28));
    if len == 0 {
        return None;
    }
    kprintln!("crashdump: the last session stopped with {:#018x} {}, dump {len} bytes kept on disk", code, name(code));
    head[24..28].fill(0);
    let _ = d.write_at(lba * 512, &head);
    Some(code)
}

/// The name of a stop code.
pub fn name(code: u32) -> String {
    loos_kdump::bugcheck::name(code).into()
}

/// Writes the dump the crash path built and shows the stop screen meanwhile. Data first, then the header: a torn write
/// is never a valid dump.
///
/// # Safety
/// `dump` has `len` bytes and room up to the next multiple of 512; `name` is NUL-terminated.
#[no_mangle]
pub unsafe extern "C" fn loos_dump_save(dump: *const u8, len: usize, code: u32, name: *const u8, addr: u64) {
    block::crashed();
    // SAFETY: per contract.
    let screen = |percent| unsafe { loos_stop_screen(name, code, addr, percent) };
    screen(0);
    let all = len.div_ceil(512);
    if let Some((mut d, lba)) = area().filter(|_| len > 0 && (all as u64) < SECTORS) {
        // SAFETY: per contract.
        let data = unsafe { core::slice::from_raw_parts(dump, all * 512) };
        let mut ok = true;
        for (i, part) in data.chunks(8 * 512).enumerate() {
            ok = ok && d.write_at((lba + 1 + 8 * i as u64) * 512, part).is_ok();
            screen((i * 8 * 95 / all) as i32);
        }
        let mut head = [0; 512];
        if ok && d.read_at(lba * 512, &mut head).is_ok() {
            head[24..28].copy_from_slice(&(len as u32).to_le_bytes());
            head[28..32].copy_from_slice(&code.to_le_bytes());
            if d.write_at(lba * 512, &head).is_ok() {
                crate::log::say("    dump saved to disk\n");
            }
        }
    }
    screen(100);
}
