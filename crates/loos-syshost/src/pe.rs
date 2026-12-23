//! PE32+ `.sys` analysis: parse a Windows kernel driver image and say,
//! in plain English, what kind of driver it is and whether LoOS can run it.
//!
//! This is the safe half of `.sys` support (no execution): the same parser
//! the loader (`crate::load`) maps the image with, and the assessment the
//! driver manager shows when a user points LoOS at a Windows driver package.

use alloc::format;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeError {
    /// Structurally not a usable PE image.
    Malformed(&'static str),
    /// A valid PE, but not one LoOS runs (not x86-64 / not PE32+).
    Unsupported(&'static str),
}

impl core::fmt::Display for PeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            PeError::Malformed(why) => write!(f, "malformed PE image: {why}"),
            PeError::Unsupported(why) => write!(f, "unsupported PE image: {why}"),
        }
    }
}

/// One section of the image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// Section name (`.text`, `.data`, …), NUL-trimmed.
    pub name: String,
    /// Virtual address (RVA) it loads at.
    pub rva: u32,
    /// Virtual size.
    pub vsize: u32,
    /// File offset of the raw data.
    pub raw_ptr: u32,
    /// Raw data size in the file.
    pub raw_size: u32,
    /// Section characteristics (executable/read/write bits).
    pub chars: u32,
}

/// One imported function (or ordinal) and where its IAT slot lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Import {
    /// DLL the driver imports from (`ntoskrnl.exe`, `ndis.sys`, …), lowercased.
    pub dll: String,
    /// Function name, or `None` for an ordinal import.
    pub name: Option<String>,
    /// Ordinal, when imported by ordinal.
    pub ordinal: u32,
    /// IAT slot RVA (the loader patches the host address here).
    pub slot_rva: u32,
}

/// One exported function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Export {
    /// Exported name, if any.
    pub name: Option<String>,
    /// Ordinal (biased).
    pub ordinal: u32,
    /// Function RVA.
    pub rva: u32,
}

/// Signature information extracted from a driver image: either an
/// Authenticode WIN_CERTIFICATE (PKCS#7) or a LoOS `LOOSSIG1` trailer
/// (`loos_security::codesign`), the latter cryptographically verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SysSignature {
    /// Signer CN (best-effort extraction; empty when unreadable).
    pub signer: String,
    /// WIN_CERTIFICATE type (2 = PKCS_SIGNED_DATA); 0 for LoOS signatures.
    pub cert_type: u16,
    /// Total signature blob length in bytes.
    pub blob_len: usize,
    /// True when a LoOS signature verified (digest + RSA) over this image.
    pub verified: bool,
    /// True when this is a LoOS LOOSSIG1 signature (not Authenticode).
    pub loos_format: bool,
}

/// A parsed `.sys` image (headers + directory tables, not yet mapped).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SysImage {
    /// COFF machine (`0x8664` = x86-64; anything else is rejected).
    pub machine: u16,
    /// Subsystem (1 = Native, i.e. a driver; 2 = Windows GUI, 3 = console…).
    pub subsystem: u16,
    /// Entry point RVA (`DriverEntry` for a `.sys`).
    pub entry_rva: u32,
    /// Preferred image base.
    pub image_base: u64,
    /// Size of the mapped image.
    pub size_of_image: u32,
    /// Size of the headers.
    pub size_of_headers: u32,
    /// Section table.
    pub sections: Vec<Section>,
    /// Import table.
    pub imports: Vec<Import>,
    /// Export table (miniport drivers usually export little; still parsed).
    pub exports: Vec<Export>,
    /// DIR64 relocation RVAs (slots the loader rebases when the image moves).
    pub reloc_rvas: Vec<u32>,
    /// PE header checksum field (often 0 in drivers; informational).
    pub checksum: u32,
    /// Characteristics flags (e.g. `IMAGE_FILE_SYSTEM` for drivers).
    pub characteristics: u16,
    /// Authenticode signature, when the security directory is present.
    pub signature: Option<SysSignature>,
}

