//! The LoOS Linux kernel host: the slice of kernel APIs a first module
//! actually calls — `printk`, pool allocation, misc/char devices, PCI
//! driver registration, and netdev registration — implemented against
//! LoOS device classes.
//!
//! Linux x86-64 uses the SysV ABI, the same as this host, so guest code
//! calls these functions directly (no thunk shuffle like `loos-syshost`).
//!
//! Struct layouts are the real ones where they are stable
//! (`file_operations` handler offsets, `pci_device_id` (32 bytes),
//! `miscdevice` head fields, `net_device_ops` handler offsets). Two
//! kernel-version-dependent monsters are handled as documented subsets:
//! `struct net_device` (host-defined fields: `name` at `+0x180`, `ops` at
//! `+0x188`, `priv` at `+0x400`) and `struct sk_buff` (`len@24`,
//! `data@32`, `head@40`). A driver that walks those structs field-by-field
//! against a specific kernel build needs the exact layout for that build;
//! the assessment reports its symbols either way.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::ffi::c_void;
use core::ptr;

// ---- struct offsets (documented above) ----

/// `file_operations` (x64): owner@0, llseek@8, read@16, write@24,
/// read_iter@32, write_iter@40, iopoll@48, iterate@56, iterate_shared@64,
/// poll@72, unlocked_ioctl@80, compat_ioctl@88, fsync@96, lock@104,
/// flock@112, release@120, open@128.
pub const FOPS_READ_OFF: usize = 16;
pub const FOPS_WRITE_OFF: usize = 24;
pub const FOPS_IOCTL_OFF: usize = 80;
pub const FOPS_OPEN_OFF: usize = 128;

/// `miscdevice`: minor@0 (i32), name@8, fops@16.
pub const MISC_NAME_OFF: usize = 8;
pub const MISC_FOPS_OFF: usize = 16;

/// `pci_driver`: name@0, id_table@8, probe@16, remove@24.
pub const PCI_DRV_NAME_OFF: usize = 0;
pub const PCI_DRV_ID_TABLE_OFF: usize = 8;
pub const PCI_DRV_PROBE_OFF: usize = 16;
pub const PCI_DRV_REMOVE_OFF: usize = 24;

/// `pci_device_id` entry size (vendor, device, subvendor, subdevice,
/// class, class_mask u32s + driver_data u64).
pub const PCI_ID_SIZE: usize = 32;
pub const PCI_ANY_ID: u32 = 0xFFFF_FFFF;

/// `net_device` subset fields.
pub const NETDEV_NAME_OFF: usize = 0x180;
pub const NETDEV_OPS_OFF: usize = 0x188;
pub const NETDEV_SIZE: usize = 0x400;

/// `net_device_ops`: ndo_init@0, ndo_uninit@8, ndo_open@16, ndo_stop@24,
/// ndo_start_xmit@32.
pub const NETOPS_OPEN_OFF: usize = 16;
pub const NETOPS_STOP_OFF: usize = 24;
pub const NETOPS_START_XMIT_OFF: usize = 32;

/// `sk_buff` subset: len@24 (u32), data@32, head@40.
pub const SKB_LEN_OFF: usize = 24;
pub const SKB_DATA_OFF: usize = 32;
pub const SKB_HEAD_OFF: usize = 40;
pub const SKB_SIZE: usize = 56;

fn cstr_at(p: *const u8) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: guest contract: NUL-terminated string.
    let s = unsafe { core::ffi::CStr::from_ptr(p as *const core::ffi::c_char) };
    s.to_string_lossy().into_owned()
}

fn read_u64(p: *const u8, off: usize) -> u64 {
    // SAFETY: guest struct per contract.
    unsafe { ptr::read_unaligned(p.add(off) as *const u64) }
}
fn read_u32_at(p: *const u8, off: usize) -> u32 {
    // SAFETY: guest struct per contract.
    unsafe { ptr::read_unaligned(p.add(off) as *const u32) }
}
fn read_i32_at(p: *const u8, off: usize) -> i32 {
    read_u32_at(p, off) as i32
}

/// A registered misc/char device.
#[derive(Debug, Clone)]
pub struct MiscDev {
    pub name: String,
    pub minor: u32,
    pub fops: u64,
    pub open: u64,
    pub read: u64,
    pub write: u64,
    pub unlocked_ioctl: u64,
}

/// A registered input device on this host.
#[derive(Debug, Clone)]
pub struct InputDevRec {
    pub ptr: u64,
    pub name: String,
}

/// A platform device on this host (subset `struct platform_device`).
#[derive(Debug, Clone)]
pub struct PlatDevRec {
    pub ptr: u64,
    pub name: String,
    pub id: i32,
}

/// A registered platform driver and the devices it bound to.
#[derive(Debug, Clone)]
pub struct PlatDriverRec {
    pub ptr: u64,
    pub name: String,
    pub bound: Vec<u64>,
}

/// A bound PCI device on this host.
#[derive(Debug, Clone)]
pub struct PciDevRec {
    pub vendor: u16,
    pub device: u16,
    pub subsystem_vendor: u16,
    pub subsystem: u16,
    /// Full 24-bit class code (base<<16 | sub<<8 | prog-if).
    pub class_code: u32,
    /// Host `struct pci_dev` subset pointer passed to probe.
    pub dev_ptr: u64,
    /// BAR0 physical base/size and IRQ line (subset pci_dev fields).
    pub bar0_phys: u64,
    pub bar0_size: u64,
    pub irq: u32,
    /// First host-assigned MSI/MSI-X vector (0 = none allocated).
    pub msi_base: u32,
    /// Number of allocated MSI/MSI-X vectors.
    pub msi_count: u32,
}

/// A pending guest timer (struct timer_list by address).
#[derive(Debug, Clone)]
pub struct KoTimerRec {
    pub ptr: u64,
    pub func: u64,
    pub expires: u64,
}

/// A registered IRQ handler.
#[derive(Debug, Clone)]
pub struct IrqRec {
    pub irq: u32,
    pub handler: u64,
    pub dev_id: u64,
}

/// A registered PCI driver.
#[derive(Debug, Clone)]
pub struct PciDriverRec {
    pub name: String,
    pub id_table: u64,
    pub probe: u64,
    pub remove: u64,
    /// (host PCI device index, guest id-table entry ptr)
    pub bound: Vec<(usize, u64)>,
}

/// A registered network device.
#[derive(Debug, Clone)]
pub struct NetDevRec {
    pub name: String,
    pub dev_ptr: u64,
    pub ops: u64,
    pub ndo_open: u64,
    pub ndo_stop: u64,
    pub ndo_start_xmit: u64,
}

/// An open char-device handle.
#[derive(Debug, Clone)]
pub struct ChrHandle {
    pub file_ptr: u64,
    pub read: u64,
    pub write: u64,
    pub unlocked_ioctl: u64,
}

struct MmioRec {
    phys: u64,
    size: usize,
    ptr: *mut u8,
}

/// The Linux kernel host state for one loaded module.
pub struct LinuxHost {
    pub log: Vec<String>,
    allocs: Vec<(*mut u8, usize)>,
    pub misc: Vec<MiscDev>,
    pub chrdevs: Vec<MiscDev>,
    /// Registered input devices (input_register_device).
    pub input_devices: Vec<InputDevRec>,
    /// Input events reported by guest drivers: (device name, type, code, value).
    pub input_events: Vec<(String, u16, u16, i32)>,
    cdev_map: Vec<(u64, u64)>, // cdev ptr -> fops ptr
    devt_map: Vec<(u64, MiscDev)>, // dev_t -> device by cdev_add
    name_map: Vec<(String, MiscDev)>, // device_create name -> device
    next_major: u32,
    next_dynamic_minor: u32,
    pub pci_devices: Vec<PciDevRec>,
    /// Platform devices (add_platform_device / platform_device_register).
    pub platform_devices: Vec<PlatDevRec>,
    /// Registered platform drivers and their bound devices.
    pub plat_drivers: Vec<PlatDriverRec>,
    pub pci_drivers: Vec<PciDriverRec>,
    /// Next host-assigned MSI/MSI-X vector (legacy lines stay < 32).
    next_msi_vector: u32,
    pub irqs: Vec<IrqRec>,
    dma_map: Vec<(u64, *mut u8, usize)>,
    dma_next: u64,
    /// Pending work items: (func, work_struct ptr).
    work_queue: Vec<(u64, u64)>,
    /// Pending timers.
    timers: Vec<KoTimerRec>,
    /// Mutex held-state by guest address.
    mutexes: Vec<(u64, bool)>,
    /// Guest-visible `jiffies` cell (pool memory; 1 tick = 1 ms here).
    jiffies_ptr: u64,
    jiffies_ms: u64,
    pub netdevs: Vec<NetDevRec>,
    pub received_frames: Vec<Vec<u8>>,
    pub open_files: Vec<ChrHandle>,
    mmio: Vec<MmioRec>,
    pub unresolved_calls: Vec<String>,
}

impl Default for LinuxHost {
    fn default() -> Self {
        LinuxHost::new()
    }
}

impl LinuxHost {
    /// A fresh host with no devices.
    pub fn new() -> Self {
        let mut host = LinuxHost {
            log: Vec::new(),
            allocs: Vec::new(),
            misc: Vec::new(),
            chrdevs: Vec::new(),
            input_devices: Vec::new(),
            input_events: Vec::new(),
            cdev_map: Vec::new(),
            devt_map: Vec::new(),
            name_map: Vec::new(),
            next_major: 200,
            next_dynamic_minor: 0,
            pci_devices: Vec::new(),
            platform_devices: Vec::new(),
            plat_drivers: Vec::new(),
            pci_drivers: Vec::new(),
            next_msi_vector: 64,
            irqs: Vec::new(),
            dma_map: Vec::new(),
            dma_next: 0xF000_0000,
            netdevs: Vec::new(),
            received_frames: Vec::new(),
            open_files: Vec::new(),
            mmio: Vec::new(),
            unresolved_calls: Vec::new(),
            work_queue: Vec::new(),
            timers: Vec::new(),
            mutexes: Vec::new(),
            jiffies_ptr: 0,
            jiffies_ms: 0,
        };
        // The guest-visible `jiffies` cell (1 tick = 1 ms, HZ=1000):
        // modules read it directly at this address.
        host.jiffies_ptr = host.pool_alloc(8) as u64;
        host
    }

    fn pool_alloc(&mut self, size: usize) -> *mut u8 {
        let layout = alloc::alloc::Layout::from_size_align(size.max(1), 16).unwrap();
        // SAFETY: valid layout; null checked by callers.
        let p = unsafe { alloc::alloc::alloc_zeroed(layout) };
        if !p.is_null() {
            self.allocs.push((p, size.max(1)));
        }
        p
    }

    fn pool_free(&mut self, p: *mut u8) {
        if let Some(i) = self.allocs.iter().position(|(a, _)| *a == p) {
            let (_, size) = self.allocs.remove(i);
            let layout = alloc::alloc::Layout::from_size_align(size, 16).unwrap();
            // SAFETY: p came from pool_alloc with this layout.
            unsafe { alloc::alloc::dealloc(p, layout) };
        }
    }

    /// Loader pool allocation (module image support data).
    pub fn loader_alloc(&mut self, size: usize) -> *mut u8 {
        self.pool_alloc(size)
    }

    /// Free a loader allocation.
    pub fn loader_dealloc(&mut self, p: *mut u8) {
        self.pool_free(p);
    }

    /// Run a direct guest call with this host installed as CURRENT
    /// (SysV guest code calls host imports back through the same slot).
    fn with_self<R>(&mut self, f: impl FnOnce() -> R) -> R {
        let prev = set_current(self);
        let r = f();
        set_current(prev);
        r
    }

    fn fops_handlers(&self, fops: u64) -> (u64, u64, u64, u64) {
        if fops == 0 {
            return (0, 0, 0, 0);
        }
        let read = read_u64(fops as *const u8, FOPS_READ_OFF);
        let write = read_u64(fops as *const u8, FOPS_WRITE_OFF);
        let ioctl = read_u64(fops as *const u8, FOPS_IOCTL_OFF);
        let open = read_u64(fops as *const u8, FOPS_OPEN_OFF);
        (open, read, write, ioctl)
    }

    fn make_misc(&self, fops: u64, name: String, minor: u32) -> MiscDev {
        let (open, read, write, ioctl) = self.fops_handlers(fops);
        MiscDev { name, minor, fops, open, read, write, unlocked_ioctl: ioctl }
    }

