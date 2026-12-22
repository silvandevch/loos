//! Synthetic `.ko` builders for tests and boot demos: hand-assembled
//! x86-64 SysV guests (misc char driver, PCI+net driver) in a minimal
//! ELF64 ET_REL image with `.modinfo`, `__versions`, symtab and RELA
//! relocations — structurally real modules, written against the
//! documented host layouts in `host.rs`.

use std::collections::HashMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

const TEXT_SEC: usize = 1;
const RODATA_SEC: usize = 2;
const DATA_SEC: usize = 3;
const BSS_SEC: usize = 4;

#[derive(Clone)]
enum Fix {
    Label(String),
}

/// Minimal assembler for guest `.text`: intra-text jumps are baked,
/// references to data/extern symbols become RELA entries.
pub struct Asm {
    code: Vec<u8>,
    labels: HashMap<String, u32>,
    fixups: Vec<(usize, String)>,
    /// (offset in code, symbol name, reloc type)
    pub relas: Vec<(usize, String, u32)>,
}

impl Asm {
    pub fn new() -> Self {
        Asm { code: Vec::new(), labels: HashMap::new(), fixups: Vec::new(), relas: Vec::new() }
    }
    pub fn label(&mut self, name: &str) {
        self.labels.insert(name.to_string(), self.code.len() as u32);
    }
    pub fn e(&mut self, bytes: &[u8]) {
        self.code.extend_from_slice(bytes);
    }
    fn rel32_placeholder(&mut self) -> usize {
        let pos = self.code.len();
        self.code.extend_from_slice(&[0, 0, 0, 0]);
        pos
    }
    /// `call <extern>` (PLT32 reloc, addend -4 baked by loader convention:
    /// we emit addend=-4 in the RELA entry).
    pub fn call_extern(&mut self, name: &str) {
        self.e(&[0xE8]);
        let pos = self.rel32_placeholder();
        self.relas.push((pos, name.to_string(), 4)); // R_X86_64_PLT32
    }
    /// `lea reg,[rip+sym]` / `mov reg,[rip+sym]` with PC32 reloc.
    pub fn rip_rel(&mut self, opcode: &[u8], sym: &str) {
        self.e(opcode);
        let pos = self.rel32_placeholder();
        self.relas.push((pos, sym.to_string(), 2)); // R_X86_64_PC32
    }
    pub fn jmp_label(&mut self, name: &str) {
        self.e(&[0xE9]);
        let pos = self.rel32_placeholder();
        self.fixups.push((pos, name.to_string()));
    }
    pub fn jcc_label(&mut self, opcode: &[u8], name: &str) {
        self.e(opcode);
        let pos = self.rel32_placeholder();
        self.fixups.push((pos, name.to_string()));
    }
    pub fn finish(&mut self) -> Vec<u8> {
        let mut code = self.code.clone();
        for (pos, label) in &self.fixups {
            let target = *self.labels.get(label).unwrap_or_else(|| panic!("label {label}"));
            let insn_end = (*pos as u32) + 4;
            let rel = (target as i64 - insn_end as i64) as i32;
            code[*pos..*pos + 4].copy_from_slice(&rel.to_le_bytes());
        }
        code
    }
    pub fn label_offset(&self, name: &str) -> u32 {
        *self.labels.get(name).expect("label")
    }
}

#[derive(Clone)]
struct SymDef {
    name: String,
    shndx: u16,
    value: u64,
    size: u64,
    info: u8, // bind<<4 | type: GLOBAL=1<<4|FUNC=2 / OBJECT=1
}

pub struct KoBuilder {
    pub asm: Asm,
    rodata: Vec<u8>,
    data: Vec<u8>,
    syms: Vec<SymDef>,
    sym_index: HashMap<String, usize>,
    data_relas: Vec<(usize, String, u32, i64)>, // (offset in .data, sym, type, addend)
    modinfo: Vec<String>,
    versions: Vec<(String, u32)>, // extern name -> crc (filled from host table unless overridden)
}

