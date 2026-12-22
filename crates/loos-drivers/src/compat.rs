//! The driver compatibility layer: how LoOS decides *which* driver runs a
//! piece of hardware, and always ends up with one that works.
//!
//! This is the piece Windows calls the driver store + INF matching and Linux
//! calls udev modalias matching, written the LoOS way: one predictable rule
//! set, in plain English, that a human (or an AI, or the shell) can follow.
//!
//! # The one rule
//!
//! > **Exact beats generic, and generic beats nothing.**
//!
//! Every device the kernel finds is turned into a [`DeviceId`]. Every driver
//! we know about — shipped in the OS, or listed in the downloadable catalog —
//! is a [`DriverInfo`]. [`DriverInfo::score`] ranks a driver against a device
//! the way Windows ranks an INF: an exact `VEN+DEV+SUBSYS` match wins, then
//! `VEN+DEV`, then vendor+class, then class, then a compatible ID, and the
//! shipped **generic** driver for that class (`LoOS Basic Display`,
//! `LoOS Silent Audio`, `LoOS Loopback Net`, …) always matches last. So a
//! machine with no vendor driver at all still boots to a desktop, sound
//! (silently), and a working loopback — and then the user can download the
//! real driver (see [`crate::manager`]).
//!
//! # What lives here
//!
//! * [`DeviceId`] / [`Device`] — one detected device, however the bus found it
//!   (PCI, USB, ACPI, platform), with the hardware-ID strings Windows people
//!   recognise (`PCI\VEN_8086&DEV_100E&…`) and a human name ("Intel 82540EM
//!   Gigabit Ethernet") when we know one.
//! * [`DriverInfo`] — one driver: what it matches, what it can do
//!   ([`Capabilities`]), how good it is ([`Tier`]), where to download it, how
//!   big it is, its SHA-256, whether it needs a reboot or firmware.
//! * [`DriverInfo::parse_manifest`] — the `.loosdrv` text format a downloaded
//!   driver package carries, so any mirror (or a USB stick) can ship one.
//! * [`builtin_catalog`] / [`vendor_catalog`] — the drivers LoOS ships today
//!   (all implemented in this crate) and the downloadable vendor GPU/NIC
//!   drivers LoOS users ask for first.
//!
//! The OS binds to the *class interfaces* in [`crate::generic`]
//! (`DisplayDevice`, `AudioDevice`, and the existing [`crate::hw::Nic`]),
//! never to a chip. That is what makes a driver swappable: generic today,
//! vendor tomorrow, same calls.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Which bus found the device — and therefore how its IDs are spelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BusKind {
    /// PCI / PCIe: vendor + device + subsystem + class code.
    Pci,
    /// USB: vendor (VID) + product (PID) + class/subclass/protocol.
    Usb,
    /// ACPI: a `_HID` (and usually a `_CID` compatible id), e.g. `PNP0C0F`.
    Acpi,
    /// Built into the machine with no enumerable bus (PS/2, the firmware
    /// framebuffer, the loopback): matched by name/class only.
    Platform,
}

impl BusKind {
    /// Short label for logs and UI ("PCI", "USB", …).
    pub const fn label(self) -> &'static str {
        match self {
            BusKind::Pci => "PCI",
            BusKind::Usb => "USB",
            BusKind::Acpi => "ACPI",
            BusKind::Platform => "Built-in",
        }
    }
}

/// The kind of device, in the words a user would use. Drivers register for
/// exactly one class; the OS talks to the class, not the chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DeviceClass {
    /// Screen / GPU.
    Display,
    /// Sound card / codec.
    Audio,
    /// Network adapter.
    Network,
    /// Keyboard, mouse, touchpad, touchscreen.
    Input,
    /// Disk controller / drive.
    Storage,
    /// A bus controller (USB xHCI, PCIe root, …).
    Bus,
    /// Battery, thermal, power button.
    Power,
    /// Anything else (matched by exact ID only; there is no generic driver).
    Other,
}

impl DeviceClass {
    /// Short label ("Display", "Audio", …).
    pub const fn label(self) -> &'static str {
        match self {
            DeviceClass::Display => "Display",
            DeviceClass::Audio => "Audio",
            DeviceClass::Network => "Network",
            DeviceClass::Input => "Input",
            DeviceClass::Storage => "Storage",
            DeviceClass::Bus => "Bus",
            DeviceClass::Power => "Power",
            DeviceClass::Other => "Other",
        }
    }

    /// The class from a PCI class code's base-class byte.
    pub const fn from_pci_base(base: u8) -> Self {
        match base {
            0x03 => DeviceClass::Display,
            0x04 => DeviceClass::Audio,
            0x02 => DeviceClass::Network,
            0x01 => DeviceClass::Storage,
            0x0c => DeviceClass::Bus,
            0x06 => DeviceClass::Bus,
            _ => DeviceClass::Other,
        }
    }

    /// The class from a USB interface class byte (`bInterfaceClass`).
    ///
    /// USB class codes are a separate namespace from PCI base classes: HID is
    /// 0x03 (which would falsely look like a PCI display) and mass storage is
    /// 0x08, not PCI's 0x01.
    pub const fn from_usb_base(base: u8) -> Self {
        match base {
            0x01 => DeviceClass::Audio,
            0x02 => DeviceClass::Network,
            0x03 => DeviceClass::Input,
            0x08 => DeviceClass::Storage,
            0x09 => DeviceClass::Bus,
            0x0e => DeviceClass::Display,
            0x0d => DeviceClass::Other,
            _ => DeviceClass::Other,
        }
    }

    /// Parse the manifest spelling (`display`, `audio`, `network`, …).
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "display" | "video" | "gpu" => DeviceClass::Display,
            "audio" | "sound" => DeviceClass::Audio,
            "network" | "net" | "nic" => DeviceClass::Network,
            "input" | "keyboard" | "mouse" => DeviceClass::Input,
            "storage" | "disk" => DeviceClass::Storage,
            "bus" => DeviceClass::Bus,
            "power" | "battery" => DeviceClass::Power,
            "other" => DeviceClass::Other,
            _ => return None,
        })
    }
}

/// What a driver can actually do, beyond "the device lights up".
///
/// A set of bits, so a UI can say "this driver will give you hardware
/// acceleration and HDMI sound" instead of a bare version number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Capabilities(pub u32);

