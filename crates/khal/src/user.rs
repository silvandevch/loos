//! The state of a user-mode thread that the kernel saves around ring 3: selectors and the XSAVE image.
extern crate alloc;
use alloc::boxed::Box;

/// User-mode code and stack selectors of the LoOS GDT (shown in signal frames).
pub const USER_CS: u16 = crate::gdt::sel::USER_CS;
/// See [`USER_CS`].
pub const USER_SS: u16 = crate::gdt::sel::USER_DS;
/// Code selector of 32-bit programs.
pub const USER_CS32: u16 = crate::gdt::sel::USER_CS32;

/// The data segments a thread has loaded, and the ones it defined (`set_thread_area`): 32-bit code finds its thread's data
/// through FS. In 64-bit code they are 0, and FS and GS have only a base.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Segments {
    /// Selectors.
    pub ds: u16,
    /// See `ds`.
    pub es: u16,
    /// See `ds`.
    pub fs: u16,
    /// See `ds`.
    pub gs: u16,
    /// Descriptors for the slots from [`TLS_SLOT`](crate::gdt::sel::TLS_SLOT), 0 where there is none.
    pub own: [u64; 3],
}

impl Segments {
    /// The descriptor of the thread's own segment that `sel` names.
    fn descriptor(&self, sel: u16) -> Option<u64> {
        let slot = usize::from(sel >> 3).checked_sub(crate::gdt::sel::TLS_SLOT)?;
        self.own.get(slot).copied().filter(|d| *d != 0 && sel & 4 == 0)
    }

    /// `sel` if the thread may load it as a data segment, else 0: loading a wrong one would fault in the kernel.
    pub fn allowed(&self, sel: u16) -> u16 {
        if sel | 3 == USER_SS || self.descriptor(sel).is_some() { sel | 3 } else { 0 }
    }

    /// Where the segment `sel` begins.
    pub fn base(&self, sel: u16) -> u64 {
        self.descriptor(sel).map_or(0, |d| d >> 16 & 0xff_ffff | d >> 32 & 0xff00_0000)
    }
}

/// Size of a thread's saved FPU area: an XSAVE image for x87 | SSE | AVX (832 bytes) with room to spare.
pub const FX_SIZE: usize = 1024;

/// XSAVE features the kernel enabled for user code (bit 0 x87, 1 SSE, 2 AVX; 0 = FXSAVE only) and their image size.
static XSTATE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Record what the CPU saves (`features` as in XCR0, 0 without XSAVE): signal frames then carry the extended
/// state the way Linux lays it out.
pub fn set_xstate(features: u32, size: u32) {
    XSTATE.store(u64::from(features) | u64::from(size) << 32, core::sync::atomic::Ordering::Relaxed);
}

/// (features, image size); features 0 means FXSAVE.
pub fn xstate() -> (u64, usize) {
    let v = XSTATE.load(core::sync::atomic::Ordering::Relaxed);
    (v & 0xffff_ffff, (v >> 32) as usize)
}

/// Make an XSAVE image safe and exact for XRSTOR: x87 and SSE are always taken from the legacy area (the kernel
/// edits xmm/MXCSR there), unknown feature bits and the reserved header are cleared (they would fault in ring 0),
/// and reserved MXCSR bits are dropped.
pub fn fx_sanitize(fx: &mut [u8; FX_SIZE]) {
    let mxcsr = u32::from_le_bytes(fx[24..28].try_into().unwrap()) & 0xffff;
    fx[24..28].copy_from_slice(&mxcsr.to_le_bytes());
    let (features, _) = xstate();
    let bv = (u64::from_le_bytes(fx[512..520].try_into().unwrap()) | 3) & features.max(3);
    fx[512..520].copy_from_slice(&bv.to_le_bytes());
    fx[520..576].fill(0);
}

/// After XSAVE: components the CPU found in their initial state are not written (their bytes are stale). Fill
/// them in, so every reader of the legacy area (signals, Prism, Win32 float returns) sees the real registers.
pub fn fx_normalize(fx: &mut [u8; FX_SIZE]) {
    let (features, size) = xstate();
    if features == 0 {
        return;
    }
    let bv = u64::from_le_bytes(fx[512..520].try_into().unwrap());
    if bv & 1 == 0 {
        fx[0..24].fill(0);
        fx[0] = 0x7f;
        fx[1] = 0x03;
        fx[32..160].fill(0);
    }
    if bv & 2 == 0 {
        fx[160..416].fill(0);
    }
    if bv & 4 == 0 && size > 576 {
        fx[576..size.min(FX_SIZE)].fill(0);
    }
    fx[512..520].copy_from_slice(&(features & 7).to_le_bytes());
}

/// Initial FPU state: x87 control word 0x37f, MXCSR 0x1f80 (all exceptions masked), AVX registers zero.
pub fn fx_default() -> Box<[u8; FX_SIZE]> {
    let mut fx = Box::new([0u8; FX_SIZE]);
    fx[0] = 0x7f;
    fx[1] = 0x03;
    fx[24..28].copy_from_slice(&0x1f80u32.to_le_bytes());
    fx[28..32].copy_from_slice(&0xffffu32.to_le_bytes()); // MXCSR_MASK
    fx[512] = 3; // XSTATE_BV: x87 + SSE from this image
    fx
}
