# LoOS — drivers and graphics

How LoOS gets hardware working: the driver model, the **default drivers** it
ships, the **default graphics driver**, and how **vendor GPU drivers** fit in —
including the two AMD sources (a Windows WDDM driver and the Linux `amdgpu`
driver). This is the plan the `drivers/` tasks implement (see §Tasks).

## Driver model

LoOS uses an NT-style model, one device class per directory under
`src/drivers/`:

- **Kernel-mode driver framework** (`kmdf`): load/unload, dispatch tables,
  `DriverEntry`, IRP/IOCTL handling.
- **I/O manager** (`iomgr`) owns the device stack and IRPs; **PnP** (`pnp`)
  enumerates devices (ACPI + PCI + USB) and matches them to drivers via their
  hardware IDs.
- **Device classes**: a driver registers a class interface (display, storage,
  net, input, audio) that the rest of the OS binds to. The display class is the
  one the compositor talks to.
- Drivers are built freestanding and signed (`codesign`); unsigned kernel
  modules are refused at load.

## The default drivers LoOS ships

The minimum set to boot to a usable desktop on QEMU **and** common x86-64
hardware. Everything below is a `drivers/` task.

| Class | Driver | Task |
|---|---|---|
| Bus | ACPI, PCI(+MSI), virtio bus | `acpi`, `pci`, `virtio` |
| Interrupt/timer | local APIC, IOAPIC, HPET | `hal` |
| Storage | AHCI + NVMe, partition manager (MBR/GPT) | `stornvme`, `partmgr` |
| USB | xHCI + HID (kbd/mouse) + mass-storage | `usb`, `hiddrv` |
| Display | **generic framebuffer** (default) + virtio-gpu | `dispdrv`, `virtio` |
| Input | PS/2 + HID | `hiddrv` |
| Audio | Intel HDA + WASAPI engine | `audiodrv` |
| Network | e1000 + virtio-net, NDIS shim | `nicdrv` |
| Power | ACPI battery/thermal | `battery`, `power` |

QEMU-first: `virtio` covers blk/net/gpu/input so LoOS boots in the dev VM before
any real-hardware driver exists.

## Default graphics driver

The default display path needs **no vendor code**:

```
firmware (UEFI GOP / legacy VBE) sets a linear framebuffer
   -> bootloader passes {address, width, height, stride, pixel format} to kernel
      -> kernel "basic display driver" (BDD) exposes it as a display-class surface
         -> compositor (`comp`) renders windows, cursors, the shell
```

- Modeset at boot comes from the firmware; LoOS does not chain-load a vendor
  GPU firmware in the default path.
- The BDD is format-agnostic (BGRA/BGRX/RGBA 32bpp, RGB565, RGB888) and does the
  fill/blit the compositor needs. Hardware cursor is optional.
- Acceleration is added **above** the BDD, never required by it, so a machine
  with only a framebuffer still reaches the desktop: `virtio-gpu` in QEMU, then
  vendor GPUs.

### Acceleration tiers

1. **Tier 0 (default):** firmware framebuffer + software rendering in `comp`.
2. **Tier 1 (VM):** `virtio-gpu` (2D) with a `virgl`/`venus` 3D path for
   `d3dvk` (D3D11-on-Vulkan) — this is how Windows apps get D3D in QEMU.
3. **Tier 2 (real GPU):** a vendor KMS/miniport driver (below).

Independent of the display tiers, PE programs on the `loos-winrt` runtime also get a
**native software Vulkan 1.4 device** (`vulkan-1.dll` in `crates/loos-winrt/src/vk.rs`,
SPIR-V executed on the CPU, swapchain frames presented into the window bitmap) next to
the OpenGL 1.x subset — see [VULKAN.md](VULKAN.md). On the Wine layer, Vulkan comes from
the host loader/Mesa stack staged by `tools/wine-runtime.sh`.

## Vendor GPU compatibility (AMD)

Two very different sources, two different plans.

### A. Linux `amdgpu` (recommended primary path)

`amdgpu` is the in-kernel DRM/KMS driver (GPL/MIT), and Mesa (`radeonsi`,
`radv`) is the userspace half. This is fully open, so it is the realistic AMDon-
LoOS plan:

- LoOS provides a **DRM/KMS-compatible display class** (`kms` task) — the kernel
  interface `amdgpu` expects (connectors, CRTCs, planes, fences, GEM).
- Port/build the **`amdgpu` kernel module** against that class (source reuse
  under GPL, logged in `THIRD-PARTY.md` per [SOURCE-POLICY.md](SOURCE-POLICY.md)).
- Userspace **Mesa** (`radeonsi` for GL, `radv` for Vulkan) runs in the **Lin**
  layer ([LINUX-COMPAT.md](LINUX-COMPAT.md)); the `d3dvk` bridge maps Windows
  D3D to Vulkan so Windows apps land on `radv`.
- Needs **GPU firmware** (microcode) loading (`gfxfw`), with the same
  no-telemetry rule as everything else.

### B. Windows AMD driver (WDDM)

The Windows AMD driver is a **WDDM miniport** (`DXGK` kernel interface, a `.sys`)
plus a proprietary **user-mode driver** (UMD) and Direct3D runtime. To load it:

- implement a **`DXGK`/`dxgkrnl` miniport host** (`amdwddm`) so the AMD `.sys`
  miniport can bind to the display class, and
- provide the **D3D UMD host + runtime** (`amdd3d`) the driver's UMD expects.