fn u16_at(b: &[u8], o: usize) -> Result<u16, PeError> {
    b.get(o..o + 2)
        .map(|x| u16::from_le_bytes([x[0], x[1]]))
        .ok_or(PeError::Malformed("truncated"))
}
fn u32_at(b: &[u8], o: usize) -> Result<u32, PeError> {
    b.get(o..o + 4)
        .map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
        .ok_or(PeError::Malformed("truncated"))
}
fn u64_at(b: &[u8], o: usize) -> Result<u64, PeError> {
    b.get(o..o + 8)
        .map(|x| u64::from_le_bytes(x.try_into().unwrap()))
        .ok_or(PeError::Malformed("truncated"))
}
fn cstr<'a>(b: &'a [u8], o: usize) -> Result<&'a str, PeError> {
    let s = b.get(o..).ok_or(PeError::Malformed("string outside image"))?;
    let n = s.iter().position(|&c| c == 0).ok_or(PeError::Malformed("unterminated string"))?;
    core::str::from_utf8(&s[..n]).map_err(|_| PeError::Malformed("non-ASCII name"))
}

/// Offset of `rva` in the file (section raw mapping), for reading tables
/// that live in sections. Headers map 1:1 below `size_of_headers`.
fn rva_to_off(img: &SysImage, rva: u32) -> Option<usize> {
    if rva < img.size_of_headers {
        return Some(rva as usize);
    }
    for s in &img.sections {
        if s.raw_size > 0 && rva >= s.rva && rva < s.rva + s.raw_size {
            return Some((s.raw_ptr + (rva - s.rva)) as usize);
        }
    }
    None
}