    /// Add a fake PCI device for probe matching (boot/test API).
    pub fn add_pci_device(&mut self, vendor: u16, device: u16, subsystem_vendor: u16, subsystem: u16, class_code: u32) {
        self.add_pci_device_ex(vendor, device, subsystem_vendor, subsystem, class_code, 0xF800_0000, 0x1000, 11);
    }

    /// Add a fake PCI device with a BAR0 aperture and IRQ line.
    /// Subset `struct pci_dev`: vendor@0, device@2, subsystem_vendor@4,
    /// subsystem@6, class@8, irq@12, bar0_phys@16, bar0_size@24.
    pub fn add_pci_device_ex(&mut self, vendor: u16, device: u16, subsystem_vendor: u16, subsystem: u16, class_code: u32, bar0_phys: u64, bar0_size: u64, irq: u32) {
        let mem = self.pool_alloc(64);
        // SAFETY: fresh zeroed host memory for the subset pci_dev.
        unsafe {
            ptr::write_unaligned(mem as *mut u16, vendor);
            ptr::write_unaligned(mem.add(2) as *mut u16, device);
            ptr::write_unaligned(mem.add(4) as *mut u16, subsystem_vendor);
            ptr::write_unaligned(mem.add(6) as *mut u16, subsystem);
            ptr::write_unaligned(mem.add(8) as *mut u32, class_code);
            ptr::write_unaligned(mem.add(12) as *mut u32, irq);
            ptr::write_unaligned(mem.add(16) as *mut u64, bar0_phys);
            ptr::write_unaligned(mem.add(24) as *mut u64, bar0_size);
        }
        self.pci_devices.push(PciDevRec { vendor, device, subsystem_vendor, subsystem, class_code, dev_ptr: mem as u64, bar0_phys, bar0_size, irq, msi_base: 0, msi_count: 0 });
    }

    /// Add a fake platform device with MEM/IO resources (test/boot API).
    /// Subset `struct platform_device`: name@0, id@8, resource@16,
    /// num_resources@24; each `struct resource` is 32 B
    /// (start@0, end@8 inclusive, flags@16, name@24).
    pub fn add_platform_device(&mut self, name: &str, id: i32, resources: &[(u64, u64, u64)]) {
        let mem = self.pool_alloc(256);
        let res_array = self.pool_alloc((32 * resources.len()).max(1));
        let name_c = alloc::ffi::CString::new(name).unwrap_or_default();
        let name_ptr = alloc::boxed::Box::leak(alloc::boxed::Box::new(name_c)).as_ptr() as *mut u8;
        // SAFETY: fresh zeroed pool memory sized for the subset structs.
        unsafe {
            ptr::write_unaligned(mem as *mut *mut u8, name_ptr);
            ptr::write_unaligned(mem.add(8) as *mut i32, id);
            ptr::write_unaligned(mem.add(16) as *mut *mut u8, res_array);
            ptr::write_unaligned(mem.add(24) as *mut u32, resources.len() as u32);
            for (i, &(phys, size, flags)) in resources.iter().enumerate() {
                let r = res_array.add(i * 32);
                ptr::write_unaligned(r as *mut u64, phys);
                ptr::write_unaligned(r.add(8) as *mut u64, phys + size.saturating_sub(1));
                ptr::write_unaligned(r.add(16) as *mut u64, flags);
            }
        }
        self.platform_devices.push(PlatDevRec { ptr: mem as u64, name: name.to_string(), id });
    }

    /// Deliver an IRQ to every registered handler for `irq` (guest ISR
    /// runs synchronously, as on the host rig). Returns handlers invoked.
    pub fn trigger_irq(&mut self, irq: u32) -> usize {
        let handlers: Vec<IrqRec> = self.irqs.iter().filter(|r| r.irq == irq).cloned().collect();
        let n = handlers.len();
        for rec in handlers {
            type IrqFn = extern "C" fn(i32, *mut c_void) -> i64;
            let f: IrqFn = unsafe { core::mem::transmute(rec.handler as usize) };
            let prev = set_current(self);
            let _ = f(irq as i32, rec.dev_id as *mut c_void);
            set_current(prev);
        }
        n
    }

    /// Run pending workqueue items (guest `work_func_t(work)`) until the
    /// queue drains, including work queued by work. Returns items run.
    pub fn run_work(&mut self) -> usize {
        let mut ran = 0;
        while ran < 10_000 && !self.work_queue.is_empty() {
            let batch: Vec<(u64, u64)> = core::mem::take(&mut self.work_queue);
            for (func, work) in batch {
                type WorkFn = extern "C" fn(*mut u8);
                let f: WorkFn = unsafe { core::mem::transmute(func as usize) };
                let prev = set_current(self);
                f(work as *mut u8);
                set_current(prev);
                ran += 1;
            }
        }
        ran
    }

    /// Advance the jiffies clock by `ms` (1 tick = 1 ms), firing due
    /// timers (their functions may re-arm via mod_timer). Returns timers fired.
    pub fn advance_jiffies(&mut self, ms: u64) -> usize {
        self.jiffies_ms = self.jiffies_ms.saturating_add(ms);
        // SAFETY: jiffies_ptr is host pool memory holding the tick count.
        unsafe { ptr::write_unaligned(self.jiffies_ptr as *mut u64, self.jiffies_ms) };
        let mut fired = 0;
        loop {
            let due: Vec<KoTimerRec> = self.timers.iter().filter(|t| t.expires <= self.jiffies_ms).cloned().collect();
            if due.is_empty() || fired >= 10_000 {
                break;
            }
            for t in due {
                self.timers.retain(|x| x.ptr != t.ptr || x.expires != t.expires);
                type TimerFn = extern "C" fn(*mut u8);
                let f: TimerFn = unsafe { core::mem::transmute(t.func as usize) };
                let prev = set_current(self);
                f(t.ptr as *mut u8);
                set_current(prev);
                fired += 1;
            }
        }
        fired
    }

    /// Read a coherent-DMA allocation by its bus address (test/boot API).
    pub fn dma_read(&self, dma_addr: u64, out: &mut [u8]) -> bool {
        let Some((_, ptr, size)) = self.dma_map.iter().find(|(a, _, _)| *a == dma_addr) else { return false };
        let n = out.len().min(*size);
        // SAFETY: tracked DMA allocation of `size` bytes.
        unsafe { ptr::copy_nonoverlapping(*ptr, out.as_mut_ptr(), n) };
        true
    }

    /// Write an MMIO aperture by physical address (test/boot API: poke
    /// fake device registers before a probe reads them).
    pub fn mmio_write(&mut self, phys: u64, data: &[u8]) -> bool {
        let Some(rec) = self.mmio.iter().find(|r| phys >= r.phys && phys < r.phys + r.size as u64) else { return false };
        let off = (phys - rec.phys) as usize;
        let n = data.len().min(rec.size - off);
        // SAFETY: rec.ptr is a live mapping.
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), rec.ptr.add(off), n) };
        true
    }

    /// Pre-create the BAR0 aperture for a host PCI device so firmware/
    /// bootloader-style pokes (and probe reads) hit the same memory
    /// `pci_iomap` will hand out. Returns the VA.
    pub fn pci_pre_map_bar0(&mut self, dev_index: usize) -> *mut u8 {
        let Some(dev) = self.pci_devices.get(dev_index).cloned() else { return ptr::null_mut() };
        if let Some(rec) = self.mmio.iter().find(|r| r.phys == dev.bar0_phys) {
            return rec.ptr;
        }
        let ptr = self.pool_alloc(dev.bar0_size.max(1) as usize);
        if !ptr.is_null() {
            self.mmio.push(MmioRec { phys: dev.bar0_phys, size: dev.bar0_size as usize, ptr });
        }
        ptr
    }

    /// Pre-create an MMIO aperture at `phys` (test/boot API): pokes land
    /// in the same memory a later ioremap hands out.
    pub fn mmio_pre_map(&mut self, phys: u64, size: usize) -> *mut u8 {
        if let Some(rec) = self.mmio.iter().find(|r| phys >= r.phys && phys < r.phys + r.size as u64) {
            // SAFETY: rec.ptr is a live mapping.
            return unsafe { rec.ptr.add((phys - rec.phys) as usize) };
        }
        let ptr = self.pool_alloc(size.max(1));
        if !ptr.is_null() {
            self.mmio.push(MmioRec { phys, size, ptr });
        }
        ptr
    }

    /// Attach an existing mapping (for example the kernel's identity-mapped
    /// real device BAR) as the aperture for a physical range. The host does
    /// not own or free the pointer.
    ///
    /// # Safety
    /// `ptr` must remain valid for `size` bytes for as long as this host lives.
    pub unsafe fn mmio_attach(&mut self, phys: u64, size: usize, ptr: *mut u8) {
        if ptr.is_null() || size == 0 {
            return;
        }
        if self.mmio.iter().any(|r| r.phys == phys || (phys >= r.phys && phys < r.phys + r.size as u64)) {
            return;
        }
        self.mmio.push(MmioRec { phys, size, ptr });
    }

    fn find_chr(&self, name: &str) -> Option<MiscDev> {
        self.misc.iter().chain(self.chrdevs.iter()).chain(self.name_map.iter().map(|(_, d)| d)).find(|d| d.name == name).cloned()
    }

    fn find_netdev(&self, name: &str) -> Option<NetDevRec> {
        self.netdevs.iter().find(|d| d.name == name).cloned()
    }

    /// Open a char device by name (misc, chrdev, or device_create node).
    pub fn chr_open(&mut self, name: &str) -> Result<usize, i64> {
        let Some(dev) = self.find_chr(name) else { return Err(-2) }; // -ENOENT
        // file struct subset: f_op@0, private_data@8, f_inode@16 (0 here).
        let file_mem = self.pool_alloc(64);
        if file_mem.is_null() {
            return Err(-12);
        }
        // SAFETY: fresh host memory.
        unsafe {
            ptr::write_unaligned(file_mem as *mut u64, dev.fops);
            ptr::write_unaligned(file_mem.add(8) as *mut u64, 0);
        }
        let inode_mem = self.pool_alloc(64);
        let handle = ChrHandle { file_ptr: file_mem as u64, read: dev.read, write: dev.write, unlocked_ioctl: dev.unlocked_ioctl };
        if dev.open != 0 {
            type OpenFn = extern "C" fn(*mut c_void, *mut c_void) -> i64;
            let f: OpenFn = unsafe { core::mem::transmute(dev.open as usize) };
            let rc = self.with_self(|| f(inode_mem as *mut c_void, file_mem as *mut c_void));
            if rc != 0 {
                return Err(rc);
            }
        }
        self.open_files.push(handle);
        Ok(self.open_files.len() - 1)
    }

    /// Read through an open handle. Guest receives the host buffer pointer.
    pub fn chr_read(&mut self, idx: usize, buf: &mut [u8], pos: &mut i64) -> i64 {
        let Some(h) = self.open_files.get(idx).cloned() else { return -9 };
        if h.read == 0 {
            return -22; // -EINVAL
        }
        type ReadFn = extern "C" fn(*mut c_void, *mut u8, usize, *mut i64) -> i64;
        let f: ReadFn = unsafe { core::mem::transmute(h.read as usize) };
        self.with_self(|| f(h.file_ptr as *mut c_void, buf.as_mut_ptr(), buf.len(), pos))
    }

    /// Write through an open handle.
    pub fn chr_write(&mut self, idx: usize, buf: &[u8], pos: &mut i64) -> i64 {
        let Some(h) = self.open_files.get(idx).cloned() else { return -9 };
        if h.write == 0 {
            return -22;
        }
        type WriteFn = extern "C" fn(*mut c_void, *const u8, usize, *mut i64) -> i64;
        let f: WriteFn = unsafe { core::mem::transmute(h.write as usize) };
        self.with_self(|| f(h.file_ptr as *mut c_void, buf.as_ptr(), buf.len(), pos))
    }

    /// unlocked_ioctl through an open handle (`arg` is a raw pointer-sized value).
    pub fn chr_ioctl(&mut self, idx: usize, cmd: u32, arg: u64) -> i64 {
        let Some(h) = self.open_files.get(idx).cloned() else { return -9 };
        if h.unlocked_ioctl == 0 {
            return -25; // -ENOTTY
        }
        type IoctlFn = extern "C" fn(*mut c_void, u32, u64) -> i64;
        let f: IoctlFn = unsafe { core::mem::transmute(h.unlocked_ioctl as usize) };
        self.with_self(|| f(h.file_ptr as *mut c_void, cmd, arg))
    }

    /// Build a subset skb holding `frame` (host side of dev_alloc_skb).
    pub fn alloc_skb(&mut self, size: usize) -> *mut u8 {
        let total = SKB_SIZE + size.max(1);
        let mem = self.pool_alloc(total);
        if mem.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: fresh host pool memory.
        unsafe {
            ptr::write_unaligned(mem.add(SKB_DATA_OFF) as *mut *mut u8, mem.add(SKB_SIZE));
            ptr::write_unaligned(mem.add(SKB_HEAD_OFF) as *mut *mut u8, mem.add(SKB_SIZE));
        }
        mem
    }

    /// Call the guest's `ndo_open` for a registered netdev, if any.
    pub fn net_open(&mut self, name: &str) -> Result<(), i64> {
        let Some(dev) = self.find_netdev(name) else { return Err(-19) };
        if dev.ndo_open == 0 {
            return Ok(());
        }
        type OpenFn = extern "C" fn(*mut c_void) -> i64;
        let f: OpenFn = unsafe { core::mem::transmute(dev.ndo_open as usize) };
        let rc = self.with_self(|| f(dev.dev_ptr as *mut c_void));
        if rc != 0 {
            return Err(rc);
        }
        Ok(())
    }

    /// Transmit one frame: build a subset skb and call `ndo_start_xmit`.
    pub fn net_transmit(&mut self, name: &str, frame: &[u8]) -> Result<(), i64> {
        let Some(dev) = self.find_netdev(name) else { return Err(-19) };
        if dev.ndo_start_xmit == 0 {
            return Err(-19);
        }
        let skb = self.alloc_skb(frame.len());
        if skb.is_null() {
            return Err(-12);
        }
        // SAFETY: skb from alloc_skb holds frame.len() data bytes.
        unsafe {
            ptr::write_unaligned(skb.add(SKB_LEN_OFF) as *mut u32, frame.len() as u32);
            let data = ptr::read_unaligned(skb.add(SKB_DATA_OFF) as *const *mut u8);
            ptr::copy_nonoverlapping(frame.as_ptr(), data, frame.len());
        }
        type XmitFn = extern "C" fn(*mut c_void, *mut c_void) -> i32;
        let f: XmitFn = unsafe { core::mem::transmute(dev.ndo_start_xmit as usize) };
        let rc = self.with_self(|| f(skb as *mut c_void, dev.dev_ptr as *mut c_void));
        self.pool_free(skb);
        if rc != 0 {
            return Err(rc as i64);
        }
        Ok(())
    }

    /// Read bytes from an ioremap mapping by physical address.
    pub fn mmio_read(&self, phys: u64, out: &mut [u8]) -> bool {
        let Some(rec) = self.mmio.iter().find(|r| phys >= r.phys && phys < r.phys + r.size as u64) else { return false };
        let off = (phys - rec.phys) as usize;
        let n = out.len().min(rec.size - off);
        // SAFETY: rec.ptr is a live mapping.
        unsafe { ptr::copy_nonoverlapping(rec.ptr.add(off), out.as_mut_ptr(), n) };
        true
    }
}

