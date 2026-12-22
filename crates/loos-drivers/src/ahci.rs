//! AHCI 1.3.1 SATA host controller driver (one command slot, polled, DMA through a bounce buffer).

use crate::hw::{DmaArena, Mmio};
use crate::storage::*;
use crate::DriverError;
use alloc::string::String;
use alloc::vec::Vec;

const GHC: usize = 0x04;
const PI: usize = 0x0c;
const GHC_AE: u32 = 1 << 31;
const P_BASE: usize = 0x100;
const P_STRIDE: usize = 0x80;
const P_CLB: usize = 0x00;
const P_FB: usize = 0x08;
const P_IS: usize = 0x10;
const P_CMD: usize = 0x18;
const P_TFD: usize = 0x20;
const P_SIG: usize = 0x24;
const P_SSTS: usize = 0x28;
const P_SERR: usize = 0x30;
const P_CI: usize = 0x38;
const CMD_ST: u32 = 1;
const CMD_FRE: u32 = 1 << 4;
const CMD_FR: u32 = 1 << 14;
const CMD_CR: u32 = 1 << 15;
const TFD_ERR: u32 = 1;
const TFD_DRQ: u32 = 1 << 3;
const TFD_BSY: u32 = 1 << 7;
const SIG_ATA: u32 = 0x0000_0101;

const ATA_IDENTIFY: u8 = 0xec;
const ATA_READ48: u8 = 0x25;
const ATA_WRITE48: u8 = 0x35;
const ATA_FLUSH48: u8 = 0xea;
/// PRDT entries per command: the 64 KiB bounce window is 16 4 KiB pages, and
/// non-contiguous pages are described separately instead of assuming PA contiguity.
const MAX_PRDT: usize = 16;

/// Arena bytes used per port: command structures (4 KiB) + 64 KiB bounce buffer.
pub const PORT_REGION: usize = 0x1_1000;
const DATA_OFF: usize = 0x1000;
const BOUNCE: usize = 0x1_0000;
const SECTOR: usize = 512;

/// One attached SATA disk.
#[derive(Debug, Clone)]
pub struct DiskInfo {
    /// Controller port number.
    pub port: usize,
    /// Capacity in 512-byte sectors.
    pub sectors: u64,
    /// IDENTIFY model string.
    pub model: String,
    region: usize,
}

/// The controller.
pub struct Ahci<M: Mmio, D: DmaArena> {
    m: M,
    dma: D,
    disks: Vec<DiskInfo>,
}

impl<M: Mmio, D: DmaArena> Ahci<M, D> {
    /// Resets nothing, enables AHCI mode, and brings up every port with a SATA disk attached.
    /// `dma` must start on a 4 KiB bus-address boundary and hold `PORT_REGION` bytes per disk.
    pub fn new(mut m: M, dma: D) -> Result<Self, DriverError> {
        if dma.phys(0) & 0xfff != 0 {
            return Err(DriverError::Invalid);
        }
        let g = m.read32(GHC);
        m.write32(GHC, g | GHC_AE);
        let pi = m.read32(PI);
        let mut a = Ahci { m, dma, disks: Vec::new() };
        for n in 0..32usize {
            if pi & (1 << n) == 0 {
                continue;
            }
            let pb = P_BASE + P_STRIDE * n;
            let ssts = a.m.read32(pb + P_SSTS);
            if ssts & 0xf != 3 || (ssts >> 8) & 0xf != 1 || a.m.read32(pb + P_SIG) != SIG_ATA {
                continue;
            }
            let region = a.disks.len() * PORT_REGION;
            if region + PORT_REGION > a.dma.len() {
                break;
            }
            a.start_port(n, region)?;
            let (sectors, model) = a.identify(n, region)?;
            a.disks.push(DiskInfo { port: n, sectors, model, region });
        }
        Ok(a)
    }

    /// Attached disks.
    pub fn disks(&self) -> &[DiskInfo] {
        &self.disks
    }

