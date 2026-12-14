//! Synthetic `.sys` builders for tests and boot demos: hand-assembled
//! PE32+ drivers (class, NDIS, DXGK, KMDF guests) written against the
//! documented host subset layouts. Feature `testdata` (or any test build).

use std::collections::HashMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[allow(dead_code)]
const TEXT_RVA: u32 = 0x1000;
const RDATA_RVA: u32 = 0x2000;
const DATA_RVA: u32 = 0x3000;
const RELOC_RVA: u32 = 0x4000;
const PREF_BASE: u64 = 0x1_4000_0000;

#[derive(Clone)]
enum Fix {
    Label(String),
    Rva(u32),
}

pub struct Asm {
    code: Vec<u8>,
    labels: HashMap<String, u32>,
    fixups: Vec<(usize, Fix)>,
}

impl Asm {
    fn new() -> Self {
        Asm { code: Vec::new(), labels: HashMap::new(), fixups: Vec::new() }
    }
    fn rva(&self) -> u32 {
        TEXT_RVA + self.code.len() as u32
    }
    fn label(&mut self, name: &str) {
        self.labels.insert(name.to_string(), self.rva());
    }
    fn e(&mut self, bytes: &[u8]) {
        self.code.extend_from_slice(bytes);
    }
    fn rel32(&mut self, target: Fix) {
        let pos = self.code.len();
        self.code.extend_from_slice(&[0, 0, 0, 0]);
        self.fixups.push((pos, target));
    }
    fn call_slot(&mut self, slot_rva: u32) {
        self.e(&[0xFF, 0x15]);
        self.rel32(Fix::Rva(slot_rva));
    }
    fn lea(&mut self, opcode: &[u8], target: Fix) {
        self.e(opcode);
        self.rel32(target);
    }
    fn finish(mut self) -> Vec<u8> {
        for (pos, target) in &self.fixups {
            let abs = match target {
                Fix::Label(l) => *self.labels.get(l).unwrap_or_else(|| panic!("label {l}")),
                Fix::Rva(r) => *r,
            };
            let insn_end = TEXT_RVA + (*pos as u32) + 4;
            let rel = (abs as i64 - insn_end as i64) as i32;
            self.code[*pos..*pos + 4].copy_from_slice(&rel.to_le_bytes());
        }
        self.code
    }
}

pub struct Builder {
    asm: Asm,
    rdata: Vec<u8>,
    data: Vec<u8>,
    relocs: Vec<u32>,
    imports: Vec<(String, Vec<String>)>,
    slots: HashMap<String, u32>, // "dll!name" -> IAT slot RVA
    desc_rva: u32,
}

impl Builder {
    fn new(imports: Vec<(String, Vec<String>)>) -> Self {
        let mut b = Builder { asm: Asm::new(), rdata: Vec::new(), data: Vec::new(), relocs: Vec::new(), imports, slots: HashMap::new(), desc_rva: 0 };
        b.layout_imports();
        b
    }

    fn rdata_push(&mut self, bytes: &[u8]) -> u32 {
        let rva = RDATA_RVA + self.rdata.len() as u32;
        self.rdata.extend_from_slice(bytes);
        rva
    }
    fn rdata_str(&mut self, s: &str) -> u32 {
        let mut v = s.as_bytes().to_vec();
        v.push(0);
        self.rdata_push(&v)
    }
    fn rdata_align(&mut self, n: usize) {
        while self.rdata.len() % n != 0 {
            self.rdata.push(0);
        }
    }

    fn layout_imports(&mut self) {
        // Descriptors first (20 bytes each + null), then per-dll ILT/IAT/names.
        let ndesc = self.imports.len();
        self.desc_rva = RDATA_RVA;
        self.rdata = vec![0u8; (ndesc + 1) * 20];
        let mut descs: Vec<(u32, u32, u32)> = Vec::new(); // oft, name, ft
        let imports = self.imports.clone();
        for (dll, names) in &imports {
            self.rdata_align(8);
            let ilt_rva = RDATA_RVA + self.rdata.len() as u32;
            // ILT entries filled after name strings are laid out: reserve.
            let ilt_off = self.rdata.len();
            self.rdata.extend_from_slice(&vec![0u8; (names.len() + 1) * 8]);
            self.rdata_align(8);
            let iat_rva = RDATA_RVA + self.rdata.len() as u32;
            let iat_off = self.rdata.len();
            self.rdata.extend_from_slice(&vec![0u8; (names.len() + 1) * 8]);
            let dll_rva = self.rdata_str(dll);
            let mut name_rvas: Vec<u32> = Vec::new();
            for name in names {
                // hint (u16 zero) + name
                let at = self.rdata.len();
                self.rdata.extend_from_slice(&[0, 0]);
                let name_rva = RDATA_RVA + at as u32;
                self.rdata.extend_from_slice(name.as_bytes());
                self.rdata.push(0);
                name_rvas.push(name_rva);
                self.slots.insert(format!("{}!{}", dll.to_ascii_lowercase(), name), iat_rva + 8 * (name_rvas.len() as u32 - 1));
            }
            for (i, nr) in name_rvas.iter().enumerate() {
                self.rdata[ilt_off + i * 8..ilt_off + i * 8 + 8].copy_from_slice(&(*nr as u64).to_le_bytes());
                self.rdata[iat_off + i * 8..iat_off + i * 8 + 8].copy_from_slice(&(*nr as u64).to_le_bytes());
            }
            descs.push((ilt_rva, dll_rva, iat_rva));
        }
        for (i, (oft, name, ft)) in descs.iter().enumerate() {
            let at = i * 20;
            self.rdata[at..at + 4].copy_from_slice(&oft.to_le_bytes());
            self.rdata[at + 12..at + 16].copy_from_slice(&name.to_le_bytes());
            self.rdata[at + 16..at + 20].copy_from_slice(&ft.to_le_bytes());
        }
    }

    fn slot(&self, dll: &str, name: &str) -> u32 {
        *self.slots.get(&format!("{}!{}", dll.to_ascii_lowercase(), name)).expect("slot")
    }