/// Parse a PE32+ image. Rejects anything that is not a well-formed
/// x86-64 PE32+ image; everything else is reported, not guessed at.
pub fn parse(file: &[u8]) -> Result<SysImage, PeError> {
    if file.get(0..2) != Some(b"MZ") {
        return Err(PeError::Malformed("no MZ header"));
    }
    let nt = u32_at(file, 0x3c)? as usize;
    if file.get(nt..nt + 4) != Some(b"PE\0\0") {
        return Err(PeError::Malformed("no PE signature"));
    }
    let machine = u16_at(file, nt + 4)?;
    if machine != 0x8664 {
        return Err(PeError::Unsupported("not x86-64"));
    }
    let nsec = usize::from(u16_at(file, nt + 6)?);
    let opt_size = usize::from(u16_at(file, nt + 20)?);
    let characteristics = u16_at(file, nt + 22)?;
    let opt = nt + 24;
    if u16_at(file, opt)? != 0x20b {
        return Err(PeError::Unsupported("not PE32+ (32-bit drivers need the WoW64 path)"));
    }
    let entry_rva = u32_at(file, opt + 16)?;
    let image_base = u64_at(file, opt + 24)?;
    let size_of_image = u32_at(file, opt + 56)?;
    let size_of_headers = u32_at(file, opt + 60)?;
    let checksum = u32_at(file, opt + 64)?;
    let subsystem = u16_at(file, opt + 68)?;
    if size_of_image == 0 || size_of_image > (256 << 20) || size_of_headers > size_of_image || size_of_headers as usize > file.len() {
        return Err(PeError::Malformed("bad image sizes"));
    }
    let dir = |n: usize| -> Result<(u32, u32), PeError> { Ok((u32_at(file, opt + 112 + n * 8)?, u32_at(file, opt + 116 + n * 8)?)) };

    let mut sections = Vec::new();
    for i in 0..nsec {
        let h = opt + opt_size + 40 * i;
        let raw_name = file.get(h..h + 8).ok_or(PeError::Malformed("section header"))?;
        let name_len = raw_name.iter().position(|&c| c == 0).unwrap_or(8);
        let name = String::from_utf8_lossy(&raw_name[..name_len]).into_owned();
        sections.push(Section {
            name,
            vsize: u32_at(file, h + 8)?,
            rva: u32_at(file, h + 12)?,
            raw_size: u32_at(file, h + 16)?,
            raw_ptr: u32_at(file, h + 20)?,
            chars: u32_at(file, h + 36)?,
        });
    }

    let mut img = SysImage {
        machine,
        subsystem,
        entry_rva,
        image_base,
        size_of_image,
        size_of_headers,
        sections,
        imports: Vec::new(),
        exports: Vec::new(),
        reloc_rvas: Vec::new(),
        checksum,
        characteristics,
        signature: None,
    };

    // Imports (directory 1).
    let (imp_rva, _) = dir(1)?;
    if imp_rva != 0 {
        let mut d = rva_to_off(&img, imp_rva).ok_or(PeError::Malformed("import directory"))?;
        loop {
            let (oft, name_rva, ft) = (u32_at(file, d)?, u32_at(file, d + 12)?, u32_at(file, d + 16)?);
            if name_rva == 0 && ft == 0 {
                break;
            }
            let dll = cstr(file, rva_to_off(&img, name_rva).ok_or(PeError::Malformed("import dll name"))?)?.to_ascii_lowercase();
            let mut t = rva_to_off(&img, if oft != 0 { oft } else { ft }).ok_or(PeError::Malformed("import thunks"))?;
            let mut slot = rva_to_off(&img, ft).ok_or(PeError::Malformed("import slots"))?;
            loop {
                let thunk = u64_at(file, t)?;
                if thunk == 0 {
                    break;
                }
                let slot_rva = ft + ((slot - rva_to_off(&img, ft).unwrap()) as u32);
                if thunk >> 63 != 0 {
                    img.imports.push(Import { dll: dll.clone(), name: None, ordinal: (thunk & 0xffff) as u32, slot_rva });
                } else {
                    let name = cstr(file, rva_to_off(&img, thunk as u32).ok_or(PeError::Malformed("import name"))? + 2)?.to_string();
                    img.imports.push(Import { dll: dll.clone(), name: Some(name), ordinal: 0, slot_rva });
                }
                t += 8;
                slot += 8;
                if img.imports.len() > 4096 {
                    return Err(PeError::Malformed("import table too large"));
                }
            }
            d += 20;
            if d > file.len() {
                return Err(PeError::Malformed("import directory overruns file"));
            }
        }
    }

    // Exports (directory 0).
    let (exp_rva, _) = dir(0)?;
    if exp_rva != 0 {
        if let Some(mut e) = rva_to_off(&img, exp_rva) {
            let base = u32_at(file, e + 16)?;
            let nfuncs = u32_at(file, e + 20)? as usize;
            let nnames = u32_at(file, e + 24)? as usize;
            let funcs_rva = u32_at(file, e + 28)?;
            let names_rva = u32_at(file, e + 32)?;
            let ords_rva = u32_at(file, e + 36)?;
            let mut by_ordinal: BTreeMap<u32, String> = BTreeMap::new();
            if let (Some(no), Some(oo)) = (rva_to_off(&img, names_rva), rva_to_off(&img, ords_rva)) {
                for i in 0..nnames.min(4096) {
                    let name_rva = u32_at(file, no + 4 * i)?;
                    let ord = u16_at(file, oo + 2 * i)?;
                    if let Ok(n) = cstr(file, rva_to_off(&img, name_rva).unwrap_or(usize::MAX)) {
                        by_ordinal.insert(base + u32::from(ord), n.to_string());
                    }
                }
            }
            if let Some(fo) = rva_to_off(&img, funcs_rva) {
                let _ = &mut e;
                for i in 0..nfuncs.min(4096) {
                    let rva = u32_at(file, fo + 4 * i)?;
                    if rva == 0 {
                        continue;
                    }
                    let ord = base + i as u32;
                    img.exports.push(Export { name: by_ordinal.remove(&ord), ordinal: ord, rva });
                }
            }
        }
    }

    // Base relocations (directory 5): keep DIR64 slots for the loader.
    let (rel_rva, rel_size) = dir(5)?;
    if rel_rva != 0 && rel_size > 0 {
        if let Some(mut r) = rva_to_off(&img, rel_rva) {
            let end = r + rel_size as usize;
            while r + 8 <= end && r + 8 <= file.len() {
                let page = u32_at(file, r)?;
                let block = u32_at(file, r + 4)? as usize;
                if block < 8 {
                    break;
                }
                for i in 0..(block - 8) / 2 {
                    let ent = u16_at(file, r + 8 + 2 * i)?;
                    if ent >> 12 == 10 {
                        // IMAGE_REL_BASED_DIR64
                        img.reloc_rvas.push(page + u32::from(ent & 0xfff));
                    }
                }
                r += block;
            }
        }
    }

    // Authenticode signature (data directory 4: the address is a *file
    // offset*, pointing at a WIN_CERTIFICATE wrapping a PKCS#7 blob).
    let (sec_off, sec_size) = dir(4)?;
    if sec_off != 0 && sec_size >= 8 {
        if let Some(cert) = file.get(sec_off as usize..(sec_off as usize + sec_size as usize).min(file.len())) {
            if cert.len() >= 8 {
                let blob_len = u32_at(cert, 0).unwrap_or(0) as usize;
                let cert_type = u16_at(cert, 6).unwrap_or(0);
                let take = blob_len.min(cert.len());
                let blob = if take > 8 { &cert[8..take] } else { &[] };
                img.signature = Some(SysSignature { signer: extract_signer(blob), cert_type, blob_len, verified: false, loos_format: false });
            }
        }
    }

    // LoOS LOOSSIG1 trailer (supersedes Authenticode info when present):
    // verified against the pinned LoOS root (unsigned images have no LoOS signature).
    if let Ok(parsed) = loos_security::codesign::parse(file) {
        let verdict = loos_security::codesign::verify_pinned(file);
        let trailer = &file[parsed.image.len()..];
        let signer = match &verdict {
            Ok(v) => v.publisher.clone(),
            Err(_) => extract_signer(trailer),
        };
        img.signature = Some(SysSignature { signer, cert_type: 0, blob_len: trailer.len(), verified: verdict.is_ok(), loos_format: true });
    }
    Ok(img)
}