impl KoBuilder {
    pub fn new() -> Self {
        KoBuilder {
            asm: Asm::new(),
            rodata: Vec::new(),
            data: Vec::new(),
            syms: Vec::new(),
            sym_index: HashMap::new(),
            data_relas: Vec::new(),
            modinfo: Vec::new(),
            versions: Vec::new(),
        }
    }

    fn sym(&mut self, name: &str, shndx: u16, value: u64, size: u64, info: u8) -> usize {
        if let Some(&i) = self.sym_index.get(name) {
            return i;
        }
        let idx = self.syms.len();
        self.syms.push(SymDef { name: name.to_string(), shndx, value, size, info });
        self.sym_index.insert(name.to_string(), idx);
        idx
    }

    /// Extern symbol index (creates the undefined entry on first use).
    pub fn extern_sym(&mut self, name: &str) -> usize {
        self.sym(name, 0, 0, 0, 0x12) // GLOBAL FUNC
    }

    /// Append bytes to .rodata; returns the symbol name registered for them.
    pub fn rodata_str(&mut self, sym_name: &str, s: &str) -> u32 {
        let off = self.rodata.len() as u32;
        self.rodata.extend_from_slice(s.as_bytes());
        self.rodata.push(0);
        self.sym(sym_name, RODATA_SEC as u16, off as u64, s.len() as u64, 0x11);
        off
    }

    /// Reserve `n` zero bytes in .data under a symbol name; returns offset.
    pub fn data_alloc(&mut self, sym_name: &str, n: usize) -> u32 {
        while self.data.len() % 8 != 0 {
            self.data.push(0);
        }
        let off = self.data.len() as u32;
        self.data.extend_from_slice(&vec![0u8; n]);
        self.sym(sym_name, DATA_SEC as u16, off as u64, n as u64, 0x11);
        off
    }

    pub fn data_write(&mut self, off: u32, bytes: &[u8]) {
        self.data[off as usize..off as usize + bytes.len()].copy_from_slice(bytes);
    }

    /// A data u64 field pointing at another symbol (ABS64 reloc).
    pub fn data_ptr_to(&mut self, field_off: u32, target_sym: &str) {
        self.data_relas.push((field_off as usize, target_sym.to_string(), 1, 0));
    }

    /// Register a label in .text as a global symbol (for ABS64 pointers).
    pub fn text_symbol(&mut self, name: &str) {
        let v = self.asm.label_offset(name) as u64;
        self.sym(name, TEXT_SEC as u16, v, 0, 0x12);
    }

    pub fn modinfo(&mut self, kv: &str) {
        self.modinfo.push(kv.to_string());
    }

    /// Record a __versions CRC for an extern (defaults come from the host table).
    pub fn version_crc(&mut self, sym_name: &str, crc: u32) {
        self.versions.retain(|(n, _)| n != sym_name);
        self.versions.push((sym_name.to_string(), crc));
    }