impl Capabilities {
    /// Can change the display mode after boot (no modeset = the firmware's
    /// mode is used until reboot, like Windows' Basic Display driver).
    pub const MODESET: u32 = 1 << 0;
    /// Hardware 2D blits/fills.
    pub const ACCEL_2D: u32 = 1 << 1;
    /// Hardware 3D (Vulkan/OpenGL off the GPU).
    pub const ACCEL_3D: u32 = 1 << 2;
    /// More than one monitor.
    pub const MULTI_MONITOR: u32 = 1 << 3;
    /// Hardware mouse cursor.
    pub const HW_CURSOR: u32 = 1 << 4;
    /// Plays sound out.
    pub const AUDIO_OUT: u32 = 1 << 5;
    /// Records sound in (microphone).
    pub const AUDIO_IN: u32 = 1 << 6;
    /// Sound over HDMI/DisplayPort to the monitor.
    pub const HDMI_AUDIO: u32 = 1 << 7;
    /// Gigabit-or-faster Ethernet.
    pub const GIGABIT: u32 = 1 << 8;
    /// Wireless (Wi-Fi).
    pub const WIFI: u32 = 1 << 9;
    /// DMA transfers (the driver moves data itself, fast).
    pub const DMA: u32 = 1 << 10;
    /// Message-signalled interrupts (no polling).
    pub const MSI: u32 = 1 << 11;
    /// Devices can appear/disappear at runtime (hotplug).
    pub const HOTPLUG: u32 = 1 << 12;
    /// Power saving / runtime suspend.
    pub const POWERSAVE: u32 = 1 << 13;
    /// `present_rect` copies only a dirty rectangle (windowed compositing
    /// without full-screen blits). Drivers without it only do whole-screen
    /// `present`.
    pub const RECT_PRESENT: u32 = 1 << 14;

    /// True when every bit in `cap` is present.
    pub const fn has(self, cap: u32) -> bool {
        self.0 & cap == cap
    }

    /// The set union of two capability sets.
    pub const fn union(self, other: Capabilities) -> Capabilities {
        Capabilities(self.0 | other.0)
    }

    /// Plain-English labels for every capability present, for UI text.
    pub fn labels(self) -> Vec<&'static str> {
        const TABLE: &[(u32, &str)] = &[
            (Capabilities::MODESET, "can change resolution"),
            (Capabilities::ACCEL_2D, "2D acceleration"),
            (Capabilities::ACCEL_3D, "3D acceleration"),
            (Capabilities::MULTI_MONITOR, "multiple monitors"),
            (Capabilities::HW_CURSOR, "hardware cursor"),
            (Capabilities::AUDIO_OUT, "plays sound"),
            (Capabilities::AUDIO_IN, "records sound"),
            (Capabilities::HDMI_AUDIO, "sound through the monitor (HDMI)"),
            (Capabilities::GIGABIT, "gigabit speed"),
            (Capabilities::WIFI, "Wi-Fi"),
            (Capabilities::DMA, "fast DMA transfers"),
            (Capabilities::MSI, "message interrupts"),
            (Capabilities::HOTPLUG, "hot-plug"),
            (Capabilities::POWERSAVE, "power saving"),
            (Capabilities::RECT_PRESENT, "partial-screen present"),
        ];
        TABLE.iter().filter(|(bit, _)| self.has(*bit)).map(|(_, label)| *label).collect()
    }
}

/// How good a driver is, once it matches. Used only to break ties between
/// two drivers that match a device equally well.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// The shipped generic driver: works everywhere in its class, does the
    /// minimum (like Windows' Basic Display / Microsoft HD Audio, Linux'
    /// `simpledrm` / `snd-dummy`).
    Generic,
    /// A correct, complete driver for a familyverbose of chips.
    Standard,
    /// The vendor's (or the best open) driver for this exact hardware.
    Vendor,
    /// Everything the hardware can do: acceleration, power saving, extras.
    Accelerated,
}

impl Tier {
    /// Short label for UI ("Generic", "Vendor", …).
    pub const fn label(self) -> &'static str {
        match self {
            Tier::Generic => "Generic",
            Tier::Standard => "Standard",
            Tier::Vendor => "Vendor",
            Tier::Accelerated => "Accelerated",
        }
    }

    /// Parse the manifest spelling (`generic`, `standard`, `vendor`,
    /// `accelerated`).
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "generic" | "basic" => Tier::Generic,
            "standard" => Tier::Standard,
            "vendor" => Tier::Vendor,
            "accelerated" | "full" => Tier::Accelerated,
            _ => return None,
        })
    }
}

/// Where a driver implementation comes from — and therefore what the
/// compatibility layer has to provide for it to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverKind {
    /// Shipped in the OS, matched by class only. The safety net: always
    /// present, always works, never downloaded.
    GenericBasic,
    /// Shipped in the OS, written against the LoOS class interfaces.
    Builtin,
    /// Downloaded as a LoOS driver package (`.loosdrv` + native payload),
    /// verified by size + SHA-256 before it may run.
    DownloadedNative,
    /// An open Linux kernel module (`amdgpu`, `nouveau`, `r8169`, …) built
    /// against LoOS' DRM/KMS class — see `docs/DRIVERS.md`.
    LinuxKmd,
    /// A Windows `.sys` through a host shim (NDIS for NICs, DXGK for GPUs).
    /// Supported for classes where a host exists; marked, never silent.
    WindowsSys,
}

impl DriverKind {
    /// Short label for UI.
    pub const fn label(self) -> &'static str {
        match self {
            DriverKind::GenericBasic => "LoOS generic (built in)",
            DriverKind::Builtin => "Built in",
            DriverKind::DownloadedNative => "Downloadable LoOS driver",
            DriverKind::LinuxKmd => "Open Linux driver (via LoOS host)",
            DriverKind::WindowsSys => "Windows driver (via LoOS shim)",
        }
    }

    /// True when the driver is already on the machine and needs no download.
    pub const fn is_installed(self) -> bool {
        matches!(self, DriverKind::GenericBasic | DriverKind::Builtin)
    }

    /// Parse the manifest spelling.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "generic" | "generic-basic" | "basic" => DriverKind::GenericBasic,
            "builtin" | "built-in" => DriverKind::Builtin,
            "downloaded" | "downloaded-native" | "native" => DriverKind::DownloadedNative,
            "linux" | "linux-kmd" | "kmd" => DriverKind::LinuxKmd,
            "windows" | "windows-sys" | "sys" => DriverKind::WindowsSys,
            _ => return None,
        })
    }
}

/// One detected device, in bus-neutral form.
///
/// PCI/Windows people will recognise [`DeviceId::hardware_ids`]; Linux people
/// will recognise the same numbers as a modalias. Both spellings are derived
/// from these fields — there is one source of truth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceId {
    /// Bus that found it.
    pub bus: BusKind,
    /// PCI vendor / USB VID. `0` = unknown/any.
    pub vendor: u16,
    /// PCI device / USB PID. `0` = unknown/any.
    pub device: u16,
    /// PCI subsystem vendor (`0` = any).
    pub subsystem_vendor: u16,
    /// PCI subsystem id (`0` = any).
    pub subsystem: u16,
    /// PCI class register: base<<16 | sub<<8 | prog-if. USB class bytes are
    /// packed the same way. `0` = unknown.
    pub class_code: u32,
    /// PCI revision (`0` for other buses).
    pub revision: u8,
    /// ACPI `_HID` (e.g. `PNP0F13`), empty on other buses.
    pub acpi_hid: String,
    /// ACPI `_CID` compatible id, if any.
    pub acpi_cid: String,
    /// A name the bus/firmware already knows (USB product string, ACPI
    /// `_STR`); empty when it does not.
    pub name_hint: String,
    /// The device class the OS should offer this device as. For PCI this is
    /// derived from the class code; for USB/ACPI the enumerator knows.
    pub class: DeviceClass,
}

