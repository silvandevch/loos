# LoOS — SMP bring-up

The stage-0 kernel brings application processors all the way up and gives each one its own
scheduler state. Bring-up happens before `loos.lin`/`loos.gui`/`loos.win`, so compat sessions see
the APs.

**Stage 2 is live:** Linux threads of the main (game) process run on the APs. The BSP remains the
only owner of `LinSystem`; APs only execute ring 3 and hand traps back through a mailbox. Child
processes stay on the BSP for now, so cross-process wait/exit is serialized. `sched_getaffinity`,
`/proc/cpuinfo` and `/sys/devices/system/cpu/online` report the online CPUs, so Mesa/lavapipe and
DXVK create their worker threads and those threads actually run in parallel.

## What is in place

| Piece | Where | State |
|---|---|---|
| AP trampoline + INIT-SIPI-SIPI | `crates/khal/src/ap_tramp.S`, `src/kernel/boot/smp.c` | works |
| Per-CPU GDT/TSS | `src/kernel/boot/cpu.c` | each AP gets its own TSS descriptor at `0x28`, ring-3 `rsp0` and IST stacks |
| Per-CPU IDT load | `src/kernel/boot/bugcheck.c` `trap_load_idt()` | shared gates, per-CPU IST stacks |
| Per-CPU `ucpu` block | `cpu.c`, `usermode.S` | GS base, kernel CR3, ring-3 trap stack, LAPIC EOI pointer |
| Local APIC enable | `cpu.c` | APIC id, spurious vector, timer masked |
| IPI vector `0x21` | `usermode.S` `kipi_stub`, `smp_wake_aps()` | all-excluding-self fixed IPI, EOI via the per-CPU block |
| Per-CPU run queues | `crates/kffi/src/smp.rs` | 32 fixed tasks per CPU, no allocation |
| AP scheduler | `crates/kffi/src/smp.rs` `loos_ap_main` | drains the queue; idles with `pause` |
| Boot proof | `crates/kffi/src/smp.rs` | one task per AP, checks all ran |

Enable it in a test run with `QEMU_SMP=4` (the scripts default to 1):

```bash
QEMU_SMP=4 boot/lin_test.sh /tmp/opencode/smp-boot
```

Expected serial lines:

```text
ACPI: RSDP ..., MADT lists 4 CPUs
SMP: AP 1 up (apic 0x0000000000000001)
SMP: AP 2 up (apic 0x0000000000000002)
SMP: AP 3 up (apic 0x0000000000000003)
SMP: 4 CPUs online
smp: workers ok
```

## Stage 2: Linux threads on the APs

- `lin_ap_worker` (`crates/modules/linux/src/session.rs`) requests a thread, runs `run_user`, and submits the
  resulting `UFrame` back to the BSP. FS/GS, CR3, the vDSO time page and the per-CPU slice timer
  travel with the mailbox.
- `Lin::service_aps` runs on the BSP at the top of the session loop. It picks a runnable main-process
  thread, fills an AP frame, and on `AP_TRAP` runs the syscall/fault handling and either resumes the
  thread or leaves it blocked.
- `lin_ap_worker` runs only threads whose pid is the session's main pid (Wine's game threads, DXVK,
  lavapipe). Child processes and wineserver stay on the BSP.
- `sched_getaffinity`, `/proc/cpuinfo` and `/sys/devices/system/cpu/{online,present,possible}` report
  the APs, so Mesa's `sysconf`/DXVK thread-pool sizing sees the real machine.
- The per-CPU LAPIC timer is armed on each AP (`user_timer_arm_cpu`), so a ring-3 thread on an AP is
  still preempted every 4 ms.

## Remaining

1. Cross-process AP scheduling: child processes are BSP-only until the process table is safe while
   the BSP is inside another syscall.
2. TLB-shootdown IPIs: a page-table change on one CPU must invalidate stale translations on the
   others.
3. Move AP idle from `pause` to `cli; hlt` with an IPI-visible wake flag.
4. Reserve the BSP for syscall service/children when all APs are busy (currently the BSP may take a
   main-process slice while AP traps wait).

## Measured

`vkcube` (lavapipe, Wayland, software Vulkan, 500×500 window) on the same image:

| QEMU CPUs | Linux CPUs visible | vkcube |
|---:|---:|---:|
| 1 | 1 | ~33 fps |
| 4 | 4 | ~53 fps |

Software rasterization is smooth at this size now; a real 3D title still needs the GPU path
(virtio-gpu/Venus or passthrough). The 12.5/15.5 fps this table used to show were dominated by the
presentation path, not by SMP or lavapipe — see the frame-presentation note in
`docs/LINUX-COMPAT.md`.
