//! Hardware-agnostic device drivers.
//!
//! Every driver talks to hardware only through the traits in [`hw`], so the whole crate is safe code
//! that is unit-tested on the host against mock devices. The kernel supplies the real port/MMIO/DMA
//! implementations (the only `unsafe`).
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod acpi;
pub mod ahci;
pub mod catalog;
pub mod compat;
pub mod display;
pub mod generic;
pub mod manager;
pub mod e1000;
pub mod gpu;
pub mod hda;
pub mod hw;
pub mod input;
pub mod nvme;
pub mod pci;
pub mod ps2;
pub mod storage;
pub mod usb;
pub mod xhci;
pub mod virtio_gpu;
pub mod virtio_net;

pub use catalog::{format_catalog, parse_catalog, sign_catalog, verify_and_parse_catalog, verify_and_parse_catalog_at, CatalogError};
pub use compat::{builtin_catalog, vendor_catalog, BusKind, Capabilities, Device, DeviceClass, DeviceId, DriverInfo, DriverKind, Tier};
pub use generic::{AudioDevice, DisplayDevice, InputQueue, LoopbackNic, OffscreenDisplay, SilentAudio};
pub use manager::{DeviceReport, DriverLoader, Manager, NoopLoader, Policy, Status};

/// Errors common to all drivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriverError {
    /// Device did not respond within the polling budget.
    Timeout,
    /// Device reported something the driver does not understand.
    Protocol,
    /// Caller passed an invalid argument (size, geometry, format).
    Invalid,
    /// No descriptor / buffer space available right now.
    Busy,
}
