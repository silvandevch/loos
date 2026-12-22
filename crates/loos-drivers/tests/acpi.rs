use loos_drivers::acpi::*;

const BASE: u64 = 0x1000_0000;

struct TestMem {
    bytes: Vec<u8>,
}

impl TestMem {
    fn new(len: usize) -> Self {
        TestMem { bytes: vec![0u8; len] }
    }
    fn put(&mut self, offset: usize, data: &[u8]) {
        self.bytes[offset..offset + data.len()].copy_from_slice(data);
    }
    fn addr(&self, offset: usize) -> u64 {
        BASE + offset as u64
    }
}

impl AcpiMemory for TestMem {
    fn read(&self, phys: u64, buf: &mut [u8]) -> bool {
        if phys < BASE {
            return false;
        }
        let off = (phys - BASE) as usize;
        if off.checked_add(buf.len()).is_none_or(|end| end > self.bytes.len()) {
            return false;
        }
        buf.copy_from_slice(&self.bytes[off..off + buf.len()]);
        true
    }
}

fn table(sig: &[u8; 4], body: &[u8], revision: u8) -> Vec<u8> {
    let len = 36 + body.len();
    let mut t = vec![0u8; len];
    t[..4].copy_from_slice(sig);
    t[4..8].copy_from_slice(&(len as u32).to_le_bytes());
    t[8] = revision;
    t[36..].copy_from_slice(body);
    let sum = t.iter().fold(0u8, |a, &b| a.wrapping_add(b));
    t[9] = 0u8.wrapping_sub(sum);
    t
}

fn fix_checksum(t: &mut [u8], at: usize) {
    t[at] = 0;
    let sum = t.iter().fold(0u8, |a, &b| a.wrapping_add(b));
    t[at] = 0u8.wrapping_sub(sum);
}

fn rsdp_v1(rsdt: u32) -> Vec<u8> {
    let mut r = vec![0u8; 20];
    r[..8].copy_from_slice(b"RSD PTR ");
    r[15] = 0;
    r[16..20].copy_from_slice(&rsdt.to_le_bytes());
    fix_checksum(&mut r, 9);
    r
}

fn rsdp_v2(rsdt: u32, xsdt: u64) -> Vec<u8> {
    let mut r = vec![0u8; 36];
    r[..8].copy_from_slice(b"RSD PTR ");
    r[15] = 2;
    r[16..20].copy_from_slice(&rsdt.to_le_bytes());
    r[20..24].copy_from_slice(&36u32.to_le_bytes());
    r[24..32].copy_from_slice(&xsdt.to_le_bytes());
    // First checksum covers bytes 0..20.
    r[9] = 0;
    let first = r[..20].iter().fold(0u8, |a, &b| a.wrapping_add(b));
    r[9] = 0u8.wrapping_sub(first);
    // Extended checksum at offset 32 covers the whole 36-byte RSDP.
    r[32] = 0;
    let full = r.iter().fold(0u8, |a, &b| a.wrapping_add(b));
    r[32] = 0u8.wrapping_sub(full);
    r
}

fn madt_body(lapic: u32, entries: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![0u8; 8];
    b[..4].copy_from_slice(&lapic.to_le_bytes());
    for e in entries {
        b.extend_from_slice(e);
    }
    b
}

fn lapic_entry(uid: u8, id: u8, enabled: bool) -> Vec<u8> {
    let mut e = vec![0u8; 8];
    e[0] = 0;
    e[1] = 8;
    e[2] = uid;
    e[3] = id;
    e[4..8].copy_from_slice(&u32::from(enabled).to_le_bytes());
    e
}

#[test]
fn rsdt_rev0_parses_processors_ioapic_and_overrides() {
    let entries = [
        lapic_entry(0, 0, true),
        lapic_entry(1, 1, false),
        {
            let mut e = vec![0u8; 12];
            e[0] = 1;
            e[1] = 12;
            e[2] = 2; // IOAPIC id
            e[4..8].copy_from_slice(&0xfec0_0000u32.to_le_bytes());
            e[8..12].copy_from_slice(&0u32.to_le_bytes());
            e
        },
        {
            let mut e = vec![0u8; 10];
            e[0] = 2;
            e[1] = 10;
            e[2] = 0; // ISA
            e[3] = 9; // IRQ9 -> GSI9, active low + level
            e[4..8].copy_from_slice(&9u32.to_le_bytes());
            e[8..10].copy_from_slice(&0x000au16.to_le_bytes());
            e
        },
    ];
    let root_addr = (BASE + 0x2000) as u32;
    let madt_addr = BASE + 0x3000;
    let madt = table(b"APIC", &madt_body(0xfee0_0000, &entries), 3);
    let mut rsdt_body = Vec::new();
    rsdt_body.extend_from_slice(&(madt_addr as u32).to_le_bytes());
    let rsdt = table(b"RSDT", &rsdt_body, 1);
    let mut mem = TestMem::new(0x6000);
    mem.put(0x1000, &rsdp_v1(root_addr));
    mem.put(0x2000, &rsdt);
    mem.put(0x3000, &madt);
    let tables = AcpiTables::new(&mem, BASE + 0x1000).unwrap();
    assert_eq!(tables.root_signature(), *b"RSDT");
    assert!(tables.find_table(b"FACP").unwrap().is_none());
    let madt = tables.parse_madt().unwrap();
    assert_eq!(madt.lapic_address, 0xfee0_0000);
    assert_eq!(madt.processors.len(), 2);
    assert_eq!(madt.processors[0], Processor { apic_id: 0, uid: 0, enabled: true, x2apic: false });
    assert_eq!(madt.processors[1], Processor { apic_id: 1, uid: 1, enabled: false, x2apic: false });
    assert_eq!(madt.enabled_apic_ids(), vec![0]);
    assert_eq!(madt.io_apics, vec![IoApic { id: 2, address: 0xfec0_0000, gsi_base: 0 }]);
    assert_eq!(madt.overrides.len(), 1);
    let iso = madt.overrides[0];
    assert_eq!((iso.bus, iso.source, iso.gsi), (0, 9, 9));
    assert!(iso.active_low() && iso.level_triggered());
}

