# LoOS — Linux application compatibility ("Lin")

Run **unmodified Debian/Ubuntu Linux apps natively** on LoOS. This is the
mirror image of Wine: instead of running a Windows app on a POSIX host by
translating Win32→POSIX, **Lin** runs a Linux *ELF* binary on the LoOS/NT kernel
by translating **Linux→LoOS**.

- **Native, not emulated.** The app's x86-64 machine code runs directly on the
  CPU in LoOS user mode. No QEMU, no binary translation, no recompilation, no
  JIT, no container/VM.
- **No app modification.** Stock `.deb` binaries from the Debian/Ubuntu archive
  run as-is (same ELF, same glibc, same files, same syscalls).
- **No sandbox.** By design the Linux process has full system access — the same
  rights a native LoOS process has. We do **not** isolate it. (The privacy
  *firewall* still governs network egress — see §7 — but that is a user policy,
  not a sandbox.)
- **Interoperable with the LoOS API.** Linux apps can call the LoOS/Win32 API
  directly (windows, files, registry, IPC) through a bridge library (§5).

Directory: `src/lin/` (the subsystem). The Linux root filesystem is an ordinary
tree on **btrfs** (`\Lin\`, i.e. the Linux `/`).

---

## 1. Why this is possible (and cheap)

LoOS is an NT-shaped kernel on x86-64. That is *exactly* the substrate Linux
expects: long mode, 4-level paging, an FS with POSIX-ish semantics (**btrfs**),
threads, and a scheduler. Linux user space only needs three things from us:

1. a **loader** that maps an ELF image and jumps to it,
2. a **syscall ABI** (`syscall`/`sysret`, x86-64) whose numbers we translate, and
3. a **root filesystem** with the layout Linux expects (`/lib`, `/usr`, `/etc`,
   `/proc`, `/dev`).

We already have (1)-class machinery for PE; Lin reuses it for ELF. We already
have btrfs natively, so the FS layer is real, not faked.

## 2. Architecture

```
   unmodified ELF app  (/usr/bin/app, dynamic or static)
            │
   ┌────────▼─────────┐   ELF loader (kernel) — PT_LOAD, PT_INTERP, auxv, TLS
   │   src/lin/ld      │   builds the initial stack/auxv exactly as Linux does
   └────────┬─────────┘
            │
   ┌────────▼─────────┐   Linux syscall dispatch (x86-64 numbers)
   │ src/lin/syscall   │   openat/read/write/mmap/brk/clone/futex/… → LoOS svcs
   └────────┬─────────┘
            │              ┌── src/lin/vfs      Linux VFS view on btrfs
            │              ├── src/lin/procfs   /proc, /sys (generated)
            │              ├── src/lin/devfs    /dev (null, zero, urandom, tty…)
            │              └── src/lin/bridge   liblooswin (LoOS/Win32 from Linux)
   ┌────────▼─────────┐
   │  LoOS executive   │  Ob / Mm / Io / Ps / Fs(btrfs) / Se / net
   └───────────────────┘
```

## 3. Components

### 3.1 ELF loader (`src/lin/ld`)
- Load `ET_EXEC` and `ET_DYN` (`PIE`) x86-64 ELFs; honour `PT_LOAD` segments,
  permissions, and `PT_GNU_STACK` (nx/non-nx).
- Honour `PT_INTERP` → load the dynamic linker (`/lib64/ld-linux-x86-64.so.2`)
  as a normal ELF too (it is just another program that makes syscalls).
- Build the process entry state Linux requires: stack with `argc/argv/envp`,
  `AT_*` auxv (`AT_PHDR`, `AT_ENTRY`, `AT_BASE`, `AT_RANDOM`, `AT_HWCAP`,
  `AT_SYSINFO_EHDR` for a vDSO), and `TLS` (`FS` base) from `PT_TLS`.
- `brk`, `mmap`-based heap, and `AT_PHDR`/`AT_BASE` must match enough that stock
  glibc's `ld.so` accepts and relocates the binary.

### 3.2 Linux syscall layer (`src/lin/syscall`)
- Entry via `syscall`/`sysret` with the **Linux x86-64 syscall numbers** (the
  apps' expectations, not ours). A generated table maps each to a LoOS service.
- Core set (must-have first):
  `read write openat close lseek fstat statx mmap mprotect munmap brk
   rt_sigaction rt_sigprocmask rt_sigreturn ioctl pread64 pwrite64
   access faccessat2 pipe2 dup2 getdents64 getcwd chdir execve exit exit_group
   arch_prctl set_tid_address set_robust_list futex clone nanosleep
   clock_gettime gettimeofday getrandom uname sysinfo prlimit64`.
- Return convention: `-errno` in `rax` on error (Linux), converted from LoOS
  NTSTATUS.
- SysV vs kernel: systemd-free assumption — we ship no init; apps are launched
  by a LoOS-resident launcher (`lin`), not by a PID-1 Linux init.

### 3.3 Linux VFS on btrfs (`src/lin/vfs`)
- btrfs already provides the on-disk format; the Linux view is a **path/ABI
  translation** on top of LoOS's VFS (device nodes, symlinks, exec bits, uid/gid
  mapping, `/etc/passwd` lookup, hardlink/symlink semantics).
- Path roots: a LoOS "Linux root" (default `\Lin`). A process's `/` is that
  tree; LoOS native dirs are reachable under a reserved mount if the user allows.
- `ld.so` needs: `/etc/ld.so.cache`, `/etc/ld.so.conf`, `/lib*`, `/usr/lib*`,
  `/usr/bin`. Provide them from the rootfs.

### 3.4 Generated filesystems
- `/proc` — `self/`, `cpuinfo`, `meminfo`, `mounts`, `self/maps`, `self/status`,
  `self/fd/*`; enough for glibc and common tools.
- `/sys` — minimal, read-mostly.
- `/dev` — `null zero full random urandom tty pts/* shm/*` (real LoOS objects).
- `/dev/shm`, `/tmp` — real dirs on btrfs.

### 3.5 Threads, signals, time
- `clone()` → LoOS threads (`CLONE_THREAD|CLONE_VM|CLONE_FS|...`); `futex` →
  a LoOS wait primitive (fast path in user space, slow path a syscall).
- Signals via Linux `rt_sigaction`/`rt_sigreturn`; altstack; `SIGSEGV`/`SIGILL`
  from LoOS exceptions.
- Clocks from the LoOS timer; `clock_gettime` monotonic + realtime.

## 4. Dynamic linking / glibc

Two supported modes:
1. **Static** (busybox-style): the simplest path — no interpreter, run and go.
2. **Dynamic**: bundle an **unmodified** upstream glibc + `ld-linux-x86-64.so.2`
   from Debian/Ubuntu in the rootfs. We make it run by implementing the syscalls
   it uses. We do **not** replace or patch glibc.
- Optional later: a vDSO at `AT_SYSINFO_EHDR` for `clock_gettime`/`gettimeofday`.

## 5. LoOS API bridge (`src/lin/bridge`, `liblooswin`)

The differentiator: Linux apps can use the **LoOS/Win32 API**.
- A small shared library `liblooswin.so` exposes selected LoOS/Win32 entry
  points with C signatures a Linux app can `dlopen`/link: window create/message,
  file mapping, registry, events, process/thread, the compat profile, and the
  permission/firewall API.
- Handles are unified: a LoOS `HANDLE` is a real object handle; the bridge keeps
  a per-process translation so a Linux `fd` and a LoOS handle can be used
  together (e.g. a Linux app opens a LoOS window and reads a Linux `fd` in the
  same event loop).
- A LoOS "console/lib" can also inject the bridge into a Linux process at launch
  (via `LD_PRELOAD` pointing at our `.so`) so an unmodified app can call LoOS
  without a rebuild — the app just `dlsym`s a LoOS symbol if present.
- Direction 2 (optional): native LoOS apps may spawn and talk to Linux apps via
  the same bridge.

### Graphics: Vulkan and OpenGL in the Linux layer

Linux apps bring their own Mesa stack from the rootfs — the stock
`libvulkan.so.1` loader, lavapipe/llvmpipe ICDs and EGL/GLX all run unmodified on the
LoOS kernel, presenting through Wayland `wl_shm`. With a 3D virtio GPU they use that instead: see [GPU.md](GPU.md). Without, two kernel pieces make Mesa's driver
discovery succeed without real GPU hardware:

- a synthesised DRM render node: `/dev/dri/card0` and `/dev/dri/renderD128`
  (listed by `getdents64`, stat-able character devices, major 226) answering the
  probing ioctls libdrm issues (`VERSION` → "LoOS" 2.4.0, `GET_CAP`, `GET_MAGIC`,
  master/auth no-ops) and `ENODEV` for GEM/modeset, which is exactly the answer that
  makes Mesa pick its software drivers;
- the Wayland compositor's `wl_shm` buffers as the present path (Mesa's Wayland EGL
  platform and the Vulkan WSI both land there).

Runnable proofs live in `boot/lin_app_test.sh`: `vkcube` and `vulkaninfo`
(Vulkan/lavapipe) and `eglinfo` (OpenGL/EGL surfaceless/llvmpipe — set
`LIBGL_ALWAYS_SOFTWARE=1`). The Windows layer has its own software Vulkan 1.4 device
and OpenGL subset for PE programs that don't go through Wine — see [VULKAN.md](VULKAN.md).

## 6. Running apps

- `lin /usr/bin/ls` — run from the Linux root.
- `lin --root=\Lin2 /usr/bin/app` — choose a rootfs.
- `.deb`: `lin-pkg install foo.deb` unpacks into the rootfs and registers the
  ELF (a dpkg-free installer; we don't run apt's maintainer scripts as root
  blindly — document what we do and what we skip).
- **No sandbox**: the process runs with the rights of the invoking LoOS user.
  It may read/write anywhere that user can, load any driver-available device,
  and call the LoOS API. This is a deliberate choice (see §7).

## 7. Privacy & the no-sandbox stance (explicit)

- **No sandbox, by design.** Lin does not confine the app. It is a compatibility
  layer, not a container. This matches how Wine behaves on a normal host.
- **Network egress** still passes through the LoOS stack, so the user's
  **firewall** and the **network LED** still see and can block it — that is a
  policy the user sets, not an app sandbox.
- Both the Linux ABI and the LoOS API can create network sockets; the same
  egress rules apply to both.
- Like Windows apps, Lin apps can be given a **compat profile** (e.g. a syscall
  logging level and a "no internet" flag) as convenience, not confinement.

## 8. Milestones

| L | Deliverable | Owner |
|---|---|---|
| L0 | native ELF loader; static ELF prints + exits (serial) | astra |
| L1 | Linux x86-64 syscall table + core syscalls | astra |
| L2 | run unmodified **static** Linux binaries (busybox `echo`/`ls`) | astra |
| L3 | run unmodified **dynamic** Debian/Ubuntu binary (bundled ld.so+glibc) | astra |
| L4 | Linux VFS + `/proc` `/sys` `/dev` `/etc`; `.deb` base install | sol / claude |
| L5 | threads, `futex`, `clone`, signals (`bash`, a threaded app) | astra |
| L6 | `liblooswin` bridge — Linux apps call the LoOS/Win32 API | sol |
| L7 | GUI: X11/Wayland served on the LoOS compositor; first big target is stock Firefox ESR ([BROWSER.md](BROWSER.md)) | claude |

## 9. Non-goals (v1)

- No emulation of other architectures (x86-64 host only).
- No isolation/sandbox, no per-app Linux namespaces.
- No Linux *kernel modules*; Lin uses the LoOS driver model.
- No requirement that the app be rebuilt, patched, or statically linked.

## Related
- `docs/BTRFS.md` (the FS the Linux view sits on), `prompts/UI-SPEC.md` (the
  compositor X11/Wayland would target), `prompts/BACKEND-SPEC.md` (executive
  services Lin maps onto), `docs/COMPAT-APPS.md` (the corpus model).


---

## How it works today

Linux programs are ordinary processes of LoOS, as Windows programs are of Wine: no virtual machine, no second kernel. The
program's code runs directly on the processor, and LoOS itself answers its system calls, on the processor that made them.
Any number of programs run at the same time beside the desktop, each until it ends.

| Part | Where |
|---|---|
| Who runs where, page tables, traps | `crates/modules/linux/src/engine.rs` |
| Starting programs, what the desktop is told about them | `crates/modules/linux/src/session.rs` |
| Their windows and terminals | `crates/modules/linux/src/windows.rs`, `term.rs` |
| The Linux system interface (host-tested) | `crates/loos-lin/src/sys.rs` and beside it: `sched` (ready queue, waiting, timers), `signal`, `tty` (terminals), `files` (names, links, inotify, FIFOs), `ipc` (locks, System V), `procfs`, `sysio` (poll, epoll), `mem` (address spaces), `loader`, `wayland` |
| Entering ring 3 | `src/kernel/boot/usermode.S`, `crates/kffi/src/user.rs` |

### Processors and the kernel lock

Programs run on every processor, on the boot processor while the desktop has nothing to do. A processor takes the kernel lock
(`crates/kffi/src/klock.rs`), serves what its program trapped for, picks the next thread, and returns to ring 3 without the
lock. [SMP.md](SMP.md) has the rest: the lock's rules, the order threads run in, kernel threads, and what happens when memory
runs out.

Before pages of a process go away or change, the other processors running it are made to leave ring 3 (`Engine::evict`). They
come back in only after the change, with fresh translations. This replaces TLB shootdown for programs.

### Memory

- Files are mapped from one page cache, read on demand in 64 KiB blocks, and shared by every process that uses them. Programs
  and libraries are mapped, not copied: starting a second process of a 200 MB program costs its page tables.
- `fork` is copy-on-write. `vfork` and `posix_spawn` run the child in the parent's memory until it starts its program.
- Touching a mapped page past the end of its file is `SIGBUS`.

### Time

The Linux clock is the processor's time stamp counter with one factor for the life of the system, so programs read it without a
system call (the vDSO). Sleeping takes real time.

### Desktop

Wayland surfaces are windows of the shell. A program started with `LOOS_CONSOLE=1` (Files does this for `*.tty.sh`) gets a
terminal window; it is the master of a pseudo-terminal, so job control, Ctrl+C, resizing and full-screen programs work. From the
console or the desktop's terminal: `loos run linux [VAR=value...] <program> [arguments]`.

What a frame goes through: the program draws into shared memory and commits the area it changed; LoOS copies that area into the
surface (under the kernel lock), puts the surfaces of the window together in the window's own pixels, paints that part of the
screen, and copies it to the screen (these three without the lock, large areas on several processors). Then
`wl_surface.frame` tells the program to draw the next one, at most 60 times a second; a program that needed longer is told at
once. To keep this cheap:

- Only what changed goes through. A viewport of the buffer's own size counts as none, because Firefox always sets one.
- Rows without see-through pixels are known all the way (`Pixels::solid`, `Window::solid`). They are copied, and nothing
  beneath them is drawn, even if the corners of the window are round.
- Windows are told that they are tiled on all sides. Toolkits then draw no shadow and square corners, and the window is opaque:
  for a browser that draws without a GPU this is up to 1.7 times faster. The desktop makes the corners round.
- Keyboard, mouse and serial port report with interrupts (`kernel::irq`). Asking them all the time stalled everything for up to
  50 ms in a virtual machine, where a port access waits for the hypervisor's own drawing.

### Speed

`boot/lin_conform_test.sh bench`, 4 processors in QEMU/KVM on an i7-10610U, on 2026-12-24. "Before" is the best of three runs of the
version that served every call on the boot processor; the host is the same machine's Linux, without a virtual machine.

| | before | now | host |
|---|--:|--:|--:|
| system calls /s, one thread | 39,000 | 267,000 | 3,198,000 |
| system calls /s, all processors | 109,000 | 264,000 | 21,292,000 |
| page faults /s | 33,000 | 398,000 | 332,000 |
| start a dynamic program /s | 13 | 698 | 1,060 |
| fork and exit with 80 MB /s | 295 | 754 | 149 |
| thread create and join /s | 4,200 | 9,100 | 22,000 |
| futex round trips /s | 32,000 | 149,000 | 104,000 |
| Firefox: start to first window | 30.9 s | 5.8 s | |
| VS Code: start to first window | 7.9 s, then stuck | 3.2 s | |

Firefox at 1920x1080 in QEMU, frames per second (`boot/firefox_smooth_test.sh`), measured one after the other on the same
machine while its processor ran at only 0.9 to 1.6 GHz. "Native" is the same Firefox without LoOS or a virtual machine, also
drawing without a GPU:

| | before | now | native |
|---|--:|--:|--:|
| scrolling | 24 | 54 | 59 |
| mouse wheel | did nothing | 59 | 60 |
| typing and moving the mouse | 52 | 55 | 60 |
| 30 moving discs over the whole page | 17 | 28 | 41 |
| a canvas over the whole page | 20 | 42 | 60 |
| 720p video | 42 | 57 | 60 |

With the GPU (`LOOS_GPU=vulkan`), on the same machine at 1.0 to 1.1 GHz, the same test ran at 57 to 59 frames per second in every
row but the discs, which ran at 54 to 56.

One lock for all system calls is what limits "all processors": programs that compute scale (3.4 to 3.9 times on 4 processors), programs
that do nothing but system calls do not.

## What is there, and what is not

`tests/lin/conform.c` checks 83 things ordinary programs rely on: processes, signals with their senders, threads, shared and
robust mutexes, files, links, locks, `inotify`, FIFOs, pipes, Unix and loopback sockets (IPv4 and IPv6), `epoll`, `signalfd`,
`timerfd`, `pidfd`, System V IPC, pseudo-terminals, `/proc`. All pass, as they do on Linux.

Known gaps:

- **A GPU only in a virtual machine** with a 3D virtio GPU ([GPU.md](GPU.md)). On real hardware there is no driver for the graphics chip:
  OpenGL and Vulkan run on the processor there (llvmpipe, lavapipe), which is the frame rate limit of games.
- **No sound** for programs.
- **No sandboxing**: no seccomp, no enforcement by namespaces (see [FLATPAK-SNAP.md](FLATPAK-SNAP.md)). Browsers run with their sandbox off.
- Every file belongs to the desktop user; `chown` is accepted and forgotten. Extended attributes answer `EOPNOTSUPP`. Of the file
  times only the modification time is kept, in seconds.
- Hard links on the RAM file system (`/tmp`) are copies that show the same inode; what is written later through one name does not
  show under the other. FIFOs and socket names do not survive a restart.
- No netlink, `io_uring`, `ptrace`, `mq_*`, `execveat` or `rseq`; `mlock` and scheduling policies are accepted without
  effect (`nice` and processor affinity work).
- IPv6 beyond loopback, and System V message queues.
- `inotify` does not see changes made by the desktop's own Files.

`lin: unimplemented syscalls:` in the log names calls a program asked for in vain.

## Tests

| Script | What it proves |
|---|---|
| `boot/lin_conform_test.sh [bench] [name...]` | the 83 checks, first on this machine's Linux, then on LoOS; or the speed |
| `boot/lin_desktop_test.sh` | KCalc, a GTK dialog and a shell in a terminal at once beside the desktop; typing reaches the shell |
| `boot/lin_app_test.sh <app>` | one real program draws and reacts: `firefox`, `vscode`, `kcalc`, `kwrite`, `win-notepad` (Wine), ... |
| `boot/firefox_smooth_test.sh [phase,...]` | how smoothly Firefox runs: frames per second, frame times and input delay while it scrolls, animates and plays a video at 1920x1080 |
| `LOOS_GPU=1` or `vulkan` before most of these | the same with the host's GPU |
| `boot/lofox_test.sh` | LoFox loads a page over HTTP through LoOS's network and paints it |
| `boot/lin_test.sh` | ring 3 without any libraries, and the `liblooswin` bridge |
| `cargo test -p loos-lin` | the system interface on the host |

A program's system calls: `STRACE=1 boot/lin_app_test.sh <app>` (or `STRACE=46,47`, `STRACE=@name`). While a program runs in the
foreground of a boot test, the log says every 10 seconds where the time went: calls, faults, waiting for the kernel lock, and the
places in programs that compute.

## Wine and games

`tools/wine-runtime.sh` stages the host's Wine with DXVK and vkd3d-proton bundles, Mono and Gecko, registry overrides and CSMT. Wine
uses the kernel's `/dev/ntsync` for fast synchronisation. Games get raw mouse movement and pointer lock
(`zwp_relative_pointer_manager_v1`, `zwp_pointer_constraints_v1`); the desktop's pointer stays where it is meanwhile.

`src/lin/liblooswin.h` is the public ABI for Linux programs that want LoOS windows directly; `src/lin/liblooswin_preload.c` builds the
client library (`tools/lin-preload.sh`).