This is a long, reverse-engineering-heavy project, is governed by AMD's licence
(no redistribution), and depends on the whole WDDM/D3D stack existing first. It
is tracked but **deprioritised** behind the Linux path, which reaches working
AMD acceleration sooner with licensable code.

### Decision

| Path | Licence | Effort | Priority |
|---|---|---|---|
| Firmware framebuffer + `comp` software | ours | low | **do first** |
| `virtio-gpu` + virgl/venus (VM, D3D via Vulkan) | MIT/OSS | medium | **do second** |
| Linux `amdgpu` + Mesa on Lin layer | GPL/MIT | high | **primary AMD** |
| Windows AMD WDDM miniport + UMD | proprietary | very high | deprioritised |

## Vendor GPU compatibility (NVIDIA)

Same two-source structure as AMD, with one extra wrinkle: recent NVIDIA GPUs
need signed **GSP firmware** to run, so even the open driver depends on
firmware loaded at runtime.

### A. Linux `nouveau` + `nvk` (recommended primary path)

Open (GPL/MIT) and the realistic NVIDIA-on-LoOS plan:

- the same **KMS display class** (`kms`) that serves `amdgpu` also hosts
  `nouveau`;
- port/build the **`nouveau` kernel module** against it, including **GSP**
  firmware loading (`gfxfw`, `nv-fw` blob, no telemetry);
- userspace **Mesa** with the **`nvk`** Vulkan driver (and `zink`/`nv50` GL) runs
  in the **Lin** layer; the `d3dvk` bridge maps Windows D3D onto Vulkan, so
  Windows apps land on `nvk`.

### B. Windows NVIDIA driver (WDDM)

The Windows driver is a **WDDM `DXGK` miniport** (`.sys`) plus a proprietary UMD
and D3D runtime — same shape as the AMD Windows case. It needs the **`dxgkrnl`
miniport host** (`nvwddm`) and the **D3D UMD host** (`nvd3d`). Proprietary, no
redistribution, deprioritised behind the open `nouveau` path.

### C. Compute / CUDA

Open compute is reachable through **Vulkan compute** and **`vk`/Level-Zero-style`
paths on `nvk`; running the **proprietary CUDA driver** (`cudadev`) is the same
WDDM/kernel problem as B and is optional. OpenCL via Mesa's **rusticl** runs in
the Lin layer.

### NVIDIA decision

| Path | Licence | Effort | Priority |
|---|---|---|---|
| Firmware framebuffer + `comp` software | ours | low | shared with AMD |
| `virtio-gpu` + virgl/venus (VM) | MIT/OSS | medium | shared with AMD |
| Linux `nouveau` + `nvk` (GSP firmware) | GPL/MIT | high | **primary NVIDIA** |
| Windows NVIDIA WDDM miniport + UMD | proprietary | very high | deprioritised |
| proprietary CUDA driver | proprietary | very high | optional |

## Tasks

Default drivers: `acpi`, `pci`, `virtio`, `stornvme`, `partmgr`, `usb`,
`hiddrv`, `dispdrv`, `audiodrv`, `nicdrv`, `battery`, `hal`, `iomgr`, `pnp`,
`kmdf`, `codesign`.
Graphics: `gfxgop`, `gfxbdd`, `comp`, `virtgpu` (under `virtio`), `d3dvk`,
`d2d`, `dwm`, `dxgi`, `dx9`.
AMD/vendor GPU: `kms`, `amdgpu`, `mesa`, `gfxfw`, `amdwddm`, `amdd3d`.
NVIDIA/vendor GPU: `nouveau`, `nvk`, `nvwddm`, `nvd3d`, `cuda`.
Both vendor paths share `kms`, `gfxfw`, `mesa`, `d3dvk`, and the D3D UMD host.

## `crates/loos-drivers` (Rust, host-tested)

Hardware-agnostic drivers; the kernel supplies `PortIo` / `Mmio` / `DmaArena` (`hw.rs`), the crate
is `#![forbid(unsafe_code)]` and unit-tested against device models (`cargo test -p loos-drivers`).

| Module | Covers |
|---|---|
| `pci` | config-space scan (multifunction), 32/64-bit and I/O BAR sizing, command/status handling, capability walk (PCIe/MSI/MSI-X), CF8/CFC and ECAM-ready backends |
| `acpi` | validated RSDP/RSDT/XSDT discovery and MADT parsing (LAPIC/x2APIC processors, IOAPIC, interrupt-source overrides, LAPIC address override) |
| `loos-kmod` | Linux `.ko` host plus native LoOS ELF driver loader (`load_native`, `NativeDevice` ABI); kernel loader pool recycles executable image memory on unload |
| `ps2` | i8042 init, set-1 keyboard decoder (E0/E1, shift/caps/ctrl/super, F-keys), mouse 3-byte + IntelliMouse wheel/5-button negotiation |
| `input` | shared `KeyEvent` / `MouseEvent` / `InputEvent` (USB HID will emit the same) |
| `display` | basic display driver: BGRX/RGBX/BGR24/RGB565 scanout, fill, `present` from a `0x00RRGGBB` backbuffer, software cursor with save-under |
| `e1000` | 8254x legacy rings, MAC from RAL/RAH or EEPROM, TX/RX polled |
| `virtio_net` | virtio 1.x PCI split virtqueues, `VERSION_1`+`MAC` negotiation, 12-byte net hdr |
| `compat` | compatibility layer: `DeviceId` hardware IDs + friendly names, INF-style driver ranking, `.loosdrv` manifest parser, shipped + downloadable catalogs |
| `generic` | default drivers + class interfaces: basic/offscreen display, silent audio, loopback NIC, input queue, per-class self-tests |
| `manager` | scan → download (HTTPS `Transport`) → verify (size + SHA-256) → probe → swap, with rollback; plain-English device reports for UI |