    /// Borrows disk `idx` as a [`BlockDev`].
    pub fn disk(&mut self, idx: usize) -> Option<AhciDisk<'_, M, D>> {
        (idx < self.disks.len()).then_some(AhciDisk { ctl: self, idx })
    }

    fn start_port(&mut self, n: usize, region: usize) -> Result<(), DriverError> {
        let pb = P_BASE + P_STRIDE * n;
        let cmd = self.m.read32(pb + P_CMD);
        self.m.write32(pb + P_CMD, cmd & !(CMD_ST | CMD_FRE));
        let m = &mut self.m;
        wait(|| m.read32(pb + P_CMD) & (CMD_FR | CMD_CR) == 0)?;
        let clb = self.dma.phys(region);
        let fb = self.dma.phys(region + 0x400);
        self.m.write32(pb + P_CLB, clb as u32);
        self.m.write32(pb + P_CLB + 4, (clb >> 32) as u32);
        self.m.write32(pb + P_FB, fb as u32);
        self.m.write32(pb + P_FB + 4, (fb >> 32) as u32);
        self.m.write32(pb + P_SERR, 0xffff_ffff);
        self.m.write32(pb + P_IS, 0xffff_ffff);
        self.m.write32(pb + P_CMD, CMD_FRE);
        self.m.write32(pb + P_CMD, CMD_FRE | CMD_ST);
        Ok(())
    }

    /// Issues one command through slot 0 and waits for completion.
    fn issue(&mut self, port: usize, region: usize, cmd: u8, lba: u64, count: u16, write: bool, bytes: usize) -> Result<(), DriverError> {
        let pb = P_BASE + P_STRIDE * port;
        let m = &mut self.m;
        wait(|| m.read32(pb + P_TFD) & (TFD_BSY | TFD_DRQ) == 0)?;
        let ctba = self.dma.phys(region + 0x500);
        // Command table: H2D register FIS + PRDT. Split at 4 KiB DMA pages and
        // merge only physically contiguous runs, so a DmaArena does not have to
        // be physically contiguous across the whole bounce buffer.
        let mut t = [0u8; 0x80 + MAX_PRDT * 16];
        t[0] = 0x27;
        t[1] = 0x80;
        t[2] = cmd;
        t[4] = lba as u8;
        t[5] = (lba >> 8) as u8;
        t[6] = (lba >> 16) as u8;
        t[7] = 0x40;
        t[8] = (lba >> 24) as u8;
        t[9] = (lba >> 32) as u8;
        t[10] = (lba >> 40) as u8;
        t[12] = count as u8;
        t[13] = (count >> 8) as u8;
        let mut entries = 0usize;
        let mut covered = 0usize;
        let mut prev_phys = 0u64;
        let mut prev_len = 0usize;
        while covered < bytes {
            let len = (bytes - covered).min(4096);
            let phys = self.dma.phys(region + DATA_OFF + covered);
            if entries > 0 && prev_phys + prev_len as u64 == phys && prev_len + len <= 0x40_0000 {
                prev_len += len;
                let dbc = ((prev_len as u32) - 1) & 0x3f_ffff;
                let at = 0x80 + (entries - 1) * 16 + 12;
                t[at..at + 4].copy_from_slice(&dbc.to_le_bytes());
            } else {
                if entries >= MAX_PRDT {
                    return Err(DriverError::Invalid);
                }
                let at = 0x80 + entries * 16;
                t[at..at + 8].copy_from_slice(&phys.to_le_bytes());
                let dbc = ((len as u32) - 1) & 0x3f_ffff;
                t[at + 12..at + 16].copy_from_slice(&dbc.to_le_bytes());
                entries += 1;
                prev_phys = phys;
                prev_len = len;
            }
            covered += len;
        }
        // Command header (slot 0): CFL=5 dwords, W, PRDT length.
        let hdr: u32 = 5 | if write { 1 << 6 } else { 0 } | ((entries as u32) << 16);
        let mut h = [0u8; 16];
        h[0..4].copy_from_slice(&hdr.to_le_bytes());
        h[8..12].copy_from_slice(&(ctba as u32).to_le_bytes());
        h[12..16].copy_from_slice(&((ctba >> 32) as u32).to_le_bytes());
        self.dma.write(region, &h);
        self.dma.write(region + 0x500, &t[..0x80 + entries * 16]);
        self.dma.barrier();
        self.m.write32(pb + P_CI, 1);
        let m = &mut self.m;
        wait(|| m.read32(pb + P_CI) & 1 == 0 || m.read32(pb + P_TFD) & TFD_ERR != 0)?;
        let err = self.m.read32(pb + P_TFD) & TFD_ERR != 0 || self.m.read32(pb + P_IS) & (1 << 30) != 0;
        self.m.write32(pb + P_IS, 0xffff_ffff);
        if err {
            self.m.write32(pb + P_SERR, 0xffff_ffff);
            return Err(DriverError::Protocol);
        }
        Ok(())
    }

    fn identify(&mut self, port: usize, region: usize) -> Result<(u64, String), DriverError> {
        self.issue(port, region, ATA_IDENTIFY, 0, 0, false, SECTOR)?;
        let mut raw = [0u8; SECTOR];
        self.dma.read(region + DATA_OFF, &mut raw);
        let w = |i: usize| u16::from_le_bytes([raw[2 * i], raw[2 * i + 1]]);
        let sectors = if w(83) & (1 << 10) != 0 {
            u64::from(w(100)) | u64::from(w(101)) << 16 | u64::from(w(102)) << 32 | u64::from(w(103)) << 48
        } else {
            u64::from(w(60)) | u64::from(w(61)) << 16
        };
        let mut model = String::new();
        for i in 27..47 {
            model.push((w(i) >> 8) as u8 as char);
            model.push(w(i) as u8 as char);
        }
        if sectors == 0 {
            return Err(DriverError::Protocol);
        }
        Ok((sectors, model.trim_matches(|c: char| c == ' ' || c == '\0').into()))
    }

    fn read_sectors(&mut self, idx: usize, lba: u64, buf: &mut [u8]) -> Result<(), DriverError> {
        let total = check_chunk(buf.len(), SECTOR as u32)?;
        let d = self.disks.get(idx).ok_or(DriverError::Invalid)?;
        let (port, region, cap) = (d.port, d.region, d.sectors);
        check_range(lba, total as u64, cap)?;
        let per = BOUNCE / SECTOR;
        let (mut done, mut cur) = (0usize, lba);
        while done < total {
            let n = (total - done).min(per);
            let bytes = n * SECTOR;
            let slice = &mut buf[done * SECTOR..done * SECTOR + bytes];
            self.issue(port, region, ATA_READ48, cur, n as u16, false, bytes)?;
            self.dma.read(region + DATA_OFF, slice);
            done += n;
            cur += n as u64;
        }
        Ok(())
    }

    fn write_sectors(&mut self, idx: usize, lba: u64, data: &[u8]) -> Result<(), DriverError> {
        let total = check_chunk(data.len(), SECTOR as u32)?;
        let d = self.disks.get(idx).ok_or(DriverError::Invalid)?;
        let (port, region, cap) = (d.port, d.region, d.sectors);
        check_range(lba, total as u64, cap)?;
        let per = BOUNCE / SECTOR;
        let (mut done, mut cur) = (0usize, lba);
        while done < total {
            let n = (total - done).min(per);
            let bytes = n * SECTOR;
            let slice = &data[done * SECTOR..done * SECTOR + bytes];
            self.dma.write(region + DATA_OFF, slice);
            self.issue(port, region, ATA_WRITE48, cur, n as u16, true, bytes)?;
            done += n;
            cur += n as u64;
        }
        // FLUSH CACHE EXT: data must be on the medium when write() returns.
        self.flush_disk(idx)
    }

    fn flush_disk(&mut self, idx: usize) -> Result<(), DriverError> {
        let d = self.disks.get(idx).ok_or(DriverError::Invalid)?;
        let (port, region) = (d.port, d.region);
        self.issue(port, region, ATA_FLUSH48, 0, 0, false, 0)
    }
}

/// A borrowed SATA disk.
pub struct AhciDisk<'a, M: Mmio, D: DmaArena> {
    ctl: &'a mut Ahci<M, D>,
    idx: usize,
}

impl<M: Mmio, D: DmaArena> BlockDev for AhciDisk<'_, M, D> {
    fn sector_size(&self) -> u32 {
        SECTOR as u32
    }
    fn sectors(&self) -> u64 {
        self.ctl.disks.get(self.idx).map_or(0, |d| d.sectors)
    }
    fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), DriverError> {
        self.ctl.read_sectors(self.idx, lba, buf)
    }
    fn write(&mut self, lba: u64, data: &[u8]) -> Result<(), DriverError> {
        self.ctl.write_sectors(self.idx, lba, data)
    }
    fn flush(&mut self) -> Result<(), DriverError> {
        self.ctl.flush_disk(self.idx)
    }
}
