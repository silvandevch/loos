//! SHA3-384 (FIPS 202) for Snap Store download verification.
//!
//! Snap publishes `sha3-384` per download. This is a compact `no_std` Keccak-f[1600] sponge.

use alloc::vec::Vec;

const RATE: usize = 104; // SHA3-384: 1600 - 2*384 bits

const RC: [u64; 24] = [
    0x0000_0000_0000_0001,
    0x0000_0000_0000_8082,
    0x8000_0000_0000_808a,
    0x8000_0000_8000_8000,
    0x0000_0000_0000_808b,
    0x0000_0000_8000_0001,
    0x8000_0000_8000_8081,
    0x8000_0000_0000_8009,
    0x0000_0000_0000_008a,
    0x0000_0000_0000_0088,
    0x0000_0000_8000_8009,
    0x0000_0000_8000_000a,
    0x0000_0000_8000_808b,
    0x8000_0000_0000_008b,
    0x8000_0000_0000_8089,
    0x8000_0000_0000_8003,
    0x8000_0000_0000_8002,
    0x8000_0000_0000_0080,
    0x0000_0000_0000_800a,
    0x8000_0000_8000_000a,
    0x8000_0000_8000_8081,
    0x8000_0000_0000_8080,
    0x0000_0000_8000_0001,
    0x8000_0000_8000_8008,
];

// Rotation offsets indexed [x][y].
const ROT: [[u32; 5]; 5] = [
    [0, 36, 3, 41, 18],
    [1, 44, 10, 45, 2],
    [62, 6, 43, 15, 61],
    [28, 55, 25, 21, 56],
    [27, 20, 39, 8, 14],
];

fn rol(v: u64, n: u32) -> u64 {
    if n == 0 { v } else { v.rotate_left(n) }
}

fn keccak_f(a: &mut [u64; 25]) {
    for rc in RC {
        // theta
        let mut c = [0u64; 5];
        for x in 0..5 {
            c[x] = a[x] ^ a[x + 5] ^ a[x + 10] ^ a[x + 15] ^ a[x + 20];
        }
        for x in 0..5 {
            let d = c[(x + 4) % 5] ^ rol(c[(x + 1) % 5], 1);
            for y in 0..5 {
                a[x + 5 * y] ^= d;
            }
        }
        // rho + pi
        let mut b = [0u64; 25];
        for x in 0..5 {
            for y in 0..5 {
                let nx = y;
                let ny = (2 * x + 3 * y) % 5;
                b[nx + 5 * ny] = rol(a[x + 5 * y], ROT[x][y]);
            }
        }
        // chi
        for x in 0..5 {
            for y in 0..5 {
                a[x + 5 * y] = b[x + 5 * y] ^ ((!b[(x + 1) % 5 + 5 * y]) & b[(x + 2) % 5 + 5 * y]);
            }
        }
        // iota
        a[0] ^= rc;
    }
}

fn absorb_block(state: &mut [u64; 25], block: &[u8]) {
    for (i, chunk) in block.chunks(8).enumerate() {
        let mut w = [0u8; 8];
        w[..chunk.len()].copy_from_slice(chunk);
        state[i] ^= u64::from_le_bytes(w);
    }
    keccak_f(state);
}

/// SHA3-384.
pub fn sha3_384(data: &[u8]) -> [u8; 48] {
    sha3_384_of([data])
}

/// SHA3-384 of all `parts` one after the other.
pub fn sha3_384_of<'a>(parts: impl IntoIterator<Item = &'a [u8]>) -> [u8; 48] {
    let mut state = [0u64; 25];
    // What did not fill a block yet.
    let (mut tail, mut held) = ([0u8; RATE], 0);
    for mut rest in parts {
        while !rest.is_empty() {
            if held == 0 && rest.len() >= RATE {
                absorb_block(&mut state, &rest[..RATE]);
                rest = &rest[RATE..];
                continue;
            }
            let n = rest.len().min(RATE - held);
            tail[held..held + n].copy_from_slice(&rest[..n]);
            (held, rest) = (held + n, &rest[n..]);
            if held == RATE {
                absorb_block(&mut state, &tail);
                held = 0;
            }
        }
    }
    tail[held..].fill(0);
    tail[held] ^= 0x06;
    tail[RATE - 1] ^= 0x80;
    absorb_block(&mut state, &tail);

    let mut out = [0u8; 48];
    for (i, chunk) in out.chunks_mut(8).enumerate() {
        chunk.copy_from_slice(&state[i].to_le_bytes()[..chunk.len()]);
    }
    out
}

/// Lower-case hex.
pub fn hex(d: &[u8]) -> Vec<u8> {
    const H: &[u8; 16] = b"0123456789abcdef";
    d.iter().flat_map(|b| [H[(b >> 4) as usize], H[(b & 15) as usize]]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(s: &[u8], want: &str) {
        assert_eq!(core::str::from_utf8(&hex(&sha3_384(s))).unwrap(), want);
    }

    #[test]
    fn fips_vectors() {
        check(b"", "0c63a75b845e4f7d01107d852e4c2485c51a50aaaa94fc61995e71bbee983a2ac3713831264adb47fb6bd1e058d5f004");
        check(b"abc", "ec01498288516fc926459f58e2c6ad8df9b473cb0fc08c2596da7cf0e49be4b298d88cea927ac7f539f1edf228376d25");
        check(b"hello\n", "459b2844fea6e3a937a8397c0d69c06d9c6c943e155da454c638f5424296e994fd0339ea234367ff014493b51adb9d2e");
    }
}