impl DeviceId {
    /// A PCI device from its config-space ids.
    pub fn pci(vendor: u16, device: u16, subsystem_vendor: u16, subsystem: u16, class_code: u32, revision: u8) -> Self {
        DeviceId {
            bus: BusKind::Pci,
            vendor,
            device,
            subsystem_vendor,
            subsystem,
            class_code,
            revision,
            acpi_hid: String::new(),
            acpi_cid: String::new(),
            name_hint: String::new(),
            class: DeviceClass::from_pci_base((class_code >> 16) as u8),
        }
    }

    /// A USB device from its descriptors.
    pub fn usb(vid: u16, pid: u16, class_code: u32, name_hint: &str) -> Self {
        DeviceId {
            bus: BusKind::Usb,
            vendor: vid,
            device: pid,
            subsystem_vendor: 0,
            subsystem: 0,
            class_code,
            revision: 0,
            acpi_hid: String::new(),
            acpi_cid: String::new(),
            name_hint: name_hint.to_string(),
            class: DeviceClass::from_usb_base((class_code >> 16) as u8),
        }
    }

    /// An ACPI device from its `_HID`/`_CID`.
    pub fn acpi(hid: &str, cid: &str, class: DeviceClass, name_hint: &str) -> Self {
        DeviceId {
            bus: BusKind::Acpi,
            vendor: 0,
            device: 0,
            subsystem_vendor: 0,
            subsystem: 0,
            class_code: 0,
            revision: 0,
            acpi_hid: hid.to_string(),
            acpi_cid: cid.to_string(),
            name_hint: name_hint.to_string(),
            class,
        }
    }

    /// The firmware framebuffer / PS/2 / loopback: no bus, matched by class.
    pub fn platform(class: DeviceClass, name_hint: &str) -> Self {
        DeviceId {
            bus: BusKind::Platform,
            vendor: 0,
            device: 0,
            subsystem_vendor: 0,
            subsystem: 0,
            class_code: 0,
            revision: 0,
            acpi_hid: String::new(),
            acpi_cid: String::new(),
            name_hint: name_hint.to_string(),
            class,
        }
    }

    /// PCI base-class byte (0 when unknown).
    pub const fn class_base(&self) -> u8 {
        (self.class_code >> 16) as u8
    }

    /// PCI sub-class byte (0 when unknown).
    pub const fn class_sub(&self) -> u8 {
        (self.class_code >> 8) as u8
    }

    /// Windows-style hardware IDs, most specific first — the strings a user
    /// copies into a forum when asking "which driver do I need?".
    pub fn hardware_ids(&self) -> Vec<String> {
        let base = self.class_base();
        let sub = self.class_sub();
        match self.bus {
            BusKind::Pci => {
                let mut ids = Vec::new();
                if self.subsystem_vendor != 0 || self.subsystem != 0 {
                    ids.push(format!(
                        "PCI\\VEN_{:04X}&DEV_{:04X}&SUBSYS_{:04X}{:04X}",
                        self.vendor, self.device, self.subsystem, self.subsystem_vendor
                    ));
                }
                if self.subsystem_vendor == 0 && self.subsystem == 0 {
                    ids.push(format!("PCI\\VEN_{:04X}&DEV_{:04X}&REV_{:02X}", self.vendor, self.device, self.revision));
                }
                ids.push(format!("PCI\\VEN_{:04X}&DEV_{:04X}", self.vendor, self.device));
                if base != 0 || sub != 0 {
                    ids.push(format!("PCI\\VEN_{:04X}&CC_{:02X}{:02X}", self.vendor, base, sub));
                    ids.push(format!("PCI\\CC_{:02X}{:02X}", base, sub));
                }
                ids
            }
            BusKind::Usb => {
                let mut ids = alloc::vec![format!("USB\\VID_{:04X}&PID_{:04X}", self.vendor, self.device), format!("USB\\VID_{:04X}", self.vendor)];
                if base != 0 || sub != 0 {
                    ids.push(format!("USB\\CLASS_{:02X}&SUBCLASS_{:02X}", base, sub));
                }
                ids
            }
            BusKind::Acpi => {
                let mut ids = Vec::new();
                if !self.acpi_hid.is_empty() {
                    ids.push(format!("ACPI\\{}", self.acpi_hid));
                }
                if !self.acpi_cid.is_empty() {
                    ids.push(format!("ACPI\\{}", self.acpi_cid));
                }
                ids
            }
            BusKind::Platform => alloc::vec![format!("PLATFORM\\{}", self.name_hint)],
        }
    }

    /// A name a human would recognise: a known chip name when we have one,
    /// else the firmware's name, else "<Vendor> <Class>".
    pub fn friendly_name(&self) -> String {
        if let Some(known) = known_device_name(self.vendor, self.device) {
            return known.to_string();
        }
        if !self.name_hint.is_empty() {
            return self.name_hint.clone();
        }
        let vendor = vendor_name(self.vendor);
        if vendor.is_empty() {
            if !self.acpi_hid.is_empty() {
                return format!("{} device ({})", self.class.label(), self.acpi_hid);
            }
            return format!("Unknown {} device", self.class.label());
        }
        if self.vendor == 0 && self.device == 0 {
            return format!("{} device", self.class.label());
        }
        format!("{} {} ({:04X}:{:04X})", vendor, self.class.label(), self.vendor, self.device)
    }
}

/// One detected device: its IDs plus where it sits (for UI: "PCI slot 3",
/// "USB hub 2, port 1").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// Bus-neutral identity.
    pub id: DeviceId,
    /// Human location, e.g. `PCI 00:1f.3`, `USB 002:003`. Empty when unknown.
    pub location: String,
}

impl Device {
    /// A device with no known location string.
    pub fn new(id: DeviceId) -> Self {
        Device { id, location: String::new() }
    }

    /// A device at a known location.
    pub fn at(id: DeviceId, location: &str) -> Self {
        Device { id, location: location.to_string() }
    }

    /// Human name (see [`DeviceId::friendly_name`]).
    pub fn friendly_name(&self) -> String {
        self.id.friendly_name()
    }
}

