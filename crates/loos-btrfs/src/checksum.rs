//! Checksums used by the Btrfs on-disk format.

/// Number of bytes reserved for a Btrfs block checksum.
pub const BTRFS_CSUM_SIZE: usize = 32;

/// Errors returned while checking a stored block checksum.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChecksumError {
    /// The input does not contain the checksum area and at least one payload byte.
    TooShort,
    /// The stored and calculated checksums differ.
    Mismatch { expected: u32, actual: u32 },
}

/// Calculate the reflected CRC32C recurrence from an arbitrary seed.
///
/// Btrfs directory hashes use this raw form with a format-defined seed.  For
/// stored block checksums, use [`crc32c`] instead.
pub fn crc32c_raw(crc: u32, bytes: &[u8]) -> u32 {
    #[cfg(target_arch = "x86_64")]
    if has_instruction() {
        return by_instruction(crc, bytes);
    }
    by_table(crc, bytes)
}

/// Whether the processor computes this checksum itself (SSE 4.2).
#[cfg(target_arch = "x86_64")]
fn has_instruction() -> bool {
    use core::sync::atomic::{AtomicU8, Ordering};
    static KNOWN: AtomicU8 = AtomicU8::new(0);
    match KNOWN.load(Ordering::Relaxed) {
        0 => {
            let has = core::arch::x86_64::__cpuid(1).ecx & 1 << 20 != 0;
            KNOWN.store(1 + u8::from(has), Ordering::Relaxed);
            has
        }
        k => k == 2,
    }
}

/// It works on general registers only, so the kernel can use it, which has no others.
#[cfg(target_arch = "x86_64")]
fn by_instruction(crc: u32, bytes: &[u8]) -> u32 {
    let mut c = u64::from(crc);
    let mut words = bytes.chunks_exact(8);
    for w in &mut words {
        let v = u64::from_le_bytes([w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]]);
        // SAFETY: the processor has the instruction; it changes `c` only.
        unsafe { core::arch::asm!("crc32 {c}, {v}", c = inout(reg) c, v = in(reg) v, options(pure, nomem, nostack)) };
    }
    let mut c = c as u32;
    for &b in words.remainder() {
        // SAFETY: as above.
        unsafe { core::arch::asm!("crc32 {c:e}, {b}", c = inout(reg) c, b = in(reg_byte) b, options(pure, nomem, nostack)) };
    }
    c
}

fn by_table(mut crc: u32, bytes: &[u8]) -> u32 {
    let mut words = bytes.chunks_exact(8);
    for w in &mut words {
        let lo = crc ^ u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
        crc = TABLES[7][(lo & 255) as usize]
            ^ TABLES[6][(lo >> 8 & 255) as usize]
            ^ TABLES[5][(lo >> 16 & 255) as usize]
            ^ TABLES[4][(lo >> 24) as usize]
            ^ TABLES[3][w[4] as usize]
            ^ TABLES[2][w[5] as usize]
            ^ TABLES[1][w[6] as usize]
            ^ TABLES[0][w[7] as usize];
    }
    for &byte in words.remainder() {
        crc = crc >> 8 ^ TABLES[0][(crc as u8 ^ byte) as usize];
    }
    crc
}

/// `TABLES[k][b]`: what byte `b` contributes with `k` bytes after it.
static TABLES: [[u32; 256]; 8] = {
    let mut t = [[0u32; 256]; 8];
    let mut b = 0;
    while b < 256 {
        let (mut crc, mut bit) = (b as u32, 0);
        while bit < 8 {
            crc = (crc >> 1) ^ (0x82f6_3b78 & 0u32.wrapping_sub(crc & 1));
            bit += 1;
        }
        t[0][b] = crc;
        b += 1;
    }
    let mut k = 1;
    while k < 8 {
        let mut b = 0;
        while b < 256 {
            t[k][b] = t[k - 1][b] >> 8 ^ t[0][(t[k - 1][b] & 255) as usize];
            b += 1;
        }
        k += 1;
    }
    t
};

/// Calculate the finalized CRC32C value used for Btrfs metadata blocks.
pub fn crc32c(bytes: &[u8]) -> u32 {
    !crc32c_raw(!0, bytes)
}

/// Verify a Btrfs CRC32C block checksum.
///
/// The first four bytes contain the little-endian CRC32C and the remaining
/// bytes of the 32-byte checksum area are reserved.  They are excluded from
/// the calculation, as required by the format.
pub fn verify_crc32c_block(block: &[u8]) -> Result<(), ChecksumError> {
    if block.len() <= BTRFS_CSUM_SIZE {
        return Err(ChecksumError::TooShort);
    }

    let expected = u32::from_le_bytes([block[0], block[1], block[2], block[3]]);
    let actual = crc32c(&block[BTRFS_CSUM_SIZE..]);
    if expected == actual {
        Ok(())
    } else {
        Err(ChecksumError::Mismatch { expected, actual })
    }
}

/// Write a Btrfs CRC32C block checksum into `block`.
///
/// This clears the reserved checksum bytes before writing the little-endian
/// value.  The slice must contain the complete 32-byte checksum area and at
/// least one payload byte.
pub fn write_crc32c_block(block: &mut [u8]) -> Result<(), ChecksumError> {
    if block.len() <= BTRFS_CSUM_SIZE {
        return Err(ChecksumError::TooShort);
    }

    let actual = crc32c(&block[BTRFS_CSUM_SIZE..]);
    block[..BTRFS_CSUM_SIZE].fill(0);
    block[..4].copy_from_slice(&actual.to_le_bytes());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_instruction_and_the_table_agree() {
        let data: [u8; 5000] = core::array::from_fn(|i| ((i as u32).wrapping_mul(2_654_435_761) >> 13) as u8);
        for (from, to) in [(0, 0), (0, 1), (3, 10), (0, 4096), (1, 4999), (7, 4100)] {
            assert_eq!(crc32c_raw(0x1234_5678, &data[from..to]), by_table(0x1234_5678, &data[from..to]));
        }
        assert_eq!(crc32c(b"123456789"), 0xe306_9283);
    }

    #[test]
    fn crc32c_known_vector() {
        assert_eq!(crc32c(b"123456789"), 0xe306_9283);
    }

    #[test]
    fn raw_crc_supports_btrfs_directory_seed() {
        assert_eq!(crc32c_raw(!1, b"hello"), 0x5d9f_2b1f);
    }

    #[test]
    fn block_checksum_round_trip_and_reserved_bytes() {
        let mut block = [0xa5u8; 64];
        write_crc32c_block(&mut block).unwrap();
        assert!(block[4..BTRFS_CSUM_SIZE].iter().all(|&byte| byte == 0));
        verify_crc32c_block(&block).unwrap();

        block[40] ^= 1;
        assert!(matches!(
            verify_crc32c_block(&block),
            Err(ChecksumError::Mismatch { .. })
        ));
    }

    #[test]
    fn checksum_rejects_missing_payload() {
        assert_eq!(
            verify_crc32c_block(&[0; BTRFS_CSUM_SIZE]),
            Err(ChecksumError::TooShort)
        );
    }
}
