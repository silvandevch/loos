//! ELF64 `.ko` analysis: parse a Linux kernel module (ET_REL x86-64) and
//! say what it is, what hardware its modaliases match, and whether the
//! LoOS Linux kernel host can run it.
//!
//! The parser is safe code in the `loos-syshost` spirit: it reads the
//! section/symbol/relocation tables a module loader needs, extracts the
//! `.modinfo` strings (`license=`, `vermagic=`, `alias=` modaliases,
//! `depends=`) and the `__versions` CRC table, and never trusts an offset.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElfError {
    /// Structurally not a usable module image.
    Malformed(&'static str),
    /// A valid ELF, but not an x86-64 relocatable module.
    Unsupported(&'static str),
}

impl core::fmt::Display for ElfError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            ElfError::Malformed(why) => write!(f, "malformed ELF module: {why}"),
            ElfError::Unsupported(why) => write!(f, "unsupported ELF module: {why}"),
        }
    }
}

/// ELF64 section types used here.
pub const SHT_PROGBITS: u32 = 1;
pub const SHT_SYMTAB: u32 = 2;
pub const SHT_STRTAB: u32 = 3;
pub const SHT_NOBITS: u32 = 8;
pub const SHT_RELA: u32 = 4;

/// Section flags (subset).
pub const SHF_WRITE: u64 = 0x1;
pub const SHF_ALLOC: u64 = 0x2;
pub const SHF_EXECINSTR: u64 = 0x4;

/// One ELF section header (name resolved).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub name: String,
    pub sh_type: u32,
    pub flags: u64,
    pub addr: u64,
    pub offset: u64,
    pub size: u64,
    pub link: u32,
    pub info: u32,
    pub addralign: u64,
    pub entsize: u64,
}

/// One symbol-table entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sym {
    pub name: String,
    /// STB_* << 4 | STT_* (bind/type packed as in ELF).
    pub info: u8,
    /// Section index (0 = undefined, 0xfff1 = ABS, 0xfff2 = COMMON).
    pub shndx: u16,
    pub value: u64,
    pub size: u64,
}

impl Sym {
    /// True when this is an undefined (extern) symbol the loader must resolve.
    pub const fn is_undefined(&self) -> bool {
        self.shndx == 0 && !self.name.is_empty()
    }
    /// True when defined in the module image.
    pub const fn is_defined(&self) -> bool {
        self.shndx != 0 && self.shndx != 0xfff1 && self.shndx != 0xfff2
    }
}

/// One RELA relocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reloc {
    /// Index of the section being relocated.
    pub section: usize,
    pub offset: u64,
    pub sym: usize,
    pub rtype: u32,
    pub addend: i64,
}

/// Relocation types the loader applies (x86-64).
pub mod rtype {
    /// R_X86_64_NONE.
    pub const NONE: u32 = 0;
    /// R_X86_64_64.
    pub const ABS64: u32 = 1;
    /// R_X86_64_PC32.
    pub const PC32: u32 = 2;
    /// R_X86_64_GOT32.
    pub const GOT32: u32 = 3;
    /// R_X86_64_PLT32.
    pub const PLT32: u32 = 4;
    /// R_X86_64_GOTPCREL.
    pub const GOTPCREL: u32 = 9;
    /// R_X86_64_32.
    pub const ABS32: u32 = 10;
    /// R_X86_64_32S.
    pub const ABS32S: u32 = 11;
    /// R_X86_64_PC64.
    pub const PC64: u32 = 24;
}

/// A parsed `.ko` image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KoImage {
    pub machine: u16,
    pub sections: Vec<Section>,
    pub symbols: Vec<Sym>,
    pub relocations: Vec<Reloc>,
    /// `.modinfo` strings as key=value.
    pub modinfo: Vec<(String, String)>,
    /// `__versions` entries: (crc, symbol name).
    pub versions: Vec<(u32, String)>,
}