impl Drop for LinuxHost {
    fn drop(&mut self) {
        for (p, size) in self.allocs.drain(..) {
            let layout = alloc::alloc::Layout::from_size_align(size, 16).unwrap();
            // SAFETY: tracked pool allocations.
            unsafe { alloc::alloc::dealloc(p, layout) };
        }
    }
}

#[cfg(not(target_os = "none"))]
thread_local! {
    /// The host guest code is currently executing against (same pattern as
    /// syshost; kernel build uses a BSP slot instead).
    pub static CURRENT: core::cell::RefCell<*mut LinuxHost> = const { core::cell::RefCell::<*mut LinuxHost>::new(core::ptr::null_mut()) };
}

#[cfg(target_os = "none")]
struct CurrentSlot(core::cell::UnsafeCell<*mut LinuxHost>);

// SAFETY: BSP-only.
#[cfg(target_os = "none")]
unsafe impl Sync for CurrentSlot {}
#[cfg(target_os = "none")]
static CURRENT_KERNEL: CurrentSlot = CurrentSlot(core::cell::UnsafeCell::new(core::ptr::null_mut()));

/// Run `f` against the current host, if a guest call is in flight.
pub fn with_host<R>(f: impl FnOnce(&mut LinuxHost) -> R) -> Option<R> {
    #[cfg(not(target_os = "none"))]
    {
        CURRENT.with(|h| {
            let p = *h.borrow();
            if p.is_null() {
                None
            } else {
                // SAFETY: caller set CURRENT to a live host for this call.
                Some(f(unsafe { &mut *p }))
            }
        })
    }
    #[cfg(target_os = "none")]
    {
        // SAFETY: BSP-only slot.
        let p = unsafe { *CURRENT_KERNEL.0.get() };
        if p.is_null() {
            None
        } else {
            Some(f(unsafe { &mut *p }))
        }
    }
}

/// Install `h` as the current host (returns the previous pointer).
pub fn set_current(h: *mut LinuxHost) -> *mut LinuxHost {
    #[cfg(not(target_os = "none"))]
    {
        CURRENT.with(|c| c.replace(h))
    }
    #[cfg(target_os = "none")]
    {
        // SAFETY: BSP-only slot.
        let old = unsafe { *CURRENT_KERNEL.0.get() };
        unsafe { *CURRENT_KERNEL.0.get() = h };
        old
    }
}

// ------------------------------------------------------------------- imports
// SysV ABI throughout (Linux x86-64), so these are called directly.

extern "C" fn k_printk(fmt: *const u8, a: u64, b: u64, c: u64, d: u64, e: u64, f: u64) -> i32 {
    if fmt.is_null() {
        return 0;
    }
    // SAFETY: guest passes a NUL-terminated format.
    let text = unsafe { core::ffi::CStr::from_ptr(fmt as *const core::ffi::c_char) }.to_string_lossy().into_owned();
    let args = [a, b, c, d, e, f];
    let mut ai = 0usize;
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        // skip length modifiers (l, ll, z, h, hh, j, t)
        let mut spec = chars.next().unwrap_or('%');
        while matches!(spec, 'l' | 'z' | 'h' | 'j' | 't') {
            spec = chars.next().unwrap_or('%');
        }
        let arg = args[ai.min(5)];
        ai += 1;
        match spec {
            's' => {
                if arg != 0 {
                    // SAFETY: %s points at a guest string.
                    out.push_str(&unsafe { core::ffi::CStr::from_ptr(arg as *const core::ffi::c_char) }.to_string_lossy());
                }
            }
            'd' | 'i' => out.push_str(&(arg as i64).to_string()),
            'u' => out.push_str(&arg.to_string()),
            'x' => out.push_str(&format!("{arg:x}")),
            'X' => out.push_str(&format!("{arg:X}")),
            'p' => out.push_str(&format!("{arg:#x}")),
            'c' => out.push(char::from_u32(arg as u32).unwrap_or('?')),
            '%' => out.push('%'),
            other => {
                out.push('%');
                out.push(other);
            }
        }
    }
    let trimmed = out.trim_end_matches('\n').to_string();
    let _ = with_host(|h| h.log.push(trimmed));
    out.len() as i32
}

extern "C" fn k_kmalloc(size: usize, _flags: u32) -> *mut u8 {
    with_host(|h| h.pool_alloc(size)).unwrap_or(ptr::null_mut())
}

extern "C" fn k_kzalloc(size: usize, flags: u32) -> *mut u8 {
    k_kmalloc(size, flags) // pool_alloc already zeroes
}

extern "C" fn k_kcalloc(n: usize, size: usize, flags: u32) -> *mut u8 {
    k_kmalloc(n.saturating_mul(size), flags)
}

extern "C" fn k_kfree(p: *mut u8) {
    let _ = with_host(|h| h.pool_free(p));
}

extern "C" fn k_memcpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    if !dst.is_null() && !src.is_null() && n > 0 {
        // SAFETY: guest guarantees n valid bytes at both pointers.
        unsafe { ptr::copy_nonoverlapping(src, dst, n) };
    }
    dst
}

extern "C" fn k_memmove(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    if !dst.is_null() && !src.is_null() && n > 0 {
        // SAFETY: guest guarantees n valid bytes at both pointers.
        unsafe { ptr::copy(src, dst, n) };
    }
    dst
}

extern "C" fn k_memset(dst: *mut u8, v: i32, n: usize) -> *mut u8 {
    if !dst.is_null() && n > 0 {
        // SAFETY: guest guarantees n valid bytes.
        unsafe { ptr::write_bytes(dst, v as u8, n) };
    }
    dst
}

extern "C" fn k_memcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    if a.is_null() || b.is_null() {
        return -1;
    }
    // SAFETY: guest guarantees n valid bytes at both pointers.
    let (sa, sb) = unsafe { (core::slice::from_raw_parts(a, n), core::slice::from_raw_parts(b, n)) };
    match sa.cmp(sb) {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Equal => 0,
        core::cmp::Ordering::Greater => 1,
    }
}

extern "C" fn k_strlen(s: *const u8) -> usize {
    if s.is_null() {
        return 0;
    }
    // SAFETY: guest NUL-terminated string.
    unsafe { core::ffi::CStr::from_ptr(s as *const core::ffi::c_char) }.to_bytes().len()
}

extern "C" fn k_strcpy(dst: *mut u8, src: *const u8) -> *mut u8 {
    if !dst.is_null() && !src.is_null() {
        let n = k_strlen(src) + 1;
        // SAFETY: guest buffers valid per contract.
        unsafe { ptr::copy_nonoverlapping(src, dst, n) };
    }
    dst
}

extern "C" fn k_strncpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    if !dst.is_null() && !src.is_null() {
        let slen = k_strlen(src);
        let take = slen.min(n);
        // SAFETY: guest buffers valid per contract.
        unsafe {
            ptr::copy_nonoverlapping(src, dst, take);
            if take < n {
                ptr::write_bytes(dst.add(take), 0, n - take);
            }
        }
    }
    dst
}

extern "C" fn k_strcmp(a: *const u8, b: *const u8) -> i32 {
    if a.is_null() || b.is_null() {
        return -1;
    }
    // SAFETY: guest NUL-terminated strings.
    let (sa, sb) = unsafe {
        (
            core::ffi::CStr::from_ptr(a as *const core::ffi::c_char).to_bytes(),
            core::ffi::CStr::from_ptr(b as *const core::ffi::c_char).to_bytes(),
        )
    };
    match sa.cmp(sb) {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Equal => 0,
        core::cmp::Ordering::Greater => 1,
    }
}

extern "C" fn k_copy_to_user(to: *mut u8, from: *const u8, n: usize) -> u64 {
    if to.is_null() || from.is_null() {
        return n as u64;
    }
    // SAFETY: on the host rig both sides are real memory (the guest ABI
    // treats them uniformly); guest guarantees n valid bytes.
    unsafe { ptr::copy_nonoverlapping(from, to, n) };
    0
}

extern "C" fn k_copy_from_user(to: *mut u8, from: *const u8, n: usize) -> u64 {
    k_copy_to_user(to, from, n)
}

extern "C" fn k_wake_up(_arg: u64) -> u32 {
    0
}

extern "C" fn k_misc_register(misc: *const u8) -> i32 {
    let Some(r) = with_host(|h| {
        if misc.is_null() {
            return -22; // -EINVAL
        }
        let minor_raw = read_i32_at(misc, 0);
        let name_ptr = read_u64(misc, MISC_NAME_OFF) as *const u8;
        let fops = read_u64(misc, MISC_FOPS_OFF);
        let minor = if minor_raw < 0 {
            let m = 200 + h.next_dynamic_minor;
            h.next_dynamic_minor += 1;
            m
        } else {
            minor_raw as u32
        };
        let dev = h.make_misc(fops, cstr_at(name_ptr), minor);
        h.log.push(format!("misc: registered {} (minor {})", dev.name, minor));
        h.misc.push(dev);
        0
    }) else {
        return -25;
    };
    r
}

extern "C" fn k_misc_deregister(misc: *const u8) -> i32 {
    let Some(r) = with_host(|h| {
        let name_ptr = read_u64(misc, MISC_NAME_OFF) as *const u8;
        let name = cstr_at(name_ptr);
        h.misc.retain(|d| d.name != name);
        0
    }) else {
        return -25;
    };
    r
}

extern "C" fn k_register_chrdev(major: i32, name: *const u8, fops: u64) -> i32 {
    let Some(r) = with_host(|h| {
        let m = if major == 0 {
            let m = h.next_major;
            h.next_major += 1;
            m
        } else {
            major as u32
        };
        let dev = h.make_misc(fops, cstr_at(name), 0);
        h.chrdevs.push(dev);
        m as i32
    }) else {
        return -25;
    };
    r
}

extern "C" fn k_unregister_chrdev(_major: u32, _name: *const u8) -> i32 {
    0
}