All NICs implement `hw::Nic` (`mac / link_up / send / recv`). Not yet wired into the C bring-up
kernel (`src/kernel/boot/ps2.c`, `video.c`): that needs `extern "C"` shims + real port/MMIO/DMA backends.

## Driver compatibility layer (`compat` / `generic` / `manager`, implemented)

The matching rules above are now code — `crates/loos-drivers/src/{compat,generic,manager}.rs`,
host-tested (`cargo test -p loos-drivers`), and called from the boot kernel
(`crates/kffi/src/drivers.rs`, driven by the PCI scan in `src/kernel/boot/kmain.c`).

**The one rule: exact beats generic, generic beats nothing.** Every detected device
becomes a `DeviceId` (PCI/USB/ACPI/platform, with Windows-style hardware IDs such as
`PCI\VEN_8086&DEV_100E&SUBSYS_…`). Every known driver is a `DriverInfo`. Matching is
INF-style ranking, highest wins:

| Score | Match |
|---:|---|
| 1000 | vendor + device + subsystem |
| 900 | vendor + device |
| 700 / 600 | vendor + full class / class base |
| 500 / 300 | full class / class base |
| 200 | ACPI `_HID`/`_CID` |
| 100 | **the generic driver for the class** (always matches, always last) |

Ties break on tier (Generic < Standard < Vendor < Accelerated), then version.

### Default (generic) drivers — shipped, always working

Like Windows' Basic Display / generic HD Audio or Linux' `simpledrm` + `snd-dummy`,
these need zero vendor code and are what a machine boots on before any download:

| Class | Generic driver | Implementation |
|---|---|---|
| Display | LoOS Basic Display (`loos-basic-display`) | firmware GOP/VBE framebuffer (`display.rs`); `OffscreenDisplay` when there is no framebuffer at all |
| Audio | LoOS Silent Audio (`loos-silent-audio`) | dummy sink over the HDA `Mixer`: accepts sound, plays silence, never errors |
| Network | LoOS Loopback Net (`loos-loopback-net`) | `LoopbackNic`: frames sent come back; local services always work |
| Input | LoOS Generic Input (`loos-generic-input`) | PS/2 + USB-HID events into one bounded `InputQueue` |

Default-driver quality details (all class-trait level, so vendor drivers
inherit the same contracts):

* **Display**: `DisplayDevice::present_rect` copies only a dirty
  rectangle (`Capabilities::RECT_PRESENT`; the firmware driver already
  had rect-capable present underneath). `set_mode` (`Capabilities::MODESET`)
  is real on `OffscreenDisplay` — resize preserving the top-left overlap —
  and honestly `false` on the firmware framebuffer, whose mode is fixed
  at this layer.
* **Audio**: the shared `Mixer` tracks a decaying post-gain **peak meter**
  (permille), exposed as `AudioDevice::peak_level` for level displays;
  `SilentAudio::pump` does no work (and no allocation) while idle.
* **Network**: `Nic::recv` has peek semantics everywhere (trait doc +
  loopback/e1000/virtio-net): a buffer smaller than the next frame
  returns `None` *without consuming it* — previously loopback truncated
  and dropped the frame, and e1000/virtio silently discarded oversize
  frames while reporting "idle". Malformed frames are still dropped
  inside the driver.
* **Input**: the PS/2 keyboard decoder handles the **keypad properly**
  (NumLock tracking; digits under NumLock/Shift, navigation/Home/End/
  PgUp/PgDn/Insert/Delete otherwise, E0 keypad `/` and Enter), and mouse
  init now ends at the standard OS defaults — 100 reports/s, resolution
  2 (4 counts/mm) — instead of wherever the IntelliMouse handshake left
  the sample rate (80 Hz).

The OS binds to class interfaces — `DisplayDevice`, `AudioDevice`, and the existing
`hw::Nic` — never to a chip, so swapping generic → vendor changes no call site.
Shipped vendor-class drivers in the same catalog: virtio-gpu, QEMU Bochs VGA, Intel
HDA, Intel e1000/e1000e, virtio-net, PS/2, USB xHCI, NVMe, AHCI
(`compat::builtin_catalog()`). There is no virtio-blk implementation yet, so no
catalog entry claims one.

### Downloading the real drivers

`manager::Manager` is the one-button flow (Windows Update / "Additional Drivers"
without the dialogs):

1. **Scan** — `scan_devices()` reports per device: working, working-on-basic
   (with the download that would fix it), or no driver. Rows come pre-written in
   plain English (`headline`, `detail`, `action_label`).
2. **Fix** — `fix_all_with_loader()` downloads each better driver through a
   caller-supplied `Transport` (HTTPS-only and size-capped by `Policy`), verifies
   size + SHA-256, loads the verified image through the kernel's `DriverLoader`
   (`.ko` via `loos-kmod`, `.sys` via `loos-syshost`, with the scanned PCI
   function and its BAR/IRQ attached), and runs the caller's hardware **probe**.
   If loading or probing fails, any loaded image is unloaded and the previous
   driver stays active — the user is never black-screened — and one failure
   never blocks the others. `rollback_with_loader()` unloads the active driver
   and returns the device to its previous driver in one call. The older
   `fix_all()`/`rollback()` helpers use `NoopLoader` for metadata-only previews
   and tests. `DriverKind::DownloadedNative` loads self-contained LoOS ELF
   drivers (ELF64 relocatable, no unresolved imports, `init_module(NativeDevice*)`
   and optional `cleanup_module()`) through the same in-kernel loader registry.
   The Settings backend also fetches and verifies the mirror's signed
   `catalog.signed` index when available; failed verification leaves the
   built-in catalog untouched.