    pub fn build(mut self, bss_size: usize) -> Vec<u8> {
        let text_labels = self.asm.labels.clone();
        let text_relas = self.asm.relas.clone();
        let text = self.asm.finish();
        // Ensure every referenced extern/text symbol exists in the table.
        let mut rela_text: Vec<(u64, u64, i64)> = Vec::new();
        for (pos, name, rtype) in &text_relas {
            let idx = self.extern_sym(name) as u64;
            rela_text.push((*pos as u64, (idx << 32) | (*rtype as u64), -4));
        }
        // Data relocations: resolve symbol indexes now that text labels exist.
        let mut rela_data: Vec<(u64, u64, i64)> = Vec::new();
        for (off, name, rtype, addend) in &self.data_relas.clone() {
            // text labels become symbols on demand
            if text_labels.contains_key(name.as_str()) && !self.sym_index.contains_key(name) {
                let v = text_labels[name.as_str()] as u64;
                self.sym(name, TEXT_SEC as u16, v, 0, 0x12);
            }
            let idx = *self.sym_index.get(name).expect("data reloc symbol") as u64;
            rela_data.push((*off as u64, (idx << 32) | (*rtype as u64), *addend));
        }

        // Entry-point symbols must exist for the loader/assessment.
        for entry in ["init_module", "cleanup_module"] {
            if text_labels.contains_key(entry) && !self.sym_index.contains_key(entry) {
                let v = text_labels[entry] as u64;
                self.sym(entry, TEXT_SEC as u16, v, 0, 0x12);
            }
        }

        // String tables.
        let mut strtab: Vec<u8> = vec![0];
        let mut name_offs: Vec<u32> = Vec::new();
        for s in &self.syms {
            name_offs.push(strtab.len() as u32);
            strtab.extend_from_slice(s.name.as_bytes());
            strtab.push(0);
        }
        let mut shstrtab: Vec<u8> = vec![0];
        let sec_names = ["", ".text", ".rodata", ".data", ".bss", ".symtab", ".strtab", ".shstrtab", ".rela.text", ".rela.data", ".modinfo", "__versions"];
        let mut sec_name_offs: Vec<u32> = Vec::new();
        for n in sec_names {
            sec_name_offs.push(shstrtab.len() as u32);
            shstrtab.extend_from_slice(n.as_bytes());
            shstrtab.push(0);
        }

        let modinfo_bytes: Vec<u8> = {
            let mut v = Vec::new();
            for kv in &self.modinfo {
                v.extend_from_slice(kv.as_bytes());
                v.push(0);
            }
            v.push(0);
            v
        };
        // __versions: one 64-byte entry per extern we recorded CRCs for
        // (default: every extern with a host-table CRC).
        let crcs = crate::host::kernel_crcs();
        let mut version_entries: Vec<(u32, String)> = Vec::new();
        {
            let mut seen: Vec<String> = Vec::new();
            for s in &self.syms {
                if s.shndx == 0 && !seen.contains(&s.name) {
                    seen.push(s.name.clone());
                }
            }
            for name in seen {
                let crc = self
                    .versions
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, c)| *c)
                    .or_else(|| crcs.get(&name).copied())
                    .unwrap_or(0);
                version_entries.push((crc, name));
            }
        }
        let versions_bytes: Vec<u8> = {
            let mut v = Vec::new();
            for (crc, name) in &version_entries {
                v.extend_from_slice(&(*crc as u64).to_le_bytes());
                let mut nb = name.as_bytes().to_vec();
                nb.resize(56, 0);
                v.extend_from_slice(&nb);
            }
            v
        };

        // Symtab: null symbol first, then ours (indexes shifted by +1).
        let mut symtab: Vec<u8> = vec![0u8; 24];
        for (i, s) in self.syms.iter().enumerate() {
            let _ = i;
            symtab.extend_from_slice(&name_offs[sym_index_of(&self.syms, &s.name)].to_le_bytes());
            symtab.push(s.info);
            symtab.push(0);
            symtab.extend_from_slice(&s.shndx.to_le_bytes());
            symtab.extend_from_slice(&s.value.to_le_bytes());
            symtab.extend_from_slice(&s.size.to_le_bytes());
        }
        // Reloc entries reference symbol indexes +1 (null shift). Fix them:
        let fix = |v: &mut Vec<(u64, u64, i64)>| {
            for e in v.iter_mut() {
                e.1 += 1 << 32;
            }
        };
        let mut rela_text = rela_text;
        let mut rela_data = rela_data;
        fix(&mut rela_text);
        fix(&mut rela_data);
        let rela_bytes = |v: &Vec<(u64, u64, i64)>| {
            let mut out = Vec::new();
            for (off, info, add) in v {
                out.extend_from_slice(&off.to_le_bytes());
                out.extend_from_slice(&info.to_le_bytes());
                out.extend_from_slice(&add.to_le_bytes());
            }
            out
        };
        let rela_text_b = rela_bytes(&rela_text);
        let rela_data_b = rela_bytes(&rela_data);

        // Layout file sections after the ELF header + section headers.
        let nsec = sec_names.len();
        let ehsize = 64usize;
        let shentsize = 64usize;
        let shoff = ehsize;
        let body_off = shoff + nsec * shentsize;
        let mut file: Vec<u8> = vec![0u8; body_off];
        let mut cur = body_off;
        let mut put = |file: &mut Vec<u8>, cur: &mut usize, bytes: &[u8]| -> u64 {
            let at = *cur as u64;
            if file.len() < *cur + bytes.len() {
                file.resize(*cur + bytes.len(), 0);
            }
            file[*cur..*cur + bytes.len()].copy_from_slice(bytes);
            *cur += bytes.len();
            at
        };
        let (text_off, rodata_off, data_off, bss_off, symtab_off, strtab_off, shstrtab_off, rela_text_off, rela_data_off, modinfo_off, versions_off);
        text_off = put(&mut file, &mut cur, &text);
        rodata_off = put(&mut file, &mut cur, &self.rodata);
        data_off = put(&mut file, &mut cur, &self.data);
        bss_off = cur as u64;
        symtab_off = put(&mut file, &mut cur, &symtab);
        let sym_count = self.syms.len() + 1;
        strtab_off = put(&mut file, &mut cur, &strtab);
        shstrtab_off = put(&mut file, &mut cur, &shstrtab);
        rela_text_off = put(&mut file, &mut cur, &rela_text_b);
        rela_data_off = put(&mut file, &mut cur, &rela_data_b);
        modinfo_off = put(&mut file, &mut cur, &modinfo_bytes);
        versions_off = put(&mut file, &mut cur, &versions_bytes);

        // ELF header.
        file[0..4].copy_from_slice(b"\x7fELF");
        file[4] = 2;
        file[5] = 1;
        file[6] = 1;
        file[16..18].copy_from_slice(&1u16.to_le_bytes()); // ET_REL
        file[18..20].copy_from_slice(&62u16.to_le_bytes()); // x86-64
        file[20..24].copy_from_slice(&1u32.to_le_bytes());
        file[40..48].copy_from_slice(&(shoff as u64).to_le_bytes());
        file[52..54].copy_from_slice(&(ehsize as u16).to_le_bytes());
        file[58..60].copy_from_slice(&(shentsize as u16).to_le_bytes());
        file[60..62].copy_from_slice(&(nsec as u16).to_le_bytes());
        file[62..64].copy_from_slice(&7u16.to_le_bytes()); // shstrndx (.shstrtab)

        let sec = |idx: usize,
                   ty: u32,
                   flags: u64,
                   off: u64,
                   size: u64,
                   link: u32,
                   info: u32,
                   align: u64,
                   entsize: u64,
                   file: &mut Vec<u8>| {
            let h = shoff + idx * shentsize;
            file[h..h + 4].copy_from_slice(&sec_name_offs[idx].to_le_bytes());
            file[h + 4..h + 8].copy_from_slice(&ty.to_le_bytes());
            file[h + 8..h + 16].copy_from_slice(&flags.to_le_bytes());
            file[h + 16..h + 24].copy_from_slice(&0u64.to_le_bytes()); // addr
            file[h + 24..h + 32].copy_from_slice(&off.to_le_bytes());
            file[h + 32..h + 40].copy_from_slice(&size.to_le_bytes());
            file[h + 40..h + 44].copy_from_slice(&link.to_le_bytes());
            file[h + 44..h + 48].copy_from_slice(&info.to_le_bytes());
            file[h + 48..h + 56].copy_from_slice(&align.to_le_bytes());
            file[h + 56..h + 64].copy_from_slice(&entsize.to_le_bytes());
        };
        const ALLOC: u64 = 0x2;
        const WRITE: u64 = 0x1;
        const EXEC: u64 = 0x4;
        sec(1, 1, ALLOC | EXEC, text_off, text.len() as u64, 0, 0, 16, 0, &mut file);
        sec(2, 1, ALLOC, rodata_off, self.rodata.len() as u64, 0, 0, 8, 0, &mut file);
        sec(3, 1, ALLOC | WRITE, data_off, self.data.len() as u64, 0, 0, 8, 0, &mut file);
        sec(4, 8, ALLOC | WRITE, bss_off, bss_size as u64, 0, 0, 8, 0, &mut file);
        sec(5, 2, 0, symtab_off, symtab.len() as u64, 6, (sym_count - 1) as u32, 8, 24, &mut file);
        sec(6, 3, 0, strtab_off, strtab.len() as u64, 0, 0, 1, 0, &mut file);
        sec(7, 3, 0, shstrtab_off, shstrtab.len() as u32 as u64, 0, 0, 1, 0, &mut file);
        sec(8, 4, 0, rela_text_off, rela_text_b.len() as u64, 5, TEXT_SEC as u32, 8, 24, &mut file);
        sec(9, 4, 0, rela_data_off, rela_data_b.len() as u64, 5, DATA_SEC as u32, 8, 24, &mut file);
        sec(10, 1, 0, modinfo_off, modinfo_bytes.len() as u64, 0, 0, 1, 0, &mut file);
        sec(11, 1, ALLOC, versions_off, versions_bytes.len() as u64, 0, 0, 8, 64, &mut file);
        file
    }
}

