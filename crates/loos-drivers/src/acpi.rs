//! Safe ACPI table discovery and MADT parsing.
//!
//! Firmware tables are untrusted input: every signature, bounds, checksum and
//! entry length is validated before a field is used. Memory access is behind
//! [`AcpiMemory`] so the parser is host-tested with fixtures and the kernel can
//! later supply its mapped physical-memory reader.

use alloc::vec::Vec;

const RSDP_SIG: &[u8; 8] = b"RSD PTR ";
const SDT_HEADER_LEN: usize = 36;
const MAX_TABLE_LEN: usize = 1 << 20;
const MAX_RSDP_LEN: usize = 4096;

/// ACPI parsing or validation failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpiError {
    /// A read crossed outside the memory provider's range.
    OutOfBounds,
    /// RSDP or root-table signature did not match.
    BadSignature,
    /// Checksum mismatch.
    BadChecksum,
    /// Table or entry length is impossible/truncated.
    BadTable,
    /// A required table (e.g. MADT) is not present.
    MissingTable,
}

/// Physical-memory reader used by the ACPI parser.
pub trait AcpiMemory {
    /// Reads exactly `buf.len()` bytes from physical address `phys`.
    /// Returns `false` when any part of the range is unavailable.
    fn read(&self, phys: u64, buf: &mut [u8]) -> bool;
}

/// Parsed RSDP information.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RsdpInfo {
    /// ACPI revision (0/1 = RSDT, >=2 may use XSDT).
    pub revision: u8,
    /// Physical address of the RSDT or XSDT.
    pub root_addr: u64,
    /// True when [`root_addr`](Self::root_addr) points at an XSDT.
    pub xsdt: bool,
}

/// A validated standard table header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SdtHeader {
    /// Physical address of the table.
    pub phys: u64,
    /// Four-byte table signature.
    pub signature: [u8; 4],
    /// Total table length in bytes.
    pub length: u32,
    /// Table revision.
    pub revision: u8,
}

impl SdtHeader {
    /// True when the signature equals `sig`.
    pub fn has_signature(&self, sig: &[u8; 4]) -> bool {
        self.signature == *sig
    }
}

/// One IOAPIC advertised by the MADT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IoApic {
    /// IOAPIC ID.
    pub id: u8,
    /// MMIO physical address.
    pub address: u32,
    /// First global system interrupt handled.
    pub gsi_base: u32,
}

/// One MADT interrupt source override.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IrqOverride {
    /// Source bus (0 = ISA).
    pub bus: u8,
    /// Source IRQ on that bus.
    pub source: u8,
    /// Destination global system interrupt.
    pub gsi: u32,
    /// MPS INTI flags.
    pub flags: u16,
}

impl IrqOverride {
    /// True when the override requires active-low signalling.
    pub const fn active_low(&self) -> bool {
        self.flags & 3 == 2
    }

    /// True when the override requires level-triggered signalling.
    pub const fn level_triggered(&self) -> bool {
        (self.flags >> 2) & 3 == 2
    }
}

/// One processor entry from the MADT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Processor {
    /// Local APIC ID (x2APIC ID for x2APIC entries).
    pub apic_id: u32,
    /// ACPI processor UID (usually the LAPIC ID for type-0 entries).
    pub uid: u32,
    /// Enabled flag (bit 0).
    pub enabled: bool,
    /// True for a processor local x2APIC entry (type 9).
    pub x2apic: bool,
}

/// Parsed Multiple APIC Description Table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Madt {
    /// Physical address of the local APIC (possibly overridden by entry type 5).
    pub lapic_address: u64,
    /// Processor entries in table order (enabled and disabled).
    pub processors: Vec<Processor>,
    /// IOAPIC entries.
    pub io_apics: Vec<IoApic>,
    /// Interrupt source overrides.
    pub overrides: Vec<IrqOverride>,
}

impl Madt {
    /// Enable processor APIC IDs (the set the kernel may start).
    pub fn enabled_apic_ids(&self) -> Vec<u32> {
        self.processors.iter().filter(|p| p.enabled).map(|p| p.apic_id).collect()
    }
}

fn read_u32<M: AcpiMemory>(mem: &M, phys: u64) -> Result<u32, AcpiError> {
    let mut b = [0u8; 4];
    mem.read(phys, &mut b).then_some(()).ok_or(AcpiError::OutOfBounds)?;
    Ok(u32::from_le_bytes(b))
}