    fn data_alloc(&mut self, bytes: &[u8]) -> u32 {
        while self.data.len() % 8 != 0 {
            self.data.push(0);
        }
        let rva = DATA_RVA + self.data.len() as u32;
        self.data.extend_from_slice(bytes);
        rva
    }
    fn data_zero(&mut self, n: usize) -> u32 {
        self.data_alloc(&vec![0u8; n])
    }
    /// UTF-16LE string + NUL in .data, returns its RVA.
    fn data_wide(&mut self, s: &str) -> u32 {
        let mut v: Vec<u8> = s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        v.extend_from_slice(&[0, 0]);
        self.data_alloc(&v)
    }
    /// A UNICODE_STRING in .data pointing at `s`; returns its RVA.
    fn data_unicode_string(&mut self, s: &str) -> u32 {
        let str_rva = self.data_wide(s);
        let us = self.data_zero(16);
        let chars = (s.encode_utf16().count() * 2) as u16;
        self.data[(us - DATA_RVA) as usize..(us - DATA_RVA) as usize + 2].copy_from_slice(&chars.to_le_bytes());
        self.data[(us - DATA_RVA) as usize + 2..(us - DATA_RVA) as usize + 4].copy_from_slice(&(chars + 2).to_le_bytes());
        let buf_va = PREF_BASE + str_rva as u64;
        self.data[(us - DATA_RVA) as usize + 8..(us - DATA_RVA) as usize + 16].copy_from_slice(&buf_va.to_le_bytes());
        self.relocs.push(us + 8);
        us
    }
    /// A u64 data slot holding the VA of `target_rva` (relocated).
    fn data_ptr(&mut self, target_rva: u32) -> u32 {
        let at = self.data_zero(8);
        let va = PREF_BASE + target_rva as u64;
        self.data[(at - DATA_RVA) as usize..(at - DATA_RVA) as usize + 8].copy_from_slice(&va.to_le_bytes());
        self.relocs.push(at);
        at
    }
    pub fn data_write(&mut self, off: u32, bytes: &[u8]) {
        self.data[(off - DATA_RVA) as usize..(off - DATA_RVA) as usize + bytes.len()].copy_from_slice(bytes);
    }
    fn set_data_ptr(&mut self, slot_rva: u32, target_rva: u32) {
        let va = PREF_BASE + target_rva as u64;
        self.data[(slot_rva - DATA_RVA) as usize..(slot_rva - DATA_RVA) as usize + 8].copy_from_slice(&va.to_le_bytes());
        self.relocs.push(slot_rva);
    }