3. **Catalog** — `compat::vendor_catalog(mirror)` lists the downloadable vendor
   drivers users ask for first: AMD `amdgpu`, NVIDIA `nouveau`/NVK (the open
   Linux-KMS path above, firmware included), Realtek `r8169`, Intel `iwlwifi`.
   Their mirror publishes SHA-256 hashes in the packages' `.loosdrv` manifests;
   until a hash is published the manager refuses the install unless policy
   explicitly allows unverified payloads. Any mirror (or a USB stick) can ship
   drivers in the manifest format documented on `DriverInfo::parse_manifest`.

Try it on the host — same calls the kernel makes, against a demo machine:

```bash
cd crates
cargo run -p loos-drivers --example loos-drivers            # the Devices & drivers screen
cargo run -p loos-drivers --example loos-drivers -- --fix   # download → verify → probe → swap → rollback
```

Boot integration: `kmain.c` feeds its PCI scan to `loos_drivers_add_pci`
(`crates/kffi/src/drivers.rs`) and logs the one-line summary plus every device a
download would improve. **Settings → Devices & drivers** (`crates/loos-shell/src/settings.rs`,
page `settings:devices`) renders the same `DeviceReport` rows — status badge,
plain-English detail, per-device and fix-everything buttons — and calls `fix_all`
through a desktop backend (`loos-drivers` query/fix slots installed by
`loos_install_drivers_backend` in `crates/kffi/src/drivers.rs`, using the shell's
native HTTPS fetch). The user pressing the button is the consent; the generic
driver underneath stays until the new one passes its probe, as above.

Honest limits: vendor payloads are served by the configured mirror (no payloads are
vendored in this repo). The kernel backend verifies a mirror-published signed
catalog index when present (`catalog.signed`) and validates each downloaded
package's manifest size/SHA-256; a missing catalog still falls back to the
built-in catalog listings.

## Windows `.sys` support (`loos-syshost`, implemented slice)

`crates/loos-syshost` loads and runs real Windows driver entry points against a
Rust implementation of the NT kernel subset. It has three layers:

