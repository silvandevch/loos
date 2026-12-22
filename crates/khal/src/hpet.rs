//! HPET register layout and timing maths (safe, host-tested).
//!
//! The MMIO access itself belongs to the kernel's volatile-memory leaf; the
//! capability decode, tick conversion and comparator configuration live here so
//! they can be unit-tested without hardware.

/// HPET MMIO register offsets.
pub mod reg {
    /// General capabilities and ID (read-only, 64-bit).
    pub const CAPABILITIES: u32 = 0x000;
    /// General configuration (bit 0 enable, bit 1 legacy replacement).
    pub const CONFIG: u32 = 0x010;
    /// General interrupt status (write-1-to-clear).
    pub const ISR: u32 = 0x020;
    /// Main counter value (64-bit when capable).
    pub const MAIN_COUNTER: u32 = 0x0f0;
    /// First timer register block low dword.
    pub const TIMER_BASE: u32 = 0x100;
    /// Spacing between timer register blocks.
    pub const TIMER_STRIDE: u32 = 0x020;
    /// Timer configuration/capabilities register.
    pub const TIMER_CONFIG: u32 = 0x00;
    /// Timer comparator value (64-bit).
    pub const TIMER_COMPARATOR: u32 = 0x08;
    /// Timer FSB interrupt route register.
    pub const TIMER_FSB: u32 = 0x10;
}

/// General configuration bits.
pub mod config {
    /// Enable the main counter.
    pub const ENABLE: u32 = 1 << 0;
    /// Route timer 0/1 to the legacy 8259 IRQ0/IRQ8.
    pub const LEGACY_REPLACEMENT: u32 = 1 << 1;
}

/// Per-timer configuration bits.
pub mod timer_config {
    /// Interrupt enables for this timer.
    pub const INTERRUPT_ENABLE: u64 = 1 << 2;
    /// Periodic mode (otherwise one-shot).
    pub const PERIODIC: u64 = 1 << 3;
    /// 64-bit comparator capability / mode.
    pub const SIZE_64BIT: u64 = 1 << 5;
    /// Set-value write semantics.
    pub const SET_VALUE: u64 = 1 << 6;
}

/// Decoded HPET general capabilities register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    /// Counter tick period in femtoseconds (10^-15 s).
    pub period_fs: u64,
    /// Number of timers (1..=32).
    pub timers: u8,
    /// True when the main counter is 64-bit.
    pub counter_64bit: bool,
    /// True when legacy replacement is supported.
    pub legacy_capable: bool,
}

impl Capabilities {
    /// Decode the 64-bit capability register; zero period is invalid.
    pub const fn from_raw(raw: u64) -> Option<Self> {
        let period_fs = raw >> 32;
        if period_fs == 0 {
            return None;
        }
        Some(Capabilities {
            period_fs,
            timers: (((raw >> 8) & 0x1f) as u8) + 1,
            counter_64bit: (raw >> 13) & 1 != 0,
            legacy_capable: (raw >> 15) & 1 != 0,
        })
    }

    /// Ticks covering `nanoseconds`, rounded down (saturating at `u64::MAX`).
    pub const fn ticks_for_ns(&self, nanoseconds: u64) -> u64 {
        if self.period_fs == 0 {
            return 0;
        }
        // 1 ns = 1_000_000 fs. Use u128 to avoid overflow for long periods.
        let ticks = (nanoseconds as u128 * 1_000_000u128) / self.period_fs as u128;
        if ticks > u64::MAX as u128 {
            u64::MAX
        } else {
            ticks as u64
        }
    }

    /// Nanoseconds represented by `ticks`, rounded down.
    pub const fn ticks_to_ns(&self, ticks: u64) -> u64 {
        let ns = (ticks as u128 * self.period_fs as u128) / 1_000_000u128;
        if ns > u64::MAX as u128 {
            u64::MAX
        } else {
            ns as u64
        }
    }

    /// Byte offset of timer `index`'s configuration register.
    pub const fn timer_offset(&self, index: u8) -> Option<u32> {
        if index >= self.timers {
            None
        } else {
            Some(reg::TIMER_BASE + index as u32 * reg::TIMER_STRIDE)
        }
    }
}

/// Build a one-shot/periodic timer configuration value, preserving the
/// read-only capability bits the caller passes in `capability_bits`.
pub const fn timer_configuration(capability_bits: u64, interrupt_enable: bool, periodic: bool, set_value: bool) -> u64 {
    let mut v = capability_bits & !(timer_config::INTERRUPT_ENABLE | timer_config::PERIODIC | timer_config::SET_VALUE);
    if interrupt_enable {
        v |= timer_config::INTERRUPT_ENABLE;
    }
    if periodic {
        v |= timer_config::PERIODIC;
    }
    if set_value {
        v |= timer_config::SET_VALUE;
    }
    v
}