fn sym_index_of(syms: &[SymDef], name: &str) -> usize {
    syms.iter().position(|s| s.name == name).unwrap_or(0)
}

// --------------------------------------------------------------- guests

/// misc char driver: init registers `loos_test`, ioctl increments bytes.
pub fn misc_driver() -> Vec<u8> {
    let mut b = KoBuilder::new();
    b.modinfo("license=GPL");
    b.modinfo("vermagic=6.8.0-loos x86_64");
    b.modinfo("name=loos_test");
    b.rodata_str("fmt_init", "loos_test: init\n");
    b.rodata_str("dev_name", "loos_test");
    let miscdev = b.data_alloc("miscdev", 0x50);
    let fops = b.data_alloc("fops", 0x90);
    // miscdev: minor=-1 (dynamic), name, fops
    b.data_write(miscdev, &(-1i32).to_le_bytes());
    b.data_ptr_to(miscdev + 8, "dev_name");
    b.data_ptr_to(miscdev + 16, "fops");
    // fops: read@16, write@24, unlocked_ioctl@80, open@128 -> labels
    b.data_ptr_to(fops + 16, "guest_read");
    b.data_ptr_to(fops + 24, "guest_write");
    b.data_ptr_to(fops + 80, "guest_ioctl");
    b.data_ptr_to(fops + 128, "guest_open");

    let a = &mut b.asm;
    a.label("init_module");
    a.e(&[0x53]); // push rbx
    a.e(&[0x48, 0x83, 0xEC, 0x10]); // sub rsp,0x10
    a.rip_rel(&[0x48, 0x8D, 0x3D], "fmt_init"); // lea rdi,[fmt]
    a.e(&[0x31, 0xC0]); // xor eax,eax
    a.call_extern("printk");
    a.rip_rel(&[0x48, 0x8D, 0x3D], "miscdev"); // lea rdi,[miscdev]
    a.call_extern("misc_register");
    a.e(&[0x48, 0x83, 0xC4, 0x10, 0x5B, 0xC3]); // add rsp; pop rbx; ret (eax=status)

    a.label("cleanup_module");
    a.e(&[0x48, 0x83, 0xEC, 0x08]);
    a.rip_rel(&[0x48, 0x8D, 0x3D], "miscdev");
    a.call_extern("misc_deregister");
    a.e(&[0x48, 0x83, 0xC4, 0x08, 0xC3]);

    a.label("guest_open");
    a.e(&[0x31, 0xC0, 0xC3]); // xor eax,eax; ret

    a.label("guest_read");
    a.e(&[0x31, 0xC0, 0xC3]); // EOF

    a.label("guest_write");
    a.e(&[0x89, 0xD0, 0xC3]); // mov eax,edx (count); ret

    a.label("guest_ioctl");
    a.e(&[0x53]); // push rbx
    a.e(&[0x48, 0x83, 0xEC, 0x10]); // sub rsp,0x10 (kbuf at [rsp])
    a.e(&[0x48, 0x89, 0xD3]); // mov rbx,rdx (arg ptr)
    a.e(&[0x81, 0xFE, 0x00, 0x20, 0x22, 0x00]); // cmp esi,0x222000
    a.e(&[0x0F, 0x85]);
    a.fixups.push((a.code.len(), "bad".into()));
    a.e(&[0, 0, 0, 0]); // placeholder consumed by fixup above pattern (see below)
    // copy_from_user(kbuf=[rsp], arg, 2)
    a.e(&[0x48, 0x89, 0xE7]); // mov rdi,rsp
    a.e(&[0x48, 0x89, 0xDE]); // mov rsi,rbx
    a.e(&[0xBA, 0x02, 0, 0, 0]); // mov edx,2
    a.e(&[0x31, 0xC0]);
    a.call_extern("copy_from_user");
    a.e(&[0x0F, 0xB6, 0x04, 0x24]); // movzx eax,byte [rsp]
    a.e(&[0xFF, 0xC0]); // inc eax
    a.e(&[0x88, 0x04, 0x24]); // mov [rsp],al
    a.e(&[0x0F, 0xB6, 0x44, 0x24, 0x01]); // movzx eax,byte [rsp+1]
    a.e(&[0xFF, 0xC0]);
    a.e(&[0x88, 0x44, 0x24, 0x01]); // mov [rsp+1],al
    // copy_to_user(arg, kbuf, 2)
    a.e(&[0x48, 0x89, 0xDF]); // mov rdi,rbx
    a.e(&[0x48, 0x89, 0xE6]); // mov rsi,rsp
    a.e(&[0xBA, 0x02, 0, 0, 0]);
    a.e(&[0x31, 0xC0]);
    a.call_extern("copy_to_user");
    a.e(&[0xB8, 0x02, 0, 0, 0]); // mov eax,2
    a.e(&[0x48, 0x83, 0xC4, 0x10, 0x5B, 0xC3]);
    a.label("bad");
    a.e(&[0xB8, 0xE7, 0xFF, 0xFF, 0xFF]); // mov eax,-25
    a.e(&[0x48, 0x98]); // cdqe (sign-extend to i64 return)
    a.e(&[0x48, 0x83, 0xC4, 0x10, 0x5B, 0xC3]);

    b.build(0x100)
}

