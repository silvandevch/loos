//! Crates that are part of the kernel image but have no call site in the boot path yet.
//!
//! `loos-kffi` is the static library the kernel links, so listing a crate as a dependency is not
//! enough: the linker only keeps objects that resolve a symbol. [`selftest`] calls one small
//! function from each crate, which both proves the crate links on `x86_64-unknown-none` and
//! exercises its core path at boot. It returns a bitmask, one bit per crate (all ones = pass).
//!
//! These are the same crates the host test suite covers; the boot test is an integration check,
//! not their main test.

use alloc::vec::Vec;

/// One bit per wired crate.
pub const CRATES: u32 = 0x3ff;

/// Exercise every crate that is otherwise only linked. Called from the boot self-test.
pub fn selftest() -> u32 {
    let mut bits = 0u32;

    // kmem: a tiny buddy allocator hands out and takes back a frame.
    {
        let mut b = loos_kmem::buddy::BuddyAllocator::new(0, 16);
        let ok = b.add_free(0, 16).is_ok() && b.alloc(0).is_ok();
        bits |= (ok as u32) << 0;
    }
    // khal: MSR encodings are plain data.
    bits |= ((loos_khal::msr::EFER == 0xc000_0080 && loos_khal::msr::EFER_LME != 0) as u32) << 1;
    // loos-btrfs: the Castagnoli CRC used by every metadata block.
    bits |= ((loos_btrfs::crc32c(b"123456789") == 0xE306_9283) as u32) << 2;
    // loos-btrfs-ops: a balance filter is the cheapest entry into the operations layer.
    bits |= ((loos_btrfs_ops::balance::Filter::all().usage_max == 100) as u32) << 3;
    // tasksched: civil-date conversion (1970-01-01 is day zero).
    bits |= ((loos_tasksched::days_from_civil(1970, 1, 1) == 0) as u32) << 4;
    // vt: feed a byte through the escape-sequence parser.
    {
        let mut p = loos_vt::parser::Parser::new();
        let mut out: Vec<loos_vt::parser::Event> = Vec::new();
        p.feed(b"loos", &mut out);
        bits |= ((out.len() == 4) as u32) << 5;
    }
    // winget: an empty manifest index searches cleanly.
    {
        let idx = loos_winget::index::Index::default();
        bits |= (idx.search("firefox").is_empty() as u32) << 6;
    }
    // msix: the zip CRC-32 of the standard check value.
    bits |= ((loos_msix::zip::crc32(b"123456789") == 0xCBF4_3926) as u32) << 7;
    // msi: directory resolver knows the Windows Installer standard folders.
    bits |= ((loos_msi::plan::is_standard_folder("TARGETDIR")) as u32) << 8;
    // kms: CVT reduced-blanking generates a mode for 1080p.
    bits |= ((loos_kms::mode::cvt_rb(1920, 1080, 60).is_some()) as u32) << 9;

    bits
}