/// True when `file` carries a LoOS signature that verifies against the pinned
/// root. Unsigned images, self-signed chains and tampered bytes are refused
/// unless the per-boot test-signing switch explicitly allows an unsigned image.
pub fn loos_signature_ok(file: &[u8]) -> bool {
    loos_security::codesign::driver_signature_ok(file)
}

/// Best-effort signer CN extraction from a PKCS#7 blob: scan for the CN OID
/// (`55 04 03`) followed by a string TLV and keep the last readable value
/// (the leaf signer trails the certificate bag in Authenticode blobs).
fn extract_signer(blob: &[u8]) -> String {
    fn read_string(blob: &[u8], mut p: usize) -> Option<String> {
        let tag = *blob.get(p)?;
        p += 1;
        if !matches!(tag, 0x12 | 0x13 | 0x0C | 0x14 | 0x16 | 0x1E) {
            return None;
        }
        let first = *blob.get(p)? as usize;
        p += 1;
        let len = if first & 0x80 == 0 {
            first
        } else {
            let n = first & 0x7f;
            if n == 0 || n > 4 {
                return None;
            }
            let mut v = 0usize;
            for k in 0..n {
                v = (v << 8) | (*blob.get(p + k)? as usize);
            }
            p += n;
            v
        };
        let bytes = blob.get(p..p + len)?;
        if tag == 0x1E {
            let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            Some(String::from_utf16_lossy(&units))
        } else {
            Some(String::from_utf8_lossy(bytes).into_owned())
        }
    }
    let mut found = String::new();
    let mut i = 0usize;
    while i + 2 < blob.len() {
        if blob[i] == 0x55 && blob[i + 1] == 0x04 && blob[i + 2] == 0x03 {
            if let Some(s) = read_string(blob, i + 3) {
                if !s.is_empty() {
                    found = s;
                }
            }
        }
        i += 1;
    }
    found
}

