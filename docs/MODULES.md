# Kernel modules

The LoOS kernel is memory, processors, processes, ring 3, the disk registry, the root volume's file tree, input decoding,
a text console and the module loader. Everything else is a module: every driver, btrfs, the network, the desktop, the
installer, and what runs Linux, Windows and macOS programs. Modules load and unload while the system runs.

## What happens at the start

1. The boot loader reads the kernel and the modules needed to reach the root volume from the boot partition (FAT32):
   `btrfs`, and the storage drivers `ata`, `ahci` and `nvme`. As with a Linux initramfs, a driver for the disk cannot come
   from that disk. On a BIOS system the same files are in the boot table.
2. The kernel checks their signatures, loads `btrfs` and the drivers for controllers that are there, and mounts the root
   volume. If that fails, the screen says why. Then only the console on the serial line works, because the keyboard
   drivers are on that volume; the first start of an update goes back to the version before it.
3. **Everything LoOS ships loads and starts by itself** from the root volume: drivers whose device is there, services,
   and the desktop. Modules that only sometimes make sense (`installer`, `linux`, `windows`) load when something needs
   them.
4. The screen shows only LoOS's name until the desktop is there, not the kernel's log. Problems are shown anyway: on the
   console, or as notifications on the desktop. `loos log` prints the log later.

### Changing that: boot options

They go on the `cmdline=` line of `\LOOS\BOOT.CFG` on the boot partition (BIOS: `--cmdline` of `boot/bios/build.sh`), or
after `./loos qemu bios`:

| Option | Effect |
|---|---|
| `loos.modules=none` | nothing loads by itself except what reaches the root volume; the console starts |
| `loos.modules=net,ps2` | only these load by themselves, and what they need. The desktop starts if `gui` is among them |
| `loos.cli` | everything but the desktop. The startup menu (F8) has this as "Console only" |
| `loos.verbose` | the kernel's log on the screen. The serial line always has it |

No option can relax signature checks.

## The `loos` command

On the screen when no desktop runs, on the serial line (115200 8N1) always, and in the desktop's terminal. An installed
system asks for a name and password first; changing anything takes an administrator.

```text
loos status                          what is running
loos module list                     every module: kind, state, version
loos module info <name>              what a module is and needs
loos module load <name>              load a module and what it depends on
loos module load --unsigned <name>   load one module that has no signature
loos module unload <name>            unload a module
loos driver list | load | unload     the same for drivers
loos gui | loos gui stop             start or close the desktop
loos run <name> [arguments]          run a module that works in the foreground
loos signing [disable | enable]      whether modules must be signed, for this session
loos log                             the kernel's log
loos restart | off | logout
```

A module that others need, that drives the disk the system is on, or that is the root's file system, does not unload; the
answer names the reason. A desktop that is running closes first.

## Signatures

A module loads only with a signature that leads to the root certificate pinned in the kernel
(`certs/loos-release-root.der`, checked by `codesign::verify_pinned`). During the start there is no way around that.

Once the system runs, an administrator can allow modules **without** a signature: `loos signing disable` until the next
start, or `--unsigned` for a single load. An unsigned module can read and change everything on the machine. While signing
is off or an unsigned module is loaded, the console's prompt says so and the desktop shows a line on top of every window.
Nothing about this is stored: the next start requires signatures again. `loos signing enable` ends it at once, and
`loos module unload` removes what was loaded.

A module with a **wrong** signature (changed after signing, signed by somebody else) is refused in every mode.

A development build signs with a key of its own checkout (`build/dev-signing`, made on first use) and its kernel trusts
only that. Release builds use `LOOS_SIGN_KEY` and `LOOS_SIGN_CERTS` (`server/release.py` sets them).

## Where things are

| Place | |
|---|---|
| boot partition `\LOOS\*.LKM` | the modules that reach the root volume (`.NEW`, `.OLD`: during and after an update) |
| `/drivers/<name>.lkm`, `/modules/<name>.lkm` | drivers; everything else |
| `/system/release` | version, kernel interface and files of the installed release |
| `/system/files` | files every system starts with; they show through until changed |
| `/system/next`, `/system/previous` | the modules of an update being tried, and of the version before it |

Updates compare the hash of every one of these files with the release's signed list and fetch what differs
([`UPDATES.md`](UPDATES.md)). Installing, updating and `./loos qemu` replace only the files a release lists. Modules you add stay, but a new kernel
with another interface refuses them until they are built again.

## Writing a module

`crates/modules/hello` is the smallest one. A module is a Rust crate named `lkm-<name>` with its manifest in `Cargo.toml`:

```toml
[package.metadata.module]
kind = "driver"            # driver, fs, service, gui or compat
load = "device"            # boot, auto (every start), device (when pci matches), demand
about = "one line for `loos module list`"
pci = "id:8086:100e"       # or class:CCSSPP; several separated by spaces
```

and a declaration:

```rust
fn init() -> Result<(), String> { ... }   // after an error nothing may stay registered
fn exit() -> Result<(), String> { ... }   // takes everything back; an error keeps the module loaded
fn main(args: &str) -> i32 { ... }        // optional: `loos run <name>`; returns when kernel::modules::stopping says so

kernel::module!(init, exit, main);
```

`kernel` (`crates/kffi`) is the interface: `block` for disks, `input` for keyboards and mice, `pci`, `services` for what
modules offer each other, `tree` for files. A dependency on another `lkm-` crate becomes a dependency of the module: it is
loaded first and its functions are called directly. `crates/modules/drv` has registers and DMA memory for PCI drivers;
the driver logic itself is in the safe, host-tested `crates/loos-drivers`.

Add the crate to `crates/Cargo.toml` and build with `boot/build-kernel.sh OUT`; the result is `OUT/modules/<name>.lkm`. A
module belongs to the exact kernel interface it was built against (`abi=`): any change a module could see gives the
interface another number, and the loader refuses the mismatch instead of crashing later.

Limits: modules run in the kernel, with all its rights; a signature says who made one, not that it is harmless. They are
built with the kernel's own toolchain, in Rust. There is no interface that stays stable between releases.

## Tests

`boot/modules_test.sh` (cases in `crates/loos-boottest`): loading and unloading at runtime, signing at the start and for a
session, changed and foreign signatures, missing root volume, boot options, Linux and Windows drivers.
