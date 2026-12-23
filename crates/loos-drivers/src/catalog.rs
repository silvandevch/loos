//! Signed driver catalogs: one signature over the whole download index.
//!
//! Format (text, one entry per line, `|`-separated, no quoting — string
//! fields must not contain `|` or newlines):
//!
//! ```text
//! LOOSDRV-CATALOG/1
//! id|name|vendor|version|class|kind|tier|bus|vendor_id|device_id|subsystem|class_base|class_sub|acpi_hid|is_generic|license|sha256|download_url|description
//! ```
//!
//! Signing reuses the LoOS `LOOSSIG1` codesign trailer (same trust model
//! as `.sys`/`.ko` images): [`verify_and_parse_catalog`] requires a valid
//! signature whose chain reaches the pinned LoOS root before any entry is
//! trusted. Unsigned, self-signed and tampered catalogs are refused.

use crate::compat::{BusKind, Capabilities, DeviceClass, DriverInfo, DriverKind, Tier};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

pub const CATALOG_HEADER: &str = "LOOSDRV-CATALOG/1";

/// Why a catalog (signed or not) could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogError {
    /// No LOOSSIG1 trailer: the bytes are unsigned.
    Unsigned,
    /// Trailer present but the signature does not verify (tampered bytes
    /// or a signer we cannot validate).
    BadSignature(String),
    /// First line is not the catalog header.
    BadHeader,
    /// A line did not parse (line number is 1-based, header is line 1).
    BadLine(usize, String),
    /// A field value would corrupt the line format (contains `|`/newline).
    BadField(String),
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CatalogError::Unsigned => write!(f, "catalog is unsigned"),
            CatalogError::BadSignature(why) => write!(f, "catalog signature invalid: {why}"),
            CatalogError::BadHeader => write!(f, "missing {CATALOG_HEADER} header"),
            CatalogError::BadLine(n, why) => write!(f, "catalog line {n}: {why}"),
            CatalogError::BadField(name) => write!(f, "field '{name}' contains '|' or a newline"),
        }
    }
}

fn class_name(c: DeviceClass) -> &'static str {
    match c {
        DeviceClass::Display => "display",
        DeviceClass::Audio => "audio",
        DeviceClass::Network => "network",
        DeviceClass::Input => "input",
        DeviceClass::Storage => "storage",
        DeviceClass::Bus => "bus",
        DeviceClass::Power => "power",
        DeviceClass::Other => "other",
    }
}

fn class_from_name(s: &str) -> Result<DeviceClass, CatalogError> {
    Ok(match s {
        "display" => DeviceClass::Display,
        "audio" => DeviceClass::Audio,
        "network" => DeviceClass::Network,
        "input" => DeviceClass::Input,
        "storage" => DeviceClass::Storage,
        "bus" => DeviceClass::Bus,
        "power" => DeviceClass::Power,
        "other" => DeviceClass::Other,
        other => return Err(CatalogError::BadField(format!("class '{other}'"))),
    })
}

fn kind_name(k: DriverKind) -> &'static str {
    match k {
        DriverKind::GenericBasic => "generic",
        DriverKind::Builtin => "builtin",
        DriverKind::DownloadedNative => "native",
        DriverKind::LinuxKmd => "linux-kmd",
        DriverKind::WindowsSys => "windows-sys",
    }
}

fn kind_from_name(s: &str) -> Result<DriverKind, CatalogError> {
    Ok(match s {
        "generic" => DriverKind::GenericBasic,
        "builtin" => DriverKind::Builtin,
        "native" => DriverKind::DownloadedNative,
        "linux-kmd" => DriverKind::LinuxKmd,
        "windows-sys" => DriverKind::WindowsSys,
        other => return Err(CatalogError::BadField(format!("kind '{other}'"))),
    })
}

fn tier_name(t: Tier) -> &'static str {
    match t {
        Tier::Generic => "generic",
        Tier::Standard => "standard",
        Tier::Vendor => "vendor",
        Tier::Accelerated => "accelerated",
    }
}

fn tier_from_name(s: &str) -> Result<Tier, CatalogError> {
    Ok(match s {
        "generic" => Tier::Generic,
        "standard" => Tier::Standard,
        "vendor" => Tier::Vendor,
        "accelerated" => Tier::Accelerated,
        other => return Err(CatalogError::BadField(format!("tier '{other}'"))),
    })
}

fn bus_name(b: BusKind) -> &'static str {
    match b {
        BusKind::Pci => "pci",
        BusKind::Usb => "usb",
        BusKind::Acpi => "acpi",
        BusKind::Platform => "platform",
    }
}

fn bus_from_name(s: &str) -> Result<BusKind, CatalogError> {
    Ok(match s {
        "pci" => BusKind::Pci,
        "usb" => BusKind::Usb,
        "acpi" => BusKind::Acpi,
        "platform" => BusKind::Platform,
        other => return Err(CatalogError::BadField(format!("bus '{other}'"))),
    })
}

fn check_field(name: &str, value: &str) -> Result<(), CatalogError> {
    if value.contains('|') || value.contains('\n') {
        return Err(CatalogError::BadField(name.to_string()));
    }
    Ok(())
}