/// What kind of driver this is, in the words a user would use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SysKind {
    /// A plain kernel driver talking IRPs to the I/O manager.
    ClassDriver,
    /// A network miniport (NDIS): the NIC hardware driver.
    NdisMiniport,
    /// A display miniport (DXGK/WDDM): the GPU hardware driver.
    DxgkMiniport,
    /// A KMDF driver: needs the Windows Driver Framework host first.
    KmdfDriver,
    /// Not a driver at all (an app or DLL that happens to be a PE).
    NotADriver,
}

impl SysKind {
    /// Short label.
    pub const fn label(self) -> &'static str {
        match self {
            SysKind::ClassDriver => "Kernel driver",
            SysKind::NdisMiniport => "Network miniport driver",
            SysKind::DxgkMiniport => "Display (WDDM) miniport driver",
            SysKind::KmdfDriver => "KMDF driver",
            SysKind::NotADriver => "Not a driver",
        }
    }
}

/// Can LoOS run this driver today?
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Level {
    /// Every import is implemented by the LoOS host.
    Runnable,
    /// Runnable once the listed host functions exist.
    NeedsShim(Vec<String>),
    /// Not a driver image at all.
    NotADriver,
}

/// The plain-English verdict on one `.sys` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assessment {
    /// Driver kind.
    pub kind: SysKind,
    /// Imports grouped by DLL (lowercased), names sorted by import order.
    pub by_dll: BTreeMap<String, Vec<String>>,
    /// Imports the LoOS host implements.
    pub supported: Vec<String>,
    /// Imports the LoOS host does not (yet) implement, as `dll!name`.
    pub missing: Vec<String>,
    /// The verdict.
    pub level: Level,
    /// Authenticode signature, when present.
    pub signature: Option<SysSignature>,
    /// One-sentence plain-English summary for UI/logs.
    pub plain: String,
}

impl Assessment {
    /// True when LoOS can load this driver now.
    pub fn runnable(&self) -> bool {
        self.level == Level::Runnable
    }
}