/// Vendor names for the chips LoOS users hit first. Unknown vendors fall
/// back to the numeric ID — the UI never prints an empty or wrong name.
pub fn vendor_name(vendor: u16) -> &'static str {
    match vendor {
        0x8086 => "Intel",
        0x1002 => "AMD",
        0x10de => "NVIDIA",
        0x10ec => "Realtek",
        0x14e4 => "Broadcom",
        0x168c => "Qualcomm Atheros",
        0x1af4 => "Red Hat (virtio)",
        0x1234 => "QEMU",
        0x15ad => "VMware",
        0x1b73 => "Fresco Logic",
        0x04ca => "Lite-On",
        0x15b7 => "SanDisk",
        0x144d => "Samsung",
        0x1987 => "SK hynix",
        _ => "",
    }
}

/// Known chip names for the devices this crate (or the common VMs) ships
/// drivers for. This table only ever *adds* a readable name; matching never
/// depends on it.
pub fn known_device_name(vendor: u16, device: u16) -> Option<&'static str> {
    Some(match (vendor, device) {
        (0x8086, 0x100e) => "Intel 82540EM Gigabit Ethernet (e1000)",
        (0x8086, 0x100f) => "Intel 82545EM Gigabit Ethernet (e1000)",
        (0x8086, 0x10d3) => "Intel 82574L Gigabit Ethernet (e1000e)",
        (0x8086, 0x2415) => "Intel ICH6 HD Audio",
        (0x1234, 0x1111) => "QEMU VGA (Bochs)",
        (0x1af4, _) => "virtio device",
        (0x15ad, 0x0405) => "VMware SVGA II",
        (0x10ec, 0x8168) => "Realtek RTL8111/8168 Ethernet",
        _ => return None,
    })
}

/// One driver as the compatibility layer sees it: what it matches, how good
/// it is, and — for downloadable drivers — where to get it and how to verify
/// it before it is allowed to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriverInfo {
    /// Stable machine name, e.g. `loos-basic-display`, `intel-hda`,
    /// `linux-amdgpu`. This is the install/rollback key.
    pub id: String,
    /// Display name, e.g. "LoOS Basic Display Driver".
    pub name: String,
    /// Who makes it: "LoOS", "Intel", "AMD (open LoOS port)", …
    pub vendor: String,
    /// Version, dotted numbers (`1.4.2`). Compared numerically.
    pub version: String,
    /// Device class this driver serves.
    pub class: DeviceClass,
    /// Where the implementation comes from.
    pub kind: DriverKind,
    /// How good it is (tie-breaker only).
    pub tier: Tier,
    /// Bus the driver binds on. A PCI driver never matches a USB device.
    pub bus: BusKind,
    /// PCI vendor / USB VID to match. `0` = any vendor.
    pub vendor_id: u16,
    /// PCI device / USB PID to match. `0` = any device from that vendor.
    pub device_id: u16,
    /// PCI subsystem (`vendor<<16 | id`). `0` = any board from that vendor.
    pub subsystem: u32,
    /// PCI/USB class base byte to match. `0xFF` = any class.
    pub class_base: u8,
    /// PCI/USB class sub byte to match. `0xFF` = any sub-class.
    pub class_sub: u8,
    /// ACPI `_HID` to match (empty = not an ACPI match).
    pub acpi_hid: String,
    /// True for the shipped generic driver for a class: matches *every*
    /// device of that class, last. This is the safety net, not a fallback
    /// hack — it is a real driver (see [`crate::generic`]).
    pub is_generic: bool,
    /// What this driver can do.
    pub capabilities: Capabilities,
    /// One plain-English sentence: what the user gets with this driver.
    pub description: String,
    /// Download URL (empty for built-ins). The mirror is configurable by
    /// the user; only HTTPS sources are accepted by the manager.
    pub download_url: String,
    /// Payload size in bytes (`0` when built-in/unknown).
    pub size_bytes: u64,
    /// Expected SHA-256 of the payload, hex (empty = the mirror has not
    /// published one yet; the manager warns loudly and, by default,
    /// refuses — see [`crate::manager::Policy`]).
    pub sha256: String,
    /// Authenticode signer name for Windows `.sys` packages (empty when
    /// unsigned or not applicable). The manager can require it via policy.
    pub signature: String,
    /// True when a LoOS LOOSSIG1 signature over this payload verified
    /// (digest + RSA self-consistency; chain trust is separate policy).
    pub signature_verified: bool,
    /// True when the machine must reboot for this driver to take over.
    pub needs_reboot: bool,
    /// True when the driver needs a firmware/microcode blob (e.g. AMD,
    /// NVIDIA GSP).
    pub needs_firmware: bool,
    /// Licence of the driver payload ("MIT", "GPL-2.0", "Proprietary", …).
    pub license: String,
}

