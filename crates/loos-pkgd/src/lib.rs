//! `pkgd` core: one local package service for apt mirrors.
//!
//! The service is deliberately I/O-free. A [`Transport`] supplies bytes (the shell uses the
//! native HTTPS stack; tests use a fixture), and a [`loos_dpkg::archive::Sink`] receives files
//! during unpack. That keeps every decision — source parsing, Release checks, index parsing,
//! SHA-256 verification, plan construction and download — host-testable and deterministic.
//!
//! Scope of this slice:
//! * apt `sources.list` and deb822 `.sources` entries, including the Ubuntu preset;
//! * `Release` parsing and Index/Package SHA-256 + size verification;
//! * `Packages.gz`/`Packages` indexes and `.deb` pool downloads;
//! * dependency plans via `loos-dpkg` (the shell installs the named package; base libraries are
//!   provided by the Linux layer);
//! * Trust: HTTPS (or a private-network HTTP mirror) and hashes from the Release file. OpenPGP
//!   verification of `InRelease`/`Release.gpg` is explicitly **not** claimed here yet.
#![no_std]

extern crate alloc;

pub mod index;
pub mod catalog;
pub mod chocolatey;
pub mod json;
pub mod sqlite;
pub mod wingetidx;
pub mod openpgp;
pub mod pe;
pub mod pwsh;
pub mod release;
pub mod service;
pub mod sha3;
pub mod snap;
pub mod snaprun;
pub mod snapstore;
pub mod sources;

pub use index::{Entry, Index};
pub use openpgp::{Keyring, verify_clearsigned};
pub use release::{HashEntry, Release};
pub use service::{InstallReport, RefreshReport, Service, Transport};
pub use sources::{parse_sources, Source};

/// Errors shared by the package service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The source URI is not acceptable under the privacy policy.
    SourceRejected(&'static str),
    /// A URL could not be built from untrusted metadata.
    BadUrl,
    /// Transport failure (DNS, TLS, HTTP, timeout).
    Transport,
    /// HTTP success but the payload is too large for this service.
    TooLarge,
    /// A Release/Index/control file is malformed.
    Parse,
    /// A hash or size did not verify.
    Hash,
    /// The OpenPGP signature is absent, malformed or does not verify.
    Signature(&'static str),
    /// No trusted OpenPGP key matched the signature issuer.
    NoKey,
    /// The Release suite/date is not acceptable.
    Release(&'static str),
    /// The requested package is not in the index.
    NotFound,
    /// The .deb payload cannot be unpacked yet (unsupported compression).
    Compression,
    /// The .deb is malformed.
    Archive,
    /// A package's install script is beyond what is read of it, for this reason.
    Script(&'static str),
    /// A caller-owned sink refused a file.
    Sink,
}
