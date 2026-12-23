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
LoOS kernel, presenting through Wayland `wl_shm`. Two kernel pieces make Mesa's driver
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

## Implementation status (crate `crates/loos-lin`, host-tested)

| Milestone | State |
|---|---|
| L0 ELF loader | `loader.rs`/`elf.rs`: ET_EXEC/ET_DYN, PT_INTERP, PT_PHDR/TLS/GNU_STACK, `#!` (4 levels), full bounds validation, Linux-exact stack + auxv (AT_PHDR/BASE/ENTRY/RANDOM/PLATFORM/EXECFN/...), growable stack, brk |
| L1 syscalls | `sys.rs`: ~120 x86-64 numbers: file I/O (+ `/dev`, generated `/proc`), stat/statx, mmap/mremap/munmap/mprotect/brk, pipes, dup/fcntl/poll, getdents64, time, uname/sysinfo/prlimit, getrandom, errno convention |
| L2 static binaries | hand-assembled static ELF runs entry→`write`→`exit_group` through loader+syscalls (test interpreter) |
| L3 dynamic | host's unmodified `ld-linux`/`libc.so.6`/`/usr/bin/true` load: entry in interp, AT_BASE, libc `mmap`ed from a real fd with exact bytes, glibc startup probes (`arch_prctl`, `set_tid_address`, `rseq`→ENOSYS) |
| L5 threads/signals | `clone`/`clone3` (thread + fork), `futex` (WAIT/WAKE/REQUEUE/CMP_REQUEUE/WAKE_OP/BITSET, timeouts), `futex_waitv`/`futex_wake`/`futex_wait` (fsync-style many-object waits), `exit` clears tid + wakes joiners, `wait4`, `execve`, signals: `rt_sigaction/procmask/sigaltstack/kill/tgkill`, Linux `rt_sigframe`, `rt_sigreturn`, EINTR, default actions |
| L6 bridge | `bridge.rs`: syscalls `0x4C4F0000+n` drive `loos-win32k` (create/show/draw/text/events/destroy) |
| Wine/games | `tools/wine-runtime.sh` stages host Wine + DXVK/vkd3d-proton bundles, Mono/Gecko, Registry overrides and CSMT; the Linux layer supplies `openat2`, `madvise`/`mincore`, `membarrier`, `getcpu`, `sched_setaffinity`, `sendfile`, `copy_file_range`, `preadv`/`pwritev`, `clone3` and a real `/dev/ntsync` device (events, mutexes, semaphores, `WAIT_ANY`/`WAIT_ALL`) so Wine uses kernel fast sync instead of its wineserver |
| Linux GUI apps | `src/lin/liblooswin.h` public bridge ABI; `crates/loos-lin/src/wayland.rs` implements the tested registry/xdg-shell wire core; standard app launch still requires the socket/ancillary-fd compositor transport |

Also: `MAP_SHARED` (shared buffers survive fork), `CLONE_VM` without `CLONE_THREAD` (vfork/posix_spawn) aliases parent memory until `execve`, and AF_UNIX/AF_INET(loopback) stream sockets (`socket/bind/listen/connect/accept4/socketpair/shutdown/getsockname`).
`crates/loos-lin::vfs::VfsLinFs` now adapts the native `MountManager` to `LinFs`, so persistent Linux paths can use the mounted LoOS filesystem. The adapter delegates stat/read/write/create/truncate/mkdir/remove/rename/list/readlink/symlink and maps VFS errors to Linux errno. `crates/dpkg::archive` safely unpacks uncompressed `data.tar` members without running maintainer scripts; compressed payloads wait for the offline decoder wiring. Generated `/proc` and `/dev` entries continue to be supplied by `LinSystem`.

The first Linux corpus case is recorded in `tests/lin/corpus.json` and can be
run with `python3 tests/lin/run_corpus.py`; it boots the ring-3 `lbox` test and
requires QEMU and the kernel build inputs.

`src/lin/liblooswin_preload.c` builds `liblooswin.so`, a syscall-only bridge
client for unmodified Linux processes. Use `tools/lin-preload.sh` to emit the
`LD_PRELOAD` assignment after the host build; it has no host-network or GUI
fallback when run outside LoOS.

`tools/lin-rootfs-pack.py` provides the L4 rootfs boundary: deterministic USTAR
packing and safe uncompressed `.deb` `data.tar` extraction. It rejects absolute
and parent-traversing paths, device nodes, and compressed archives, and never
runs maintainer scripts.

Wayland support is now split at a real protocol boundary: Lin exposes the
synthetic `/run/user/1000/wayland-0` AF_UNIX endpoint, handles `sendmsg`/
`recvmsg` `SCM_RIGHTS`, imports `memfd_create` + `wl_shm` buffers, and exposes
committed frames to Win32k for framebuffer composition. Wine and DXVK games get
`zwp_relative_pointer_manager_v1` (raw relative motion) and
`zwp_pointer_constraints_v1` (pointer lock/confine) — when a game locks the
pointer, the desktop cursor stays put and PS/2 deltas go to the window as
`relative_motion`. The protocol core is covered by
`crates/loos-lin/tests/wayland.rs`; an unmodified egui/winit app still requires
an end-to-end QEMU run to validate its full dependency set.