impl DriverInfo {
    /// Match score of this driver against `dev`, Windows-INF style: higher
    /// is a better match, `None` is "does not drive this device".
    ///
    /// * 1000 — exact vendor + device + subsystem
    /// * 900 — exact vendor + device
    /// * 700 — vendor + full class (any device by that vendor in the class)
    /// * 600 — vendor + class base only
    /// * 500 — full class only (base + sub)
    /// * 300 — class base only
    /// * 200 — ACPI `_HID`/`_CID`
    /// * 100 — the generic driver for this class
    pub fn score(&self, dev: &DeviceId) -> Option<u16> {
        if self.class != dev.class {
            return None;
        }
        if self.is_generic {
            return Some(100);
        }
        match (self.bus, dev.bus) {
            (BusKind::Acpi, BusKind::Acpi) => {
                if !self.acpi_hid.is_empty() && (self.acpi_hid == dev.acpi_hid || self.acpi_hid == dev.acpi_cid) {
                    Some(200)
                } else {
                    None
                }
            }
            (BusKind::Platform, BusKind::Platform) => {
                // Platform generics match by class (handled above); a named
                // platform driver such as PS/2 matches its ACPI ids too.
                if dev.acpi_hid.is_empty() && dev.vendor == 0 && dev.device == 0 {
                    Some(150)
                } else {
                    None
                }
            }
            (a, b) if a == b => {
                if self.vendor_id != 0 && self.vendor_id != dev.vendor {
                    return None;
                }
                if self.device_id != 0 && self.device_id != dev.device {
                    return None;
                }
                if self.subsystem != 0 {
                    let want = ((dev.subsystem_vendor as u32) << 16) | dev.subsystem as u32;
                    if want != self.subsystem {
                        return None;
                    }
                    return Some(1000);
                }
                if self.vendor_id != 0 && self.device_id != 0 {
                    return Some(900);
                }
                // From here the driver names no exact device, so it matches
                // by vendor/class. A class byte the driver *specifies* must
                // match exactly; `0xFF` means "any".
                if self.class_base != 0xff && self.class_base != dev.class_base() {
                    return None;
                }
                if self.class_sub != 0xff && self.class_sub != dev.class_sub() {
                    return None;
                }
                match (self.vendor_id != 0, self.class_base != 0xff, self.class_sub != 0xff) {
                    (true, true, true) => Some(700),
                    (true, true, false) => Some(600),
                    (_, true, true) => Some(500),
                    (_, true, false) => Some(300),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// True when this driver needs to be downloaded before it can run.
    pub fn needs_download(&self) -> bool {
        !self.kind.is_installed()
    }

    /// Parse a `.loosdrv` manifest — the text file every downloadable driver
    /// package carries next to its payload.
    ///
    /// Format: one `key=value` per line, `#` comments, blank lines ignored.
    /// Required: `id`, `name`, `class`. Everything else has a sane default.
    /// Unknown keys are ignored (old LoOS reads new packages).
    pub fn parse_manifest(text: &str) -> Result<DriverInfo, String> {
        let mut d = DriverInfo {
            id: String::new(),
            name: String::new(),
            vendor: "Unknown".to_string(),
            version: "1.0.0".to_string(),
            class: DeviceClass::Other,
            kind: DriverKind::DownloadedNative,
            tier: Tier::Standard,
            bus: BusKind::Pci,
            vendor_id: 0,
            device_id: 0,
            subsystem: 0,
            class_base: 0xff,
            class_sub: 0xff,
            acpi_hid: String::new(),
            is_generic: false,
            capabilities: Capabilities::default(),
            description: String::new(),
            download_url: String::new(),
            size_bytes: 0,
            sha256: String::new(),
            signature: String::new(),
            signature_verified: false,
            needs_reboot: false,
            needs_firmware: false,
            license: String::new(),
        };
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else { continue };
            let (key, value) = (key.trim().to_ascii_lowercase(), value.trim());
            match key.as_str() {
                "id" => d.id = value.to_string(),
                "name" => d.name = value.to_string(),
                "vendor" => d.vendor = value.to_string(),
                "version" => d.version = value.to_string(),
                "class" => d.class = DeviceClass::parse(value).ok_or_else(|| format!("unknown class {value:?}"))?,
                "kind" => d.kind = DriverKind::parse(value).ok_or_else(|| format!("unknown kind {value:?}"))?,
                "tier" => d.tier = Tier::parse(value).ok_or_else(|| format!("unknown tier {value:?}"))?,
                "bus" => {
                    d.bus = match value.to_ascii_lowercase().as_str() {
                        "pci" => BusKind::Pci,
                        "usb" => BusKind::Usb,
                        "acpi" => BusKind::Acpi,
                        "platform" => BusKind::Platform,
                        _ => return Err(format!("unknown bus {value:?}")),
                    }
                }
                "vendor-id" | "vid" => d.vendor_id = parse_u16(value)?,
                "device-id" | "pid" => d.device_id = parse_u16(value)?,
                "subsystem" => d.subsystem = parse_u32(value)?,
                "class-base" => d.class_base = parse_u16(value)? as u8,
                "class-sub" => d.class_sub = parse_u16(value)? as u8,
                "acpi-hid" => {
                    d.acpi_hid = value.to_string();
                    d.bus = BusKind::Acpi;
                }
                "generic" => d.is_generic = parse_bool(value),
                "capabilities" => d.capabilities = parse_capabilities(value),
                "description" => d.description = value.to_string(),
                "url" | "download-url" => d.download_url = value.to_string(),
                "size" | "size-bytes" => d.size_bytes = value.parse().map_err(|_| format!("bad size {value:?}"))?,
                "sha256" => d.sha256 = value.to_ascii_lowercase(),
                "signature" => d.signature = value.to_string(),
                "signature-verified" => d.signature_verified = parse_bool(value),
                "needs-reboot" => d.needs_reboot = parse_bool(value),
                "needs-firmware" => d.needs_firmware = parse_bool(value),
                "license" => d.license = value.to_string(),
                _ => {} // forward-compatible: ignore unknown keys
            }
        }
        if d.id.is_empty() {
            return Err("manifest is missing id=".to_string());
        }
        if d.name.is_empty() {
            return Err("manifest is missing name=".to_string());
        }
        if d.kind.is_installed() && d.is_generic {
            d.kind = DriverKind::GenericBasic;
        }
        Ok(d)
    }
}

fn parse_u16(s: &str) -> Result<u16, String> {
    let t = s.trim();
    let v = if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).map_err(|_| format!("bad number {s:?}"))?
    } else {
        t.parse().map_err(|_| format!("bad number {s:?}"))?
    };
    u16::try_from(v).map_err(|_| format!("number out of range {s:?}"))
}

fn parse_u32(s: &str) -> Result<u32, String> {
    let t = s.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).map_err(|_| format!("bad number {s:?}"))
    } else {
        t.parse().map_err(|_| format!("bad number {s:?}"))
    }
}

fn parse_bool(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "yes" | "true" | "1" | "on")
}

fn parse_capabilities(s: &str) -> Capabilities {
    let mut caps = Capabilities::default();
    for part in s.split(',') {
        caps.0 |= match part.trim().to_ascii_lowercase().as_str() {
            "modeset" => Capabilities::MODESET,
            "accel-2d" | "2d" => Capabilities::ACCEL_2D,
            "accel-3d" | "3d" => Capabilities::ACCEL_3D,
            "multi-monitor" => Capabilities::MULTI_MONITOR,
            "hw-cursor" | "hardware-cursor" => Capabilities::HW_CURSOR,
            "audio-out" | "sound-out" => Capabilities::AUDIO_OUT,
            "audio-in" | "sound-in" | "microphone" => Capabilities::AUDIO_IN,
            "hdmi-audio" => Capabilities::HDMI_AUDIO,
            "gigabit" => Capabilities::GIGABIT,
            "wifi" | "wi-fi" => Capabilities::WIFI,
            "dma" => Capabilities::DMA,
            "msi" => Capabilities::MSI,
            "hotplug" => Capabilities::HOTPLUG,
            "powersave" | "power-saving" => Capabilities::POWERSAVE,
            "rect-present" | "partial-present" => Capabilities::RECT_PRESENT,
            _ => 0,
        };
    }
    caps
}

/// Compare two dotted version strings numerically (`1.10.0 > 1.9.9`).
pub fn version_cmp(a: &str, b: &str) -> core::cmp::Ordering {
    let parts = |v: &str| -> [u32; 4] {
        let mut out = [0u32; 4];
        for (i, seg) in v.split('.').take(4).enumerate() {
            out[i] = seg.trim().parse().unwrap_or(0);
        }
        out
    };
    parts(a).cmp(&parts(b))
}

/// The best driver for `dev` out of `catalog`, if any driver matches at all.
/// Ties break towards the better tier, then the newer version — the same
/// order Windows shows in its driver list.
pub fn best_match<'a>(dev: &DeviceId, catalog: &'a [DriverInfo]) -> Option<&'a DriverInfo> {
    catalog
        .iter()
        .filter_map(|d| d.score(dev).map(|s| (s, d.tier, d)))
        .max_by(|a, b| {
            a.0.cmp(&b.0)
                .then(a.1.cmp(&b.1))
                .then_with(|| version_cmp(&a.2.version, &b.2.version))
        })
        .map(|(_, _, d)| d)
}

