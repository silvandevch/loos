//! `loos-syshost` — Windows `.sys` driver support for LoOS.
//!
//! Three layers, each honest about what it is:
//!
//! 1. **Analysis** (`pe`, `inf`): parse a PE32+ driver image and its INF
//!    package, classify it (class driver / NDIS miniport / WDDM miniport /
//!    KMDF), and say in plain English whether LoOS can run it. This layer
//!    is safe code and is what the driver manager shows the user.
//! 2. **Host** (`nt`, `load`): map the image, bind its imports to a Rust
//!    implementation of the NT kernel subset (device objects, IRPs, pool,
//!    symlinks), and call `DriverEntry` for real. On the host this runs
//!    under `mmap`; in the kernel it needs the VA allocator + executable
//!    data policy that the next kernel step provides.
//! 3. **Bridges** (`ndis`, `dxgk`): miniport registration and packet /
//!    frame flow to LoOS class interfaces (`hw::Nic`, display scanout),
//!    implementing the documented subsets in those modules.
//!
//! The test suite builds synthetic `.sys` images byte-by-byte and runs
//! their entry points end-to-end (create device → IOCTL echo; NDIS
//! register → send/receive; DXGK register → present), so the ABI bridges
//! are proven rather than asserted.

// ABI structs mirror Windows layouts field-for-field; per-field docs would
// only restate the NT headers, so the module docs carry the layout story.
#![allow(missing_docs)]
#![cfg_attr(target_os = "none", no_std)]

extern crate alloc;

pub mod dxgk;
pub mod kmdf;
#[cfg(any(test, feature = "testdata"))]
pub mod testdata;
pub mod inf;
pub mod load;
pub mod ndis;
pub mod nt;
pub mod pe;

pub use load::{load_and_start, load_image, LoadedSys};
pub use nt::NtHost;
pub use pe::{assess, parse, Assessment, SysImage, SysKind};