/// Classify a parsed image against the host import table (`known` entries
/// are `"dll!name"` strings, DLL lowercased).
pub fn assess(img: &SysImage, known: &[&str]) -> Assessment {
    let mut by_dll: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut supported = Vec::new();
    let mut missing = Vec::new();
    for imp in &img.imports {
        let label = match &imp.name {
            Some(n) => n.clone(),
            None => format!("#{}", imp.ordinal),
        };
        by_dll.entry(imp.dll.clone()).or_default().push(label.clone());
        let key = format!("{}!{}", imp.dll, label);
        if known.contains(&key.as_str()) {
            supported.push(key);
        } else {
            missing.push(key);
        }
    }
    let has = |dll: &str, name: &str| img.imports.iter().any(|i| i.dll == dll && i.name.as_deref() == Some(name));
    let from_dll = |dll: &str| img.imports.iter().any(|i| i.dll == dll);

    let kind = if img.subsystem != 1 && !from_dll("ndis.sys") && !from_dll("dxgkrnl.sys") {
        SysKind::NotADriver
    } else if from_dll("dxgkrnl.sys") || img.imports.iter().any(|i| i.name.as_deref().is_some_and(|n| n.starts_with("Dxgk"))) {
        SysKind::DxgkMiniport
    } else if from_dll("ndis.sys") || has("ndis.sys", "NdisMRegisterMiniportDriver") {
        SysKind::NdisMiniport
    } else if from_dll("wdfldr.sys") || from_dll("wdf01000.sys") {
        SysKind::KmdfDriver
    } else {
        SysKind::ClassDriver
    };

    let level = match kind {
        SysKind::NotADriver => Level::NotADriver,
        _ if missing.is_empty() => Level::Runnable,
        _ => Level::NeedsShim(missing.clone()),
    };
    let mut plain = match (&kind, &level) {
        (SysKind::NotADriver, _) => "This is not a Windows driver (it is an app or DLL), so there is nothing to load.".to_string(),
        (k, Level::Runnable) => format!("{}: LoOS can load this driver now ({} of its {} kernel functions are implemented).", k.label(), supported.len(), supported.len() + missing.len()),
        (k, Level::NeedsShim(m)) => format!(
            "{}: LoOS recognises it, but {} kernel function(s) it needs (such as {}) are not implemented yet, so it cannot run yet.",
            k.label(),
            m.len(),
            m.first().cloned().unwrap_or_default()
        ),
        (_, Level::NotADriver) => unreachable!(),
    };
    match &img.signature {
        Some(sig) if sig.loos_format && sig.verified => plain.push_str(&format!(" LoOS-signed by {} (signature verified).", sig.signer)),
        Some(sig) if sig.loos_format => plain.push_str(&format!(" LoOS signature by {} FAILED verification — image was altered or the signature is corrupt.", sig.signer)),
        Some(sig) if !sig.signer.is_empty() => plain.push_str(&format!(" Signed by {}.", sig.signer)),
        Some(_) => plain.push_str(" (Authenticode-signed; signer name unreadable)."),
        None => {}
    }
    Assessment { kind, by_dll, supported, missing, level, signature: img.signature.clone(), plain }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A minimal synthetic PE32+ built in-memory (see tests/ for the full
    // builder); here we only need the headers + one import descriptor.
    fn tiny_pe() -> Vec<u8> {
        let mut b = alloc::vec![0u8; 0x600];
        b[0..2].copy_from_slice(b"MZ");
        b[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        b[0x80..0x84].copy_from_slice(b"PE\0\0");
        b[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes()); // machine
        b[0x86..0x88].copy_from_slice(&1u16.to_le_bytes()); // nsec
        b[0x94..0x96].copy_from_slice(&240u16.to_le_bytes()); // opt size
        b[0x96..0x98].copy_from_slice(&0x22u16.to_le_bytes()); // characteristics
        let opt = 0x98;
        b[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        b[opt + 16..opt + 20].copy_from_slice(&0x1000u32.to_le_bytes()); // entry
        b[opt + 24..opt + 32].copy_from_slice(&0x1_4000_0000u64.to_le_bytes()); // base
        b[opt + 56..opt + 60].copy_from_slice(&0x3000u32.to_le_bytes()); // size image
        b[opt + 60..opt + 64].copy_from_slice(&0x200u32.to_le_bytes()); // size headers
        b[opt + 68..opt + 70].copy_from_slice(&1u16.to_le_bytes()); // subsystem Native
        // import dir (data dir 1 at opt+120): desc at RVA 0x2000, in .rdata raw at 0x400
        b[opt + 120..opt + 124].copy_from_slice(&0x2000u32.to_le_bytes());
        b[opt + 124..opt + 128].copy_from_slice(&40u32.to_le_bytes());
        // section header at opt+240
        let sec = opt + 240;
        b[sec..sec + 6].copy_from_slice(b".rdata");
        b[sec + 8..sec + 12].copy_from_slice(&0x100u32.to_le_bytes()); // vsize
        b[sec + 12..sec + 16].copy_from_slice(&0x2000u32.to_le_bytes()); // rva
        b[sec + 16..sec + 20].copy_from_slice(&0x100u32.to_le_bytes()); // raw size
        b[sec + 20..sec + 24].copy_from_slice(&0x400u32.to_le_bytes()); // raw ptr
        // descriptor at file 0x400: OFT=0x2040, Name=0x2080, FT=0x2060
        b[0x400..0x404].copy_from_slice(&0x2040u32.to_le_bytes());
        b[0x40c..0x410].copy_from_slice(&0x2080u32.to_le_bytes());
        b[0x410..0x414].copy_from_slice(&0x2060u32.to_le_bytes());
        // ILT at 0x440: one entry -> hint/name at 0x2090, then null
        b[0x440..0x448].copy_from_slice(&0x2090u64.to_le_bytes());
        // IAT at 0x460: copy of ILT (loader patches it)
        b[0x460..0x468].copy_from_slice(&0x2090u64.to_le_bytes());
        // dll name at 0x480, fn name at 0x490 (hint u16 + name)
        for (off, s) in [(0x480usize, "ntoskrnl.exe"), (0x492, "IoCreateDevice")] {
            b[off..off + s.len()].copy_from_slice(s.as_bytes());
        }
        b
    }

    #[test]
    fn parses_headers_imports_and_classifies() {
        let img = parse(&tiny_pe()).unwrap();
        assert_eq!(img.machine, 0x8664);
        assert_eq!(img.subsystem, 1);
        assert_eq!(img.entry_rva, 0x1000);
        assert_eq!(img.imports.len(), 1);
        assert_eq!(img.imports[0].dll, "ntoskrnl.exe");
        assert_eq!(img.imports[0].name.as_deref(), Some("IoCreateDevice"));
        assert_eq!(img.imports[0].slot_rva, 0x2060);
        let a = assess(&img, &["ntoskrnl.exe!IoCreateDevice"]);
        assert_eq!(a.kind, SysKind::ClassDriver);
        assert_eq!(a.level, Level::Runnable);
        let b = assess(&img, &[]);
        assert!(matches!(b.level, Level::NeedsShim(_)));
        assert!(b.plain.contains("Kernel driver"));
    }

    #[test]
    fn authenticode_signer_is_extracted() {
        let mut pe = tiny_pe();
        // Append a WIN_CERTIFICATE at 0x600: header + fake PKCS#7 blob with
        // two CNs (issuer first, leaf signer last — the leaf must win).
        let mut blob: Vec<u8> = Vec::new();
        let cn = |blob: &mut Vec<u8>, v: &str| {
            blob.extend_from_slice(&[0x55, 0x04, 0x03, 0x13, v.len() as u8]);
            blob.extend_from_slice(v.as_bytes());
        };
        cn(&mut blob, "Example Root CA");
        cn(&mut blob, "LoOS Test Signer");
        let total = 8 + blob.len();
        pe.resize(0x600 + total, 0);
        pe[0x600..0x604].copy_from_slice(&(total as u32).to_le_bytes());
        pe[0x604..0x606].copy_from_slice(&0x0200u16.to_le_bytes());
        pe[0x606..0x608].copy_from_slice(&2u16.to_le_bytes());
        pe[0x608..0x608 + blob.len()].copy_from_slice(&blob);
        let opt = 0x98usize;
        pe[opt + 144..opt + 148].copy_from_slice(&0x600u32.to_le_bytes()); // security dir offset (file offset!)
        pe[opt + 148..opt + 152].copy_from_slice(&(total as u32).to_le_bytes());

        let img = parse(&pe).unwrap();
        let sig = img.signature.clone().expect("signature parsed");
        assert_eq!(sig.signer, "LoOS Test Signer");
        assert_eq!(sig.cert_type, 2);
        let a = assess(&img, &["ntoskrnl.exe!IoCreateDevice"]);
        assert!(a.plain.contains("Signed by LoOS Test Signer"), "{}", a.plain);
    }

    #[test]
    fn rejects_garbage_and_non64() {
        assert!(matches!(parse(b"hello"), Err(PeError::Malformed(_))));
        let mut pe = tiny_pe();
        pe[0x84] = 0x4c; // machine 0x014c (i386)
        pe[0x85] = 0x01;
        assert!(matches!(parse(&pe), Err(PeError::Unsupported(_))));
    }
}