extern "C" fn k_alloc_chrdev_region(out_dev: *mut u64, _baseminor: u32, _count: u32, _name: *const u8) -> i32 {
    let Some(r) = with_host(|h| {
        if out_dev.is_null() {
            return -22;
        }
        let major = h.next_major;
        h.next_major += 1;
        // SAFETY: guest out pointer per contract.
        unsafe { *out_dev = ((major as u64) << 20) | (_baseminor as u64) };
        0
    }) else {
        return -25;
    };
    r
}

extern "C" fn k_unregister_chrdev_region(_dev: u64, _count: u32) -> i32 {
    0
}

extern "C" fn k_cdev_init(cdev: *mut u8, fops: *const u8) -> i32 {
    let Some(r) = with_host(|h| {
        if cdev.is_null() {
            return -22;
        }
        h.cdev_map.push((cdev as u64, fops as u64));
        0
    }) else {
        return -25;
    };
    r
}

extern "C" fn k_cdev_add(cdev: *mut u8, dev: u64, _count: u32) -> i32 {
    let Some(r) = with_host(|h| {
        let Some((_, fops)) = h.cdev_map.iter().find(|(c, _)| *c == cdev as u64).cloned() else {
            return -22;
        };
        let devrec = h.make_misc(fops, String::new(), (dev & 0xfffff) as u32);
        h.devt_map.push((dev, devrec));
        0
    }) else {
        return -25;
    };
    r
}

extern "C" fn k_cdev_del(_cdev: *mut u8) {}

extern "C" fn k_class_create(_owner: u64, name: *const u8) -> *mut u8 {
    with_host(|h| {
        let mem = h.pool_alloc(64);
        if !mem.is_null() {
            let n = cstr_at(name);
            h.log.push(format!("class_create({n})"));
            // stash the name pointer target: guest reads class->name? keep host-side only
            let _ = n;
        }
        mem
    })
    .unwrap_or(ptr::null_mut())
}

extern "C" fn k_device_create(_class: *mut c_void, _parent: *mut c_void, devt: u64, _data: *mut c_void, fmt: *const u8) -> *mut u8 {
    with_host(|h| {
        let name = cstr_at(fmt);
        let mem = h.pool_alloc(64);
        if mem.is_null() {
            return ptr::null_mut();
        }
        h.log.push(format!("device_create({name})"));
        if let Some((_, devrec)) = h.devt_map.iter().find(|(d, _)| *d == devt).cloned() {
            let mut named = devrec;
            named.name = name.clone();
            h.name_map.push((name, named));
        }
        mem
    })
    .unwrap_or(ptr::null_mut())
}

extern "C" fn k_device_destroy(_class: *mut c_void, devt: u64) {
    let _ = with_host(|h| {
        h.name_map.retain(|(d, _)| {
            !h.devt_map.iter().any(|(dt, _)| *dt == devt && d.is_empty())
        });
    });
}

fn pci_probe_matches(h: &LinuxHost, drv: &PciDriverRec, dev: &PciDevRec) -> Option<u64> {
    let mut entry = drv.id_table;
    loop {
        if entry == 0 {
            return None;
        }
        // SAFETY: guest pci_device_id table (32-byte entries).
        let (vendor, device, subvendor, subdevice, class, class_mask) = unsafe {
            (
                read_u32_at(entry as *const u8, 0),
                read_u32_at(entry as *const u8, 4),
                read_u32_at(entry as *const u8, 8),
                read_u32_at(entry as *const u8, 12),
                read_u32_at(entry as *const u8, 16),
                read_u32_at(entry as *const u8, 20),
            )
        };
        if vendor == 0 && device == 0 {
            return None; // terminator
        }
        let class_ok = (dev.class_code & class_mask) == (class & class_mask);
        let vend_ok = vendor == PCI_ANY_ID || vendor == dev.vendor as u32;
        let dev_ok = device == PCI_ANY_ID || device == dev.device as u32;
        let subv_ok = subvendor == PCI_ANY_ID || subvendor == dev.subsystem_vendor as u32;
        let subd_ok = subdevice == PCI_ANY_ID || subdevice == dev.subsystem as u32;
        if vend_ok && dev_ok && subv_ok && subd_ok && class_ok {
            return Some(entry);
        }
        entry += PCI_ID_SIZE as u64;
    }
}

extern "C" fn k_pci_register_driver(drv: *mut u8, _owner: u64) -> i32 {
    let Some(r) = with_host(|h| {
        if drv.is_null() {
            return -22;
        }
        let name_ptr = read_u64(drv, PCI_DRV_NAME_OFF) as *const u8;
        let rec = PciDriverRec {
            name: cstr_at(name_ptr),
            id_table: read_u64(drv, PCI_DRV_ID_TABLE_OFF),
            probe: read_u64(drv, PCI_DRV_PROBE_OFF),
            remove: read_u64(drv, PCI_DRV_REMOVE_OFF),
            bound: Vec::new(),
        };
        h.log.push(format!("pci: registering driver {}", rec.name));
        let idx = h.pci_drivers.len();
        h.pci_drivers.push(rec);
        // Match against every host PCI device.
        for di in 0..h.pci_devices.len() {
            let dev = h.pci_devices[di].clone();
            let Some(entry) = pci_probe_matches(h, &h.pci_drivers[idx].clone(), &dev) else { continue };
            let probe = h.pci_drivers[idx].probe;
            if probe == 0 {
                continue;
            }
            let prev_bound = h.pci_drivers[idx].bound.len();
            let _ = prev_bound;
            type ProbeFn = extern "C" fn(*mut c_void, *const c_void) -> i32;
            let f: ProbeFn = unsafe { core::mem::transmute(probe as usize) };
            let rc = f(dev.dev_ptr as *mut c_void, entry as *const c_void);
            if rc == 0 {
                h.log.push(format!("pci: {} probed {:04x}:{:04x}", h.pci_drivers[idx].name, dev.vendor, dev.device));
                h.pci_drivers[idx].bound.push((di, entry));
            } else {
                h.log.push(format!("pci: {} probe {:04x}:{:04x} -> {rc}", h.pci_drivers[idx].name, dev.vendor, dev.device));
            }
        }
        0
    }) else {
        return -25;
    };
    r
}

extern "C" fn k_pci_unregister_driver(drv: *mut u8) {
    let _ = with_host(|h| {
        let Some(pos) = h.pci_drivers.iter().position(|d| {
            // match by id_table or probe identity is overkill: first driver with this drv object's table
            read_u64(drv, PCI_DRV_ID_TABLE_OFF) == d.id_table
        }) else { return };
        let rec = h.pci_drivers.remove(pos);
        if rec.remove != 0 {
            for (di, _) in &rec.bound {
                let dev_ptr = h.pci_devices[*di].dev_ptr;
                type RemoveFn = extern "C" fn(*mut c_void);
                let f: RemoveFn = unsafe { core::mem::transmute(rec.remove as usize) };
                f(dev_ptr as *mut c_void);
            }
        }
    });
}

extern "C" fn k_alloc_etherdev_mqs(sizeof_priv: usize, _queues: u32) -> *mut u8 {
    with_host(|h| {
        let total = NETDEV_SIZE + ((sizeof_priv + 7) & !7);
        let dev = h.pool_alloc(total);
        if !dev.is_null() {
            // SAFETY: fresh host memory; name zeroed by pool_alloc.
        }
        dev
    })
    .unwrap_or(ptr::null_mut())
}

extern "C" fn k_register_netdev(dev: *mut u8) -> i32 {
    let Some(r) = with_host(|h| {
        if dev.is_null() {
            return -22;
        }
        let name = cstr_at(unsafe { dev.add(NETDEV_NAME_OFF) });
        let ops = read_u64(dev, NETDEV_OPS_OFF);
        let (ndo_open, ndo_stop, ndo_start_xmit) = if ops == 0 {
            (0, 0, 0)
        } else {
            (
                read_u64(ops as *const u8, NETOPS_OPEN_OFF),
                read_u64(ops as *const u8, NETOPS_STOP_OFF),
                read_u64(ops as *const u8, NETOPS_START_XMIT_OFF),
            )
        };
        h.log.push(format!("netdev: registered {name}"));
        h.netdevs.push(NetDevRec { name, dev_ptr: dev as u64, ops, ndo_open, ndo_stop, ndo_start_xmit });
        0
    }) else {
        return -25;
    };
    r
}

extern "C" fn k_unregister_netdev(dev: *mut u8) {
    let _ = with_host(|h| {
        if let Some(pos) = h.netdevs.iter().position(|d| d.dev_ptr == dev as u64) {
            let rec = h.netdevs.remove(pos);
            if rec.ndo_stop != 0 {
                type StopFn = extern "C" fn(*mut c_void) -> i32;
                let f: StopFn = unsafe { core::mem::transmute(rec.ndo_stop as usize) };
                let _ = f(dev as *mut c_void);
            }
        }
    });
}

extern "C" fn k_free_netdev(dev: *mut u8) {
    let _ = with_host(|h| h.pool_free(dev));
}

extern "C" fn k_alloc_skb(size: usize, _flags: u32, _flags2: u32) -> *mut u8 {
    with_host(|h| h.alloc_skb(size)).unwrap_or(ptr::null_mut())
}

extern "C" fn k_skb_put(skb: *mut u8, len: u32) -> *mut u8 {
    if skb.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: subset skb layout.
    unsafe {
        let data = ptr::read_unaligned(skb.add(SKB_DATA_OFF) as *const *mut u8);
        let cur = ptr::read_unaligned(skb.add(SKB_LEN_OFF) as *const u32);
        ptr::write_unaligned(skb.add(SKB_LEN_OFF) as *mut u32, cur + len);
        data.add(cur as usize)
    }
}

extern "C" fn k_skb_pull(skb: *mut u8, len: u32) -> *mut u8 {
    if skb.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: subset skb layout.
    unsafe {
        let data = ptr::read_unaligned(skb.add(SKB_DATA_OFF) as *const *mut u8).add(len as usize);
        let cur = ptr::read_unaligned(skb.add(SKB_LEN_OFF) as *const u32);
        ptr::write_unaligned(skb.add(SKB_LEN_OFF) as *mut u32, cur.saturating_sub(len));
        ptr::write_unaligned(skb.add(SKB_DATA_OFF) as *mut *mut u8, data);
        data
    }
}

extern "C" fn k_kfree_skb(skb: *mut u8) {
    if !skb.is_null() {
        let _ = with_host(|h| h.pool_free(skb));
    }
}

extern "C" fn k_netif_rx(skb: *mut u8) -> i32 {
    let Some(r) = with_host(|h| {
        if skb.is_null() {
            return -22;
        }
        // SAFETY: subset skb layout.
        let (data, len) = unsafe {
            (
                ptr::read_unaligned(skb.add(SKB_DATA_OFF) as *const *mut u8),
                ptr::read_unaligned(skb.add(SKB_LEN_OFF) as *const u32) as usize,
            )
        };
        if !data.is_null() && len > 0 {
            // SAFETY: skb from alloc_skb holds len bytes at data.
            h.received_frames.push(unsafe { core::slice::from_raw_parts(data, len) }.to_vec());
        }
        h.pool_free(skb);
        0
    }) else {
        return -38;
    };
    r
}

fn ioremap_inner(h: &mut LinuxHost, phys: u64, size: usize) -> *mut u8 {
    // Mapping a physical range that is already mapped returns the existing
    // mapping (real MMIO semantics: two ioremaps of one aperture alias).
    if let Some(rec) = h.mmio.iter().find(|r| phys >= r.phys && phys < r.phys + r.size as u64) {
        // SAFETY: rec.ptr is a live mapping.
        return unsafe { rec.ptr.add((phys - rec.phys) as usize) };
    }
    let ptr = h.pool_alloc(size.max(1));
    if ptr.is_null() {
        return ptr::null_mut();
    }
    h.mmio.push(MmioRec { phys, size, ptr });
    h.log.push(format!("ioremap({phys:#x}, {size:#x})"));
    ptr
}

extern "C" fn k_ioremap(phys: u64, size: usize) -> *mut u8 {
    with_host(|h| ioremap_inner(h, phys, size)).unwrap_or(ptr::null_mut())
}

extern "C" fn k_iounmap(va: *mut u8) {
    let _ = with_host(|h| {
        if let Some(i) = h.mmio.iter().position(|r| r.ptr == va) {
            h.mmio.remove(i);
            h.pool_free(va);
        }
    });
}

extern "C" fn k_pci_enable_device(_dev: *mut u8) -> i32 {
    0
}