impl KoImage {
    /// `.modinfo` value for `key`.
    pub fn modinfo_get(&self, key: &str) -> Option<&str> {
        self.modinfo.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
    /// All `alias=` modalias strings.
    pub fn aliases(&self) -> Vec<&str> {
        self.modinfo.iter().filter(|(k, _)| k == "alias").map(|(_, v)| v.as_str()).collect()
    }
    /// Address (section value offset) of a defined symbol by name.
    pub fn find_symbol(&self, name: &str) -> Option<&Sym> {
        self.symbols.iter().find(|s| s.name == name && s.is_defined())
    }
    /// Undefined symbol names, in table order.
    pub fn undefined(&self) -> Vec<&str> {
        self.symbols.iter().filter(|s| s.is_undefined()).map(|s| s.name.as_str()).collect()
    }
    /// Raw bytes of a PROGBITS section by index.
    pub fn section_bytes<'a>(&self, file: &'a [u8], idx: usize) -> Option<&'a [u8]> {
        let s = self.sections.get(idx)?;
        if s.sh_type != SHT_PROGBITS {
            return None;
        }
        file.get(s.offset as usize..s.offset as usize + s.size as usize)
    }
}

fn u16_at(b: &[u8], o: usize) -> Result<u16, ElfError> {
    b.get(o..o + 2).map(|x| u16::from_le_bytes([x[0], x[1]])).ok_or(ElfError::Malformed("truncated"))
}
fn u32_at(b: &[u8], o: usize) -> Result<u32, ElfError> {
    b.get(o..o + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]])).ok_or(ElfError::Malformed("truncated"))
}
fn u64_at(b: &[u8], o: usize) -> Result<u64, ElfError> {
    b.get(o..o + 8).map(|x| u64::from_le_bytes(x.try_into().unwrap())).ok_or(ElfError::Malformed("truncated"))
}
fn i64_at(b: &[u8], o: usize) -> Result<i64, ElfError> {
    Ok(u64_at(b, o)? as i64)
}
fn cstr(b: &[u8], base: usize, off: u32) -> Result<String, ElfError> {
    let start = base.checked_add(off as usize).ok_or(ElfError::Malformed("string offset"))?;
    let s = b.get(start..).ok_or(ElfError::Malformed("string outside file"))?;
    let n = s.iter().position(|&c| c == 0).ok_or(ElfError::Malformed("unterminated string"))?;
    Ok(String::from_utf8_lossy(&s[..n]).into_owned())
}