/// PCI network driver: probe on 8086:100E creates `ethX`, start_xmit
/// copies the frame to the ioremap'd fake NIC aperture at 0xF8000000.
pub fn pci_net_driver() -> Vec<u8> {
    pci_net_driver_crc(true)
}

pub fn pci_net_driver_crc(good_crc: bool) -> Vec<u8> {
    let mut b = KoBuilder::new();
    b.modinfo("license=GPL");
    b.modinfo("vermagic=6.8.0-loos x86_64");
    b.modinfo("alias=pci:v00008086d0000100Esv00008086sd00001234bc02sc00i00");
    b.modinfo("name=loos_pci_net");
    if !good_crc {
        b.version_crc("printk", 0xDEAD_BEEF);
    }
    b.rodata_str("fmt_probe", "loos_pci_net: probe\n");
    b.rodata_str("drv_name", "loos_pci_net");
    b.rodata_str("net_name", "ethX");
    let pci_drv = b.data_alloc("pci_drv", 0x20);
    b.data_ptr_to(pci_drv + 0, "drv_name");
    b.data_ptr_to(pci_drv + 8, "id_table");
    b.data_ptr_to(pci_drv + 16, "guest_probe");
    b.data_ptr_to(pci_drv + 24, "guest_remove");
    let id_table = b.data_alloc("id_table", 0x40);
    b.data_write(id_table, &0x8086u32.to_le_bytes());
    b.data_write(id_table + 4, &0x100Eu32.to_le_bytes());
    b.data_write(id_table + 8, &0xFFFF_FFFFu32.to_le_bytes());
    b.data_write(id_table + 12, &0xFFFF_FFFFu32.to_le_bytes());
    b.data_write(id_table + 16, &0x0200_00u32.to_le_bytes());
    b.data_write(id_table + 20, &0xFF_FF00u32.to_le_bytes());
    let ops = b.data_alloc("netdev_ops", 0x40);
    b.data_ptr_to(ops + 16, "guest_open_tiny");
    b.data_ptr_to(ops + 32, "guest_xmit");

    let a = &mut b.asm;
    a.label("init_module");
    a.e(&[0x48, 0x83, 0xEC, 0x08]);
    a.rip_rel(&[0x48, 0x8D, 0x3D], "pci_drv"); // lea rdi,[pci_drv]
    a.e(&[0x31, 0xF6]); // xor esi,esi (owner)
    a.call_extern("__pci_register_driver");
    a.e(&[0x48, 0x83, 0xC4, 0x08, 0xC3]);

    a.label("cleanup_module");
    a.e(&[0x48, 0x83, 0xEC, 0x08]);
    a.rip_rel(&[0x48, 0x8D, 0x3D], "pci_drv");
    a.call_extern("pci_unregister_driver");
    a.e(&[0x31, 0xC0, 0x48, 0x83, 0xC4, 0x08, 0xC3]);

    a.label("guest_probe");
    a.e(&[0x53, 0x55]); // push rbx; push rbp
    a.e(&[0x48, 0x83, 0xEC, 0x08]);
    a.e(&[0x48, 0x89, 0xE8]); // mov rax,rdi — placeholder replaced below
    // (real sequence:)
    a.e(&[0x48, 0x89, 0xFD]); // mov rbp,rdi (dev)
    a.e(&[0x0F, 0xB7, 0x07]); // movzx eax,word [rdi]
    a.e(&[0x3D, 0x86, 0x80, 0, 0]); // cmp eax,0x8086
    a.e(&[0x0F, 0x85]);
    a.fixups.push((a.code.len(), "nodev".into()));
    a.e(&[0, 0, 0, 0]);
    a.rip_rel(&[0x48, 0x8D, 0x3D], "fmt_probe"); // lea rdi,[fmt]
    a.e(&[0x31, 0xC0]);
    a.call_extern("printk");
    a.e(&[0x31, 0xFF]); // xor edi,edi (sizeof_priv = 0)
    a.e(&[0x31, 0xF6]); // xor esi,esi (queues)
    a.call_extern("alloc_etherdev_mqs");
    a.e(&[0x48, 0x85, 0xC0]); // test rax,rax
    a.e(&[0x0F, 0x84]);
    a.fixups.push((a.code.len(), "fail".into()));
    a.e(&[0, 0, 0, 0]);
    a.e(&[0x48, 0x89, 0xC3]); // mov rbx,rax (dev)
    // strcpy(dev+0x180, "ethX")
    a.e(&[0x48, 0x8D, 0xBB, 0x80, 0x01, 0x00, 0x00]); // lea rdi,[rbx+0x180]
    a.rip_rel(&[0x48, 0x8D, 0x35], "net_name"); // lea rsi,[rip+net_name]
    a.call_extern("strcpy");
    // *(dev+0x188) = ops
    a.rip_rel(&[0x48, 0x8D, 0x05], "netdev_ops"); // lea rax,[ops]
    a.e(&[0x48, 0x89, 0x83, 0x88, 0x01, 0x00, 0x00]); // mov [rbx+0x188],rax
    // register_netdev(dev)
    a.e(&[0x48, 0x89, 0xDF]); // mov rdi,rbx
    a.call_extern("register_netdev");
    a.e(&[0x85, 0xC0]);
    a.e(&[0x0F, 0x85]);
    a.fixups.push((a.code.len(), "fail".into()));
    a.e(&[0, 0, 0, 0]);
    a.e(&[0x31, 0xC0]);
    a.label("probe_done");
    a.e(&[0x48, 0x83, 0xC4, 0x08, 0x5D, 0x5B, 0xC3]);
    a.label("nodev");
    a.e(&[0xB8, 0xED, 0xFF, 0xFF, 0xFF]); // mov eax,-19
    a.e(&[0xE9]);
    a.fixups.push((a.code.len(), "probe_done".into()));
    a.e(&[0, 0, 0, 0]);
    a.label("fail");
    a.e(&[0xB8, 0xF4, 0xFF, 0xFF, 0xFF]); // mov eax,-12
    a.e(&[0x48, 0x83, 0xC4, 0x08, 0x5D, 0x5B, 0xC3]);

    a.label("guest_remove");
    a.e(&[0xC3]);

    a.label("guest_open_tiny");
    a.e(&[0x31, 0xC0, 0xC3]);

    a.label("guest_xmit");
    a.e(&[0x53, 0x55]); // push rbx; push rbp
    a.e(&[0x48, 0x83, 0xEC, 0x08]);
    a.e(&[0x48, 0x89, 0xFB]); // mov rbx,rdi (skb)
    // ioremap(0xF8000000, 0x1000)
    a.e(&[0xB8, 0x00, 0x00, 0x00, 0xF8]); // mov eax,0xF8000000
    a.e(&[0x48, 0x89, 0xC7]); // mov rdi,rax
    a.e(&[0xBE, 0x00, 0x10, 0, 0]); // mov esi,0x1000
    a.call_extern("ioremap");
    a.e(&[0x48, 0x89, 0xC5]); // mov rbp,rax (aperture)
    // memcpy(aperture, [rbx+32], [rbx+24])
    a.e(&[0x48, 0x89, 0xEF]); // mov rdi,rbp
    a.e(&[0x48, 0x8B, 0x73, 0x20]); // mov rsi,[rbx+32]
    a.e(&[0x8B, 0x53, 0x18]); // mov edx,[rbx+24]
    a.call_extern("memcpy");
    a.e(&[0x31, 0xC0, 0x48, 0x83, 0xC4, 0x08, 0x5D, 0x5B, 0xC3]);

    b.build(0x100)
}

