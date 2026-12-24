# LoOS — processors and threads

LoOS uses up to 32 processors, for programs and for itself. This page says who runs where, what the rules for shared data
are, and how to measure. The code: `crates/kffi/src/{smp,thread,klock,memory}.rs`, `crates/modules/linux/src/{engine,relief}.rs`,
`crates/loos-lin/src/sched.rs`, `crates/loos-shell/src/{work,bands}.rs`.

## What each processor does

The **boot processor** has the main loop: the desktop, input, and what services do per frame. While that has nothing to do
it runs programs, in slices that end when the desktop wants to go on.

Every **other processor** goes round the same loop (`smp::loos_ap_main`):

1. help with a job somebody split (`smp::parallel`);
2. run a kernel thread that is ready;
3. run programs (`smp::Runner`, which the `linux` module provides);
4. look for work for 30 µs, then sleep until somebody has some (`smp::kick`) or something is due. One sleeper keeps an eye
   on the clock for all.

A processor that waits for the kernel lock to do 2 or 3 leaves that when there is a job to help with, or when somebody else
took the work.

With one processor everything takes turns: threads run between two steps of the main loop.

## The kernel lock

Kernel code runs with **one lock** (`klock`). Whoever is there when it becomes free takes it; who waited 0.1 ms is served
next. "Shared state" below is everything it protects: the file tree, the network, services, processes. It is not recursive
and not taken by interrupt handlers. Processors that should wake up are told once it is free (`smp::wake_later`).

| Who | How long it holds the lock |
|---|---|
| main loop | a step; not while it draws, copies to the screen or sleeps |
| kernel thread | until it sleeps, pauses, or works in `thread::outside` |
| processor with a program | while it serves a system call or fault; not in ring 3, and not while `fsync` waits for the disk |

What takes long and needs nothing shared belongs outside: decryption, checksums, drawing, writing a commit to the disk.
Smaller locks exist where code runs without the kernel lock: the heap, the disk drivers (one lock for all), the glyph cache.

## Kernel threads

`thread::spawn(name, class, work)` returns a `Job`: `take()` its result, `cancel()` it, `stop(ms)` to wait. Dropping a job
cancels it. Classes: `Urgent` (network, sound), `Normal` (somebody waits), `Background`. A thread that waited 100 ms goes
first whatever its class. Threads are cooperative: they are never interrupted, and switch only in `sleep_us`, `pause`,
`moved` and at the end of a step in `inside`.

**The rule:** no reference into shared state may be held across one of these calls.

The shell (`crates/loos-shell`) starts work with `work::start`. That runs *without* the lock and must be `Send`, so that the
compiler refuses to share state by accident; each step that touches files, the network or the backend is a `work::inside`.
In host tests there are no threads and the work is done at once.

| Thread | Module | Class |
|---|---|---|
| `network` | net | urgent; every ms while there are sockets, else every 10 ms |
| `sound` | hda | urgent; every 10 ms |
| `disk` | gui | background; saves the file tree once a second |
| `memory` | linux | background; see below |
| `web page`, `store ...`, `files`, `update ...`, `installer`, `repair` | gui and others | while there is such work |

## One job on many processors

`smp::parallel(n, f)` calls `f(0..n)`; processors with nothing else to do help, and the caller does the rest. It never waits
for a processor that runs a program. The desktop uses it through `bands::rows` for windows, wallpaper, blur, night light
and the copy to the screen, if the area is larger than 64 K pixels. What keeps state while it draws (icons, taskbar, menus)
stays on one processor.

## Programs

Runnable threads stand in one queue, ordered by the processor time they had, weighted: a quarter more per step of `nice`,
and about a third for the program whose window has the focus. A thread that slept comes back at most 6 ms ahead, so
whoever mostly waits is served soon. Of those within 2 ms the one that ran here last goes first. A slice is 4 ms, and only
the program with the focus may interrupt another program's. `sched_setaffinity` binds threads.

Before pages of a process change or go, other processors running it leave ring 3 (`Engine::evict`) and cannot return before
the lock is free.

## Disk writes

A btrfs commit has three parts (`crates/loos-btrfs-ops/src/store.rs`): *prepare* ends the transaction in memory, *write*
needs only the disk, *finish* takes in the result. The first and last hold the kernel lock, the second does not. Until
the finish, blocks on their way are found in memory and the space they replace is not used again. Order on the disk: data and
tree blocks, flush, then each superblock copy with a flush of its own. Whoever writes a lot flushes itself
(`tree::keep_up`).

## Memory

| Free | What happens |
|---|---|
| below 1/8 | cached files nobody maps go, the longest unused first |
| below 1/16 | pages of programs not used since the last look (0.5 s) are compressed, if that halves them |
| below 1/32 | the program with the most memory is ended, and the desktop says so |

Drivers and surfaces keep up to 64 MiB below 4 GiB that programs do not get, and the heap has 8 MiB in reserve that carry
the kernel until room is made.

## Measuring

- `loos threads` on any console: how busy each processor was, kernel threads, who held the kernel lock for how long, and the
  main loop's longest step since the last call. The Task Manager shows the same.
- `boot/lin_conform_test.sh bench`: system calls, faults, threads, scaling. `QEMU_SMP=n` sets the processors.
- `tests/boot/responsive_qemu.py [n]`: the longest desktop step while a page loads and a large file is copied; the limit is
  50 ms. Run it with nothing else on the machine.
- `boot/memory_test.sh`: memory runs out in a 1 GiB machine.
- `smp: workers ok` in the start-up log: every processor answers, splits a job and runs a thread. The conformance test fails
  without it.
- The report every 10 s of `loos.lin=` runs: system calls by time, who held the kernel lock, and the
  time processors waited for it.

## Known limits

- A lock that is handed from thread to thread (`PTHREAD_PRIO_INHERIT`) is slow while every processor is busy: each hand-over
  waits for a time slice. `pi_mutex` of the conformance test can then need more than its 4 seconds.
- One lock: many processors in system calls at once still wait for each other.
- Reading files from the disk, and ending a program with a lot of memory, hold the lock (about 100 ms for 700 MB).
- Disks and network cards are polled, not interrupt driven.
- The interpreter for Apple Silicon programs holds the lock while it runs.
- Only xAPIC mode; a machine that locks x2APIC mode on runs on one processor.