fn builtin(
    id: &str,
    name: &str,
    vendor: &str,
    class: DeviceClass,
    tier: Tier,
    bus: BusKind,
    vendor_id: u16,
    device_id: u16,
    class_base: u8,
    class_sub: u8,
    caps: u32,
    description: &str,
) -> DriverInfo {
    DriverInfo {
        id: id.to_string(),
        name: name.to_string(),
        vendor: vendor.to_string(),
        version: "1.0.0".to_string(),
        class,
        kind: if tier == Tier::Generic { DriverKind::GenericBasic } else { DriverKind::Builtin },
        tier,
        bus,
        vendor_id,
        device_id,
        subsystem: 0,
        class_base,
        class_sub,
        acpi_hid: String::new(),
        is_generic: tier == Tier::Generic,
        capabilities: Capabilities(caps),
        description: description.to_string(),
        download_url: String::new(),
        size_bytes: 0,
        sha256: String::new(),
            signature: String::new(),
            signature_verified: false,
        needs_reboot: false,
        needs_firmware: false,
        license: "MIT (LoOS)".to_string(),
    }
}

/// The drivers LoOS ships in the OS image today — every one of them is
/// implemented in this crate and needs no download:
///
/// * **Display:** firmware-framebuffer Basic Display (the default, always),
///   virtio-gpu and Bochs/QEMU VGA above it.
/// * **Audio:** Intel HDA, with the Silent (dummy) audio as the generic.
/// * **Network:** e1000/e1000e, virtio-net, with Loopback as the generic.
/// * **Input / storage:** PS/2 input, USB HID (xHCI), NVMe and AHCI storage.
///   There is no virtio-blk implementation yet, so no listing is claimed.
///
/// A machine with *none* of the vendor drivers still gets a desktop, a
/// sound device and a network stack from the generic entries — exactly
/// like Windows' Basic Display + HD Audio inbox drivers, or Linux'
/// `simpledrm`.
pub fn builtin_catalog() -> Vec<DriverInfo> {
    const MODESET: u32 = Capabilities::MODESET;
    const ACCEL_2D: u32 = Capabilities::ACCEL_2D;
    const HW_CURSOR: u32 = Capabilities::HW_CURSOR;
    const AUDIO_OUT: u32 = Capabilities::AUDIO_OUT;
    const GIGABIT: u32 = Capabilities::GIGABIT;
    const DMA: u32 = Capabilities::DMA;
    const MSI: u32 = Capabilities::MSI;
    const HOTPLUG: u32 = Capabilities::HOTPLUG;
    let mut v = Vec::new();
    // --- Display ---
    let mut basic = builtin(
        "loos-basic-display",
        "LoOS Basic Display Driver",
        "LoOS",
        DeviceClass::Display,
        Tier::Generic,
        BusKind::Platform,
        0,
        0,
        0xff,
        0xff,
        0,
        "Uses the screen mode your firmware already set up. Works on every PC; no hardware acceleration or resolution change until a vendor display driver is installed.",
    );
    basic.is_generic = true;
    v.push(basic);
    v.push(builtin(
        "virtio-gpu",
        "Red Hat virtio GPU",
        "Red Hat",
        DeviceClass::Display,
        Tier::Standard,
        BusKind::Pci,
        0x1af4,
        0,
        0x03,
        0x00,
        MODESET | ACCEL_2D | HW_CURSOR | HOTPLUG,
        "The accelerated display driver for virtual machines (QEMU/KVM).",
    ));
    v.push(builtin(
        "qemu-vga",
        "QEMU VGA (Bochs)",
        "QEMU",
        DeviceClass::Display,
        Tier::Standard,
        BusKind::Pci,
        0x1234,
        0x1111,
        0x03,
        0x00,
        MODESET | ACCEL_2D | HW_CURSOR,
        "Display driver for QEMU/VirtualBox/VBoxVGA virtual machines; can change resolution.",
    ));
    // --- Audio ---
    v.push(builtin(
        "intel-hda",
        "Intel HD Audio",
        "Intel",
        DeviceClass::Audio,
        Tier::Standard,
        BusKind::Pci,
        0x8086,
        0,
        0x04,
        0x03,
        AUDIO_OUT | DMA,
        "Sound for Intel HD Audio controllers (speakers and headphones).",
    ));
    v.push(builtin(
        "loos-silent-audio",
        "LoOS Silent Audio (dummy)",
        "LoOS",
        DeviceClass::Audio,
        Tier::Generic,
        BusKind::Platform,
        0,
        0,
        0xff,
        0xff,
        AUDIO_OUT,
        "A pretend sound card that accepts sound and plays nothing. Apps never fail for lack of audio; install a sound driver to hear anything.",
    ));
    // --- Network ---
    v.push(builtin(
        "intel-e1000",
        "Intel 8254x Ethernet (e1000)",
        "Intel",
        DeviceClass::Network,
        Tier::Standard,
        BusKind::Pci,
        0x8086,
        0x100e,
        0x02,
        0x00,
        GIGABIT | DMA,
        "Wired networking for Intel e1000 adapters (QEMU's default NIC).",
    ));
    v.push(builtin(
        "intel-e1000e",
        "Intel 82574L Ethernet (e1000e)",
        "Intel",
        DeviceClass::Network,
        Tier::Standard,
        BusKind::Pci,
        0x8086,
        0x10d3,
        0x02,
        0x00,
        GIGABIT | DMA | MSI,
        "Wired networking for Intel e1000e adapters.",
    ));
    v.push(builtin(
        "virtio-net",
        "Red Hat virtio Net",
        "Red Hat",
        DeviceClass::Network,
        Tier::Standard,
        BusKind::Pci,
        0x1af4,
        0,
        0x02,
        0x00,
        GIGABIT | DMA | MSI | HOTPLUG,
        "The fast network driver for virtual machines (QEMU/KVM).",
    ));
    v.push(builtin(
        "loos-loopback-net",
        "LoOS Loopback Network",
        "LoOS",
        DeviceClass::Network,
        Tier::Generic,
        BusKind::Platform,
        0,
        0,
        0xff,
        0xff,
        0,
        "A virtual network card wired to itself. Local services and tests work with no network cable; install a NIC driver to reach the internet.",
    ));
    // --- Input / buses / storage ---
    let mut ps2 = builtin(
        "ps2-input",
        "PS/2 Keyboard & Mouse",
        "LoOS",
        DeviceClass::Input,
        Tier::Standard,
        BusKind::Acpi,
        0,
        0,
        0xff,
        0xff,
        HOTPLUG,
        "The built-in keyboard and mouse ports nearly every PC still has.",
    );
    ps2.acpi_hid = "PNP0303".to_string(); // keyboard; mouse PNP0F13 scores the same way
    v.push(ps2);
    v.push(builtin(
        "loos-generic-input",
        "LoOS Generic Input (PS/2 + HID)",
        "LoOS",
        DeviceClass::Input,
        Tier::Generic,
        BusKind::Platform,
        0,
        0,
        0xff,
        0xff,
        HOTPLUG,
        "Standard keyboard/mouse support. Works for USB and PS/2 devices without a vendor driver.",
    ));
    v.push(builtin(
        "usb-xhci",
        "USB xHCI Controller",
        "LoOS",
        DeviceClass::Bus,
        Tier::Standard,
        BusKind::Pci,
        0,
        0,
        0x0c,
        0x03,
        DMA | MSI | HOTPLUG,
        "USB 3.x host controller: keyboards, mice, drives and more.",
    ));
    v.push(builtin(
        "nvme-storage",
        "NVMe SSD Storage",
        "LoOS",
        DeviceClass::Storage,
        Tier::Standard,
        BusKind::Pci,
        0,
        0,
        0x01,
        0x08,
        DMA | MSI,
        "Fast SSDs on the NVMe interface.",
    ));
    v.push(builtin(
        "ahci-storage",
        "SATA AHCI Storage",
        "LoOS",
        DeviceClass::Storage,
        Tier::Standard,
        BusKind::Pci,
        0,
        0,
        0x01,
        0x06,
        DMA | MSI,
        "SATA disks and SSDs in AHCI mode.",
    ));
    v
}

