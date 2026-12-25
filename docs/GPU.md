# 3D graphics

In a virtual machine with a 3D virtio GPU, programs on LoOS draw with the host's graphics chip: OpenGL 4.3 and OpenGL ES 3.2 through
Mesa's `virgl`, Vulkan 1.4 through Mesa's `venus`, and Direct3D of Windows programs through Wine and DXVK on top of Vulkan. These are the
unmodified drivers of a Linux distribution. 32-bit Windows programs use them as well: Wine passes their calls on to the 64-bit driver
(`boot/win32_3d_test.sh` draws with Direct3D 9, 11 and OpenGL from one). `boot/run-desktop.sh` turns it on by itself if this machine has a graphics chip and
QEMU has `virtio-vga-gl` (`LOOS_GPU=0`: off).

There is **no driver for real graphics chips**. On real hardware everything is drawn by the processor, as before.

## The parts

| Part | Where | What it does |
|---|---|---|
| Transport | `crates/loos-drivers/src/virtio_gpu.rs` | the control queue: messages to the host, many at a time; which of them are done (fences) |
| Module | `crates/modules/virtio-gpu` | offers the GPU to others (`kernel::services::GPU`) and shows the screen |
| Device for programs | `crates/loos-lin/src/drm.rs` | `/dev/dri/renderD128` with the interface of Linux's `virtio_gpu` driver: buffers, contexts, fences, dma-buf, sync files |
| Windows | `crates/loos-lin/src/wayland.rs` | `zwp_linux_dmabuf_v1`: programs show GPU buffers |

A buffer's pages are ordinary pages of LoOS's memory (textures, with a copy at the host) or the host's memory, seen through a window of
the device (Vulkan). Programs map either.

Somebody who waits for the GPU is woken by whoever looks at the queue next: every system call does, and the clock every 100 us while
somebody waits.

In QEMU, give the device `ioeventfd=on` (`-device virtio-vga-gl,ioeventfd=on,...`), as the scripts in `boot/` do. It is off by default for
this device, and then the processor that hands work to the GPU stands still until QEMU has done it, with the kernel lock held.

## The screen

The screen is a picture on the GPU. A frame is put together there:

1. What the desktop drew into its own memory is uploaded into a second picture, and copied onto the screen.
2. Pictures of programs are copied onto the screen. They never leave the GPU.
3. The desktop's picture is drawn over them once more, blended.

For step 3 the desktop leaves *holes*: pixels that are 0, alpha included, where a program's picture is (`WF_HOLES`, `GpuPiece`). Whatever
is drawn there afterwards, the pointer, a menu, the round corners of the window, is blended onto nothing and so becomes premultiplied
(`draw::blend`). A frame in which only a program's picture changed costs the desktop no drawing at all.

With night light or a dimmed screen the desktop needs the pixels itself: pictures are then brought back from the host (about 10 ms for a
large window), as they are if a program puts the picture somewhere else than at the start of its buffer.

If the kernel crashes, it resets the device, and the screen is the firmware's again.

## Tests

- `cargo test -p loos-drivers virtio_gpu`, `cargo test -p loos-lin --test drm`: transport and device against a host made of memory.
- `LOOS_GPU=1` (OpenGL) or `LOOS_GPU=vulkan` with `boot/lin_app_test.sh <app>` and `boot/firefox_smooth_test.sh`.
- QEMU's `screendump` cannot see a GPU's screen. With `loos.gpushot` LoOS keeps a copy in memory, which
  `boot/tools/gpu_shot.sh` fetches.

## What is missing

- Drivers for real graphics chips.
- Explicit synchronisation (`wp_linux_drm_syncobj`), timeline semaphores between processes, video decoding on the GPU.
- Previews of windows on the taskbar are black where a program's GPU picture is.