extern "C" fn k_pci_disable_device(_dev: *mut u8) {}
extern "C" fn k_pci_request_regions(_dev: *mut u8, _name: *const u8) -> i32 {
    0
}
extern "C" fn k_pci_release_regions(_dev: *mut u8) {}
extern "C" fn k_pci_request_selected_regions(_dev: *mut u8, _bars: i32, _name: *const u8) -> i32 {
    0
}
extern "C" fn k_pci_release_selected_regions(_dev: *mut u8, _bars: i32) {}
extern "C" fn k_pci_set_master(_dev: *mut u8) {}
extern "C" fn k_pci_clear_master(_dev: *mut u8) {}
extern "C" fn k_pci_resource_flags(dev: *mut u8, bar: u32) -> u64 {
    with_host(|h| if bar == 0 && pci_dev_index(h, dev).is_some() { 0x200 } else { 0 }).unwrap_or(0)
}
extern "C" fn k_netif_noop() {}
extern "C" fn k_msleep(ms: u64) {
    let _ = with_host(|h| h.advance_jiffies(ms));
}
extern "C" fn k_usleep_range(min_us: u64, _max_us: u64) {
    let _ = with_host(|h| h.advance_jiffies(min_us.div_ceil(1000)));
}

fn pci_dev_index(h: &LinuxHost, dev: *mut u8) -> Option<usize> {
    h.pci_devices.iter().position(|d| d.dev_ptr == dev as u64)
}

extern "C" fn k_pci_iomap(dev: *mut u8, bar: u32, _maxlen: u64) -> *mut u8 {
    with_host(|h| {
        if bar != 0 {
            return ptr::null_mut();
        }
        let Some(idx) = pci_dev_index(h, dev) else { return ptr::null_mut() };
        let pre = h.pci_devices[idx].clone();
        if let Some(rec) = h.mmio.iter().find(|r| r.phys == pre.bar0_phys) {
            return rec.ptr;
        }
        let ptr = h.pool_alloc(pre.bar0_size.max(1) as usize);
        if !ptr.is_null() {
            h.mmio.push(MmioRec { phys: pre.bar0_phys, size: pre.bar0_size as usize, ptr });
        }
        ptr
    })
    .unwrap_or(ptr::null_mut())
}

extern "C" fn k_pci_iounmap(dev: *mut u8, ptr: *mut u8) {
    let _ = with_host(|h| {
        let _ = dev;
        if let Some(i) = h.mmio.iter().position(|r| r.ptr == ptr) {
            h.mmio.remove(i);
            h.pool_free(ptr);
        }
    });
}

extern "C" fn k_pci_resource_start(dev: *mut u8, bar: u32) -> u64 {
    with_host(|h| {
        if bar != 0 {
            return 0;
        }
        pci_dev_index(h, dev).map_or(0, |i| h.pci_devices[i].bar0_phys)
    })
    .unwrap_or(0)
}

extern "C" fn k_pci_resource_len(dev: *mut u8, bar: u32) -> u64 {
    with_host(|h| {
        if bar != 0 {
            return 0;
        }
        pci_dev_index(h, dev).map_or(0, |i| h.pci_devices[i].bar0_size)
    })
    .unwrap_or(0)
}

// MSI/MSI-X allocation (linux/pci.h flags: LEGACY=1<<0, MSI=1<<1, MSIX=1<<2).
// The host hands out message-signaled vectors from a small pool (starting
// at 64, above legacy lines); request_irq/trigger_irq treat them like any
// other vector number.
const PCI_IRQ_LEGACY: u32 = 1 << 0;
const PCI_IRQ_MSI: u32 = 1 << 1;
const PCI_IRQ_MSIX: u32 = 1 << 2;

extern "C" fn k_pci_alloc_irq_vectors(dev: *mut u8, min_vecs: i32, max_vecs: i32, flags: u32) -> i32 {
    with_host(|h| {
        if min_vecs < 1 || max_vecs < min_vecs {
            return -22; // -EINVAL
        }
        let Some(idx) = pci_dev_index(h, dev) else { return -19 };
        if flags & (PCI_IRQ_MSI | PCI_IRQ_MSIX) != 0 {
            let rec = &mut h.pci_devices[idx];
            if rec.msi_base == 0 {
                rec.msi_base = h.next_msi_vector;
                rec.msi_count = min_vecs as u32;
                h.next_msi_vector += min_vecs as u32;
            }
            return rec.msi_count as i32;
        }
        if flags & PCI_IRQ_LEGACY != 0 {
            return 1; // the device's legacy line, via pci_irq_vector(dev, 0)
        }
        -28 // -ENOSPC: no usable interrupt type requested
    })
    .unwrap_or(-38)
}

extern "C" fn k_pci_free_irq_vectors(dev: *mut u8) {
    let _ = with_host(|h| {
        if let Some(idx) = pci_dev_index(h, dev) {
            h.pci_devices[idx].msi_base = 0;
            h.pci_devices[idx].msi_count = 0;
        }
    });
}

extern "C" fn k_pci_irq_vector(dev: *mut u8, nr: u32) -> i32 {
    with_host(|h| {
        let Some(idx) = pci_dev_index(h, dev) else { return -19 };
        let rec = &h.pci_devices[idx];
        if rec.msi_base != 0 && nr < rec.msi_count {
            (rec.msi_base + nr) as i32
        } else if nr == 0 {
            rec.irq as i32
        } else {
            -22 // -EINVAL
        }
    })
    .unwrap_or(-38)
}

extern "C" fn k_pci_enable_msi(dev: *mut u8) -> i32 {
    with_host(|h| {
        let Some(idx) = pci_dev_index(h, dev) else { return -19 };
        if h.pci_devices[idx].msi_base == 0 {
            h.pci_devices[idx].msi_base = h.next_msi_vector;
            h.pci_devices[idx].msi_count = 1;
            h.next_msi_vector += 1;
        }
        0
    })
    .unwrap_or(-38)
}

extern "C" fn k_pci_disable_msi(dev: *mut u8) {
    let _ = with_host(|h| {
        if let Some(idx) = pci_dev_index(h, dev) {
            h.pci_devices[idx].msi_base = 0;
            h.pci_devices[idx].msi_count = 0;
        }
    });
}

extern "C" fn k_dma_alloc_coherent(_dev: *mut c_void, size: usize, dma_handle: *mut u64, _flags: u32) -> *mut u8 {
    with_host(|h| {
        if dma_handle.is_null() {
            return ptr::null_mut();
        }
        let ptr = h.pool_alloc(size.max(1));
        if ptr.is_null() {
            return ptr::null_mut();
        }
        let addr = h.dma_next;
        h.dma_next += ((size.max(1) + 0xffff) & !0xffff) as u64;
        h.dma_map.push((addr, ptr, size));
        // SAFETY: guest out pointer per contract.
        unsafe { *dma_handle = addr };
        ptr
    })
    .unwrap_or(ptr::null_mut())
}

extern "C" fn k_dma_free_coherent(_dev: *mut c_void, _size: usize, ptr: *mut u8, dma_addr: u64) {
    let _ = with_host(|h| {
        if let Some(i) = h.dma_map.iter().position(|(a, _, _)| *a == dma_addr) {
            h.dma_map.remove(i);
            h.pool_free(ptr);
        }
    });
}

extern "C" fn k_request_irq(irq: u32, handler: u64, _flags: u64, _name: *const u8, dev_id: *mut c_void) -> i32 {
    let Some(r) = with_host(|h| {
        if handler == 0 {
            return -22;
        }
        h.irqs.push(IrqRec { irq, handler, dev_id: dev_id as u64 });
        h.log.push(format!("request_irq({irq})"));
        0
    }) else {
        return -38;
    };
    r
}

extern "C" fn k_free_irq(irq: u32, dev_id: *mut c_void) {
    let _ = with_host(|h| {
        h.irqs.retain(|r| !(r.irq == irq && r.dev_id == dev_id as u64));
    });
}

// ---------------------------------------------------- deferred work & timers
// struct work_struct: data@0, entry@8 (16 B), func@24. struct timer_list:
// entry@0 (16 B), expires@16, function@24. struct completion: done@0 (u32).

fn work_func_of(work: *mut u8) -> u64 {
    if work.is_null() {
        return 0;
    }
    // SAFETY: guest work_struct per layout above.
    unsafe { ptr::read_unaligned(work.add(24) as *const u64) }
}

fn queue_work_inner(h: &mut LinuxHost, work: *mut u8) -> i32 {
    let func = work_func_of(work);
    if func == 0 || work.is_null() {
        return 0;
    }
    if h.work_queue.iter().any(|(_, w)| *w == work as u64) {
        return 0; // already pending
    }
    h.work_queue.push((func, work as u64));
    1
}

extern "C" fn k_queue_work(_wq: *mut c_void, work: *mut u8) -> i32 {
    with_host(|h| queue_work_inner(h, work)).unwrap_or(0)
}

extern "C" fn k_queue_work_on(_cpu: i32, _wq: *mut c_void, work: *mut u8) -> i32 {
    with_host(|h| queue_work_inner(h, work)).unwrap_or(0)
}

extern "C" fn k_cancel_work_sync(work: *mut u8) -> i32 {
    with_host(|h| {
        let before = h.work_queue.len();
        h.work_queue.retain(|(_, w)| *w != work as u64);
        (h.work_queue.len() != before) as i32
    })
    .unwrap_or(0)
}

extern "C" fn k_flush_work(work: *mut u8) -> i32 {
    with_host(|h| {
        if let Some(pos) = h.work_queue.iter().position(|(_, w)| *w == work as u64) {
            let (func, w) = h.work_queue.remove(pos);
            type WorkFn = extern "C" fn(*mut u8);
            let f: WorkFn = unsafe { core::mem::transmute(func as usize) };
            let prev = set_current(h);
            f(w as *mut u8);
            set_current(prev);
            1
        } else {
            0
        }
    })
    .unwrap_or(0)
}

fn arm_timer(h: &mut LinuxHost, timer: *mut u8, expires: u64) -> i32 {
    if timer.is_null() {
        return 0;
    }
    // SAFETY: guest timer_list per layout above.
    let func = unsafe { ptr::read_unaligned(timer.add(24) as *const u64) };
    unsafe { ptr::write_unaligned(timer.add(16) as *mut u64, expires) };
    if func == 0 {
        return 0;
    }
    let was = h.timers.iter().any(|t| t.ptr == timer as u64) as i32;
    h.timers.retain(|t| t.ptr != timer as u64);
    h.timers.push(KoTimerRec { ptr: timer as u64, func, expires });
    was
}

extern "C" fn k_mod_timer(timer: *mut u8, expires: u64) -> i32 {
    with_host(|h| arm_timer(h, timer, expires)).unwrap_or(0)
}

extern "C" fn k_add_timer(timer: *mut u8) -> i32 {
    with_host(|h| {
        if timer.is_null() {
            return 0;
        }
        // SAFETY: guest timer_list per layout above.
        let expires = unsafe { ptr::read_unaligned(timer.add(16) as *const u64) };
        arm_timer(h, timer, expires)
    })
    .unwrap_or(0)
}

extern "C" fn k_del_timer(timer: *mut u8) -> i32 {
    with_host(|h| {
        let before = h.timers.len();
        h.timers.retain(|t| t.ptr != timer as u64);
        (h.timers.len() != before) as i32
    })
    .unwrap_or(0)
}

extern "C" fn k_complete(c: *mut u8) {
    if c.is_null() {
        return;
    }
    // SAFETY: completion.done is the first u32.
    unsafe {
        let d: *mut u32 = c as *mut u32;
        *d = (*d).saturating_add(1);
    }
}

extern "C" fn k_complete_all(c: *mut u8) {
    if c.is_null() {
        return;
    }
    // SAFETY: completion.done is the first u32.
    unsafe { *(c as *mut u32) = 0x7fff_ffff };
}

/// The host cannot block: a not-yet-completed wait reports an instant
/// timeout (0 remaining). Signal first (complete/work/IRQ), then wait.
extern "C" fn k_wait_for_completion_timeout(c: *mut u8, timeout: i64) -> i64 {
    if c.is_null() {
        return 0;
    }
    // SAFETY: completion.done is the first u32.
    let done = unsafe { ptr::read_unaligned(c as *const u32) };
    if done == 0 {
        return 0;
    }
    // SAFETY: completion.done is the first u32.
    unsafe { ptr::write_unaligned(c as *mut u32, done - 1) };
    if timeout < 0 { 1 } else { timeout }
}

extern "C" fn k_wait_for_completion(c: *mut u8) {
    let _ = k_wait_for_completion_timeout(c, -1);
}

