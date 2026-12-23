# LoOS — installing the OS

How a machine gets LoOS onto it: the boot path, the installer, deployment,
recovery, and the media builder. The bootloader itself is defined by the `boot`
tasks; this doc is the user-facing install story.

## Boot path

- **UEFI**: LoOS ships an EFI application (`boot`) on the ESP; the firmware
  launches it directly. Optional **Secure Boot** signing chain (`codesign`).
- **Legacy BIOS**: MBR → stage-2 (`bootlegacy`) with El Torito for
  CD/DVD boot, plus a boot menu and a **safe mode** (`bugcheck`).
- **Dual-boot**: `instdual` manages a menu for LoOS + Windows + Linux and never
  silently seizes the existing boot order.

## Installer (`instcore`)

A WinPE-style pre-installation environment boots from USB/DVD and runs the
installer:

1. pick the target disk and a free region,
2. create/format **btrfs** — the **only** filesystem LoOS offers ([BTRFS.md](BTRFS.md));
   the installer creates the standard subvolumes (`@`, `@home`, snapshot subvol)
   plus a FAT32 ESP. No NTFS/ext4/exFAT choice is presented,
3. deploy the OS image,
4. install the bootloader (UEFI or legacy; dual-boot aware),
5. first-boot: create a local account, stamp **machine identity** (hostname, OEM/
   product fields, splash — see [BRANDING.md](BRANDING.md); app branding is
   already in the sources), enable the privacy defaults.

Supporting pieces: `instunattend` (answer files / OEM provisioning),
`instmedia` (build the USB/DVD), `instdrv` (offline driver injection),
`instupgrade` (upgrade-in-place + migration from an earlier LoOS install).

## Try it: QEMU and VMware (Windows 11 Pro host)

Build the UEFI install ISO on the Linux box (`./loos install-iso`, or `boot/iso/build.sh`) → `out/boot/loos.iso`, and copy it to
the Windows machine. `boot/iso/iso_test.sh` checks the full flow (CD boot → install → boot the installed disk) in QEMU+OVMF.
Quick QEMU run: `boot/run-desktop.sh uefi`.

VMware Workstation (Pro/Player) on Windows 11:

1. New Virtual Machine → Custom → *Other* / *Other 64-bit* (or Other Linux 6.x 64-bit) → firmware **UEFI**.
2. **Disable Secure Boot**: VM Settings → Options → Advanced → untick *Enable secure boot* (or Esc/F2 into the VM firmware →
   Device Manager → Secure Boot Configuration). `BOOTX64.EFI` is unsigned. No TPM/encryption is needed.
3. Memory ≥ 2 GB, 2+ CPUs, disk **≥ 4 GB** (installer minimum is 2 GiB) as **NVMe** or **SATA**. Do not use SCSI/LSI (no driver).
   Leave the keyboard/mouse on the default (PS/2); there is no USB HID or xHCI driver yet.
4. CD/DVD → *Use ISO image file* → `loos.iso`, *Connect at power on*. Power on; the wizard starts and offers
   **Install LoOS** or **Try LoOS**. *Try* opens the live desktop with an **Install LoOS** icon; clicking that icon
   opens the same installer wizard, and *Back to desktop* (or Esc before installation starts) returns to the live desktop.
   Pick the disk, create an account, install.
5. When it finishes, power off, then set the CD/DVD to *Use physical drive* or untick *Connected* (otherwise the firmware boots the
   ISO again), and power on: sign in with your account.

The screen shows only LoOS's name while it starts. To see what it does, add `loos.verbose` to the `cmdline=` line of
`\LOOS\BOOT.CFG`; [`MODULES.md`](MODULES.md) lists the other boot options. If the screen stays black, add `video=1280x720` to the `cmdline=` line in `\LOOS\BOOT.CFG` of the ISO's `efiboot.img` or tell
me what the VM's serial/debug output says (VM Settings → Add → Serial Port → output to file; the kernel logs to COM1).

## Recovery

A USB stick that repairs an installed (UEFI) LoOS when it no longer works, for example after power was cut at a bad
moment. Download the recovery image from the website and write it to a stick. This **erases the stick**; put its
device name (from `lsblk`) in place of `sdX`:

```bash
sudo dd if=loos-recovery-VERSION.iso of=/dev/sdX bs=4M conv=fsync status=progress
```

On Windows use a tool such as Rufus in DD mode. Boot the computer from the stick. The screen lists the LoOS
installations it found, what is damaged, and these repairs:

| Repair | What it does |
| --- | --- |
| Reinstall the boot loader | For a computer that no longer starts LoOS |
| Reinstall LoOS from this media | The stick's kernel and desktop; the one on disk is kept as the previous version |
| Go back to the previous version | Swaps to the kernel from before the last update or repair |
| Download the latest version | The newest signed release; needs a wired network |
| Reset settings to default | Accounts and files are kept |
| Reset boot options | Drops words added to the boot command line |
| Rebuild the boot partition | For an unreadable boot partition. Files are kept; accounts and settings are replaced by one account, `user`, with no password |

The stick needs no password of yours: anyone who can boot it can do all of this.

## Updates (`updatesvc`)

Settings → Updates compares what is installed with the newest signed release, downloads what
differs and tries it once, with a way back. Systems from 0.1.0 on can update to every later version. See [UPDATES.md](UPDATES.md) for what is protected and what is not.

## Reproducible media

`reproiso` makes the install ISO byte-for-byte reproducible and signed, so a
build can be independently verified. CI builds and boots the ISO in QEMU
(`ci`, `tboot`) on every push.

## Disk layout (default)

| Partition | FS | Content |
|---|---|---|
| ESP | FAT32 | UEFI loader + secure-boot chain |
| Recovery | btrfs | Recovery Environment + snapshots |
| Root | btrfs subvol `@` | OS + packages |
| Home | btrfs subvol `@home` | user data |
| Swap | — | paging file / swap (optional, `mmpagefile`) |

## Tasks

`boot`, `bootlegacy`, `codesign`, `instcore`, `instunattend`, `instmedia`,
`instupgrade`, `instdrv`, `instdual`, `winre`, `factoryreset`, `updatesvc`,
`updateab`, `updatestage`, `updatefw`, `updateui`, `reproiso`.