### Frame presentation: what actually limited the frame rate

A Linux program's window reaches the screen through `Lin::show` (`crates/modules/linux/src/session.rs`), which
renders the shell's damaged rectangle into the video backbuffer and then calls `gui_present_rect`.
Two things kept every GUI program — Wine games included — at ~8–14 fps regardless of how many CPUs
it had:

1. The console panel (`show_console`, shown while a program has no window yet) was only toggled with
   F12, so a test or a session launched without the desktop composited the **whole screen** every
   frame (`render_all` + `gui_present`) instead of the damaged rectangle. The panel now goes away
   when the program's first window appears, as `show_console`'s contract says.
2. `video_present` pushed every rectangle through a `loos_compositor` surface (`commit` copy in,
   `compose` copy out) although the Linux desktop is a single opaque full-screen surface. It is now
   one masked row copy (in the module `linux`).

The idle path also reset `last_present_us` to zero to flush a throttled frame, which defeated the
console's own 4 Hz repaint limit and repainted the full screen ~12 times a second during Wine's
boot. `Lin::show_inner(force)` now skips only the 60 Hz throttle, not the console rate limit.

Measured with Chocolate Doom + Freedoom (320×200 window, `-timedemo demo1` / normal play, 4 vCPUs,
1600×1200 scan-out):

| | before | after |
|---|---:|---:|
| present per frame | ~60 ms (render 51, blit 9.5) | 2.7 ms (render 2.5, blit 0.2) |
| Doom `-timedemo` (uncapped) | ~14 fps | ~65 fps |
| Doom gameplay (35 fps cap) | ~8.5 fps | ~28 fps |

Limits: file-backed `MAP_SHARED` is not written back; AF_INET datagrams use the attached LoOS stack after `LinSystem::attach_net`/`poll_net`, while stream sockets and non-loopback operation without an attached stack fail (`EPROTONOSUPPORT`/`ENETUNREACH`); no vDSO yet.
**Not yet wired to the kernel entry** (`src/kernel/boot`): the `syscall` path for Linux
threads must call `LinSystem::syscall` and the user-mode switch must honour `Sys` results.


## Kernel integration (ring 3) — done

`./boot/lin_test.sh` boots LoOS in QEMU and runs `tests/lin/lbox.c` (a freestanding static x86-64 ELF) from a tar initrd
in **ring 3** on the real kernel: `write/open/read/getdents64`, `brk/mmap/munmap`, demand stack growth via #PF, `fork` + pipe + `wait4`,
`MAP_SHARED` across fork, signal handler + `rt_sigreturn`, `socketpair`, `nanosleep`, `fork`+`execve`, SSE math, `liblooswin` window calls.

| Piece | Where |
|---|---|
| GDT: user data `0x18`, user code64 `0x20`, TSS moved to `0x28`; `TSS.rsp0` = trap stack | `entry.S`, `bugcheck.c` |
| `SYSCALL`/`SYSRET` MSRs, SSE enable (CR0/CR4), per-CPU block via `swapgs` | `user.c`, `usermode.S` |
| `run_user(frame)`: loads a full register frame + FPU state, switches CR3, `iretq`; returns on SYSCALL or ring-3 exception | `usermode.S` |
| Exceptions from ring 3 diverted before `ktrap` (no bugcheck): #PF resolved by stack growth, else SIGSEGV/SIGILL/SIGFPE/... | `trap.S`, `lin.rs` |
| User page tables built from the model: backing pages are page-aligned (`PageBuf`), so the CPU maps the very bytes `LinSystem` reads/writes; PML4[511] (kernel image) is shared, everything else is user-only. Rebuilt when `UserMem::version` changes | `lin.rs`, `mem.rs` |
| Run loop: round-robin over runnable threads, signals delivered before resume, virtual clock follows `time_us`, deadlock detection | `crates/modules/linux/src/session.rs` |
| Boot: `loos.lin=/bin/prog,arg1,arg2` + module `initrd=<ustar tar>` becomes the root fs (`MemFs::load_tar`) | `crates/modules/linux/src/lib.rs` |

Limits: user scheduling stays on the BSP (the APIC slice timer preempts code that never traps; application processors
are brought online but parked), console is the serial port,
stdin is EOF, root fs is the initrd (a btrfs-backed `LinFs` still needs a btrfs write adapter), file-backed `MAP_SHARED` writes back on
`msync`/`munmap`/exit. Real busybox/bash binaries were not available offline on the build host; they only need the same syscalls
(drop them into the tar).

### Firefox: Wayland frame-callback vsync (open bug)

With `widget.wayland.vsync.enabled=true` (Firefox's default) the window and toolbar draw but web content never
paints. Answering pending `wl_surface.frame` callbacks on a 60 Hz tick did not change this, so the stall is not just a
missing vblank. Until it is found, `tests/lin/firefox-prefs.js` (installed as a Firefox default pref by
`boot/lin_app_test.sh`) makes Firefox use its timer vsync, and pages render normally.