fn mutex_slot(h: &mut LinuxHost, m: *mut u8) -> &mut bool {
    let idx = match h.mutexes.iter().position(|(p, _)| *p == m as u64) {
        Some(i) => i,
        None => {
            h.mutexes.push((m as u64, false));
            h.mutexes.len() - 1
        }
    };
    &mut h.mutexes[idx].1
}

extern "C" fn k_mutex_lock(m: *mut u8) {
    let _ = with_host(|h| {
        *mutex_slot(h, m) = true;
    });
}

extern "C" fn k_mutex_unlock(m: *mut u8) {
    let _ = with_host(|h| {
        *mutex_slot(h, m) = false;
    });
}

extern "C" fn k_mutex_trylock(m: *mut u8) -> i32 {
    with_host(|h| {
        let held = mutex_slot(h, m);
        if *held {
            0
        } else {
            *held = true;
            1
        }
    })
    .unwrap_or(0)
}

extern "C" fn k_mutex_lock_interruptible(m: *mut u8) -> i32 {
    k_mutex_lock(m);
    0
}

// ------------------------------------------------------------ input subsystem
// Subset `struct input_dev` layout (x86_64): name@0, phys@8, uniq@16,
// id{bustype@24, vendor@26, product@28, version@30}, evbit@32 (2*u64),
// keybit@48 (12*u64 = 768 bits), relbit@144 (2*u64), absbit@160 (2*u64),
// swbit@176, open@184, close@192, private@200. The real struct is larger
// and version-dependent past `private`; allocate_device hands out 256 B.
const IDEV_SIZE: usize = 256;
const IDEV_EVBIT: usize = 32;
const IDEV_KEYBIT: usize = 48;
const IDEV_RELBIT: usize = 144;
const IDEV_ABSBIT: usize = 160;
const IDEV_SWBIT: usize = 176;
const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_REL: u16 = 2;
const EV_ABS: u16 = 3;
const EV_SW: u16 = 5;

extern "C" fn k_input_allocate_device() -> *mut u8 {
    with_host(|h| h.pool_alloc(IDEV_SIZE)).unwrap_or(ptr::null_mut())
}

extern "C" fn k_input_free_device(dev: *mut u8) {
    let _ = with_host(|h| {
        h.input_devices.retain(|d| d.ptr != dev as u64);
        h.pool_free(dev);
    });
}

extern "C" fn k_input_register_device(dev: *mut u8) -> i32 {
    if dev.is_null() {
        return -22;
    }
    // SAFETY: guest input_dev.name is a NUL-terminated string when set.
    let name_ptr = unsafe { ptr::read_unaligned(dev as *const *const u8) };
    if name_ptr.is_null() {
        return -22;
    }
    let name = unsafe { core::ffi::CStr::from_ptr(name_ptr as *const core::ffi::c_char) }.to_string_lossy().into_owned();
    with_host(|h| {
        if !h.input_devices.iter().any(|d| d.ptr == dev as u64) {
            h.input_devices.push(InputDevRec { ptr: dev as u64, name: name.clone() });
        }
        h.log.push(format!("input: registered {name}"));
        0
    })
    .unwrap_or(-38)
}

extern "C" fn k_input_unregister_device(dev: *mut u8) {
    let _ = with_host(|h| {
        h.input_devices.retain(|d| d.ptr != dev as u64);
    });
}

extern "C" fn k_input_set_capability(dev: *mut u8, ty: u32, code: u32) {
    if dev.is_null() {
        return;
    }
    let set_bit = |base: usize, c: u32| {
        // SAFETY: bitmaps live inside the 256 B subset struct.
        unsafe {
            let w = dev.add(base + (c / 64) as usize * 8) as *mut u64;
            *w |= 1u64 << (c % 64);
        }
    };
    set_bit(IDEV_EVBIT, ty);
    match ty as u16 {
        EV_KEY => set_bit(IDEV_KEYBIT, code),
        EV_REL => set_bit(IDEV_RELBIT, code),
        EV_ABS => set_bit(IDEV_ABSBIT, code),
        EV_SW => set_bit(IDEV_SWBIT, code),
        _ => {}
    }
}

fn input_report(dev: *mut u8, ty: u16, code: u16, value: i32) {
    if dev.is_null() {
        return;
    }
    let _ = with_host(|h| {
        let name = h
            .input_devices
            .iter()
            .find(|d| d.ptr == dev as u64)
            .map(|d| d.name.clone())
            .unwrap_or_else(|| "?".to_string());
        h.input_events.push((name, ty, code, value));
    });
}

extern "C" fn k_input_event(dev: *mut u8, ty: u32, code: u32, value: i32) {
    input_report(dev, ty as u16, code as u16, value);
}

extern "C" fn k_input_report_key(dev: *mut u8, code: u32, value: i32) {
    input_report(dev, EV_KEY, code as u16, value);
}

extern "C" fn k_input_report_rel(dev: *mut u8, code: u32, value: i32) {
    input_report(dev, EV_REL, code as u16, value);
}

extern "C" fn k_input_report_abs(dev: *mut u8, code: u32, value: i32) {
    input_report(dev, EV_ABS, code as u16, value);
}

extern "C" fn k_input_report_sw(dev: *mut u8, code: u32, value: i32) {
    input_report(dev, EV_SW, code as u16, value);
}

extern "C" fn k_input_sync(dev: *mut u8) {
    input_report(dev, EV_SYN, 0, 0);
}

// ------------------------------------------------------- platform bus driver
// Subset layouts: platform_driver { probe@0, remove@8, name@16, id_table@24 }
// (the real struct embeds device_driver after the callbacks; the host
// reads only these fields). Matching is by device name (or "name.id").
const IORESOURCE_MEM: u64 = 0x200;

fn plat_read_name(struct_ptr: *mut u8, off: usize) -> Option<String> {
    if struct_ptr.is_null() {
        return None;
    }
    // SAFETY: guest subset struct field per layouts above.
    let p = unsafe { ptr::read_unaligned(struct_ptr.add(off) as *const *const u8) };
    if p.is_null() {
        return None;
    }
    Some(unsafe { core::ffi::CStr::from_ptr(p as *const core::ffi::c_char) }.to_string_lossy().into_owned())
}

fn plat_name_matches(drv_name: &str, dev: &PlatDevRec) -> bool {
    dev.name == drv_name || (dev.id >= 0 && dev.name == format!("{drv_name}.{}", dev.id))
}

fn plat_probe_one(h: &mut LinuxHost, drv_rec: &mut PlatDriverRec, dev: &PlatDevRec, probe: u64) -> bool {
    type ProbeFn = extern "C" fn(*mut u8) -> i32;
    let f: ProbeFn = unsafe { core::mem::transmute(probe as usize) };
    let prev = set_current(h);
    let rc = f(dev.ptr as *mut u8);
    set_current(prev);
    if rc == 0 {
        drv_rec.bound.push(dev.ptr);
        true
    } else {
        false
    }
}

extern "C" fn k___platform_driver_register(drv: *mut u8, _owner: *mut c_void) -> i32 {
    if drv.is_null() {
        return -22;
    }
    // SAFETY: guest subset platform_driver per layout above.
    let probe = unsafe { ptr::read_unaligned(drv as *const u64) };
    let Some(drv_name) = plat_read_name(drv, 16) else { return -22 };
    if probe == 0 {
        return -22;
    }
    with_host(|h| {
        let mut rec = PlatDriverRec { ptr: drv as u64, name: drv_name.clone(), bound: Vec::new() };
        let devs: Vec<PlatDevRec> = h.platform_devices.iter().filter(|d| plat_name_matches(&drv_name, d)).cloned().collect();
        for dev in &devs {
            plat_probe_one(h, &mut rec, dev, probe);
        }
        h.log.push(format!("platform: driver {drv_name} registered ({} bound)", rec.bound.len()));
        h.plat_drivers.retain(|d| d.ptr != drv as u64);
        h.plat_drivers.push(rec);
        0
    })
    .unwrap_or(-38)
}

extern "C" fn k_platform_driver_unregister(drv: *mut u8) -> i32 {
    let _ = with_host(|h| {
        if let Some(pos) = h.plat_drivers.iter().position(|d| d.ptr == drv as u64) {
            let rec = h.plat_drivers.remove(pos);
            let remove_fn = if drv.is_null() {
                0
            } else {
                // SAFETY: guest subset platform_driver remove@8.
                unsafe { ptr::read_unaligned(drv.add(8) as *const u64) }
            };
            if remove_fn != 0 {
                type RemoveFn = extern "C" fn(*mut u8) -> i32;
                let f: RemoveFn = unsafe { core::mem::transmute(remove_fn as usize) };
                for dev_ptr in &rec.bound {
                    let prev = set_current(h);
                    let _ = f(*dev_ptr as *mut u8);
                    set_current(prev);
                }
            }
        }
    });
    0 // void in the kernel; 0 keeps the caller's eax deterministic
}

extern "C" fn k_platform_get_resource(dev: *mut u8, ty: u32, num: u32) -> *mut u8 {
    with_host(|h| {
        let _ = h;
        if dev.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: guest subset platform_device fields.
        let (res_ptr, count) = unsafe {
            (
                ptr::read_unaligned(dev.add(16) as *const *mut u8),
                ptr::read_unaligned(dev.add(24) as *const u32),
            )
        };
        let mut seen = 0u32;
        for i in 0..count as usize {
            let entry = unsafe { res_ptr.add(i * 32) };
            // SAFETY: resource entries per subset layout (flags@16).
            let flags = unsafe { ptr::read_unaligned(entry.add(16) as *const u64) };
            if flags & ty as u64 != 0 {
                if seen == num {
                    return entry;
                }
                seen += 1;
            }
        }
        ptr::null_mut()
    })
    .unwrap_or(ptr::null_mut())
}

extern "C" fn k_devm_platform_ioremap_resource(dev: *mut u8, index: u32) -> *mut u8 {
    let res = k_platform_get_resource(dev, IORESOURCE_MEM as u32, index);
    if res.is_null() {
        return (-19isize) as *mut u8; // ERR_PTR(-ENODEV)
    }
    // SAFETY: resource entry per subset layout (start@0, end@8).
    let (start, end) = unsafe {
        (
            ptr::read_unaligned(res as *const u64),
            ptr::read_unaligned(res.add(8) as *const u64),
        )
    };
    with_host(|h| ioremap_inner(h, start, (end - start + 1) as usize)).unwrap_or(ptr::null_mut())
}

extern "C" fn k_platform_device_register(pdev: *mut u8) -> i32 {
    if pdev.is_null() {
        return -22;
    }
    let Some(name) = plat_read_name(pdev, 0) else { return -22 };
    // SAFETY: guest subset platform_device id@8.
    let id = unsafe { ptr::read_unaligned(pdev.add(8) as *const i32) };
    with_host(|h| {
        let rec = PlatDevRec { ptr: pdev as u64, name: name.clone(), id };
        h.platform_devices.push(rec.clone());
        // Probe already-registered matching drivers.
        let mut bound_to: Vec<usize> = Vec::new();
        for (i, drv) in h.plat_drivers.iter().enumerate() {
            if plat_name_matches(&drv.name, &rec) {
                bound_to.push(i);
            }
        }
        for i in bound_to {
            let drv_ptr = h.plat_drivers[i].ptr;
            let probe = unsafe { ptr::read_unaligned(drv_ptr as *const u64) };
            if probe != 0 {
                let mut dummy = PlatDriverRec { ptr: 0, name: String::new(), bound: Vec::new() };
                dummy.bound = h.plat_drivers[i].bound.clone();
                let ok = plat_probe_one(h, &mut dummy, &rec, probe);
                if ok {
                    h.plat_drivers[i].bound = dummy.bound;
                }
            }
        }
        0
    })
    .unwrap_or(-38)
}

extern "C" fn k_platform_device_unregister(pdev: *mut u8) {
    let _ = with_host(|h| {
        h.platform_devices.retain(|d| d.ptr != pdev as u64);
    });
}

extern "C" fn k_panic_stub() -> i64 {
    let _ = with_host(|h| h.log.push("panic() called by guest module".to_string()));
    0
}

/// The unresolved-symbol stub: logs and returns -ENOSYS visibly.
extern "C" fn unresolved_stub() -> i64 {
    let _ = with_host(|h| h.unresolved_calls.push("unresolved kernel symbol called".to_string()));
    -38
}

/// Address of the stub unresolved symbols point at.
pub fn unresolved_stub_addr() -> usize {
    unresolved_stub as *const () as usize
}

/// `module_layout` compatibility symbol storage (guests reference its address).
static MODULE_LAYOUT: u32 = 0;