/// Parse an ELF64 relocatable (ET_REL) x86-64 module image.
pub fn parse(file: &[u8]) -> Result<KoImage, ElfError> {
    if file.get(0..4) != Some(b"\x7fELF") {
        return Err(ElfError::Malformed("no ELF magic"));
    }
    if file.get(4) != Some(&2) {
        return Err(ElfError::Unsupported("not ELF64"));
    }
    if file.get(5) != Some(&1) {
        return Err(ElfError::Unsupported("not little-endian"));
    }
    let ty = u16_at(file, 16)?;
    if ty != 1 {
        return Err(ElfError::Unsupported("not a relocatable module (ET_REL expected)"));
    }
    let machine = u16_at(file, 18)?;
    if machine != 62 {
        return Err(ElfError::Unsupported("not x86-64"));
    }
    let shoff = u64_at(file, 40)? as usize;
    let shentsize = usize::from(u16_at(file, 58)?);
    let shnum = usize::from(u16_at(file, 60)?);
    let shstrndx = usize::from(u16_at(file, 62)?);
    if shentsize < 64 || shnum == 0 || shnum > 512 {
        return Err(ElfError::Malformed("bad section header table"));
    }
    let mut raw: Vec<Section> = Vec::new();
    for i in 0..shnum {
        let h = shoff + i * shentsize;
        raw.push(Section {
            name: String::new(),
            sh_type: u32_at(file, h + 4)?,
            flags: u64_at(file, h + 8)?,
            addr: u64_at(file, h + 16)?,
            offset: u64_at(file, h + 24)?,
            size: u64_at(file, h + 32)?,
            link: u32_at(file, h + 40)?,
            info: u32_at(file, h + 44)?,
            addralign: u64_at(file, h + 48)?,
            entsize: u64_at(file, h + 56)?,
        });
    }
    let shstr_off = raw.get(shstrndx).map(|s| s.offset as usize).ok_or(ElfError::Malformed("shstrtab index"))?;
    let mut sections = raw.clone();
    for (i, s) in sections.iter_mut().enumerate() {
        let name_off = u32_at(file, shoff + i * shentsize)?;
        s.name = cstr(file, shstr_off, name_off).unwrap_or_default();
    }

    // Symbols from the (single) SYMTAB.
    let mut symbols: Vec<Sym> = Vec::new();
    let mut relocations: Vec<Reloc> = Vec::new();
    for (si, s) in sections.iter().enumerate() {
        if s.sh_type == SHT_SYMTAB {
            let entsize = if s.entsize == 0 { 24 } else { s.entsize as usize };
            let str_off = sections.get(s.link as usize).map(|x| x.offset as usize).ok_or(ElfError::Malformed("symtab strtab link"))?;
            let count = (s.size as usize) / entsize;
            for i in 0..count {
                let o = s.offset as usize + i * entsize;
                let name = cstr(file, str_off, u32_at(file, o)?).unwrap_or_default();
                symbols.push(Sym {
                    name,
                    info: file.get(o + 4).copied().ok_or(ElfError::Malformed("symbol truncated"))?,
                    shndx: u16_at(file, o + 6)?,
                    value: u64_at(file, o + 8)?,
                    size: u64_at(file, o + 16)?,
                });
            }
        }
        if s.sh_type == SHT_RELA {
            let entsize = if s.entsize == 0 { 24 } else { s.entsize as usize };
            let count = (s.size as usize) / entsize;
            for i in 0..count {
                let o = s.offset as usize + i * entsize;
                let info = u64_at(file, o + 8)?;
                relocations.push(Reloc {
                    section: s.info as usize,
                    offset: u64_at(file, o)?,
                    sym: (info >> 32) as usize,
                    rtype: (info & 0xffff_ffff) as u32,
                    addend: i64_at(file, o + 16)?,
                });
            }
            let _ = si;
        }
    }

    // .modinfo strings and __versions.
    let mut modinfo: Vec<(String, String)> = Vec::new();
    let mut versions: Vec<(u32, String)> = Vec::new();
    for s in &sections {
        if s.name == ".modinfo" {
            if let Some(bytes) = file.get(s.offset as usize..s.offset as usize + s.size as usize) {
                for part in bytes.split(|&b| b == 0) {
                    if part.is_empty() {
                        continue;
                    }
                    let text = String::from_utf8_lossy(part).into_owned();
                    if let Some((k, v)) = text.split_once('=') {
                        modinfo.push((k.trim().to_string(), v.trim().to_string()));
                    }
                }
            }
        }
        if s.name == "__versions" {
            // struct modversion { unsigned long crc; char name[56]; } (64-byte entries on x86-64).
            let entsize = if s.entsize == 0 { 64 } else { s.entsize as usize };
            let count = (s.size as usize) / entsize;
            for i in 0..count {
                let o = s.offset as usize + i * entsize;
                let crc = u32_at(file, o).unwrap_or(0);
                let name = cstr(file, o + 8, 0).unwrap_or_default();
                if !name.is_empty() {
                    versions.push((crc, name));
                }
            }
        }
    }

    Ok(KoImage { machine, sections, symbols, relocations, modinfo, versions })
}

/// What kind of Linux driver this module is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KoKind {
    /// Character device via misc/cdev registration.
    CharDevice,
    /// PCI driver (probe matches pci_device_id tables).
    PciDriver,
    /// Network driver (alloc_etherdev + register_netdev).
    NetDriver,
    /// Anything else (generic module init only).
    Generic,
}