#[test]
fn xsdt_rev2_reads_x2apic_and_lapic_override() {
    let entries = [
        {
            let mut e = vec![0u8; 16];
            e[0] = 9;
            e[1] = 16;
            e[4..8].copy_from_slice(&300u32.to_le_bytes());
            e[8..12].copy_from_slice(&1u32.to_le_bytes());
            e[12..16].copy_from_slice(&7u32.to_le_bytes());
            e
        },
        {
            let mut e = vec![0u8; 12];
            e[0] = 5;
            e[1] = 12;
            e[4..12].copy_from_slice(&0xfee0_1000u64.to_le_bytes());
            e
        },
    ];
    let madt_addr = BASE + 0x3000;
    let madt = table(b"APIC", &madt_body(0xfee0_0000, &entries), 5);
    let mut xsdt_body = Vec::new();
    xsdt_body.extend_from_slice(&madt_addr.to_le_bytes());
    let xsdt = table(b"XSDT", &xsdt_body, 1);
    let mut mem = TestMem::new(0x6000);
    let root_addr = BASE + 0x2000;
    mem.put(0x1000, &rsdp_v2(root_addr as u32, root_addr));
    mem.put(0x2000, &xsdt);
    mem.put(0x3000, &madt);
    let tables = AcpiTables::new(&mem, BASE + 0x1000).unwrap();
    assert_eq!(tables.root_signature(), *b"XSDT");
    let madt = tables.parse_madt().unwrap();
    assert_eq!(madt.lapic_address, 0xfee0_1000);
    assert_eq!(madt.processors.len(), 1);
    assert_eq!(madt.processors[0], Processor { apic_id: 300, uid: 7, enabled: true, x2apic: true });
    assert_eq!(madt.enabled_apic_ids(), vec![300]);
}

#[test]
fn malformed_firmware_tables_are_rejected() {
    let root_addr = (BASE + 0x2000) as u32;
    let madt_addr = (BASE + 0x3000) as u32;
    // Bad RSDP signature.
    let mut mem = TestMem::new(0x4000);
    let mut r = rsdp_v1(root_addr);
    r[0] = b'X';
    mem.put(0x1000, &r);
    assert_eq!(AcpiTables::new(&mem, BASE + 0x1000).err(), Some(AcpiError::BadSignature));

    // Bad first checksum.
    let mut mem = TestMem::new(0x4000);
    let mut r = rsdp_v1(root_addr);
    r[9] = r[9].wrapping_add(1);
    mem.put(0x1000, &r);
    assert_eq!(AcpiTables::new(&mem, BASE + 0x1000).err(), Some(AcpiError::BadChecksum));

    // Bad root-table checksum.
    let mut mem = TestMem::new(0x4000);
    let rsdt = table(b"RSDT", &[0u8; 4], 1);
    mem.put(0x1000, &rsdp_v1(root_addr));
    mem.put(0x2000, &rsdt);
    mem.bytes[0x2000 + 9] ^= 1;
    assert_eq!(AcpiTables::new(&mem, BASE + 0x1000).err(), Some(AcpiError::BadChecksum));

    // Missing MADT table.
    let mut mem = TestMem::new(0x4000);
    mem.put(0x1000, &rsdp_v1(root_addr));
    mem.put(0x2000, &table(b"RSDT", &[], 1));
    let tables = AcpiTables::new(&mem, BASE + 0x1000).unwrap();
    assert_eq!(tables.parse_madt().err(), Some(AcpiError::MissingTable));

    // Bad MADT checksum is reported, not silently ignored.
    let mut mem = TestMem::new(0x6000);
    mem.put(0x1000, &rsdp_v1(root_addr));
    mem.put(0x2000, &table(b"RSDT", &madt_addr.to_le_bytes(), 1));
    let mut madt = table(b"APIC", &madt_body(0xfee0_0000, &[]), 3);
    madt[9] ^= 1;
    mem.put(0x3000, &madt);
    let tables = AcpiTables::new(&mem, BASE + 0x1000).unwrap();
    assert_eq!(tables.find_table(b"APIC"), Err(AcpiError::BadChecksum));
    assert_eq!(tables.parse_madt().err(), Some(AcpiError::BadChecksum));

    // Truncated MADT entry length is rejected.
    let mut mem = TestMem::new(0x6000);
    mem.put(0x1000, &rsdp_v1(root_addr));
    mem.put(0x2000, &table(b"RSDT", &madt_addr.to_le_bytes(), 1));
    let mut body = madt_body(0xfee0_0000, &[]);
    body.extend_from_slice(&[0, 8, 0, 0]); // entry claims 8 bytes, only 4 remain
    let madt = table(b"APIC", &body, 3);
    mem.put(0x3000, &madt);
    let tables = AcpiTables::new(&mem, BASE + 0x1000).unwrap();
    assert_eq!(tables.parse_madt().err(), Some(AcpiError::BadTable));

    // Out-of-bounds physical table is an error, not a panic.
    let mem = TestMem::new(0x100);
    assert_eq!(parse_rsdp(&mem, BASE + 0x1000), Err(AcpiError::OutOfBounds));
}