fn read_u64<M: AcpiMemory>(mem: &M, phys: u64) -> Result<u64, AcpiError> {
    let mut b = [0u8; 8];
    mem.read(phys, &mut b).then_some(()).ok_or(AcpiError::OutOfBounds)?;
    Ok(u64::from_le_bytes(b))
}

fn checksum<M: AcpiMemory>(mem: &M, phys: u64, len: usize) -> Result<u8, AcpiError> {
    let mut sum = 0u8;
    let mut off = 0usize;
    let mut chunk = [0u8; 64];
    while off < len {
        let n = (len - off).min(chunk.len());
        mem.read(phys + off as u64, &mut chunk[..n]).then_some(()).ok_or(AcpiError::OutOfBounds)?;
        for b in &chunk[..n] {
            sum = sum.wrapping_add(*b);
        }
        off += n;
    }
    Ok(sum)
}

/// Validates an RSDP at `phys` and returns where its root table lives.
pub fn parse_rsdp<M: AcpiMemory>(mem: &M, phys: u64) -> Result<RsdpInfo, AcpiError> {
    let mut rsdp = [0u8; 20];
    mem.read(phys, &mut rsdp).then_some(()).ok_or(AcpiError::OutOfBounds)?;
    if &rsdp[..8] != RSDP_SIG {
        return Err(AcpiError::BadSignature);
    }
    if checksum(mem, phys, 20)? != 0 {
        return Err(AcpiError::BadChecksum);
    }
    let revision = rsdp[15];
    if revision >= 2 {
        let length = read_u32(mem, phys + 20)? as usize;
        if length < SDT_HEADER_LEN || length > MAX_RSDP_LEN {
            return Err(AcpiError::BadTable);
        }
        if checksum(mem, phys, length)? != 0 {
            return Err(AcpiError::BadChecksum);
        }
    }
    let rsdt = u32::from_le_bytes(rsdp[16..20].try_into().unwrap()) as u64;
    let xsdt = if revision >= 2 { read_u64(mem, phys + 24)? } else { 0 };
    let (root_addr, xsdt) = if xsdt != 0 {
        (xsdt, true)
    } else if rsdt != 0 {
        (rsdt, false)
    } else {
        return Err(AcpiError::BadTable);
    };
    Ok(RsdpInfo { revision, root_addr, xsdt })
}

/// ACPI table set discovered through an RSDP.
pub struct AcpiTables<'a, M: AcpiMemory> {
    mem: &'a M,
    /// Validated root-pointer information.
    pub rsdp: RsdpInfo,
    root_sig: [u8; 4],
    root_len: u32,
    entry_size: usize,
}

impl<'a, M: AcpiMemory> AcpiTables<'a, M> {
    /// Locates and validates the root table described by the RSDP at `rsdp_phys`.
    pub fn new(mem: &'a M, rsdp_phys: u64) -> Result<Self, AcpiError> {
        let rsdp = parse_rsdp(mem, rsdp_phys)?;
        let mut hdr = [0u8; SDT_HEADER_LEN];
        mem.read(rsdp.root_addr, &mut hdr).then_some(()).ok_or(AcpiError::OutOfBounds)?;
        let expected = if rsdp.xsdt { b"XSDT" } else { b"RSDT" };
        if &hdr[..4] != expected {
            return Err(AcpiError::BadSignature);
        }
        let length = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
        let len = length as usize;
        if len < SDT_HEADER_LEN || len > MAX_TABLE_LEN {
            return Err(AcpiError::BadTable);
        }
        if checksum(mem, rsdp.root_addr, len)? != 0 {
            return Err(AcpiError::BadChecksum);
        }
        let entry_size = if rsdp.xsdt { 8 } else { 4 };
        Ok(AcpiTables {
            mem,
            rsdp,
            root_sig: hdr[..4].try_into().unwrap(),
            root_len: length,
            entry_size,
        })
    }

    /// Root table signature (`RSDT` or `XSDT`).
    pub fn root_signature(&self) -> [u8; 4] {
        self.root_sig
    }

    fn entry_count(&self) -> usize {
        (self.root_len as usize - SDT_HEADER_LEN) / self.entry_size
    }

    fn entry_phys(&self, index: usize) -> Result<u64, AcpiError> {
        let at = self.rsdp.root_addr + (SDT_HEADER_LEN + index * self.entry_size) as u64;
        if self.entry_size == 8 {
            read_u64(self.mem, at)
        } else {
            read_u32(self.mem, at).map(u64::from)
        }
    }