/// Self-contained native LoOS ELF driver: `init_module(const NativeDevice *)`
/// writes a marker through `bar0_ptr` (offset 32) and returns 0, rejects a
/// null BAR with `-ENODEV`, and has a no-argument `cleanup_module`.
pub fn native_driver() -> Vec<u8> {
    let mut b = KoBuilder::new();
    b.asm.label("init_module");
    b.asm.e(&[0x48, 0x8B, 0x47, 0x20]); // mov rax,[rdi+32] (bar0_ptr)
    b.asm.e(&[0x48, 0x85, 0xC0]); // test rax,rax
    b.asm.e(&[0x74, 0x09]); // jz fail
    b.asm.e(&[0xC7, 0x00, 0x78, 0x56, 0x34, 0x12]); // mov dword [rax],0x12345678
    b.asm.e(&[0x31, 0xC0]); // xor eax,eax
    b.asm.e(&[0xC3]); // ret
    b.asm.label("fail");
    b.asm.e(&[0xB8, 0xED, 0xFF, 0xFF, 0xFF]); // mov eax,-19
    b.asm.e(&[0xC3]); // ret
    b.asm.label("cleanup_module");
    b.asm.e(&[0x31, 0xC0, 0xC3]); // xor eax,eax; ret
    b.build(0)
}