impl KoKind {
    /// Short label.
    pub const fn label(self) -> &'static str {
        match self {
            KoKind::CharDevice => "Linux character driver",
            KoKind::PciDriver => "Linux PCI driver",
            KoKind::NetDriver => "Linux network driver",
            KoKind::Generic => "Linux kernel module",
        }
    }
}

/// Can the LoOS Linux host run this module today?
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KoLevel {
    /// Every undefined symbol is implemented by the host.
    Runnable,
    /// Runnable once the listed kernel symbols exist.
    NeedsShim(Vec<String>),
    /// CRC/version mismatch against the host table.
    VersionMismatch(String),
}

/// The plain-English verdict on one `.ko` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KoAssessment {
    pub kind: KoKind,
    /// Kernel symbols the module needs that the host implements.
    pub supported: Vec<String>,
    /// Kernel symbols the module needs that the host does not (yet).
    pub missing: Vec<String>,
    /// Modalias strings from `.modinfo`.
    pub aliases: Vec<String>,
    /// True when `init_module` was found.
    pub has_init: bool,
    pub level: KoLevel,
    pub plain: String,
}

impl KoAssessment {
    /// True when LoOS can load this module now.
    pub fn runnable(&self) -> bool {
        self.level == KoLevel::Runnable
    }
}

/// Classify a parsed module against the host symbol table (`known` entries
/// are plain symbol names) and CRC table (`crcs`: name → expected CRC;
/// modules built for a different kernel generation mismatch here).
pub fn assess(img: &KoImage, known: &[&str], crcs: &BTreeMap<String, u32>) -> KoAssessment {
    let undefined: Vec<&str> = img.undefined();
    let mut supported = Vec::new();
    let mut missing = Vec::new();
    for name in &undefined {
        if known.contains(name) {
            supported.push((*name).to_string());
        } else {
            missing.push((*name).to_string());
        }
    }
    let has = |name: &str| undefined.iter().any(|u| *u == name);
    let kind = if has("alloc_etherdev_mqs") || has("register_netdev") || has("alloc_etherdev") {
        KoKind::NetDriver
    } else if has("pci_register_driver") || has("__pci_register_driver") {
        KoKind::PciDriver
    } else if has("misc_register") || has("cdev_add") || has("register_chrdev") || has("alloc_chrdev_region") {
        KoKind::CharDevice
    } else {
        KoKind::Generic
    };
    let has_init = img.find_symbol("init_module").is_some();
    let aliases: Vec<String> = img.aliases().iter().map(|s| s.to_string()).collect();

    let mut crc_mismatch: Option<String> = None;
    for (crc, name) in &img.versions {
        if let Some(want) = crcs.get(name) {
            if want != crc {
                crc_mismatch = Some(format!("symbol {name} CRC {crc:#010x} (host kernel wants {want:#010x})"));
                break;
            }
        }
    }
    let level = if let Some(why) = crc_mismatch {
        KoLevel::VersionMismatch(why)
    } else if missing.is_empty() && has_init {
        KoLevel::Runnable
    } else {
        let mut m = missing.clone();
        if !has_init {
            m.push("(no init_module entry point)".to_string());
        }
        KoLevel::NeedsShim(m)
    };
    let plain = match (&kind, &level) {
        (_, KoLevel::VersionMismatch(why)) => format!("{}: built for a different kernel generation ({why}); LoOS cannot load it safely.", kind.label()),
        (k, KoLevel::Runnable) => format!("{}: LoOS can load this module now ({} kernel symbols implemented{}).", k.label(), supported.len(), if aliases.is_empty() { "".to_string() } else { alloc::format!(", matches {}", aliases[0]) }),
        (k, KoLevel::NeedsShim(m)) => format!(
            "{}: LoOS recognises it, but {} kernel symbol(s) it needs (such as {}) are not implemented yet.",
            k.label(),
            m.len(),
            m.first().cloned().unwrap_or_default()
        ),
    };
    KoAssessment { kind, supported, missing, aliases, has_init, level, plain }
}