/// Downloadable vendor drivers a LoOS user is likely to want first — the
/// "get the real driver" list. `mirror` is the user's configured driver
/// mirror base URL (HTTPS only; see [`crate::manager`]).
///
/// These entries are *catalog listings*: the manager downloads, verifies
/// (size + SHA-256 once the mirror publishes hashes) and installs them,
/// keeping the generic driver underneath until the vendor driver passes
/// its self-test. GPU entries use the open Linux KMS path from
/// `docs/DRIVERS.md` (the recommended AMD/NVIDIA plan), not the
/// proprietary Windows WDDM drivers.
pub fn vendor_catalog(mirror: &str) -> Vec<DriverInfo> {
    const MODESET: u32 = Capabilities::MODESET;
    const ACCEL_2D: u32 = Capabilities::ACCEL_2D;
    const ACCEL_3D: u32 = Capabilities::ACCEL_3D;
    const MULTI_MONITOR: u32 = Capabilities::MULTI_MONITOR;
    const HW_CURSOR: u32 = Capabilities::HW_CURSOR;
    const HDMI_AUDIO: u32 = Capabilities::HDMI_AUDIO;
    const GIGABIT: u32 = Capabilities::GIGABIT;
    const WIFI: u32 = Capabilities::WIFI;
    const DMA: u32 = Capabilities::DMA;
    const MSI: u32 = Capabilities::MSI;
    const HOTPLUG: u32 = Capabilities::HOTPLUG;
    const POWERSAVE: u32 = Capabilities::POWERSAVE;
    let mk = |id: &str,
              name: &str,
              vendor: &str,
              class: DeviceClass,
              kind: DriverKind,
              vendor_id: u16,
              device_id: u16,
              class_base: u8,
              class_sub: u8,
              caps: u32,
              description: &str,
              size: u64|
     -> DriverInfo {
        DriverInfo {
            id: id.to_string(),
            name: name.to_string(),
            vendor: vendor.to_string(),
            version: "1.0.0".to_string(),
            class,
            kind,
            tier: Tier::Accelerated,
            bus: BusKind::Pci,
            vendor_id,
            device_id,
            subsystem: 0,
            class_base,
            class_sub,
            acpi_hid: String::new(),
            is_generic: false,
            capabilities: Capabilities(caps),
            description: description.to_string(),
            download_url: format!("{mirror}/{id}.loosdrv-payload"),
            size_bytes: size,
            sha256: String::new(),
            signature: String::new(),
            signature_verified: false,
            needs_reboot: class == DeviceClass::Display,
            needs_firmware: class == DeviceClass::Display,
            license: "GPL-2.0 (open driver)".to_string(),
        }
    };
    alloc::vec![
        mk(
            "linux-amdgpu",
            "AMD Radeon (amdgpu + Mesa RADV)",
            "AMD",
            DeviceClass::Display,
            DriverKind::LinuxKmd,
            0x1002,
            0,
            0x03,
            0x00,
            MODESET | ACCEL_2D | ACCEL_3D | MULTI_MONITOR | HW_CURSOR | HDMI_AUDIO | POWERSAVE,
            "Hardware-accelerated graphics for AMD Radeon cards, including 3D/Vulkan. Needs the GPU firmware blob, which is downloaded with the driver.",
            48_000_000,
        ),
        mk(
            "linux-nouveau-nvk",
            "NVIDIA GeForce (nouveau + NVK)",
            "NVIDIA",
            DeviceClass::Display,
            DriverKind::LinuxKmd,
            0x10de,
            0,
            0x03,
            0x00,
            MODESET | ACCEL_2D | ACCEL_3D | MULTI_MONITOR | HW_CURSOR | HDMI_AUDIO | POWERSAVE,
            "Hardware-accelerated graphics for NVIDIA GeForce cards (open driver). Recent cards also need signed GSP firmware, downloaded with the driver.",
            36_000_000,
        ),
        mk(
            "linux-r8169",
            "Realtek RTL81xx Ethernet (r8169)",
            "Realtek",
            DeviceClass::Network,
            DriverKind::LinuxKmd,
            0x10ec,
            0x8168,
            0x02,
            0x00,
            GIGABIT | DMA | MSI | POWERSAVE,
            "Gigabit wired networking for Realtek RTL8111/8168 adapters, common on desktop and laptop boards.",
            800_000,
        ),
        mk(
            "linux-iwlwifi",
            "Intel Wireless (iwlwifi)",
            "Intel",
            DeviceClass::Network,
            DriverKind::LinuxKmd,
            0x8086,
            0,
            0x02,
            0x80,
            WIFI | DMA | MSI | POWERSAVE,
            "Wi-Fi for Intel wireless adapters. Needs the adapter firmware, downloaded with the driver.",
            9_000_000,
        ),
        mk(
            "linux-e1000-ko",
            "Intel e1000 Ethernet (.ko)",
            "Intel (Linux)",
            DeviceClass::Network,
            DriverKind::LinuxKmd,
            0x8086,
            0x100e,
            0x02,
            0x00,
            GIGABIT | DMA,
            "The Linux e1000 kernel module (.ko) for Intel 82540EM-class adapters, loaded by the LoOS Linux module host.",
            180_000,
        ),
        mk(
            "linux-virtio-net-ko",
            "Red Hat virtio Net (.ko)",
            "Red Hat (Linux)",
            DeviceClass::Network,
            DriverKind::LinuxKmd,
            0x1af4,
            0,
            0x02,
            0x00,
            GIGABIT | DMA | MSI | HOTPLUG,
            "The Linux virtio-net kernel module (.ko) for virtual machines, loaded by the LoOS Linux module host.",
            90_000,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pci_hardware_ids_most_specific_first() {
        let d = DeviceId::pci(0x8086, 0x100e, 0x8086, 0x1234, 0x0200_00, 6);
        let ids = d.hardware_ids();
        assert_eq!(ids[0], "PCI\\VEN_8086&DEV_100E&SUBSYS_12348086");
        assert_eq!(ids[1], "PCI\\VEN_8086&DEV_100E");
        assert_eq!(ids[2], "PCI\\VEN_8086&CC_0200");
        assert_eq!(ids[3], "PCI\\CC_0200");
        assert_eq!(d.class, DeviceClass::Network);
        assert_eq!(d.friendly_name(), "Intel 82540EM Gigabit Ethernet (e1000)");
    }

    #[test]
    fn exact_beats_vendor_beats_class_beats_generic() {
        let catalog = builtin_catalog();
        let mut vendor = DriverInfo::parse_manifest(
            "id=linux-r8169\nname=Realtek r8169\nclass=network\nkind=linux\nbus=pci\nvendor-id=0x10ec\ndevice-id=0x8168\n",
        )
        .unwrap();
        vendor.tier = Tier::Vendor;
        let mut all = catalog.clone();
        all.push(vendor);

        let e1000 = DeviceId::pci(0x8086, 0x100e, 0, 0, 0x0200_00, 0);
        assert_eq!(best_match(&e1000, &all).unwrap().id, "intel-e1000");

        let realtek = DeviceId::pci(0x10ec, 0x8168, 0, 0, 0x0200_00, 0);
        assert_eq!(best_match(&realtek, &all).unwrap().id, "linux-r8169");

        // A NIC LoOS has never heard of still gets the generic driver.
        let mystery = DeviceId::pci(0x9999, 0x4242, 0, 0, 0x0200_00, 0);
        let m = best_match(&mystery, &all).unwrap();
        assert_eq!(m.id, "loos-loopback-net");
        assert!(m.is_generic);
    }

    #[test]
    fn generic_display_matches_any_gpu_but_loses_to_vendor() {
        let mut catalog = builtin_catalog();
        catalog.extend(vendor_catalog("https://drivers.example.test"));
        let radeon = DeviceId::pci(0x1002, 0x73ff, 0, 0, 0x0300_02, 0);
        assert_eq!(best_match(&radeon, &catalog).unwrap().id, "linux-amdgpu");
        let unknown_gpu = DeviceId::pci(0x7777, 0x0001, 0, 0, 0x0300_00, 0);
        assert_eq!(best_match(&unknown_gpu, &catalog).unwrap().id, "loos-basic-display");
    }

    #[test]
    fn usb_and_acpi_ids() {
        let u = DeviceId::usb(0x046d, 0xc31c, 0x0301_00, "Logitech Keyboard");
        assert_eq!(u.hardware_ids()[0], "USB\\VID_046D&PID_C31C");
        assert_eq!(u.friendly_name(), "Logitech Keyboard");
        // USB classes are not PCI class codes: HID (0x03) is Input, not Display.
        assert_eq!(u.class, DeviceClass::Input);
        assert_eq!(DeviceId::usb(0, 0, 0x0806_50, "").class, DeviceClass::Storage);
        assert_eq!(DeviceId::usb(0, 0, 0x0202_00, "").class, DeviceClass::Network);
        assert_eq!(DeviceId::usb(0, 0, 0x0101_00, "").class, DeviceClass::Audio);
        assert_eq!(DeviceId::usb(0, 0, 0x0e01_00, "").class, DeviceClass::Display);
        let a = DeviceId::acpi("PNP0F13", "PNP0F12", DeviceClass::Input, "");
        assert_eq!(a.hardware_ids(), alloc::vec!["ACPI\\PNP0F13", "ACPI\\PNP0F12"]);
    }

    #[test]
    fn usb_hid_device_matches_generic_input_not_display() {
        let catalog = builtin_catalog();
        let kbd = DeviceId::usb(0x046d, 0xc31c, 0x0301_00, "USB Keyboard");
        let m = best_match(&kbd, &catalog).unwrap();
        assert_eq!(m.id, "loos-generic-input");
        assert_eq!(m.class, DeviceClass::Input);
    }

    #[test]
    fn rect_present_capability_is_listed_and_parsed() {
        let text = "id=x\nname=y\nclass=display\ncapabilities=rect-present,modeset\n";
        let d = DriverInfo::parse_manifest(text).unwrap();
        assert!(d.capabilities.has(Capabilities::RECT_PRESENT | Capabilities::MODESET));
        let labels = d.capabilities.labels();
        assert!(labels.contains(&"partial-screen present"));
        assert!(labels.contains(&"can change resolution"));
    }

    #[test]
    fn manifest_round_trip_and_errors() {
        let text = "\
# Realtek driver
id=linux-r8169
name=Realtek RTL81xx Ethernet (r8169)
vendor=Realtek
version=22.1.0
class=network
kind=linux-kmd
tier=vendor
bus=pci
vendor-id=0x10ec
device-id=0x8168
capabilities=gigabit,dma,msi
description=Gigabit wired networking.
url=https://drivers.example.test/linux-r8169.payload
size=812345
sha256=ABCDEF
needs-reboot=no
license=GPL-2.0
future-key=ignored
";
        let d = DriverInfo::parse_manifest(text).unwrap();
        assert_eq!(d.id, "linux-r8169");
        assert_eq!(d.vendor_id, 0x10ec);
        assert_eq!(d.device_id, 0x8168);
        assert!(d.capabilities.has(Capabilities::GIGABIT | Capabilities::DMA));
        assert_eq!(d.sha256, "abcdef");
        assert_eq!(d.size_bytes, 812345);
        assert!(d.needs_download());
        assert!(DriverInfo::parse_manifest("name=No id\nclass=network\n").is_err());
        assert!(DriverInfo::parse_manifest("id=x\nname=y\nclass=wizard\n").is_err());
    }

    #[test]
    fn version_compare_is_numeric() {
        assert_eq!(version_cmp("1.10.0", "1.9.9"), core::cmp::Ordering::Greater);
        assert_eq!(version_cmp("2.0", "2.0.0"), core::cmp::Ordering::Equal);
    }

    #[test]
    fn capabilities_labels() {
        let c = Capabilities(Capabilities::ACCEL_3D | Capabilities::HDMI_AUDIO);
        assert_eq!(c.labels(), alloc::vec!["3D acceleration", "sound through the monitor (HDMI)"]);
    }
}