    fn build(self, subsystem: u16) -> Vec<u8> {
        let entry_rva = self.asm.labels.get("entry").copied().unwrap_or(TEXT_RVA);
        let text = self.asm.finish();
        let align200 = |n: usize| (n + 0x1ff) / 0x200 * 0x200;
        let text_raw = 0x400usize;
        let rdata_raw = text_raw + align200(text.len().max(1));
        let data_raw = rdata_raw + align200(self.rdata.len().max(1));
        // Reloc section content.
        let mut reloc_bytes: Vec<u8> = Vec::new();
        let mut sorted = self.relocs.clone();
        sorted.sort_unstable();
        let mut i = 0;
        while i < sorted.len() {
            let page = sorted[i] & !0xfff;
            let mut entries: Vec<u16> = Vec::new();
            while i < sorted.len() && sorted[i] & !0xfff == page {
                entries.push(10u16 << 12 | (sorted[i] & 0xfff) as u16);
                i += 1;
            }
            reloc_bytes.extend_from_slice(&page.to_le_bytes());
            reloc_bytes.extend_from_slice(&((8 + entries.len() * 2) as u32).to_le_bytes());
            for e in entries {
                reloc_bytes.extend_from_slice(&e.to_le_bytes());
            }
            if reloc_bytes.len() % 4 != 0 {
                reloc_bytes.extend_from_slice(&[0, 0]);
            }
        }
        let reloc_raw = data_raw + align200(self.data.len().max(1));
        let file_len = reloc_raw + align200(reloc_bytes.len().max(1));
        let mut f = vec![0u8; file_len];
        // MZ + PE.
        f[0..2].copy_from_slice(b"MZ");
        f[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        f[0x80..0x84].copy_from_slice(b"PE\0\0");
        f[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
        f[0x86..0x88].copy_from_slice(&4u16.to_le_bytes());
        f[0x94..0x96].copy_from_slice(&240u16.to_le_bytes());
        let opt = 0x98usize;
        f[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        f[opt + 16..opt + 20].copy_from_slice(&entry_rva.to_le_bytes());
        f[opt + 24..opt + 32].copy_from_slice(&PREF_BASE.to_le_bytes());
        f[opt + 56..opt + 60].copy_from_slice(&0x5000u32.to_le_bytes());
        f[opt + 60..opt + 64].copy_from_slice(&0x400u32.to_le_bytes());
        f[opt + 68..opt + 70].copy_from_slice(&subsystem.to_le_bytes());
        // import dir (index 1), reloc dir (index 5)
        f[opt + 120..opt + 124].copy_from_slice(&self.desc_rva.to_le_bytes());
        f[opt + 124..opt + 128].copy_from_slice(&40u32.to_le_bytes());
        f[opt + 112 + 40..opt + 116 + 40].copy_from_slice(&RELOC_RVA.to_le_bytes());
        f[opt + 116 + 40..opt + 120 + 40].copy_from_slice(&(reloc_bytes.len() as u32).to_le_bytes());
        // section headers
        let secs: [(&str, u32, u32, u32, u32, u32); 4] = [
            (".text", TEXT_RVA, text.len() as u32, text_raw as u32, text.len() as u32, 0x6000_0020),
            (".rdata", RDATA_RVA, self.rdata.len() as u32, rdata_raw as u32, self.rdata.len() as u32, 0x4000_0040),
            (".data", DATA_RVA, self.data.len() as u32, data_raw as u32, self.data.len() as u32, 0xC000_0040),
            (".reloc", RELOC_RVA, reloc_bytes.len() as u32, reloc_raw as u32, reloc_bytes.len() as u32, 0x4200_0040),
        ];
        for (i, (name, rva, vsize, raw_ptr, raw_size, chars)) in secs.iter().enumerate() {
            let h = opt + 240 + 40 * i;
            f[h..h + name.len()].copy_from_slice(name.as_bytes());
            f[h + 8..h + 12].copy_from_slice(&vsize.to_le_bytes());
            f[h + 12..h + 16].copy_from_slice(&rva.to_le_bytes());
            f[h + 16..h + 20].copy_from_slice(&raw_size.to_le_bytes());
            f[h + 20..h + 24].copy_from_slice(&raw_ptr.to_le_bytes());
            f[h + 36..h + 40].copy_from_slice(&chars.to_le_bytes());
        }
        f[text_raw..text_raw + text.len()].copy_from_slice(&text);
        f[rdata_raw..rdata_raw + self.rdata.len()].copy_from_slice(&self.rdata);
        f[data_raw..data_raw + self.data.len()].copy_from_slice(&self.data);
        f[reloc_raw..reloc_raw + reloc_bytes.len()].copy_from_slice(&reloc_bytes);
        f
    }

}

// ------------------------------------------------------------ guest 1: class

pub fn class_driver() -> (Vec<u8>, u32 /*devname USDlabel RVA*/) {
    let mut b = Builder::new(vec![(
        "ntoskrnl.exe".into(),
        vec!["IoCreateDevice".into(), "IoCreateSymbolicLink".into(), "IofCompleteRequest".into(), "IoGetCurrentIrpStackLocation".into()],
    )]);
    let dev_us = b.data_unicode_string("\\Device\\LoosEcho");
    let link_us = b.data_unicode_string("\\DosDevices\\LoosEcho");
    let dev_obj_ptr = b.data_zero(8);
    let s_create = b.slot("ntoskrnl.exe", "IoCreateDevice");
    let s_link = b.slot("ntoskrnl.exe", "IoCreateSymbolicLink");
    let s_complete = b.slot("ntoskrnl.exe", "IofCompleteRequest");
    let s_stack = b.slot("ntoskrnl.exe", "IoGetCurrentIrpStackLocation");

    let a = &mut b.asm;
    a.label("entry");
    a.e(&[0x53]); // push rbx
    a.e(&[0x48, 0x83, 0xEC, 0x40]); // sub rsp,0x40 (shadow + stack args, keeps rsp%16==0 at calls)
    a.e(&[0x48, 0x89, 0xCB]); // mov rbx,rcx
    a.e(&[0xBA, 0x40, 0, 0, 0]); // mov edx,0x40
    a.lea(&[0x4C, 0x8D, 0x05], Fix::Rva(dev_us)); // lea r8,[dev_us]
    a.e(&[0x41, 0xB9, 0x22, 0, 0, 0]); // mov r9d,0x22
    a.e(&[0xC7, 0x44, 0x24, 0x20, 0, 0, 0, 0]); // mov dword [rsp+0x20],0
    a.e(&[0xC6, 0x44, 0x24, 0x28, 0x00]); // mov byte [rsp+0x28],0
    a.lea(&[0x48, 0x8D, 0x05], Fix::Rva(dev_obj_ptr)); // lea rax,[dev_obj_ptr]
    a.e(&[0x48, 0x89, 0x44, 0x24, 0x30]); // mov [rsp+0x30],rax
    a.e(&[0x48, 0x89, 0xD9]); // mov rcx,rbx
    a.call_slot(s_create);
    a.e(&[0x85, 0xC0]); // test eax,eax
    a.e(&[0x0F, 0x85]);
    a.rel32(Fix::Label("fail".into()));
    a.lea(&[0x48, 0x8D, 0x05], Fix::Label("dispatch_create".into()));
    a.e(&[0x48, 0x89, 0x43, 0x38]); // mov [rbx+0x38],rax
    a.lea(&[0x48, 0x8D, 0x05], Fix::Label("dispatch_ioctl".into()));
    a.e(&[0x48, 0x89, 0x83, 0xA8, 0x00, 0x00, 0x00]); // mov [rbx+0xA8],rax (MajorFunction[14])
    a.lea(&[0x48, 0x8D, 0x0D], Fix::Rva(link_us)); // lea rcx,[link_us]
    a.lea(&[0x48, 0x8D, 0x15], Fix::Rva(dev_us)); // lea rdx,[dev_us]
    a.call_slot(s_link);
    a.e(&[0x31, 0xC0]); // xor eax,eax
    a.label("exit_ok");
    a.e(&[0x48, 0x83, 0xC4, 0x40, 0x5B, 0xC3]); // add rsp,0x40; pop rbx; ret
    a.label("fail");
    a.e(&[0x48, 0x83, 0xC4, 0x40, 0x5B, 0xC3]);

    a.label("dispatch_create");
    a.e(&[0x48, 0x83, 0xEC, 0x28]); // sub rsp,0x28 (align for the call + shadow space)
    a.e(&[0x31, 0xC0]); // xor eax,eax
    a.e(&[0x89, 0x42, 0x30]); // mov [rdx+0x30],eax
    a.e(&[0x48, 0x89, 0x42, 0x38]); // mov [rdx+0x38],rax
    a.e(&[0x48, 0x89, 0xD1]); // mov rcx,rdx
    a.e(&[0x31, 0xD2]); // xor edx,edx
    a.call_slot(s_complete);
    a.e(&[0x31, 0xC0]);
    a.e(&[0x48, 0x83, 0xC4, 0x28, 0xC3]);

    a.label("dispatch_ioctl");
    a.e(&[0x53, 0x56]); // push rbx; push rsi
    a.e(&[0x48, 0x83, 0xEC, 0x28]); // sub rsp,0x28 (keeps rsp%16==0 at calls)
    a.e(&[0x48, 0x89, 0xD3]); // mov rbx,rdx
    a.e(&[0x48, 0x89, 0xD1]); // mov rcx,rdx
    a.call_slot(s_stack);
    a.e(&[0x48, 0x89, 0xC6]); // mov rsi,rax
    a.e(&[0x8B, 0x46, 0x18]); // mov eax,[rsi+0x18]
    a.e(&[0x3D, 0x00, 0x20, 0x22, 0x00]); // cmp eax,0x222000
    a.e(&[0x0F, 0x85]);
    a.rel32(Fix::Label("bad".into()));
    a.e(&[0x48, 0x8B, 0x43, 0x18]); // mov rax,[rbx+0x18] (SystemBuffer)
    a.e(&[0x48, 0x8B, 0x4E, 0x10]); // mov rcx,[rsi+0x10] (input_len)
    a.e(&[0x31, 0xD2]); // xor edx,edx (i)
    a.label("loop");
    a.e(&[0x48, 0x39, 0xCA]); // cmp rdx,rcx
    a.e(&[0x0F, 0x83]);
    a.rel32(Fix::Label("done".into()));
    a.e(&[0x44, 0x0F, 0xB6, 0x44, 0x10, 0x00]); // movzx r8d,byte [rax+rdx]
    a.e(&[0x41, 0xFF, 0xC0]); // inc r8d
    a.e(&[0x44, 0x88, 0x44, 0x10, 0x00]); // mov [rax+rdx],r8b
    a.e(&[0x48, 0xFF, 0xC2]); // inc rdx
    a.e(&[0xE9]);
    a.rel32(Fix::Label("loop".into()));
    a.label("done");
    a.e(&[0x31, 0xC0]);
    a.e(&[0x89, 0x43, 0x30]); // mov [rbx+0x30],eax
    a.e(&[0x48, 0x89, 0x4B, 0x38]); // mov [rbx+0x38],rcx
    a.e(&[0x48, 0x89, 0xD9, 0x31, 0xD2]); // mov rcx,rbx; xor edx,edx
    a.call_slot(s_complete);
    a.e(&[0x31, 0xC0]);
    a.e(&[0x48, 0x83, 0xC4, 0x28, 0x5E, 0x5B, 0xC3]);
    a.label("bad");
    a.e(&[0x31, 0xC9]); // xor ecx,ecx
    a.e(&[0x48, 0x89, 0x4B, 0x38]); // mov [rbx+0x38],rcx
    a.e(&[0xB8, 0x10, 0x00, 0x00, 0xC0]); // mov eax,0xC0000010
    a.e(&[0x89, 0x43, 0x30]);
    a.e(&[0x48, 0x89, 0xD9, 0x31, 0xD2]);
    a.call_slot(s_complete);
    a.e(&[0xB8, 0x10, 0x00, 0x00, 0xC0]);
    a.e(&[0x48, 0x83, 0xC4, 0x28, 0x5E, 0x5B, 0xC3]);

    (b.build(1), dev_us + 8)
}

// ------------------------------------------------------------- guest 2: NDIS

pub fn ndis_driver() -> Vec<u8> {
    // Real NDIS 6.30 miniport: 5-arg register, rev3 characteristics
    // (0xA0), InitializeEx(handle, ctx, params) + SetMiniportAttributes,
    // CheckForHang builds an NBL and indicates a receive.
    let mut b = Builder::new(vec![(
        "ndis.sys".into(),
        vec![
            "NdisMRegisterMiniportDriver".into(),
            "NdisMSetMiniportAttributes".into(),
            "NdisGetDataBuffer".into(),
            "NdisMSendNetBufferListsComplete".into(),
            "NdisAllocateNetBufferListPool".into(),
            "NdisAllocateNetBufferList".into(),
            "NdisMIndicateReceiveNetBufferLists".into(),
        ],
    )]);
    let chars = b.data_zero(0xA0);
    // Header: Size=0xA0 @2, Revision=3 @4; MajorNdisVersion=6 @8, Minor=30 @9.
    b.data[(chars - DATA_RVA) as usize + 2..(chars - DATA_RVA) as usize + 4].copy_from_slice(&0xA0u16.to_le_bytes());
    b.data[(chars - DATA_RVA) as usize + 4..(chars - DATA_RVA) as usize + 6].copy_from_slice(&3u16.to_le_bytes());
    b.data[(chars - DATA_RVA) as usize + 8] = 6;
    b.data[(chars - DATA_RVA) as usize + 9] = 30;
    let static_ctx = b.data_zero(8);
    let handle_slot = b.data_zero(8);
    let saved_handle = b.data_zero(8);
    // NDIS_MINIPORT_ADAPTER_ATTRIBUTES subset: RegistrationAttributes at
    // +0x20, its MiniportAdapterContext at +0x28.
    let attrs = b.data_zero(0x60);
    b.set_data_ptr(attrs + 0x28, static_ctx);
    let mdl = b.data_zero(0x30);
    let frame = b.data_alloc(&[0xAB, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 0x08, 0x46, 0, 0]);
    let pool_params = b.data_zero(40);
    let pool_slot = b.data_zero(8);
    let s_reg = b.slot("ndis.sys", "NdisMRegisterMiniportDriver");
    let s_setattr = b.slot("ndis.sys", "NdisMSetMiniportAttributes");
    let s_get = b.slot("ndis.sys", "NdisGetDataBuffer");
    let s_done = b.slot("ndis.sys", "NdisMSendNetBufferListsComplete");
    let s_pool = b.slot("ndis.sys", "NdisAllocateNetBufferListPool");
    let s_alloc = b.slot("ndis.sys", "NdisAllocateNetBufferList");
    let s_ind = b.slot("ndis.sys", "NdisMIndicateReceiveNetBufferLists");

    let a = &mut b.asm;
    a.label("entry");
    a.e(&[0x53, 0x56]); // push rbx; push rsi
    a.e(&[0x48, 0x83, 0xEC, 0x38]); // sub rsp,0x38 (shadow + 5th arg slot)
    a.e(&[0x48, 0x89, 0xCB]); // mov rbx,rcx (DriverObject)
    a.e(&[0x48, 0x89, 0xF6]); // mov rsi,rdx (RegistryPath)
    a.e(&[0x48, 0x89, 0xD9]); // mov rcx,rbx
    a.e(&[0x48, 0x89, 0xF2]); // mov rdx,rsi
    a.e(&[0x45, 0x31, 0xC0]); // xor r8d,r8d (driver context = NULL)
    a.lea(&[0x4C, 0x8D, 0x0D], Fix::Rva(chars)); // lea r9,[chars]
    a.lea(&[0x48, 0x8D, 0x05], Fix::Rva(handle_slot)); // lea rax,[handle]
    a.e(&[0x48, 0x89, 0x44, 0x24, 0x20]); // mov [rsp+0x20],rax (5th arg)
    a.call_slot(s_reg);
    a.e(&[0x48, 0x83, 0xC4, 0x38, 0x5E, 0x5B, 0xC3]);

    a.label("mp_initialize");
    a.e(&[0x48, 0x89, 0x0D]);
    a.rel32(Fix::Rva(saved_handle)); // mov [rip+saved],rcx (handle)
    a.e(&[0x48, 0x83, 0xEC, 0x28]); // sub rsp,0x28
    a.e(&[0x48, 0x8B, 0x0D]);
    a.rel32(Fix::Rva(saved_handle)); // mov rcx,[rip+saved]
    a.lea(&[0x48, 0x8D, 0x15], Fix::Rva(attrs)); // lea rdx,[attrs]
    a.call_slot(s_setattr);
    a.e(&[0x31, 0xC0, 0x48, 0x83, 0xC4, 0x28, 0xC3]);

    a.label("mp_send");
    a.e(&[0x53, 0x56, 0x55]); // push rbx,rsi,rbp
    a.e(&[0x48, 0x83, 0xEC, 0x20]);
    a.e(&[0x48, 0x89, 0xCD]); // mov rbp,rcx (adapter ctx)
    a.e(&[0x48, 0x89, 0xD3]); // mov rbx,rdx (nbl)
    a.e(&[0x48, 0x8B, 0x42, 0x08]); // mov rax,[rdx+8] (FirstNetBuffer, real offset)
    a.e(&[0x48, 0x89, 0xC6]); // mov rsi,rax
    a.e(&[0x48, 0x89, 0xF1]); // mov rcx,rsi
    a.e(&[0xBA, 0x00, 0x01, 0, 0]); // mov edx,0x100
    a.e(&[0x45, 0x31, 0xC0]); // xor r8d,r8d
    a.e(&[0x41, 0xB9, 0x01, 0, 0, 0]); // mov r9d,1
    a.call_slot(s_get);
    a.e(&[0xC6, 0x00, 0xEE]); // mov byte [rax],0xEE
    a.e(&[0x48, 0x89, 0xE9]); // mov rcx,rbp
    a.e(&[0x48, 0x89, 0xDA]); // mov rdx,rbx
    a.e(&[0x45, 0x31, 0xC0]); // xor r8d,r8d
    a.call_slot(s_done);
    a.e(&[0x31, 0xC0]);
    a.e(&[0x48, 0x83, 0xC4, 0x20, 0x5D, 0x5E, 0x5B, 0xC3]);

    a.label("mp_check_for_hang");
    a.e(&[0x53, 0x56, 0x55]); // push rbx,rsi,rbp
    a.e(&[0x48, 0x83, 0xEC, 0x20]);
    a.e(&[0x48, 0x89, 0xCD]); // mov rbp,rcx (ignored)
    // MDL over frame_static (real MDL offsets).
    a.lea(&[0x48, 0x8D, 0x05], Fix::Rva(mdl)); // lea rax,[mdl]
    a.lea(&[0x48, 0x8D, 0x0D], Fix::Rva(frame)); // lea rcx,[frame]
    a.e(&[0x48, 0x89, 0x48, 0x18]); // mov [rax+0x18],rcx (MappedSystemVa)
    a.e(&[0x48, 0x89, 0x48, 0x20]); // mov [rax+0x20],rcx (StartVa)
    a.e(&[0x66, 0xC7, 0x40, 0x08, 0x30, 0x00]); // mov word [rax+8],0x30 (Size)
    a.e(&[0xC7, 0x40, 0x28, 14, 0, 0, 0]); // mov dword [rax+0x28],14 (ByteCount)
    // pool = NdisAllocateNetBufferListPool(&params)
    a.lea(&[0x48, 0x8D, 0x0D], Fix::Rva(pool_params)); // lea rcx,[params]
    a.call_slot(s_pool);
    a.e(&[0x48, 0x89, 0x05]);
    a.rel32(Fix::Rva(pool_slot)); // mov [rip+pool],rax
    // nbl = NdisAllocateNetBufferList(pool, 0, 0, &mdl)
    a.e(&[0x48, 0x8B, 0x0D]);
    a.rel32(Fix::Rva(pool_slot)); // mov rcx,[rip+pool]
    a.e(&[0x31, 0xD2]); // xor edx,edx
    a.e(&[0x45, 0x31, 0xC0]); // xor r8d,r8d
    a.lea(&[0x4C, 0x8D, 0x0D], Fix::Rva(mdl)); // lea r9,[mdl]
    a.call_slot(s_alloc);
    a.e(&[0x48, 0x89, 0xC6]); // mov rsi,rax (nbl)
    // NdisMIndicateReceiveNetBufferLists(handle, nbl, 0, 1)
    a.e(&[0x48, 0x8B, 0x0D]);
    a.rel32(Fix::Rva(saved_handle)); // mov rcx,[rip+saved]
    a.e(&[0x48, 0x89, 0xF2]); // mov rdx,rsi
    a.e(&[0x45, 0x31, 0xC0]); // xor r8d,r8d
    a.e(&[0x41, 0xB9, 0x01, 0, 0, 0]); // mov r9d,1
    a.call_slot(s_ind);
    a.e(&[0x31, 0xC0]);
    a.e(&[0x48, 0x83, 0xC4, 0x20, 0x5D, 0x5E, 0x5B, 0xC3]);

    let init_rva = b.asm.labels["mp_initialize"];
    let send_rva = b.asm.labels["mp_send"];
    let hang_rva = b.asm.labels["mp_check_for_hang"];
    // Real characteristics offsets: InitializeHandlerEx@0x18,
    // SendNetBufferListsHandler@0x48, CheckForHangHandlerEx@0x60.
    b.set_data_ptr(chars + 0x18, init_rva);
    b.set_data_ptr(chars + 0x48, send_rva);
    b.set_data_ptr(chars + 0x60, hang_rva);
    b.build(1)
}

// ------------------------------------------------------------- guest 3: DXGK

pub fn dxgk_driver() -> Vec<u8> {
    let mut b = Builder::new(vec![
        ("dxgkrnl.sys".into(), vec!["DxgkInitializeDisplayBasicDriver".into(), "DxgkGetScanoutBuffer".into()]),
        ("ntoskrnl.exe".into(), vec!["RtlCopyMemory".into(), "MmMapIoSpace".into()]),
    ]);
    let chars = b.data_zero(0x38);
    let static_ctx = b.data_zero(8);
    let out_ptr = b.data_zero(8);
    let aperture_ptr = b.data_zero(8);
    let s_init = b.slot("dxgkrnl.sys", "DxgkInitializeDisplayBasicDriver");
    let s_scan = b.slot("dxgkrnl.sys", "DxgkGetScanoutBuffer");
    let s_copy = b.slot("ntoskrnl.exe", "RtlCopyMemory");
    let s_map = b.slot("ntoskrnl.exe", "MmMapIoSpace");

    let a = &mut b.asm;
    a.label("entry");
    a.e(&[0x53, 0x48, 0x83, 0xEC, 0x20]);
    a.e(&[0x48, 0x89, 0xCB]);
    a.lea(&[0x48, 0x8D, 0x15], Fix::Rva(chars));
    a.e(&[0x48, 0x89, 0xD9]);
    a.call_slot(s_init);
    a.e(&[0x48, 0x83, 0xC4, 0x20, 0x5B, 0xC3]);

    a.label("dd_add");
    a.lea(&[0x48, 0x8D, 0x05], Fix::Rva(static_ctx));
    a.e(&[0x48, 0x89, 0x01, 0x31, 0xC0, 0xC3]);

    a.label("dd_start");
    a.e(&[0x48, 0x83, 0xEC, 0x28]); // sub rsp,0x28
    a.e(&[0x48, 0xB8, 0x00, 0x00, 0x00, 0xF8, 0x00, 0x00, 0x00, 0x00]); // mov rax,0xF8000000
    a.e(&[0x48, 0x89, 0xC1]); // mov rcx,rax (PhysicalAddress)
    a.e(&[0xBA, 0x00, 0x10, 0, 0]); // mov edx,0x1000
    a.e(&[0x45, 0x31, 0xC0]); // xor r8d,r8d
    a.call_slot(s_map);
    a.e(&[0x48, 0x89, 0x05]);
    a.rel32(Fix::Rva(aperture_ptr)); // mov [rip+aperture],rax
    a.e(&[0x31, 0xC0, 0x48, 0x83, 0xC4, 0x28, 0xC3]);

    a.label("dd_present");
    a.e(&[0x53, 0x48, 0x83, 0xEC, 0x20]); // push rbx; sub rsp,0x28
    a.e(&[0x48, 0x89, 0xD3]); // mov rbx,rdx (present*)
    // Aperture write first (RtlCopyMemory may clobber caller-saved regs):
    // RtlCopyMemory(aperture_ptr, present->Source, pitch*height)
    a.e(&[0x48, 0x8B, 0x0D]);
    a.rel32(Fix::Rva(aperture_ptr)); // mov rcx,[aperture]
    a.e(&[0x48, 0x8B, 0x13]); // mov rdx,[rbx]
    a.e(&[0x44, 0x8B, 0x43, 0x10]); // mov r8d,[rbx+0x10]
    a.e(&[0x8B, 0x43, 0x0C]); // mov eax,[rbx+0x0C]
    a.e(&[0x44, 0x0F, 0xAF, 0xC0]); // imul r8d,eax
    a.call_slot(s_copy);
    a.lea(&[0x48, 0x8D, 0x0D], Fix::Rva(static_ctx)); // lea rcx,[ctx]
    a.lea(&[0x48, 0x8D, 0x15], Fix::Rva(out_ptr)); // lea rdx,[out]
    a.call_slot(s_scan);
    a.e(&[0x48, 0x8B, 0x05]);
    a.rel32(Fix::Rva(out_ptr)); // mov rax,[out]
    a.e(&[0x48, 0x89, 0xC1]); // mov rcx,rax
    a.e(&[0x48, 0x8B, 0x13]); // mov rdx,[rbx]
    a.e(&[0x44, 0x8B, 0x43, 0x10]); // mov r8d,[rbx+0x10] (pitch)
    a.e(&[0x8B, 0x43, 0x0C]); // mov eax,[rbx+0x0C] (height)
    a.e(&[0x44, 0x0F, 0xAF, 0xC0]); // imul r8d,eax -> pitch*height (subset: pitches match)
    a.call_slot(s_copy);
    a.e(&[0x31, 0xC0, 0x48, 0x83, 0xC4, 0x20, 0x5B, 0xC3]);

    let add_rva = b.asm.labels["dd_add"];
    let start_rva = b.asm.labels["dd_start"];
    let present_rva = b.asm.labels["dd_present"];
    b.set_data_ptr(chars + 0x08, add_rva);
    b.set_data_ptr(chars + 0x10, start_rva);
    b.set_data_ptr(chars + 0x28, present_rva);
    b.build(1)
}



pub fn kmdf_driver() -> Vec<u8> {
    // Real KMDF 1.15 flow: FxDriverEntry-style bind (WDF_BIND_INFO with
    // Version{Major,Minor,Build}@16, FuncCount@28, FuncTable@40), then
    // table calls at canonical indexes with globals-first signatures:
    // WdfDriverCreate=116, WdfDeviceCreate=75, CreateSymbolicLink=80,
    // WdfIoQueueCreate=152, RetrieveInputBuffer=269,
    // CompleteWithInformation=265, Complete=263.
    let mut b = Builder::new(vec![
        ("wdfldr.sys".into(), vec!["WdfVersionBind".into()]),
        ("ntoskrnl.exe".into(), vec!["MmMapIoSpace".into()]),
    ]);
    let bind_info = b.data_zero(48);
    b.data_write(bind_info, &48u32.to_le_bytes());
    b.data_write(bind_info + 16, &1u32.to_le_bytes()); // Version.Major
    b.data_write(bind_info + 20, &15u32.to_le_bytes()); // Version.Minor
    let comp_globals = b.data_zero(8);
    let config = b.data_zero(32);
    b.data_write(config, &32u32.to_le_bytes());
    let queue_config = b.data_zero(96);
    b.data_write(queue_config, &96u32.to_le_bytes());
    let globals = b.data_zero(64);
    let dev_us = b.data_unicode_string("\\Device\\LoosKmdf");
    let link_us = b.data_unicode_string("\\DosDevices\\LoosKmdf");
    let dev_init = b.data_zero(16);
    b.data_write(dev_init, &16u32.to_le_bytes());
    b.set_data_ptr(dev_init + 8, dev_us);
    let init_slot = b.data_zero(8);
    b.set_data_ptr(init_slot, dev_init);
    let driver_slot = b.data_zero(8);
    let device_slot = b.data_zero(8);
    let queue_slot = b.data_zero(8);
    let buf_slot = b.data_zero(8);
    let len_slot = b.data_zero(8);
    let callbacks = b.data_zero(0x90);
    b.data_write(callbacks, &0x90u32.to_le_bytes()); // WDF_PNPPOWER_EVENT_CALLBACKS.Size
    let bar_slot = b.data_zero(8);
    let s_bind = b.slot("wdfldr.sys", "WdfVersionBind");
    let s_map = b.slot("ntoskrnl.exe", "MmMapIoSpace");

    let a = &mut b.asm;
    macro_rules! load_table {
        () => {{
            a.lea(&[0x48, 0x8D, 0x05], Fix::Rva(bind_info));
            a.e(&[0x48, 0x8B, 0x40, 0x20]); // mov rax,[rax+0x20] (FuncTable@32)
            a.e(&[0x48, 0x89, 0xC6]); // mov rsi,rax
        }};
    }

    a.label("entry");
    a.e(&[0x53, 0x56, 0x55]); // push rbx; push rsi; push rbp
    a.e(&[0x48, 0x83, 0xEC, 0x40]); // sub rsp,0x40 (shadow + 2 stack args)
    a.e(&[0x48, 0x89, 0xED]); // mov rbp,rdx (RegistryPath)
    a.e(&[0x48, 0x89, 0xCB]); // mov rbx,rcx (DriverObject)
    a.e(&[0x48, 0x89, 0xD9]); // mov rcx,rbx
    a.e(&[0x48, 0x89, 0xEA]); // mov rdx,rbp (RegistryPath)
    a.e(&[0x4C, 0x8D, 0x05]);
    a.rel32(Fix::Rva(bind_info)); // lea r8,[bind_info]
    a.lea(&[0x4C, 0x8D, 0x0D], Fix::Rva(comp_globals)); // lea r9,[comp_globals]
    a.call_slot(s_bind);
    a.e(&[0x85, 0xC0]); // test eax,eax
    a.e(&[0x0F, 0x85]);
    a.rel32(Fix::Label("fail".into()));
    load_table!();
    // WdfDriverCreate(globals, drv=rbx, reg=rbp, attrs=0, &config, &driver_slot)
    a.lea(&[0x48, 0x8D, 0x0D], Fix::Rva(globals)); // lea rcx,[globals]
    a.e(&[0x48, 0x89, 0xDA]); // mov rdx,rbx
    a.e(&[0x49, 0x89, 0xED]); // mov r8,rbp (RegistryPath)
    a.e(&[0x45, 0x31, 0xC9]); // xor r9d,r9d (attrs = NULL)
    a.lea(&[0x48, 0x8D, 0x05], Fix::Rva(config)); // lea rax,[config]
    a.e(&[0x48, 0x89, 0x44, 0x24, 0x20]); // mov [rsp+0x20],rax (arg5 config)
    a.lea(&[0x48, 0x8D, 0x05], Fix::Rva(driver_slot)); // lea rax,[driver_slot]
    a.e(&[0x48, 0x89, 0x44, 0x24, 0x28]); // mov [rsp+0x28],rax (arg6 out)
    a.e(&[0xFF, 0x96, 0xA0, 0x03, 0x00, 0x00]); // call [rsi+116*8]
    a.e(&[0x85, 0xC0]);
    a.e(&[0x0F, 0x85]);
    a.rel32(Fix::Label("fail".into()));
    a.e(&[0x31, 0xC0]);
    a.label("exit");
    a.e(&[0x48, 0x83, 0xC4, 0x40, 0x5D, 0x5E, 0x5B, 0xC3]);
    a.label("fail");
    a.e(&[0x48, 0x83, 0xC4, 0x40, 0x5D, 0x5E, 0x5B, 0xC3]);

    a.label("evt_device_add");
    a.e(&[0x53, 0x56]); // push rbx; push rsi
    a.e(&[0x48, 0x83, 0xEC, 0x28]);
    a.e(&[0x48, 0x89, 0xD3]); // mov rbx,rdx (DeviceInit**)
    load_table!();
    // WdfDeviceInitSetPnpPowerEventCallbacks(globals, init=rbx, &callbacks) idx55
    a.lea(&[0x48, 0x8D, 0x0D], Fix::Rva(globals));
    a.e(&[0x48, 0x89, 0xDA]); // mov rdx,rbx
    a.lea(&[0x4C, 0x8D, 0x05], Fix::Rva(callbacks));
    a.e(&[0xFF, 0x96, 0xB8, 0x01, 0x00, 0x00]); // call [rsi+55*8]
    a.e(&[0x85, 0xC0]);
    a.e(&[0x0F, 0x85]);
    a.rel32(Fix::Label("dev_fail".into()));
    // WdfDeviceCreate(globals, init=rbx, attrs=0, &device_slot) idx75
    a.lea(&[0x48, 0x8D, 0x0D], Fix::Rva(globals));
    a.e(&[0x48, 0x89, 0xDA]); // mov rdx,rbx
    a.e(&[0x45, 0x31, 0xC0]); // xor r8d,r8d
    a.lea(&[0x4C, 0x8D, 0x0D], Fix::Rva(device_slot));
    a.e(&[0xFF, 0x96, 0x58, 0x02, 0x00, 0x00]); // call [rsi+75*8]
    a.e(&[0x85, 0xC0]);
    a.e(&[0x0F, 0x85]);
    a.rel32(Fix::Label("dev_fail".into()));
    // WdfDeviceCreateSymbolicLink(globals, device, &link_us) idx80
    a.lea(&[0x48, 0x8D, 0x0D], Fix::Rva(globals));
    a.e(&[0x48, 0x8B, 0x15]);
    a.rel32(Fix::Rva(device_slot)); // mov rdx,[device_slot]
    a.lea(&[0x4C, 0x8D, 0x05], Fix::Rva(link_us)); // lea r8,[link_us]
    a.e(&[0xFF, 0x96, 0x80, 0x02, 0x00, 0x00]); // call [rsi+80*8]
    a.e(&[0x85, 0xC0]);
    a.e(&[0x0F, 0x85]);
    a.rel32(Fix::Label("dev_fail".into()));
    // WdfIoQueueCreate(globals, device, &queue_config, 0, &queue_slot) idx152
    a.lea(&[0x48, 0x8D, 0x0D], Fix::Rva(globals));
    a.e(&[0x48, 0x8B, 0x15]);
    a.rel32(Fix::Rva(device_slot)); // mov rdx,[device_slot]
    a.lea(&[0x4C, 0x8D, 0x05], Fix::Rva(queue_config)); // lea r8,[queue_config]
    a.e(&[0x45, 0x31, 0xC9]); // xor r9d,r9d
    a.lea(&[0x48, 0x8D, 0x05], Fix::Rva(queue_slot)); // lea rax,[queue_slot]
    a.e(&[0x48, 0x89, 0x44, 0x24, 0x20]); // mov [rsp+0x20],rax (arg5)
    a.e(&[0xFF, 0x96, 0xC0, 0x04, 0x00, 0x00]); // call [rsi+152*8]
    a.e(&[0x31, 0xC0]);
    a.label("dev_exit");
    a.e(&[0x48, 0x83, 0xC4, 0x28, 0x5E, 0x5B, 0xC3]);
    a.label("dev_fail");
    a.e(&[0x48, 0x83, 0xC4, 0x28, 0x5E, 0x5B, 0xC3]);

    a.label("evt_prepare_hardware");
    a.e(&[0x53, 0x56]); // push rbx; push rsi
    a.e(&[0x48, 0x83, 0xEC, 0x28]);
    a.e(&[0x48, 0x89, 0xD3]); // mov rbx,r8 (ResourcesTranslated)
    load_table!();
    // count = WdfCmResourceListGetCount(globals, translated) idx304
    a.lea(&[0x48, 0x8D, 0x0D], Fix::Rva(globals));
    a.e(&[0x48, 0x89, 0xDA]); // mov rdx,rbx
    a.e(&[0xFF, 0x96, 0x80, 0x09, 0x00, 0x00]); // call [rsi+304*8]
    a.e(&[0x85, 0xC0]);
    a.e(&[0x0F, 0x84]);
    a.rel32(Fix::Label("prep_fail".into()));
    // desc = WdfCmResourceListGetDescriptor(globals, translated, 0) idx305
    a.lea(&[0x48, 0x8D, 0x0D], Fix::Rva(globals));
    a.e(&[0x48, 0x89, 0xDA]);
    a.e(&[0x45, 0x31, 0xC0]); // xor r8d,r8d (index 0)
    a.e(&[0xFF, 0x96, 0x88, 0x09, 0x00, 0x00]); // call [rsi+305*8]
    a.e(&[0x48, 0x89, 0xC6]); // mov rsi,rax (descriptor)
    a.e(&[0x0F, 0xB6, 0x06]); // movzx eax,byte [rsi] (Type)
    a.e(&[0x3C, 0x03]); // cmp al,3 (memory)
    a.e(&[0x0F, 0x85]);
    a.rel32(Fix::Label("prep_fail".into()));
    // bar = MmMapIoSpace(*(u64*)(rsi+8), *(u32*)(rsi+16), 0) -- MS ABI args rcx/rdx/r8
    a.e(&[0x48, 0x8B, 0x4E, 0x08]); // mov rcx,[rsi+8] (Start)
    a.e(&[0x8B, 0x56, 0x10]); // mov edx,[rsi+16] (Length)
    a.e(&[0x45, 0x31, 0xC0]); // xor r8d,r8d (protect)
    a.call_slot(s_map);
    a.e(&[0x48, 0x89, 0x05]);
    a.rel32(Fix::Rva(bar_slot)); // mov [rip+bar_slot],rax
    a.e(&[0x48, 0x85, 0xC0]); // test rax,rax
    a.e(&[0x0F, 0x84]);
    a.rel32(Fix::Label("prep_fail".into()));
    a.e(&[0x81, 0x38, 0x53, 0x4F, 0x4F, 0x4C]); // cmp dword [rax],0x4C4F4F53
    a.e(&[0x0F, 0x85]);
    a.rel32(Fix::Label("prep_fail".into()));
    a.e(&[0xC7, 0x40, 0x04, 0x34, 0x12, 0x00, 0x00]); // mov dword [rax+4],0x1234
    a.e(&[0x31, 0xC0]);
    a.e(&[0x48, 0x83, 0xC4, 0x28, 0x5E, 0x5B, 0xC3]);
    a.label("prep_fail");
    a.e(&[0xB8, 0xED, 0xFF, 0xFF, 0xFF]); // mov eax,-19
    a.e(&[0x48, 0x83, 0xC4, 0x28, 0x5E, 0x5B, 0xC3]);

    a.label("evt_io_device_control");
    a.e(&[0x53, 0x56]); // push rbx; push rsi
    a.e(&[0x48, 0x83, 0xEC, 0x28]);
    a.e(&[0x48, 0x89, 0xD3]); // mov rbx,rdx (Request)
    load_table!();
    // WdfRequestRetrieveInputBuffer(globals, req, 1, &buf, &len) idx269
    a.lea(&[0x48, 0x8D, 0x0D], Fix::Rva(globals));
    a.e(&[0x48, 0x89, 0xDA]); // mov rdx,rbx
    a.e(&[0x41, 0xB8, 0x01, 0, 0, 0]); // mov r8d,1
    a.lea(&[0x4C, 0x8D, 0x0D], Fix::Rva(buf_slot)); // lea r9,[buf]
    a.lea(&[0x48, 0x8D, 0x05], Fix::Rva(len_slot)); // lea rax,[len]
    a.e(&[0x48, 0x89, 0x44, 0x24, 0x20]); // mov [rsp+0x20],rax (arg5)
    a.e(&[0xFF, 0x96, 0x68, 0x08, 0x00, 0x00]); // call [rsi+269*8]
    a.e(&[0x85, 0xC0]);
    a.e(&[0x0F, 0x85]);
    a.rel32(Fix::Label("bad".into()));
    a.e(&[0x48, 0x8B, 0x05]);
    a.rel32(Fix::Rva(buf_slot)); // mov rax,[buf]
    a.e(&[0x48, 0x8B, 0x0D]);
    a.rel32(Fix::Rva(len_slot)); // mov rcx,[len]
    a.e(&[0x31, 0xD2]); // xor edx,edx (i)
    a.label("kloop");
    a.e(&[0x48, 0x39, 0xCA]); // cmp rdx,rcx
    a.e(&[0x0F, 0x83]);
    a.rel32(Fix::Label("done".into()));
    a.e(&[0x44, 0x0F, 0xB6, 0x44, 0x10, 0x00]); // movzx r8d,byte [rax+rdx]
    a.e(&[0x41, 0xFF, 0xC0]); // inc r8d
    a.e(&[0x44, 0x88, 0x44, 0x10, 0x00]); // mov [rax+rdx],r8b
    a.e(&[0x48, 0xFF, 0xC2]); // inc rdx
    a.e(&[0xE9]);
    a.rel32(Fix::Label("kloop".into()));
    a.label("done");
    // WdfRequestCompleteWithInformation(globals, req, 0, len) idx265
    a.e(&[0x49, 0x89, 0xC9]); // mov r9,rcx (len) -- before lea rcx clobbers it
    a.lea(&[0x48, 0x8D, 0x0D], Fix::Rva(globals));
    a.e(&[0x48, 0x89, 0xDA]); // mov rdx,rbx
    a.e(&[0x45, 0x31, 0xC0]); // xor r8d,r8d (status)
    a.e(&[0xFF, 0x96, 0x48, 0x08, 0x00, 0x00]); // call [rsi+265*8]
    a.e(&[0x31, 0xC0, 0x48, 0x83, 0xC4, 0x28, 0x5E, 0x5B, 0xC3]);
    a.label("bad");
    // WdfRequestComplete(globals, req, STATUS_INVALID_PARAMETER) idx263
    a.lea(&[0x48, 0x8D, 0x0D], Fix::Rva(globals));
    a.e(&[0x48, 0x89, 0xDA]); // mov rdx,rbx
    a.e(&[0x41, 0xB8, 0x0D, 0x00, 0x00, 0xC0]); // mov r8d,0xC000000D
    a.e(&[0xFF, 0x96, 0x38, 0x08, 0x00, 0x00]); // call [rsi+263*8]
    a.e(&[0x31, 0xC0, 0x48, 0x83, 0xC4, 0x28, 0x5E, 0x5B, 0xC3]);

    let add_rva = b.asm.labels["evt_device_add"];
    let ioctl_rva = b.asm.labels["evt_io_device_control"];
    b.set_data_ptr(config + 8, add_rva);
    b.set_data_ptr(callbacks + 40, b.asm.labels["evt_prepare_hardware"]);
    b.set_data_ptr(queue_config + 40, ioctl_rva);
    b.build(1)
}
