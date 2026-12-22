//! IOAPIC redirection-table encodings and register maths.
//!
//! Like [`crate::apic`], this module is pure data: register offsets, entry
//! bitfields and validation live here so the interrupt controller driver is a
//! thin MMIO wrapper and everything is host-tested.

/// MMIO window registers.
pub mod mmio {
    /// Indirect register selector (write a register index here).
    pub const IOREGSEL: u32 = 0x00;
    /// Indirect register data window.
    pub const IOWIN: u32 = 0x10;
}

/// Register indices selected through [`mmio::IOREGSEL`].
pub mod index {
    /// IOAPIC ID register.
    pub const ID: u8 = 0x00;
    /// IOAPIC version register.
    pub const VERSION: u8 = 0x01;
    /// IOAPIC arbitration priority register.
    pub const ARBITRATION: u8 = 0x02;
    /// First redirection-table register (pin 0 low dword).
    pub const REDIR_BASE: u8 = 0x10;
}

/// Redirection-table register index for the low dword of `pin`.
pub const fn redir_lo(pin: u8) -> u8 {
    index::REDIR_BASE.wrapping_add(pin.wrapping_mul(2))
}

/// Redirection-table register index for the high dword of `pin`.
pub const fn redir_hi(pin: u8) -> u8 {
    redir_lo(pin).wrapping_add(1)
}

/// Maximum pin number from an IOAPIC version register (bits 23:16, zero-based).
pub const fn max_pin(version: u32) -> Option<u8> {
    let n = ((version >> 16) & 0xff) as u8;
    if n == 0 {
        None
    } else {
        Some(n - 1)
    }
}

/// Interrupt delivery mode (bits 10:8 of a redirection entry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryMode {
    /// Deliver to the vector normally.
    Fixed = 0,
    /// Lowest-priority arbitration.
    LowestPriority = 1,
    /// System management interrupt.
    Smi = 2,
    /// Non-maskable interrupt.
    Nmi = 4,
    /// INIT IPI.
    Init = 5,
    /// ExtINT (legacy 8259 cascade).
    ExtInt = 7,
}

impl DeliveryMode {
    /// Decode the 3-bit field; reserved encodings return `None`.
    pub const fn from_bits(bits: u32) -> Option<Self> {
        match bits & 7 {
            0 => Some(Self::Fixed),
            1 => Some(Self::LowestPriority),
            2 => Some(Self::Smi),
            4 => Some(Self::Nmi),
            5 => Some(Self::Init),
            7 => Some(Self::ExtInt),
            _ => None,
        }
    }
}

/// Redirection entry pin polarity (bit 13).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Polarity {
    /// Active-high.
    High = 0,
    /// Active-low.
    Low = 1,
}

/// Redirection entry trigger mode (bit 15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// Edge-triggered.
    Edge = 0,
    /// Level-triggered.
    Level = 1,
}

/// Decoded encoding of one 64-bit IOAPIC redirection entry.
pub const fn encode(
    vector: u8,
    delivery: DeliveryMode,
    logical_destination: bool,
    polarity: Polarity,
    trigger: Trigger,
    masked: bool,
    destination: u8,
) -> u64 {
    let mut v = vector as u64;
    v |= (delivery as u64) << 8;
    v |= (logical_destination as u64) << 11;
    v |= (polarity as u64) << 13;
    v |= (trigger as u64) << 15;
    v |= (masked as u64) << 16;
    v |= (destination as u64) << 56;
    v
}

/// Low dword of an encoded redirection entry.
pub const fn lo_dword(entry: u64) -> u32 {
    entry as u32
}

/// High dword of an encoded redirection entry.
pub const fn hi_dword(entry: u64) -> u32 {
    (entry >> 32) as u32
}

/// A decoded redirection entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RedirEntry {
    /// Interrupt vector delivered to the CPU (usually 0x20..=0xfe).
    pub vector: u8,
    /// Delivery mode.
    pub delivery: DeliveryMode,
    /// True when `destination` is a logical APIC ID set.
    pub logical_destination: bool,
    /// Pin polarity.
    pub polarity: Polarity,
    /// Trigger mode.
    pub trigger: Trigger,
    /// True when the pin is masked.
    pub masked: bool,
    /// Physical APIC ID or logical destination mask.
    pub destination: u8,
}

impl RedirEntry {
    /// Encode to the 64-bit register value.
    pub const fn encode(&self) -> u64 {
        encode(self.vector, self.delivery, self.logical_destination, self.polarity, self.trigger, self.masked, self.destination)
    }

    /// Decode a raw 64-bit register value; reserved delivery modes return `None`.
    pub const fn decode(v: u64) -> Option<Self> {
        let Some(delivery) = DeliveryMode::from_bits(((v >> 8) & 7) as u32) else {
            return None;
        };
        Some(Self {
            vector: v as u8,
            delivery,
            logical_destination: (v >> 11) & 1 != 0,
            polarity: if (v >> 13) & 1 != 0 { Polarity::Low } else { Polarity::High },
            trigger: if (v >> 15) & 1 != 0 { Trigger::Level } else { Trigger::Edge },
            masked: (v >> 16) & 1 != 0,
            destination: (v >> 56) as u8,
        })
    }
}
