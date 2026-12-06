//! LoOS Store: the local app catalog and its install model.
//!
//! The store is deliberately **local only**. The catalog is compiled into the shell, so opening
//! the store does not open a socket, ask for an account or report usage. Every entry names the
//! layer that runs it:
//!
//! * [`Source::Windows`] — Win32 / Wine applications on the Windows layer,
//! * [`Source::Linux`] — ELF applications on the Linux layer (`loos-lin`),
//! * [`Source::MacOs`] — Mach-O applications through Prism,
//! * [`Source::Loos`] — applications written for LoOS itself.
//!
//! [`catalog`] holds the curated list; [`model`] holds the pure search/filter/install state used
//! by the GUI. Both are `no_std` + `alloc` and unit-tested on the host.
#![no_std]

extern crate alloc;

pub mod catalog;
pub mod model;

pub use catalog::{CatalogApp, Category, Runtime, Source, CATALOG};
pub use model::{Store, View, MAX_RESULTS};