// ------------------------------------------------------------- module params
// struct kernel_param_ops (include/linux/moduleparam.h, x86-64):
// flags@0 (u32), set@8, get@16, free@24, next@32. struct kernel_param:
// name@0, ops@8, perm@16, level@18, arg@24.

#[repr(C)]
struct KernelParamOps {
    flags: u32,
    _pad: u32,
    set: Option<extern "C" fn(*const core::ffi::c_char, *const u8) -> i32>,
    get: Option<extern "C" fn(*mut core::ffi::c_char, *const u8) -> i32>,
    free: Option<extern "C" fn(*mut c_void)>,
    next: usize, // *const KernelParamOps, stored as usize so statics stay Sync
}

fn kp_arg(kp: *const u8) -> *mut u8 {
    // SAFETY: kp is a guest struct kernel_param; arg lives at +24.
    unsafe { ptr::read_unaligned(kp.add(24) as *const *mut u8) }
}

/// Kernel kstrto*-style parse with base 0 (0x = hex, leading 0 = octal).
fn parse_i64_base0(s: &str) -> Option<i64> {
    let s = s.trim();
    let (sign, rest) = if let Some(r) = s.strip_prefix('-') {
        (-1i64, r)
    } else if let Some(r) = s.strip_prefix('+') {
        (1, r)
    } else {
        (1, s)
    };
    let (digits, radix) = if let Some(r) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        (r, 16)
    } else if rest.len() > 1 && rest.starts_with('0') {
        (&rest[1..], 8)
    } else {
        (rest, 10)
    };
    if digits.is_empty() {
        return if rest == "0" { Some(0) } else { None };
    }
    i64::from_str_radix(digits, radix).ok().map(|v| v * sign)
}

fn val_str(val: *const core::ffi::c_char) -> Option<String> {
    if val.is_null() {
        return None;
    }
    // SAFETY: param values are NUL-terminated strings.
    Some(unsafe { core::ffi::CStr::from_ptr(val) }.to_string_lossy().into_owned())
}

fn fmt_into(buf: *mut core::ffi::c_char, s: &str) -> i32 {
    if buf.is_null() {
        return -22;
    }
    let bytes = s.as_bytes();
    // SAFETY: kernel param get buffers are page-sized; copy ours + NUL.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), buf as *mut u8, bytes.len());
        *buf.add(bytes.len()) = 0;
    }
    bytes.len() as i32
}

macro_rules! param_int_set {
    ($name:ident, $ty:ty) => {
        extern "C" fn $name(val: *const core::ffi::c_char, kp: *const u8) -> i32 {
            let Some(text) = val_str(val) else { return -22 };
            let Some(v) = parse_i64_base0(&text) else { return -22 };
            let Ok(v) = <$ty>::try_from(v) else { return -22 };
            // SAFETY: kp.arg points at the parameter variable.
            unsafe { *(kp_arg(kp) as *mut $ty) = v };
            0
        }
    };
}
macro_rules! param_int_get {
    ($name:ident, $ty:ty) => {
        extern "C" fn $name(buf: *mut core::ffi::c_char, kp: *const u8) -> i32 {
            // SAFETY: kp.arg points at the parameter variable.
            let v = unsafe { *(kp_arg(kp) as *const $ty) };
            fmt_into(buf, &format!("{v}"))
        }
    };
}

param_int_set!(param_set_int, i32);
param_int_set!(param_set_uint, u32);
param_int_set!(param_set_long, i64);
param_int_set!(param_set_ulong, u64);
param_int_set!(param_set_short, i16);
param_int_set!(param_set_ushort, u16);
param_int_set!(param_set_byte, u8);
param_int_get!(param_get_int, i32);
param_int_get!(param_get_uint, u32);
param_int_get!(param_get_long, i64);
param_int_get!(param_get_ulong, u64);
param_int_get!(param_get_short, i16);
param_int_get!(param_get_ushort, u16);
param_int_get!(param_get_byte, u8);

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "1" | "y" | "yes" | "true" | "on" => Some(true),
        "0" | "n" | "no" | "false" | "off" => Some(false),
        _ => None,
    }
}

extern "C" fn param_set_bool(val: *const core::ffi::c_char, kp: *const u8) -> i32 {
    let Some(text) = val_str(val) else { return -22 };
    let Some(v) = parse_bool(&text) else { return -22 };
    // SAFETY: kp.arg points at the bool (stored as int by the kernel).
    unsafe { *(kp_arg(kp) as *mut i32) = v as i32 };
    0
}

extern "C" fn param_get_bool(buf: *mut core::ffi::c_char, kp: *const u8) -> i32 {
    // SAFETY: kp.arg points at the bool (stored as int).
    let v = unsafe { *(kp_arg(kp) as *const i32) };
    fmt_into(buf, if v != 0 { "1" } else { "0" })
}

extern "C" fn param_set_charp(val: *const core::ffi::c_char, kp: *const u8) -> i32 {
    if val.is_null() {
        return -22;
    }
    // SAFETY: val is a NUL-terminated string; kernel charp params keep the
    // pointer, so the copy is intentionally leaked for the module's lifetime.
    let bytes = unsafe { core::ffi::CStr::from_ptr(val) }.to_bytes();
    let owned = alloc::ffi::CString::new(bytes).unwrap_or_default();
    let leaked = Box::leak(Box::new(owned));
    // SAFETY: kp.arg is char**.
    unsafe { *(kp_arg(kp) as *mut *mut core::ffi::c_char) = leaked.as_ptr() as *mut core::ffi::c_char };
    0
}

extern "C" fn param_get_charp(buf: *mut core::ffi::c_char, kp: *const u8) -> i32 {
    // SAFETY: kp.arg is char*; value is NUL-terminated when set.
    let p = unsafe { *(kp_arg(kp) as *const *const core::ffi::c_char) };
    if p.is_null() {
        return fmt_into(buf, "");
    }
    let s = unsafe { core::ffi::CStr::from_ptr(p) }.to_string_lossy();
    fmt_into(buf, &s)
}

const fn param_ops(
    set: extern "C" fn(*const core::ffi::c_char, *const u8) -> i32,
    get: extern "C" fn(*mut core::ffi::c_char, *const u8) -> i32,
) -> KernelParamOps {
    KernelParamOps { flags: 0, _pad: 0, set: Some(set), get: Some(get), free: None, next: 0 }
}

static PARAM_OPS_INT: KernelParamOps = param_ops(param_set_int, param_get_int);
static PARAM_OPS_UINT: KernelParamOps = param_ops(param_set_uint, param_get_uint);
static PARAM_OPS_LONG: KernelParamOps = param_ops(param_set_long, param_get_long);
static PARAM_OPS_ULONG: KernelParamOps = param_ops(param_set_ulong, param_get_ulong);
static PARAM_OPS_SHORT: KernelParamOps = param_ops(param_set_short, param_get_short);
static PARAM_OPS_USHORT: KernelParamOps = param_ops(param_set_ushort, param_get_ushort);
static PARAM_OPS_BYTE: KernelParamOps = param_ops(param_set_byte, param_get_byte);
static PARAM_OPS_BOOL: KernelParamOps = param_ops(param_set_bool, param_get_bool);
static PARAM_OPS_CHARP: KernelParamOps = param_ops(param_set_charp, param_get_charp);

/// True for symbols that are variables, not functions. The loader gives
/// these image-local cells (a guest PC32 data reference cannot reach
/// host memory across the >2 GiB gap); ABS64/GOT references still get
/// the true host address.
pub fn is_data_symbol(name: &str) -> bool {
    matches!(name, "jiffies")
}

/// Point the guest-visible `jiffies` cell at `addr` (a loaded module's
/// image-local cell) and publish the current tick count into it.
pub fn set_jiffies_cell(h: &mut LinuxHost, addr: u64) {
    if addr != 0 {
        h.jiffies_ptr = addr;
        // SAFETY: addr is a writable cell inside the loaded guest image.
        unsafe { ptr::write_unaligned(addr as *mut u64, h.jiffies_ms) };
    }
}

/// Resolve a kernel symbol name to a host address, if implemented.
pub fn resolve_symbol(name: &str) -> Option<usize> {
    // `jiffies` is per-host state (the tick cell modules read directly),
    // so it resolves against whichever host is current during load.
    if name == "jiffies" {
        return with_host(|h| h.jiffies_ptr as usize).filter(|&p| p != 0);
    }
    Some(match name {
        "printk" => k_printk as *const () as usize,
        "__kmalloc" | "kmalloc" => k_kmalloc as *const () as usize,
        "kzalloc" => k_kzalloc as *const () as usize,
        "kcalloc" => k_kcalloc as *const () as usize,
        "kfree" => k_kfree as *const () as usize,
        "memcpy" => k_memcpy as *const () as usize,
        "memmove" => k_memmove as *const () as usize,
        "memset" => k_memset as *const () as usize,
        "memcmp" => k_memcmp as *const () as usize,
        "strlen" => k_strlen as *const () as usize,
        "strcpy" => k_strcpy as *const () as usize,
        "strncpy" => k_strncpy as *const () as usize,
        "strcmp" => k_strcmp as *const () as usize,
        "copy_to_user" => k_copy_to_user as *const () as usize,
        "copy_from_user" => k_copy_from_user as *const () as usize,
        "misc_register" => k_misc_register as *const () as usize,
        "misc_deregister" => k_misc_deregister as *const () as usize,
        "register_chrdev" => k_register_chrdev as *const () as usize,
        "unregister_chrdev" => k_unregister_chrdev as *const () as usize,
        "alloc_chrdev_region" => k_alloc_chrdev_region as *const () as usize,
        "unregister_chrdev_region" => k_unregister_chrdev_region as *const () as usize,
        "cdev_init" => k_cdev_init as *const () as usize,
        "cdev_add" => k_cdev_add as *const () as usize,
        "cdev_del" => k_cdev_del as *const () as usize,
        "__class_create" | "class_create" => k_class_create as *const () as usize,
        "device_create" => k_device_create as *const () as usize,
        "device_destroy" => k_device_destroy as *const () as usize,
        "__pci_register_driver" | "pci_register_driver" => k_pci_register_driver as *const () as usize,
        "pci_unregister_driver" => k_pci_unregister_driver as *const () as usize,
        "alloc_etherdev_mqs" | "alloc_etherdev" => k_alloc_etherdev_mqs as *const () as usize,
        "register_netdev" => k_register_netdev as *const () as usize,
        "unregister_netdev" => k_unregister_netdev as *const () as usize,
        "free_netdev" => k_free_netdev as *const () as usize,
        "__alloc_skb" | "dev_alloc_skb" | "alloc_skb" => k_alloc_skb as *const () as usize,
        "skb_put" => k_skb_put as *const () as usize,
        "skb_pull" => k_skb_pull as *const () as usize,
        "kfree_skb" => k_kfree_skb as *const () as usize,
        "netif_rx" | "__netif_rx" => k_netif_rx as *const () as usize,
        "ioremap" => k_ioremap as *const () as usize,
        "iounmap" => k_iounmap as *const () as usize,
        "pci_enable_device" => k_pci_enable_device as *const () as usize,
        "pci_disable_device" => k_pci_disable_device as *const () as usize,
        "pci_iomap" => k_pci_iomap as *const () as usize,
        "pci_iounmap" => k_pci_iounmap as *const () as usize,
        "pci_resource_start" => k_pci_resource_start as *const () as usize,
        "pci_resource_len" => k_pci_resource_len as *const () as usize,
        "pci_resource_flags" => k_pci_resource_flags as *const () as usize,
        "pci_request_regions" => k_pci_request_regions as *const () as usize,
        "pci_release_regions" => k_pci_release_regions as *const () as usize,
        "pci_request_selected_regions" => k_pci_request_selected_regions as *const () as usize,
        "pci_release_selected_regions" => k_pci_release_selected_regions as *const () as usize,
        "pci_set_master" => k_pci_set_master as *const () as usize,
        "pci_clear_master" => k_pci_clear_master as *const () as usize,
        "netif_carrier_on" | "netif_carrier_off" | "netif_start_queue" | "netif_stop_queue"
        | "netif_wake_queue" => k_netif_noop as *const () as usize,
        "msleep" | "mdelay" => k_msleep as *const () as usize,
        "usleep_range" | "udelay" => k_usleep_range as *const () as usize,
        "pci_alloc_irq_vectors" => k_pci_alloc_irq_vectors as *const () as usize,
        "pci_free_irq_vectors" => k_pci_free_irq_vectors as *const () as usize,
        "pci_irq_vector" => k_pci_irq_vector as *const () as usize,
        "pci_enable_msi" => k_pci_enable_msi as *const () as usize,
        "pci_disable_msi" => k_pci_disable_msi as *const () as usize,
        "dma_alloc_coherent" => k_dma_alloc_coherent as *const () as usize,
        "dma_free_coherent" => k_dma_free_coherent as *const () as usize,
        "request_irq" => k_request_irq as *const () as usize,
        "free_irq" => k_free_irq as *const () as usize,
        "__queue_work" | "queue_work" => k_queue_work as *const () as usize,
        "queue_work_on" => k_queue_work_on as *const () as usize,
        "cancel_work_sync" => k_cancel_work_sync as *const () as usize,
        "flush_work" => k_flush_work as *const () as usize,
        "mod_timer" => k_mod_timer as *const () as usize,
        "add_timer" => k_add_timer as *const () as usize,
        "del_timer" => k_del_timer as *const () as usize,
        "complete" => k_complete as *const () as usize,
        "complete_all" => k_complete_all as *const () as usize,
        "wait_for_completion_timeout" => k_wait_for_completion_timeout as *const () as usize,
        "wait_for_completion" => k_wait_for_completion as *const () as usize,
        "mutex_lock" => k_mutex_lock as *const () as usize,
        "mutex_unlock" => k_mutex_unlock as *const () as usize,
        "mutex_trylock" => k_mutex_trylock as *const () as usize,
        "mutex_lock_interruptible" => k_mutex_lock_interruptible as *const () as usize,
        "input_allocate_device" | "devm_input_allocate_device" => k_input_allocate_device as *const () as usize,
        "input_free_device" => k_input_free_device as *const () as usize,
        "input_register_device" => k_input_register_device as *const () as usize,
        "input_unregister_device" => k_input_unregister_device as *const () as usize,
        "input_set_capability" => k_input_set_capability as *const () as usize,
        "input_event" => k_input_event as *const () as usize,
        "input_report_key" => k_input_report_key as *const () as usize,
        "input_report_rel" => k_input_report_rel as *const () as usize,
        "input_report_abs" => k_input_report_abs as *const () as usize,
        "input_report_sw" => k_input_report_sw as *const () as usize,
        "input_sync" => k_input_sync as *const () as usize,
        "__platform_driver_register" | "platform_driver_register" => k___platform_driver_register as *const () as usize,
        "platform_driver_unregister" => k_platform_driver_unregister as *const () as usize,
        "platform_get_resource" => k_platform_get_resource as *const () as usize,
        "devm_platform_ioremap_resource" => k_devm_platform_ioremap_resource as *const () as usize,
        "platform_device_register" => k_platform_device_register as *const () as usize,
        "platform_device_unregister" => k_platform_device_unregister as *const () as usize,
        "__devm_kzalloc" | "devm_kzalloc" => k_kzalloc as *const () as usize,
        "devm_kfree" => k_kfree as *const () as usize,
        "wake_up" | "__wake_up" => k_wake_up as *const () as usize,
        "panic" => k_panic_stub as *const () as usize,
        "module_layout" => &MODULE_LAYOUT as *const u32 as usize,
        "param_ops_int" => &PARAM_OPS_INT as *const KernelParamOps as usize,
        "param_ops_uint" => &PARAM_OPS_UINT as *const KernelParamOps as usize,
        "param_ops_long" => &PARAM_OPS_LONG as *const KernelParamOps as usize,
        "param_ops_ulong" => &PARAM_OPS_ULONG as *const KernelParamOps as usize,
        "param_ops_short" => &PARAM_OPS_SHORT as *const KernelParamOps as usize,
        "param_ops_ushort" => &PARAM_OPS_USHORT as *const KernelParamOps as usize,
        "param_ops_byte" => &PARAM_OPS_BYTE as *const KernelParamOps as usize,
        "param_ops_bool" => &PARAM_OPS_BOOL as *const KernelParamOps as usize,
        "param_ops_charp" => &PARAM_OPS_CHARP as *const KernelParamOps as usize,
        "param_set_int" => param_set_int as *const () as usize,
        "param_set_uint" => param_set_uint as *const () as usize,
        "param_set_long" => param_set_long as *const () as usize,
        "param_set_ulong" => param_set_ulong as *const () as usize,
        "param_set_short" => param_set_short as *const () as usize,
        "param_set_ushort" => param_set_ushort as *const () as usize,
        "param_set_byte" => param_set_byte as *const () as usize,
        "param_set_bool" => param_set_bool as *const () as usize,
        "param_set_charp" => param_set_charp as *const () as usize,
        _ => return None,
    })
}

