//! `loos-kmod` — Linux kernel module (`.ko`) support for LoOS.
//!
//! The Linux twin of `loos-syshost`: parse an ELF64 module, assess it
//! (kind, modaliases, symbol CRCs against the LoOS kernel generation,
//! missing kernel symbols), map it, resolve its kernel symbols against a
//! Rust implementation of the Linux kernel API subset (`printk`,
//! `kmalloc`, misc/char devices, PCI registration, netdev registration),
//! apply relocations, and call `init_module` for real.
//!
//! Linux x86-64 uses the SysV ABI, so — unlike PE drivers — guest code
//! calls host functions directly with no translation thunks.
//!
//! The same loader runs on the host (mmap, for tests and tooling) and in
//! the LoOS kernel (`kalloc` + `vm_protect`, via `crates/kffi/src/sysload.rs`
//! equivalents for modules: `loos_ko_load`).

// ABI structs mirror real kernel layouts field-for-field where stable.
#![allow(missing_docs)]
#![cfg_attr(target_os = "none", no_std)]

extern crate alloc;

pub mod elf;
pub mod host;
pub mod load;
#[cfg(any(test, feature = "testdata"))]
pub mod testdata;

pub use elf::{assess, parse, KoAssessment, KoImage, KoKind, ModaliasBus};
pub use host::LinuxHost;
pub use load::{load_and_init, load_ko, NativeDevice, LoadedKo};

use alloc::format;
use alloc::string::{String, ToString};
use loos_drivers::manager::sha256_hex;
use loos_drivers::{BusKind, Capabilities, DeviceClass, DriverInfo, DriverKind, Tier};

/// Build a downloadable [`DriverInfo`] for a Linux `.ko` package: modalias
/// hardware matching (PCI/USB) when the module carries one, kind-derived
/// class otherwise. The SHA-256 is over the real `.ko` bytes.
pub fn linux_driver_info(ko_bytes: &[u8], file_name: &str, mirror: &str) -> Result<(DriverInfo, KoAssessment), String> {
    let img = elf::parse(ko_bytes).map_err(|e| e.to_string())?;
    let assessment = elf::assess(&img, host::KNOWN_SYMBOLS, &host::kernel_crcs());
    let stem = file_name.trim_end_matches(".ko").trim_end_matches(".KO").to_string();
    let mut bus = BusKind::Platform;
    let (mut vendor_id, mut device_id, mut subsystem, mut class_base, mut class_sub) = (0u16, 0u16, 0u32, 0xffu8, 0xffu8);
    let mut class = match assessment.kind {
        KoKind::NetDriver => DeviceClass::Network,
        KoKind::CharDevice => DeviceClass::Other,
        KoKind::PciDriver => DeviceClass::Other,
        KoKind::Generic => DeviceClass::Other,
    };
    for alias in img.aliases() {
        let m = elf::parse_modalias(alias);
        match m.bus {
            ModaliasBus::Pci => {
                bus = BusKind::Pci;
                vendor_id = m.vendor;
                device_id = m.device;
                subsystem = ((m.subsystem_vendor as u32) << 16) | m.subsystem as u32;
                if subsystem == 0 {
                    subsystem = 0;
                }
                class_base = (m.class_code >> 16) as u8;
                class_sub = (m.class_code >> 8) as u8;
                class = DeviceClass::from_pci_base(class_base);
                break;
            }
            ModaliasBus::Usb => {
                bus = BusKind::Usb;
                vendor_id = m.vendor;
                device_id = m.device;
                class_base = (m.class_code >> 16) as u8;
                class_sub = (m.class_code >> 8) as u8;
                class = DeviceClass::from_pci_base(class_base);
                break;
            }
            ModaliasBus::Other => {}
        }
    }
    let (signature, signature_verified) = match loos_security::codesign::Policy::verify_signature_only(ko_bytes) {
        Ok(v) => (v.publisher, true),
        Err(_) => (String::new(), false),
    };
    let license = img.modinfo_get("license").unwrap_or("see module").to_string();
    let capabilities = if class == DeviceClass::Network {
        Capabilities(loos_drivers::Capabilities::DMA)
    } else {
        Capabilities::default()
    };
    let info = DriverInfo {
        id: format!("linux-{stem}"),
        name: format!("{} ({stem}.ko)", assessment.kind.label()),
        vendor: "Linux kernel module".to_string(),
        version: img.modinfo_get("version").unwrap_or("1.0.0").to_string(),
        class,
        kind: DriverKind::LinuxKmd,
        tier: Tier::Vendor,
        bus,
        vendor_id,
        device_id,
        subsystem,
        class_base,
        class_sub,
        acpi_hid: String::new(),
        is_generic: false,
        capabilities,
        description: assessment.plain.clone(),
        download_url: format!("{}/{}", mirror.trim_end_matches('/'), file_name),
        size_bytes: ko_bytes.len() as u64,
        sha256: sha256_hex(ko_bytes),
        signature,
        signature_verified,
        needs_reboot: false,
        needs_firmware: false,
        license,
    };
    Ok((info, assessment))
}