/// One parsed modalias match (PCI/USB), in `DeviceId` terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Modalias {
    pub bus: ModaliasBus,
    pub vendor: u16,
    pub device: u16,
    pub subsystem_vendor: u16,
    pub subsystem: u16,
    /// PCI class bytes (base<<16 | sub<<8 | interface) or USB class bytes.
    pub class_code: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModaliasBus {
    Pci,
    Usb,
    Other,
}

fn hex_at(s: &str, i: usize, n: usize) -> Option<u32> {
    let part = s.get(i..i + n)?;
    if !part.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(part, 16).ok()
}

/// Parse a kernel modalias: `pci:v00008086d0000100Esv00008086sd00001234bc02sc00i00`
/// (8-hex-digit fields) or `usb:v046DpC31Cd0110dc00dsc00dp00ic03isc01ip01`
/// (4-hex-digit fields), or anything else (returns `Other`).
pub fn parse_modalias(alias: &str) -> Modalias {
    let field = |s: &str, start: usize, n: usize| -> u32 { hex_at(s, start, n).unwrap_or(0) };
    if let Some(s) = alias.strip_prefix("pci:") {
        // v%08X d%08X sv%08X sd%08X bc%02X sc%02X i%02X (trailing fields optional)
        let has = |i: usize, tag: &str| s.get(i..i + tag.len()) == Some(tag);
        let mut vendor = 0u16;
        let mut device = 0u16;
        let mut subsv = 0u16;
        let mut subsd = 0u16;
        let (mut bc, mut sc, mut ic) = (0u32, 0u32, 0u32);
        if has(0, "v") {
            vendor = field(s, 1, 8) as u16;
        }
        if has(9, "d") {
            device = field(s, 10, 8) as u16;
        }
        if has(18, "sv") {
            subsv = field(s, 20, 8) as u16;
        }
        if has(28, "sd") {
            subsd = field(s, 30, 8) as u16;
        }
        if has(38, "bc") {
            bc = field(s, 40, 2);
        }
        if has(42, "sc") {
            sc = field(s, 44, 2);
        }
        if has(46, "i") {
            ic = field(s, 47, 2);
        }
        return Modalias { bus: ModaliasBus::Pci, vendor, device, subsystem_vendor: subsv, subsystem: subsd, class_code: (bc << 16) | (sc << 8) | ic };
    }
    if let Some(s) = alias.strip_prefix("usb:") {
        // v%04X p%04X d%04X dc%02X dsc%02X dp%02X ic%02X isc%02X ip%02X
        let vendor = if s.starts_with('v') { field(s, 1, 4) as u16 } else { 0 };
        let device = if s.get(5..6) == Some("p") { field(s, 6, 4) as u16 } else { 0 };
        let ic_at = s.find("ic").filter(|&i| i > 10);
        let (bc, sc) = match ic_at {
            Some(i) => (field(s, i + 2, 2), field(s, i + 6, 2)),
            None => match s.find("dc").filter(|&i| i > 10) {
                Some(i) => (field(s, i + 2, 2), field(s, i + 6, 2)),
                None => (0, 0),
            },
        };
        return Modalias { bus: ModaliasBus::Usb, vendor, device, subsystem_vendor: 0, subsystem: 0, class_code: (bc << 16) | (sc << 8) };
    }
    Modalias { bus: ModaliasBus::Other, vendor: 0, device: 0, subsystem_vendor: 0, subsystem: 0, class_code: 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modalias_pci_parses() {
        let m = parse_modalias("pci:v00008086d0000100Esv00008086sd00001234bc02sc00i00");
        assert_eq!(m.bus, ModaliasBus::Pci);
        assert_eq!((m.vendor, m.device), (0x8086, 0x100e));
        assert_eq!((m.subsystem_vendor, m.subsystem), (0x8086, 0x1234));
        assert_eq!(m.class_code, 0x02_00_00);
        let u = parse_modalias("usb:v046DpC31Cd0110dc00dsc00dp00ic03isc01ip01");
        assert_eq!(u.bus, ModaliasBus::Usb);
        assert_eq!((u.vendor, u.device), (0x046d, 0xc31c));
    }
}