/// Every kernel symbol the host implements (for `elf::assess`).
pub const KNOWN_SYMBOLS: &[&str] = &[
    "printk", "__kmalloc", "kmalloc", "kzalloc", "kcalloc", "kfree", "memcpy", "memmove", "memset", "memcmp", "strlen", "strcpy", "strncpy", "strcmp", "copy_to_user", "copy_from_user", "misc_register", "misc_deregister", "register_chrdev", "unregister_chrdev", "alloc_chrdev_region", "unregister_chrdev_region", "cdev_init", "cdev_add", "cdev_del", "__class_create", "class_create", "device_create", "device_destroy", "__pci_register_driver", "pci_register_driver", "pci_unregister_driver", "alloc_etherdev_mqs", "alloc_etherdev", "register_netdev", "unregister_netdev", "free_netdev", "__alloc_skb", "dev_alloc_skb", "alloc_skb", "skb_put", "skb_pull", "kfree_skb", "netif_rx", "__netif_rx", "ioremap", "iounmap", "pci_enable_device", "pci_disable_device", "pci_iomap", "pci_iounmap", "pci_resource_start", "pci_resource_len", "pci_resource_flags", "pci_request_regions", "pci_release_regions", "pci_request_selected_regions", "pci_release_selected_regions", "pci_set_master", "pci_clear_master", "pci_alloc_irq_vectors", "pci_free_irq_vectors", "pci_irq_vector", "pci_enable_msi", "pci_disable_msi", "dma_alloc_coherent", "dma_free_coherent", "request_irq", "free_irq", "netif_carrier_on", "netif_carrier_off", "netif_start_queue", "netif_stop_queue", "netif_wake_queue", "msleep", "mdelay", "usleep_range", "udelay", "__queue_work", "queue_work", "queue_work_on", "cancel_work_sync", "flush_work", "mod_timer", "add_timer", "del_timer", "complete", "complete_all", "wait_for_completion_timeout", "wait_for_completion", "mutex_lock", "mutex_unlock", "mutex_trylock", "mutex_lock_interruptible", "jiffies", "input_allocate_device", "devm_input_allocate_device", "input_free_device", "input_register_device", "input_unregister_device", "input_set_capability", "input_event", "input_report_key", "input_report_rel", "input_report_abs", "input_report_sw", "input_sync", "__platform_driver_register", "platform_driver_register", "platform_driver_unregister", "platform_get_resource", "devm_platform_ioremap_resource", "platform_device_register", "platform_device_unregister", "__devm_kzalloc", "devm_kzalloc", "devm_kfree", "wake_up", "__wake_up", "panic", "module_layout",
    "param_ops_int", "param_ops_uint", "param_ops_long", "param_ops_ulong", "param_ops_short", "param_ops_ushort", "param_ops_byte", "param_ops_bool", "param_ops_charp",
    "param_set_int", "param_set_uint", "param_set_long", "param_set_ulong", "param_set_short", "param_set_ushort", "param_set_byte", "param_set_bool", "param_set_charp",
];

/// The LoOS kernel's symbol CRC table (genksyms-style; a module built for a
/// different generation mismatches here and is refused).
pub fn kernel_crcs() -> BTreeMap<String, u32> {
    const TABLE: &[(&str, u32)] = &[
        ("printk", 0xA001_0001),
        ("__kmalloc", 0xA001_0002),
        ("kfree", 0xA001_0003),
        ("misc_register", 0xA001_0004),
        ("misc_deregister", 0xA001_0005),
        ("__pci_register_driver", 0xA001_0006),
        ("alloc_etherdev_mqs", 0xA001_0007),
        ("register_netdev", 0xA001_0008),
        ("copy_to_user", 0xA001_0009),
        ("copy_from_user", 0xA001_000A),
        ("ioremap", 0xA001_000B),
        ("module_layout", 0xA001_000C),
        ("pci_enable_device", 0xA001_000D),
        ("pci_iomap", 0xA001_000E),
        ("dma_alloc_coherent", 0xA001_000F),
        ("dma_free_coherent", 0xA001_0010),
        ("request_irq", 0xA001_0011),
        ("free_irq", 0xA001_0012),
        ("pci_resource_start", 0xA001_0013),
        ("pci_resource_len", 0xA001_0014),
        ("__devm_kzalloc", 0xA001_0015),
        ("param_ops_int", 0xA001_0016),
        ("param_ops_uint", 0xA001_0017),
        ("param_ops_long", 0xA001_0018),
        ("param_ops_ulong", 0xA001_0019),
        ("param_ops_bool", 0xA001_001A),
        ("param_ops_charp", 0xA001_001B),
        ("param_ops_short", 0xA001_001C),
        ("param_ops_ushort", 0xA001_001D),
        ("param_ops_byte", 0xA001_001E),
        ("param_set_int", 0xA001_001F),
        ("param_set_uint", 0xA001_0020),
        ("param_set_long", 0xA001_0021),
        ("param_set_ulong", 0xA001_0022),
        ("param_set_short", 0xA001_0023),
        ("param_set_ushort", 0xA001_0024),
        ("param_set_byte", 0xA001_0025),
        ("param_set_bool", 0xA001_0026),
        ("param_set_charp", 0xA001_0027),
        ("pci_alloc_irq_vectors", 0xA001_0028),
        ("pci_irq_vector", 0xA001_0029),
        ("pci_free_irq_vectors", 0xA001_002A),
        ("pci_enable_msi", 0xA001_002B),
        ("pci_disable_msi", 0xA001_002C),
        ("__queue_work", 0xA001_002D),
        ("mod_timer", 0xA001_002E),
        ("complete", 0xA001_002F),
        ("wait_for_completion_timeout", 0xA001_0030),
        ("jiffies", 0xA001_0031),
        ("queue_work", 0xA001_0032),
        ("cancel_work_sync", 0xA001_0033),
        ("flush_work", 0xA001_0034),
        ("add_timer", 0xA001_0035),
        ("del_timer", 0xA001_0036),
        ("complete_all", 0xA001_0037),
        ("wait_for_completion", 0xA001_0038),
        ("mutex_lock", 0xA001_0039),
        ("mutex_unlock", 0xA001_003A),
        ("mutex_trylock", 0xA001_003B),
        ("mutex_lock_interruptible", 0xA001_003C),
        ("queue_work_on", 0xA001_003D),
        ("input_allocate_device", 0xA001_003E),
        ("input_register_device", 0xA001_003F),
        ("input_unregister_device", 0xA001_0040),
        ("input_free_device", 0xA001_0041),
        ("input_set_capability", 0xA001_0042),
        ("input_report_key", 0xA001_0043),
        ("input_report_rel", 0xA001_0044),
        ("input_report_abs", 0xA001_0045),
        ("input_sync", 0xA001_0046),
        ("input_event", 0xA001_0047),
        ("devm_input_allocate_device", 0xA001_0048),
        ("input_report_sw", 0xA001_0049),
        ("__platform_driver_register", 0xA001_004A),
        ("platform_driver_register", 0xA001_004B),
        ("platform_driver_unregister", 0xA001_004C),
        ("platform_get_resource", 0xA001_004D),
        ("devm_platform_ioremap_resource", 0xA001_004E),
        ("platform_device_register", 0xA001_004F),
        ("platform_device_unregister", 0xA001_0050),
        ("pci_resource_flags", 0xA001_0051),
        ("pci_request_regions", 0xA001_0052),
        ("pci_release_regions", 0xA001_0053),
        ("pci_request_selected_regions", 0xA001_0054),
        ("pci_release_selected_regions", 0xA001_0055),
        ("pci_set_master", 0xA001_0056),
        ("pci_clear_master", 0xA001_0057),
        ("netif_carrier_on", 0xA001_0058),
        ("netif_carrier_off", 0xA001_0059),
        ("netif_start_queue", 0xA001_005A),
        ("netif_stop_queue", 0xA001_005B),
        ("netif_wake_queue", 0xA001_005C),
        ("msleep", 0xA001_005D),
        ("mdelay", 0xA001_005E),
        ("usleep_range", 0xA001_005F),
        ("udelay", 0xA001_0060),
    ];
    TABLE.iter().map(|(n, c)| ((*n).to_string(), *c)).collect()
}