/// Serialize catalog entries (unsigned). String fields containing `|` or
/// newlines are rejected rather than silently corrupting the format.
pub fn format_catalog(entries: &[DriverInfo]) -> Result<Vec<u8>, CatalogError> {
    let mut out = format!("{CATALOG_HEADER}\n");
    for e in entries {
        for (name, value) in [
            ("id", &e.id),
            ("name", &e.name),
            ("vendor", &e.vendor),
            ("version", &e.version),
            ("acpi_hid", &e.acpi_hid),
            ("license", &e.license),
            ("sha256", &e.sha256),
            ("download_url", &e.download_url),
            ("description", &e.description),
        ] {
            check_field(name, value)?;
        }
        out.push_str(&format!(
            "{}|{}|{}|{}|{}|{}|{}|{}|0x{:x}|0x{:x}|0x{:x}|0x{:x}|0x{:x}|{}|{}|{}|{}|{}|{}\n",
            e.id,
            e.name,
            e.vendor,
            e.version,
            class_name(e.class),
            kind_name(e.kind),
            tier_name(e.tier),
            bus_name(e.bus),
            e.vendor_id,
            e.device_id,
            e.subsystem,
            e.class_base,
            e.class_sub,
            e.acpi_hid,
            e.is_generic as u8,
            e.license,
            e.sha256,
            e.download_url,
            e.description,
        ));
    }
    Ok(out.into_bytes())
}

fn parse_u64(s: &str, line: usize, field: &str) -> Result<u64, CatalogError> {
    let s = s.trim();
    let v = if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16)
    } else {
        s.parse::<u64>()
    };
    v.map_err(|_| CatalogError::BadLine(line, format!("bad {field} '{s}'")))
}

fn bad_line<T>(line: usize, why: impl Into<String>) -> Result<T, CatalogError> {
    Err(CatalogError::BadLine(line, why.into()))
}

/// Parse an (unsigned) catalog text. Signing is handled by
/// [`verify_and_parse_catalog`]; this is for tooling/tests.
pub fn parse_catalog(bytes: &[u8]) -> Result<Vec<DriverInfo>, CatalogError> {
    let text = core::str::from_utf8(bytes).map_err(|_| CatalogError::BadLine(0, "catalog is not UTF-8".to_string()))?;
    let mut lines = text.lines();
    match lines.next() {
        Some(first) if first.trim() == CATALOG_HEADER => {}
        _ => return Err(CatalogError::BadHeader),
    }
    let mut entries = Vec::new();
    for (i, line) in lines.enumerate() {
        let n = i + 2; // header is line 1
        if line.trim().is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split('|').collect();
        if f.len() != 19 {
            return bad_line(n, format!("expected 19 fields, found {}", f.len()));
        }
        let info = DriverInfo {
            id: f[0].to_string(),
            name: f[1].to_string(),
            vendor: f[2].to_string(),
            version: f[3].to_string(),
            class: class_from_name(f[4]).map_err(|e| wrap_field(n, e))?,
            kind: kind_from_name(f[5]).map_err(|e| wrap_field(n, e))?,
            tier: tier_from_name(f[6]).map_err(|e| wrap_field(n, e))?,
            bus: bus_from_name(f[7]).map_err(|e| wrap_field(n, e))?,
            vendor_id: parse_u64(f[8], n, "vendor_id")? as u16,
            device_id: parse_u64(f[9], n, "device_id")? as u16,
            subsystem: parse_u64(f[10], n, "subsystem")? as u32,
            class_base: parse_u64(f[11], n, "class_base")? as u8,
            class_sub: parse_u64(f[12], n, "class_sub")? as u8,
            acpi_hid: f[13].to_string(),
            is_generic: match f[14] {
                "0" => false,
                "1" => true,
                other => return bad_line(n, format!("bad is_generic '{other}'")),
            },
            capabilities: Capabilities::default(),
            description: f[18].to_string(),
            download_url: f[17].to_string(),
            size_bytes: 0,
            sha256: f[16].to_string(),
            signature: String::new(),
            signature_verified: false,
            needs_reboot: false,
            needs_firmware: false,
            license: f[15].to_string(),
        };
        if info.id.is_empty() {
            return bad_line(n, "empty driver id");
        }
        entries.push(info);
    }
    Ok(entries)
}

fn wrap_field(line: usize, e: CatalogError) -> CatalogError {
    match e {
        CatalogError::BadField(why) => CatalogError::BadLine(line, why),
        other => other,
    }
}

/// Verify the LOOSSIG1 signature over a catalog against the pinned LoOS
/// root and parse it. Unsigned bytes are [`CatalogError::Unsigned`];
/// tampered or untrusted/self-signed bytes are [`CatalogError::BadSignature`].
pub fn verify_and_parse_catalog(signed: &[u8]) -> Result<Vec<DriverInfo>, CatalogError> {
    verify_and_parse_catalog_at(signed, loos_security::codesign::wall_clock())
}

/// Like [`verify_and_parse_catalog`] at an explicit verification time.
pub fn verify_and_parse_catalog_at(signed: &[u8], now: i64) -> Result<Vec<DriverInfo>, CatalogError> {
    let parsed = loos_security::codesign::parse(signed).map_err(|_| CatalogError::Unsigned)?;
    loos_security::codesign::verify_pinned_at(signed, now)
        .map_err(|e| CatalogError::BadSignature(format!("{e:?}")))?;
    parse_catalog(parsed.image)
}

/// Sign catalog text with the `(n, d)` key whose certificate chain (leaf
/// first) is `chain`. Used by tests and catalog tooling; production
/// mirrors sign with their release key.
pub fn sign_catalog(unsigned: &[u8], chain: &[&[u8]], n: &[u8], d: &[u8], time: u64) -> Vec<u8> {
    loos_security::codesign::sign_image(unsigned, chain, n, d, time)
}

impl crate::manager::Manager {
    /// Verify a signed catalog and merge its entries (same-id entries
    /// replace existing ones). Returns the number of entries added.
    /// Unsigned or tampered catalogs are refused wholesale.
    pub fn add_signed_catalog(&mut self, signed: &[u8]) -> Result<usize, CatalogError> {
        let entries = verify_and_parse_catalog(signed)?;
        let n = entries.len();
        for e in entries {
            self.add_catalog(e);
        }
        Ok(n)
    }
}
