//! Windows programs without what only a debugger reads. Three quarters of Wine's packages are that, and Wine copies all its
//! libraries into every `C:` it sets up.

use alloc::vec::Vec;

fn le16(b: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?).into())
}
fn le32(b: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// `file` without its debug sections and symbols. `None`: it is no Windows program, or has none at its end.
pub fn strip(file: &[u8]) -> Option<Vec<u8>> {
    if !file.starts_with(b"MZ") {
        return None;
    }
    let pe = le32(file, 0x3c)?;
    if file.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    let (count, optional) = (le16(file, pe + 6)?, le16(file, pe + 20)?);
    let (align, table) = (le32(file, pe + 24 + 32)?, pe + 24 + optional);
    let section = |i: usize| file.get(table + i * 40..table + i * 40 + 40);
    // Their names are too long for the table: "/" and where the name is. So is `.eh_frame`, but that is further in front.
    let kept = (0..count).rfind(|i| section(*i).is_some_and(|s| s[0] != b'/'))? + 1;
    if kept == count || !align.is_power_of_two() {
        return None;
    }
    // Something signed, or with data behind its sections, stays as it is.
    let directories = pe + 24 + if le16(file, pe + 24)? == 0x20b { 112 } else { 96 };
    if le32(file, directories + 4 * 8 + 4)? != 0 {
        return None;
    }
    let (mut end, mut image) = (table + count * 40, 0);
    for i in 0..kept {
        let s = section(i)?;
        let (size, address, raw, at) = (le32(s, 8)?, le32(s, 12)?, le32(s, 16)?, le32(s, 20)?);
        end = end.max(at.checked_add(raw)?);
        image = image.max(address.checked_add(size.max(raw))?);
    }
    let mut out = file.get(..end)?.to_vec();
    out[pe + 6..pe + 8].copy_from_slice(&(kept as u16).to_le_bytes());
    out[pe + 12..pe + 20].fill(0); // the symbol table
    out[table + kept * 40..table + count * 40].fill(0);
    let image = u32::try_from(image.checked_next_multiple_of(align)?).ok()?;
    out[pe + 24 + 56..pe + 24 + 60].copy_from_slice(&image.to_le_bytes());
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(names: &[&str]) -> Vec<u8> {
        let mut f = alloc::vec![0u8; 0x400 + names.len() * 0x200];
        f[..2].copy_from_slice(b"MZ");
        f[0x3c] = 0x80;
        f[0x80..0x84].copy_from_slice(b"PE\0\0");
        f[0x86] = names.len() as u8;
        f[0x8c] = 1; // symbols
        f[0x94] = 240;
        f[0x98..0x9a].copy_from_slice(&0x20bu16.to_le_bytes());
        f[0x98 + 32..0x98 + 36].copy_from_slice(&0x1000u32.to_le_bytes());
        for (i, n) in names.iter().enumerate() {
            let at = 0x98 + 240 + i * 40;
            f[at..at + n.len()].copy_from_slice(n.as_bytes());
            for (k, v) in [(8, 0x123), (12, 0x1000 * (i + 1)), (16, 0x200), (20, 0x400 + i * 0x200)] {
                f[at + k..at + k + 4].copy_from_slice(&(v as u32).to_le_bytes());
            }
        }
        f
    }

    #[test]
    fn debug_sections_at_the_end_go() {
        let out = strip(&program(&[".text", ".reloc", "/4", "/19"])).unwrap();
        assert_eq!((out.len(), out[0x86], out[0x8c], &out[0x98 + 56..0x98 + 60]), (0x800, 2, 0, &0x3000u32.to_le_bytes()[..]));
        assert!(strip(&out).is_none(), "nothing left to take");
        assert!(strip(&program(&[".text", "/4", ".reloc"])).is_none() && strip(&program(&[".text", "/4", ".reloc", "/19"])).unwrap()[0x86] == 3 && strip(&program(&["/4"])).is_none());
        assert!(strip(b"MZ").is_none() && strip(b"\x7fELF").is_none() && strip(&program(&[".text", "/4"])[..0x90]).is_none());
        let mut signed = program(&[".text", "/4"]);
        signed[0x98 + 112 + 36] = 8;
        assert!(strip(&signed).is_none());
    }
}