1. **Analysis** (`pe.rs`, `inf.rs`): a safe PE32+ parser (headers, sections,
   imports/exports, DIR64 relocations) plus a minimal INF parser. Together they
   classify a driver — class driver, NDIS miniport, DXGK/WDDM miniport, KMDF —
   and print a plain verdict ("Network miniport driver: LoOS recognises it, but
   3 kernel functions it needs … are not implemented yet"). `windows_driver_info`
   turns an INF + `.sys` pair into a downloadable `DriverInfo`
   (`DriverKind::WindowsSys`) whose SHA-256 is computed over the actual `.sys`
   bytes, so the manager above verifies real Windows packages unchanged.
2. **NT host** (`nt.rs`, `load.rs`): the image is `mmap`-mapped, rebased, and its
   imports bound to host functions through generated MS→SysV thunks (guest →
   host), with SysV→MS trampolines for `DriverEntry` and dispatch routines
   (host → guest). Implemented today: `IoCreateDevice`/`IoDeleteDevice`,
   symbolic links, IRP allocation/completion, `IoGetCurrentIrpStackLocation`,
   pool (`ExAllocatePoolWithTag`/`ExFreePool…`), `DbgPrint`, spinlocks,
   `RtlInitUnicodeString`/`RtlCopyMemory`/`memset`, `MmGetSystemAddressForMdlSafe`,
   `ZwClose`, `PsGetCurrentProcessId`, `KeBugCheckEx` (recorded, not fatal on the
   host rig). Struct layouts match the documented x64 offsets for the fields the
   subset touches (`MajorFunction` at `DRIVER_OBJECT+0x38`, `IoStatus` at
   `IRP+0x30`, IO_STACK_LOCATION params at `+0x08`); anything a driver reaches
   beyond the subset reads zeros today and shows up in the assessment's missing
   list.
3. **Miniport bridges** (`ndis.rs`, `dxgk.rs`): NDIS registration
   (`NdisMRegisterMiniportDriver`), initialize/send/receive bridged to
   `hw::Nic` packet-for-packet; DXGK in **all three registration models** —
   the legacy display-basic subset (`DxgkInitializeDisplayBasicDriver` +
   `DxgkGetScanoutBuffer` scanout), the real **KMDDOD display-only**
   miniport (`DxgkInitializeDisplayOnlyDriver` +
   `KMDDOD_INITIALIZATION_DATA`, `PresentDisplayOnly` at offset 256 with
   the real `DXGKARG_PRESENT_DISPLAYONLY` layout), and **full WDDM**
   registration (`DxgkInitialize` + `DRIVER_INITIALIZATION_DATA`) — with
   the shared add/start/stop/remove lifecycle, `DXGK_START_INFO` +
   `DXGKRNL_INTERFACE` hand-off, and `QueryChildRelations`/`QueryChildStatus`
   enumeration. Layouts are documented in the module; two compiled
   fixtures (`dxgkfull.sys` KMDDOD, `dxgkmin.sys` full) plus the synthetic
   test drivers in
   `crates/loos-syshost/tests/syshost.rs` are written against them and run
   end-to-end (class driver create+IOCTL echo, NDIS send/receive through a
   loopback NIC, DXGK present into scanout). Legacy **NDIS 5.1** miniports are
  also supported (`NdisInitializeWrapper` + `NdisMRegisterMiniport` with the
  5.x characteristics layout, v5 `InitializeHandler`, packet-based
  `SendHandler` via `NdisGetFirstBufferFromPacket`), proven against a real
  MinGW-built NDIS 5.1 miniport fixture.

What a `.sys` needs beyond this slice, honestly: KMDF (`WdfLdr`) drivers need the
framework host first — the assessment says so; display miniports that poke the
GPU aperture need `MmMapIoSpace`-class imports; NDIS miniports that touch
NET_BUFFER_LIST fields directly need the full versioned layouts; and loading in
the LoOS kernel itself (rather than the host rig) needs the kernel VA allocator
plus an executable-data policy exception for driver images — the host code is
written so that step is a mapping-policy change, not a rewrite. Unsigned-driver
policy (Windows requires signatures; LoOS follows the `codesign` rule in the
driver model above) applies before any of this runs it by default.

> **Update:** those four limits are now addressed — see below. The `.sys`
> assessment (`pe::assess`) reflects the grown host surface.

## KMDF, MmMapIoSpace, versioned NDIS, in-kernel loading (implemented)

* **KMDF host** (`loos-syshost/src/kmdf.rs`): `WdfVersionBind` fills the
  function table at the **canonical KMDF 1.15+ indexes** (`WdfDriverCreate=116`,
  `WdfDeviceCreate=75`, `WdfDeviceCreateSymbolicLink=80`, `WdfIoQueueCreate=152`,
  `WdfRequestComplete=263`, `…WithInformation=265`, `…RetrieveInputBuffer=269`,
  `WdfObjectDelete=208`; all other slots are NOT_IMPLEMENTED stubs) with the
  real globals-first PFN signatures. `WdfDriverCreate` captures
  `EvtDriverDeviceAdd`, the host calls it, and IOCTLs arrive through the
  registered `EvtIoDeviceControl` queue callback. PnP is covered too:
  `WdfDeviceInitSetPnpPowerEventCallbacks` (index 55) captures
  `EvtDevicePrepareHardware`/`EvtDeviceReleaseHardware`, and
  `WdfCmResourceListGetCount`/`GetDescriptor` (304/305) walk the real
  `CM_PARTIAL_RESOURCE_LIST` the host delivers (`kmdf_add_device_with_resources`);
  the synthetic guest maps its BAR in PrepareHardware and checks a magic
  register before queue creation. Also implemented: `WdfDeviceInitAssignName`
  (67), `WdfIoQueueGetDevice` (157), `WdfObjectGetTypedContextWorker` (202) +
  `WdfObjectAllocateContext` (203) with real `WDF_OBJECT_ATTRIBUTES`/
  `WDF_OBJECT_CONTEXT_TYPE_INFO` layouts (cleanup callbacks run on
  `WdfObjectDelete`), `WdfRequestGetIoQueue` (282, valid during
  `EvtIoDeviceControl`), the `WdfSpinLock*` trio (315–317), and
  `WdfTimerCreate`/`Start`/`Stop` (318–320) + `WdfDpcCreate`/`Enqueue`/
  `Cancel` (111–113) built on the NT timer/DPC machinery below — 27 real
  table entries; the MinGW KMDF fixture exercises all of them (it assigns
  its own device name over the host placeholder, round-trips
  request → queue → device → typed context per IOCTL, queues a DPC from
  `EvtIoDeviceControl`, and runs a periodic 50 ms `WDF_TIMER_CONFIG`
  timer whose `EvtTimerFunc` stamps the BAR). File objects too:
  `WdfDeviceInitSetFileObjectConfig` (71) stages
  `EvtDeviceFileCreate`/`EvtFileCleanup`/`EvtFileClose` against the
  device-init token; the host delivers CREATE (allocating the subset
  FILE_OBJECT and an MJ_CREATE request the callback completes, with
  typed-context allocation available inside the callback — the real
  `WdfFileObjectGetFileContext` is a macro over
  `WdfObjectGetTypedContextWorker`) and CLOSE (cleanup → close →
  context cleanups) via `kmdf_create_file`/`kmdf_close_file`, plus
  `WdfFileObjectGetFileName` (137) / `GetDevice` (139).
* **WDM PnP resources + interrupts** (`nt.rs`): `pnp_start_device_with_resources`
  delivers `IRP_MJ_PNP`/START_DEVICE with a real translated/raw
  `CM_PARTIAL_RESOURCE_LIST` (memory + interrupt descriptors) at
  `Parameters.StartDevice` (stack+8/+16); `IoConnectInterrupt`/
  `IoDisconnectInterrupt` register guest ISRs the host raises with
  `trigger_interrupt(vector)` (chain stops at the first ISR returning TRUE).
  The MinGW WDM fixture reads both descriptors, maps the BAR, connects its
  ISR, and an IOCTL reports the ISR-incremented BAR counter.
* **NT synchronization, timers, DPCs** (`nt.rs`): the `Ke*` dispatcher-object
  surface real drivers actually live on — `KeInitializeEvent`/`KeSetEvent`/
  `KeResetEvent`/`KeWaitForSingleObject`, mutexes, semaphores, `IoCreate{Notification,
  Synchronization}Event`, periodic `KeSetTimerEx` timers on a host clock
  (`KeQuerySystemTime`, `KeDelayExecutionThread`), and `KDPC`s the host runs
  via `run_dpcs()` after `advance_time_ms()` expires timers. The host is
  single-threaded, so an unsignaled wait reports `STATUS_TIMEOUT` instead of
  blocking (signal-then-wait is the supported pattern); `SignalState` (+8) is
  mirrored into guest objects. The WDM fixture arms a 50 ms periodic timer
  whose DPC stamps the BAR and signals an event an IOCTL waits on.
  `ExAllocatePool2` and `KeGetCurrentThread` are covered too.
* **NT registry** (`nt.rs`): an in-memory hive behind `ZwCreateKey`/
  `ZwOpenKey`/`ZwSetValueKey`/`ZwQueryValueKey` (partial-information
  class, `STATUS_BUFFER_TOO_SMALL` probing included) with
  case-insensitive paths, `RootDirectory`-relative names, and
  created/opened disposition reporting. Tests/tools pre-seed values with
  `reg_set_dword`/`reg_set_sz`; the WDM fixture reads its `PollMs` config
  DWORD at START_DEVICE and writes+reads back a `Started` flag.
* **NT file I/O** (`nt.rs`): `ZwCreateFile`/`ZwReadFile`/`ZwWriteFile`/
  `ZwClose` over an in-memory file table (`fs_seed` test API) with the
  five create dispositions and `IO_STATUS_BLOCK` information codes, plus
  IRP_MJ_CREATE/MJ_CLOSE delivery (`nt_open_file`/`nt_close_file`) with a
  subset FILE_OBJECT (`FsContext@24`, inline `FileName@112`) in the stack
  location. The WDM fixture reads `/LoOS/config.txt` into the BAR at
  START and claims an FsContext marker on CREATE. (This round also fixed
  the import thunk to forward MS stack args 8–11 — `ZwCreateFile`'s
  11-parameter signature was arriving with garbage disposition.)
* **`MmMapIoSpace` aperture access** (`nt.rs`): `MmMapIoSpace`/`MmUnmapIoSpace`/
  `MmGetPhysicalAddress` plus `READ/WRITE_REGISTER_ULONG/USHORT/UCHAR` map
  host-backed apertures a miniport can poke directly (the DXGK test guest
  writes its frame through one); mapping a range that is already mapped
  returns the existing mapping, like real MMIO. NDIS `NdisMMapIoSpace`
  likewise.
* **Versioned NDIS layouts** (`ndis.rs`, rewritten): real
  `NDIS_MINIPORT_DRIVER_CHARACTERISTICS` (Header.Size selects revision
  1/2/3 → 0x88/0x98/0xA0, bad sizes refused), the real 5-argument
  `NdisMRegisterMiniportDriver`, `MiniportInitializeEx(handle, ctx,
  InitParameters)` with a filled `NDIS_MINIPORT_INIT_PARAMETERS`,
  `NdisMSetMiniportAttributes` reading the adapter context from the embedded
  registration attributes, and real `NET_BUFFER_LIST`/`NET_BUFFER`/`MDL`
  field offsets when the host builds packets and when it walks guest-built
  receive indications. Receive stays guest-driven (no callback exists in
  the real characteristics): the host polls via `CheckForHangHandlerEx`.
* **In-kernel loading** (`kffi/src/sysload.rs` + `vm_protect` in `vm.c`):
  `loos.sys=<boot module>` maps the image with `kalloc`, binds imports,
  tightens per-section protections (text RX, data RW-) with 2 MiB→4 KiB
  leaf splitting, and calls `DriverEntry` in ring 0. Proven by
  `boot/sys_test.sh` in QEMU (serial: `sys: echo IOCTL ok (AB->BC)`).

## Linux kernel modules (`.ko`, `loos-kmod`, implemented)

`crates/loos-kmod` is the Linux twin of `loos-syshost`:

* **Analysis** (`elf.rs`): safe ELF64 ET_REL parser (sections, symtab,
  RELA relocations), `.modinfo` extraction (license, vermagic, modaliases),
  `__versions` CRC table checked against the LoOS kernel generation, and
  PCI/USB modalias parsing into `DeviceId` match fields.
  `linux_driver_info()` turns a `.ko` + mirror into a downloadable
  `DriverInfo` (`DriverKind::LinuxKmd`) with a real SHA-256.
* **Host** (`host.rs`): the Linux kernel API subset guests call directly
  (SysV — no ABI translation needed): `printk`, `__kmalloc`/`kfree`,
  string/copy helpers, `misc_register` and chrdev/cdev registration with
  open/read/write/ioctl delivery, `__pci_register_driver` with
  `pci_device_id` (32-byte entries) matching and probe calls, and netdev
  registration (`alloc_etherdev_mqs`/`register_netdev`) with
  `ndo_start_xmit` bridged to an `ioremap` aperture. `file_operations`,
  `miscdevice`, `pci_driver`, and `net_device_ops` use their real field
  offsets; `net_device`/`sk_buff` internals are a documented subset.
* **Loader** (`load.rs`): section layout in one mapping, symbol resolution
  with local PLT thunks (PC32 relocations can't reach host text across the
  address-space gap — required on the host and in-kernel alike), RELA
  application (ABS64/PC32/PLT32/32/32S/PC64/GOT), then `init_module`.
  Synthetic guests in `testdata` (misc char driver; PCI+net driver) run
  end-to-end in `tests/kmod.rs`.
* **In-kernel**: `loos.ko=<boot module>` (via `kffi/src/komodule.rs`) loads
  with `kalloc` + per-section `vm_protect`; `boot/ko_test.sh` proves it in
  QEMU (`ko: echo IOCTL ok (AB->BC)`).

Remaining honest limits for `.ko`: vermagic is reported but only symbol
CRCs are enforced; `net_device`/`sk_buff` field offsets are the documented
subset (a driver built for a specific kernel's exact layout needs that
layout table).

## Real-compiler fixtures, PnP delivery, DMA/IRQ, Authenticode (implemented)

Beyond the hand-assembled guests, both hosts now run **real compiler-built
drivers** (sources in each crate's `tests/fixtures/`, binaries regenerated by
`tools/build_driver_fixtures.sh`):

* `wdm.sys` — a MinGW-built WDM driver (`-nostdlib`, subsystem native) whose
  `DriverEntry` only registers `DriverExtension->AddDevice`. The host PnP
  manager (`NtHost::pnp_add_device` / `pnp_start_device`) creates the PDO,
  calls `AddDevice`, delivers a START_DEVICE IRP (major 27), and the FDO
  then answers the echo IOCTL. NT layouts were verified against the DDK
  headers (`IO_STACK_LOCATION` is 72 bytes with `FileObject@0x30`;
  `Tail.Overlay.CurrentStackLocation@0xB8`; `AddDevice` lives in
  `DRIVER_EXTENSION`, not `DRIVER_OBJECT`).
* `loos_test.ko` / `pcinet.ko` — clang-built (`-mcmodel=kernel`) Linux
  modules: misc char echo, and a PCI driver whose probe checks BAR magic
  via `pci_iomap`, allocates a coherent-DMA counter, registers an IRQ
  (`request_irq` + host-triggered ISR delivery), and transmits through the
  BAR aperture. The loader maps images below 4 GiB (`MAP_32BIT`) so
  `R_X86_64_32S` relocations fit, exactly as in-kernel.
* `pcinet_msi.ko` — the PCI NIC fixture using **MSI** instead of INTx:
  `pci_alloc_irq_vectors(PCI_IRQ_MSI)` + `pci_irq_vector` (host assigns
  message-signaled vectors from 64 up; `pci_enable_msi`/`pci_disable_msi`/
  `pci_free_irq_vectors` also implemented). The test proves the legacy
  line stays silent while the MSI vector drives the ISR.
* `parammod.ko` — clang-built module exercising **module parameters**:
  `load_and_init_params(host, file, &[("bump","10"), …])` applies insmod-style
  `name=value` arguments before `init_module` by calling each declared
  `__param_*` kernel_param's `ops.set` (host `param_ops_int/uint/long/ulong/
  short/ushort/byte/bool/charp` tables with real kstrto-style parsing;
  unknown names and bad values are refused, like the kernel).
  `module_params()` lists a loaded module's declared parameters. The
  loader resolves extern **data** symbols (ABS64/GOT) to their true host
  addresses and extern code (PLT32/PC32) through local thunks, so a
  module's `&param_ops_int` initializer is the host struct, not a
  trampoline.
* `workmod.ko` — clang-built module exercising **deferred execution**:
  `__queue_work`/`queue_work`/`queue_work_on` + `cancel_work_sync`/
  `flush_work` (host runs pending work via `run_work()`), `mod_timer`/
  `add_timer`/`del_timer` on a host `jiffies` clock (`advance_jiffies(ms)`
  fires due timers; the `jiffies` variable itself is an image-local cell
  the loader syncs, since PC32 data references cannot reach host memory),
  `complete`/`complete_all`/`wait_for_completion_timeout` (host cannot
  block: an uncompleted wait reports an instant timeout), and `mutex_*`.
  The fixture queues work + a 50-tick timer in init and reads the counters
  and completion state back over its misc IOCTLs.
* `inputmod.ko` — clang-built module exercising the **input subsystem**:
  `input_allocate_device`/`input_register_device`/`input_unregister_device`/
  `input_free_device` (+ devm alias), `input_set_capability` writing the
  evbit/keybit/relbit/absbit bitmaps of the documented subset
  `struct input_dev` layout, and `input_report_key`/`rel`/`abs`/`sw` +
  `input_sync` captured into `host.input_events` verbatim. The fixture
  reports a key press + relative motion at init and more on a misc ioctl.
* `platmod.ko` — clang-built module exercising the **platform bus**:
  `__platform_driver_register`/`platform_driver_unregister` with
  name-based matching against host-registered platform devices
  (`add_platform_device` test API), `platform_get_resource` over the
  documented subset resource layout, and
  `devm_platform_ioremap_resource` (sharing pre-mapped apertures through
  the same overlap-reuse `ioremap` now guarantees). The fixture's probe
  ioremaps its MEM resource, verifies the host-poked magic, and stamps
  the BAR; `remove()` runs on unregister. `platform_device_register`/
  `unregister` (driver-created devices) are covered too.
* `kmdf.sys` — a MinGW-built KMDF driver (wdfldr import lib generated by
  `dlltool` in the build script): standard `WdfVersionBind` glue with the
  real `WDF_BIND_INFO` layout (FuncTable@32, 48 bytes) and canonical table
  indexes, PnP `EvtDevicePrepareHardware` over the resource list, and a
  compiled `EvtIoDeviceControl` that validates queue-callback argument
  delivery end-to-end. (Getting the fixture to pass fixed two latent
  host→guest trampoline bugs the synthetic guests never exercised:
  REX bits in the arg3/arg4 saves, and MS stack slots for SysV register
  args 5/6.)
* `dxgkfull.sys` / `dxgkmin.sys` — MinGW-built DXGK miniports (dxgkrnl
  import lib generated by `dlltool`): KMDDOD display-only registration
  with dirty-rect `PresentDisplayOnly` blitting into the mapped BAR, and
  full-model `DxgkInitialize` registration with the same lifecycle;
  both report one video-output child as connected. The full-model fixture
  also exercises `DxgkDdiQueryAdapterInfo` (real `DXGKARG_QUERYADAPTERINFO`
  layout — guest fills the output buffer, host reads it back) and
  `DxgkDdiCreateAllocation`/`DestroyAllocation` bookkeeping (88-byte
  `DXGK_ALLOCATION_INFO` stride, `hAllocation` written at +0x38).
  The render `DxgkDdiPresent` path is captured at registration but not
  driven (its arg layout lives in `dxgkkmd.h`, not available here).
* **WDM remove lifecycle**: `NtHost::pnp_remove_device` delivers
  IRP_MN_REMOVE_DEVICE; the fixture disconnects its interrupt, calls
  `IoDetachDevice` + `IoDeleteDevice`, and the device disappears from the
  host namespace (IOCTLs then fail).
* **Signatures**: `pe::parse` reads the Authenticode security directory and
  extracts the PKCS#7 signer CN. LoOS's own `LOOSSIG1` format
  (`loos_security::codesign`) is verified against the **pinned LoOS root**:
  image digest + RSA PKCS#1 v1.5 over `digest||time` under the leaf
  certificate, with the certificate chain validated to the compiled-in root
  (`Policy::verify`, `codesign::verify_pinned`). Unsigned, self-signed,
  untrusted-chain, expired and tampered images are refused. The kernel target
  embeds `certs/loos-release-root.der`; host test builds pin the public test
  roots (`crates/loos-security/testdata/`) and boot tests pass
  `LOOS_ROOT_DER=<test root>` when building a test kernel. No private signing
  key is stored in the repository; the release root/signer live outside it
  (see below). `DriverInfo.signature`/`signature_verified` carry the result
  through the manager, whose `Policy::require_signature` defaults to true and
  re-verifies each downloaded `.sys`/`.ko`/native payload against the pinned
  root. The in-kernel loaders (`loos_sys_load`/`loos_ko_load` and the
  downloaded-driver path) use the same pinned gate and refuse unsigned images.
* **Signed driver catalog** (`loos-drivers/src/catalog.rs`): a whole
  download index in one signature — `LOOSDRV-CATALOG/1` text (one
  pipe-separated entry per driver: ids, class/kind/tier/bus, SHA-256,
  URL) wrapped in the same LOOSSIG1 trailer. `Manager::add_signed_catalog`
  verifies the chain against the pinned root before merging anything
  (unsigned → `Unsigned`, tampered/self-signed → `BadSignature`, wholesale
  refusal); per-package SHA + pinned-signature policy in `install_driver`
  still applies on top at install time.
  `tools/build_driver_catalog.py` emits the catalog over the signed
  fixtures; `tools/build_driver_fixtures.sh` signs it into
  `loos-drivers/tests/fixtures/catalog.signed`.

### Unsigned drivers (driver-developer test signing only)

By default unsigned kernel drivers are refused everywhere (boot modules,
downloads and the catalog). Settings → Devices & drivers has an **Allow
unsigned drivers (test signing)** toggle for driver developers. The page
warns in red that unsigned kernel drivers can be used to give malware full
control of the PC, that only driver developers should use it and never
normal users. It is intentionally session-only: the key
`drivers.allow_unsigned` is `saved: false`, so the shell never writes it back
and the switch resets to off on the next restart. The boot menu has a matching
`Allow unsigned drivers (test signing - UNSAFE)` entry (and the command line
accepts `loos.allow_unsigned=1`), which enables it for that one boot via
`loos_allow_unsigned_drivers`; the Settings toggle shows it as on while
active. Even with the switch on, a present-but-tampered, self-signed or
untrusted signature is still refused — only an image with no `LOOSSIG1`
trailer at all is let through.

### Release signing key

The LoOS release key is kept outside the repository (on the operator's
machine: `~/.loos-release-keys/`, mode 700 — `root.key`/`root.pem`/`root.der`,
`signer.key`/`signer.pem`/`signer.der`). Only the **public** root certificate
is committed as `certs/loos-release-root.der` (SHA-256 fingerprint
`DC:5B:BD:48:0B:DC:C2:D8:E9:B0:59:B1:0E:DB:2F:56:18:50:82:3C:87:31:65:A1:2B:BF:68:33:2B:78:88:3D`);
rotate both key and pinned certificate together.
Sign an image with the external signer key and chain (leaf first):

```sh
python3 tools/sign_loos.py --time "$(date +%s)" driver.ko \
  ~/.loos-release-keys/signer.key driver.signed.ko \
  ~/.loos-release-keys/signer.der ~/.loos-release-keys/root.der
```

Never copy a private key into the repository. Test fixtures are signed by
`tools/build_driver_fixtures.sh` with an ephemeral throwaway test root; the
script writes that public root to `crates/loos-security/testdata/loos-test-root.der`
and deletes the private key.