    /// Validates the header and checksum of a table at `phys`.
    pub fn validate_table(&self, phys: u64) -> Result<SdtHeader, AcpiError> {
        let mut hdr = [0u8; SDT_HEADER_LEN];
        self.mem.read(phys, &mut hdr).then_some(()).ok_or(AcpiError::OutOfBounds)?;
        let length = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
        let len = length as usize;
        if len < SDT_HEADER_LEN || len > MAX_TABLE_LEN {
            return Err(AcpiError::BadTable);
        }
        if checksum(self.mem, phys, len)? != 0 {
            return Err(AcpiError::BadChecksum);
        }
        Ok(SdtHeader { phys, signature: hdr[..4].try_into().unwrap(), length, revision: hdr[8] })
    }

    /// Finds a table by signature in the RSDT/XSDT.
    pub fn find_table(&self, sig: &[u8; 4]) -> Result<Option<SdtHeader>, AcpiError> {
        for i in 0..self.entry_count() {
            let phys = self.entry_phys(i)?;
            if phys == 0 {
                continue;
            }
            let mut sig_buf = [0u8; 4];
            if !self.mem.read(phys, &mut sig_buf) {
                continue;
            }
            if &sig_buf == sig {
                return self.validate_table(phys).map(Some);
            }
        }
        Ok(None)
    }

    fn read_table(&self, hdr: &SdtHeader) -> Result<Vec<u8>, AcpiError> {
        let mut bytes = alloc::vec![0u8; hdr.length as usize];
        self.mem.read(hdr.phys, &mut bytes).then_some(()).ok_or(AcpiError::OutOfBounds)?;
        Ok(bytes)
    }

    /// Parses the MADT (signature `APIC`), including x2APIC/IOAPIC entries
    /// and interrupt source overrides.
    pub fn parse_madt(&self) -> Result<Madt, AcpiError> {
        let hdr = self.find_table(b"APIC")?.ok_or(AcpiError::MissingTable)?;
        let bytes = self.read_table(&hdr)?;
        if bytes.len() < 44 {
            return Err(AcpiError::BadTable);
        }
        let lapic_address = u32::from_le_bytes(bytes[36..40].try_into().unwrap()) as u64;
        let mut madt = Madt { lapic_address, processors: Vec::new(), io_apics: Vec::new(), overrides: Vec::new() };
        let mut off = 44usize;
        while off < bytes.len() {
            if off + 2 > bytes.len() {
                return Err(AcpiError::BadTable);
            }
            let kind = bytes[off];
            let elen = bytes[off + 1] as usize;
            if elen < 2 || off + elen > bytes.len() {
                return Err(AcpiError::BadTable);
            }
            let p = &bytes[off..off + elen];
            match kind {
                0 if elen >= 8 => {
                    let uid = u32::from(p[2]);
                    let id = u32::from(p[3]);
                    let flags = u32::from_le_bytes(p[4..8].try_into().unwrap());
                    let enabled = flags & 1 != 0;
                    if !madt.processors.iter().any(|x| !x.x2apic && x.apic_id == id) {
                        madt.processors.push(Processor { apic_id: id, uid, enabled, x2apic: false });
                    }
                }
                1 if elen >= 12 => {
                    madt.io_apics.push(IoApic {
                        id: p[2],
                        address: u32::from_le_bytes(p[4..8].try_into().unwrap()),
                        gsi_base: u32::from_le_bytes(p[8..12].try_into().unwrap()),
                    });
                }
                2 if elen >= 10 => {
                    madt.overrides.push(IrqOverride {
                        bus: p[2],
                        source: p[3],
                        gsi: u32::from_le_bytes(p[4..8].try_into().unwrap()),
                        flags: u16::from_le_bytes(p[8..10].try_into().unwrap()),
                    });
                }
                5 if elen >= 12 => {
                    madt.lapic_address = u64::from_le_bytes(p[4..12].try_into().unwrap());
                }
                9 if elen >= 16 => {
                    let id = u32::from_le_bytes(p[4..8].try_into().unwrap());
                    let flags = u32::from_le_bytes(p[8..12].try_into().unwrap());
                    let uid = u32::from_le_bytes(p[12..16].try_into().unwrap());
                    let enabled = flags & 1 != 0;
                    if !madt.processors.iter().any(|x| x.apic_id == id) {
                        madt.processors.push(Processor { apic_id: id, uid, enabled, x2apic: true });
                    }
                }
                _ => {}
            }
            off += elen;
        }
        Ok(madt)
    }
}
