# LoOS — Vulkan

LoOS runs Vulkan **alongside** OpenGL, not instead of it. There are two Vulkan paths, and
they serve different guests:

| Path | Guest | Where |
|---|---|---|
| **Native software Vulkan 1.4** | PE programs run by `loos-winrt` (the same runtime that provides the OpenGL 1.x subset in `crates/loos-winrt/src/gl.rs`) | `crates/loos-winrt/src/vk.rs` + `spirv.rs` |
| **Host Vulkan via Wine** | real Windows games/apps on the Linux layer: Wine's loader finds Mesa (`radv`/`nvk`/`lavapipe` on QEMU) and DXVK/vkd3d-proton translate D3D onto it | `tools/wine-runtime.sh` (already the main path, see [COMPAT-APPS.md](COMPAT-APPS.md)) |

OpenGL stays as-is: `opengl32`/`glu32`/`wgl` imports in `gl.rs` are untouched.

## Native Vulkan (loos-winrt)

A Vulkan 1.4 device implemented in Rust `#![forbid(unsafe_code)]`, mirroring the OpenGL
subset's architecture: PE imports (`vulkan-1.dll`, plus anything resolved through
`vkGetInstanceProcAddr`/`vkGetDeviceProcAddr`/`GetProcAddress`) trap into
`Process::vk_syscall`, object tables live in `Process::vk`, and finished frames are copied
into the window's client bitmap by `Win32k::present_pixels` — the same present path
`SwapBuffers` uses. Console-subsystem processes get the same device with presentation
skipped (offscreen rendering still works).

### Version

The device reports the newest Vulkan revision at the time of writing —
**1.4.371** (`VK_MAKE_API_VERSION(0, 1, 4, 371)`, Khronos, December 2026) — from
`vkEnumerateInstanceVersion`, `VkApplicationInfo`-style queries and
`VkPhysicalDeviceProperties.apiVersion`, and negotiates 1.1–1.4 features through
`VkPhysicalDeviceFeatures2` pNext chains (`Vulkan11/12/13/14Features`,
`Synchronization2Features`, `DynamicRenderingFeatures`, `Maintenance4/5Features`,
`ShaderDrawParametersFeatures`). Core 1.3/1.4 surface that is actually implemented:

- **Dynamic rendering** (`vkCmdBeginRendering`, pipelines created with
  `renderPass == VK_NULL_HANDLE`) in addition to classic render passes.
- **Synchronization2**: `vkQueueSubmit2`, `vkCmdPipelineBarrier2`, timeline semaphores
  (`vkGetSemaphoreCounterValue`, `vkSignalSemaphore`, `vkWaitSemaphores`).
- **Maintenance4/5** feature bits and `vkGetDeviceMemoryRequirements(2)`.
- **Draw parameters/indirect count**: `vkCmdDrawIndirectCount`, `vkCmdDrawIndirect` /
  `vkCmdDrawIndexedIndirect`.

Instance extensions: `VK_KHR_surface`, `VK_KHR_win32_surface`,
`VK_KHR_get_physical_device_properties2`, `VK_KHR_portability_enumeration`,
`VK_EXT_debug_utils`. Device extensions: `VK_KHR_swapchain`,
`VK_KHR_synchronization2`, `VK_KHR_dynamic_rendering`, `VK_KHR_maintenance4`,
`VK_KHR_maintenance5`, `VK_KHR_external_memory/semaphore/fence`,
`VK_KHR_sampler_ycbcr_conversion`, `VK_EXT_vertex_attribute_divisor`,
`VK_KHR_cooperative_matrix` (+NV), `VK_KHR_acceleration_structure`,
`VK_KHR_ray_tracing_pipeline`, `VK_KHR_ray_query`,
`VK_KHR_deferred_host_operations`, `VK_EXT_mesh_shader`, `VK_KHR_video_queue`,
`VK_KHR_video_decode_queue` (enabling any other extension name fails with
`VK_ERROR_EXTENSION_NOT_PRESENT`, as it should).

### Execution model

One graphics/compute/transfer queue family, executed **synchronously at submit**:
command buffers are recorded as compact command lists (`Cmd` in `vk.rs`), replayed in
order by `vkQueueSubmit`/`vkQueueSubmit2`, and fences/semaphores signal immediately —
waits never block (a zero-timeout fence wait on an unsignaled fence still returns
`VK_NOT_READY` until the submit that signals it). Barriers are accepted and are no-ops:
the single queue already orders everything.

Shaders are real SPIR-V. `spirv.rs` is a small SSA interpreter (scalar/vector/matrix
arithmetic, access chains with the module's Offset/ArrayStride/MatrixStride decorations,
structured control flow with `OpPhi`, function calls, push constants and
uniform/storage-buffer descriptors) that runs one invocation at a time — per vertex in
the vertex stage, per pixel in the fragment stage, per thread for compute dispatch
(storage-buffer writes are written back after the draw/dispatch). If a shader uses an
opcode outside the interpreter's set, the draw falls back to fixed attribute passthrough
(location 0 → position, location 1 → colour) instead of failing.

Performance work in the interpreter (it is still an interpreter — no JIT — so it is
not competitive with Mesa's LLVM-JIT lavapipe on raw throughput): SSA values use inline
small-vector storage (no heap allocation per operand/result for ≤4 scalars), the
register file is a module-wide id-indexed array cleared per activation instead of
per-activation maps, global backing storage is likewise id-indexed (no per-invocation
map rebuilds), type layouts (sizes/aligns/member offsets/array strides) are
precomputed at module parse, access-chain constant prefixes, arithmetic result kinds
and branch targets are predecoded per instruction, loads avoid whole-buffer clones,
and the per-invocation context moves (rather than clones) its descriptor/texture/phys
maps into the execution environment, shared as `Rc` maps built once per draw.
Vertex/fragment/compute invocations within a draw also reuse a `Scratch` (register
storage + global backing buffers) instead of reallocating per invocation, and the
rasterizer reads shader outputs clone-free from the borrowed backing bytes.

Rasterisation is the fast path: `f32` (the OpenGL subset is `f64`), homogeneous
Sutherland–Hodgman clipping with perspective-correct attribute interpolation
(attributes are carried premultiplied by `1/w`), edge-function triangle coverage
per **multisample position** (1/2/4/8/16-sample attachments rasterise per-sample and
resolve by averaging at subpass end), span-clipped to the render area/scissor,
combined **depth + stencil** testing with the full stencil-op state machine
(fail/depth-fail/pass ops, compare/write masks, per-face references, dynamic
`vkCmdSetStencil*` state), **multiple colour attachments** (fragment outputs by
location), **multiple subpasses** (`vkCmdNextSubpass` carries attachments into the
next subpass with resolves between them), sRGB encoding for `*_SRGB` attachments,
and **`gl_FragDepth`** applied to the depth test. Buffers
and images live in one host allocation each; `vkMapMemory` returns a genuine guest
mapping whose contents sync back on unmap/flush/submit and out on invalidate, so
persistently mapped buffers work with no copies in the common case.

**Textures are real**: sampled images (combined and separate sampler/texture),
storage images (`OpImageWrite`, texel pointers), texel buffers, mip levels
(filtering incl. trilinear), nearest/linear filtering, repeat/mirror/clamp/border
addressing, cube face selection, `texelFetch`, gather, and the `OpImageQuery*` family
are executed by the SPIR-V interpreter against the descriptor-bound images.

**Geometry and tessellation shaders run**: geometry shaders execute per input
primitive (points/lines/triangles and adjacency forms, multi-invocation, `EmitVertex`/
`EndPrimitive` snapshots become the output primitives — including per-vertex array
outputs such as `gl_out[]`, whose emitted element is snapshot per vertex), and
tessellation runs the control shader for levels and the evaluation shader per
generated domain vertex (triangles/quads/isolines grids). **Unequal outer/inner
levels** are honoured exactly: the triangular lattice is refined at the LCM of the
per-edge division counts, so each edge carries precisely its outer divisions.

**Derivatives are analytic**: the rasterizer computes perspective-correct varying
gradients per triangle and feeds them through the interpreter (`OpDPdx/DPdy/Fwidth`
family, propagated through float arithmetic), which also drives **implicit LOD**
selection for `texture()` calls. **Wide lines** (state-set or dynamic width, up to
the advertised range) rasterise by distance-to-segment coverage, and **large
points** (`gl_PointSize`) stamp their full square footprint.

**Sparse and external memory**: images/buffers are always fully resident, so sparse
bindings (`vkBindImageMemorySparse`, `vkQueueBindSparse`) are accepted no-ops and
`vkGetImageSparseMemoryRequirements` reports per-level requirements. External
sharing is **real within a session**: `vkGetMemory/Semaphore/FenceFdKHR` export a
token registered in the window-system session (`Win32k`), and another guest process
imports the *same* backing bytes / sync state — memory via a
`VkImportMemoryFdInfoKHR` pNext on `vkAllocateMemory`, semaphores/fences via
`vkImportSemaphore/FenceFdKHR` into the pre-created handle named in the info — so
writes are visible across processes (verified by a two-process test). Export requires a
Win32k session (the normal GUI path); console-only processes without one get
`VK_ERROR_FEATURE_NOT_PRESENT`. Also advertised/implemented:
`VK_EXT_vertex_attribute_divisor` (per-binding divisors), `VK_KHR_sampler_ycbcr_conversion`
(objects accepted; sampling treats images as plain RGBA), `VK_EXT_debug_utils`
(messenger + label no-ops), and the `*MemoryRequirements2` entry points.

**Fractional tessellation spacing** (even and odd) follows the spec subdivision:
effective levels round up to even/odd, edges carry `n−2` equal long segments plus two
symmetric short segments whose length shrinks as the level rises — so fractional
levels animate smoothly instead of popping. **Quad domains honour inner levels**
exactly via tensor grids over the union of outer-edge and inner-line fractions;
triangular domains likewise place inner lines at the fractional inner level.
Point mode emits points instead of lines/triangles.

**Physical storage buffers** (`bufferDeviceAddress` feature): `vkGetBufferDeviceAddress`
returns stable per-buffer device addresses, and shaders dereference them through
`OpConvertUToPtr`/`OpPtrCastToGeneric` against the actual buffer backing (pointer
values carried in variables keep their identity in the interpreter).

**Cooperative matrices** (`VK_KHR_cooperative_matrix` / `VK_NV_cooperative_matrix`):
`OpTypeCooperativeMatrixNV/KHR` with load/store/MulAdd executed as dense row-major
matrix math in the interpreter (subgroup scope executes as ordinary per-invocation
dense matrices — numerically identical results, no tensor-core speed).

**Ray tracing**: acceleration structures are built from guest buffers at submit time
(`vkCmdBuildAccelerationStructuresKHR` — BLAS triangles/AABBs and TLAS instances with
per-instance transforms, custom indices, masks and SBT offsets; geometry is flattened
to world space). **Ray query** (`VK_KHR_ray_query`) executes the full candidate
machinery: opaque triangles auto-confirm inside `OpRayQueryProceedKHR`, non-opaque
candidates are returned for `OpRayQueryConfirmIntersectionKHR`, AABB candidates via
`OpRayQueryGenerateIntersectionKHR`, with all `OpRayQueryGetIntersection*` accessors.
**Ray tracing pipelines** (`VK_KHR_ray_tracing_pipeline`) execute `OpTraceRayKHR` per
launch pixel: raygen/miss/closest-hit/callable shaders run with payload snapshots
passed between stages, any-hit shaders can drop candidates via
`OpIgnoreIntersectionKHR`, SBT records are read from guest buffers using the handles
our `vkGetRayTracingShaderGroupHandlesKHR` writes, and `vkCmdTraceRaysIndirectKHR`
reads launch dimensions from a buffer. Procedural (intersection-shader) hits are the
one partial area: intersection shaders run, but their reported `t` is not yet fed back
as a generated hit in pipeline traces.

**Mesh shading** (`VK_EXT_mesh_shader`): task shaders (`OpEmitMeshTasksEXT` launch
counts and payload) and mesh shaders produce vertices/primitives that are rasterised
like geometry-shader output, including `gl_CullPrimitiveEXT` culling; direct,
indirect and indirect-count draws are supported.

**Video** (`VK_KHR_video_decode_queue`): session/pipeline objects and the coding
command lifecycle (`vkCmdBeginVideoCodingKHR` … `vkQueueSubmitKHR`) are accepted so
apps can create and submit through the API, but **no bitstream is decoded** —
capability/format queries return zeros, so no codec profile is claimed. Treat video
as lifecycle-compatible only.

### What's covered / not covered

Covered: instances/devices/queues, Win32 surfaces and swapchains
(`vkCreateWin32SurfaceKHR`, acquire/present, `B8G8R8A8_SRGB` first format, FIFO/mailbox/
immediate), buffers/images/views/memory (host-visible type 1 + device-local type 0,
mip levels, array layers, multisampled images), render passes with **multiple
subpasses and colour attachments**, framebuffers, dynamic rendering (incl. depth
resolve), graphics/compute/geometry/tessellation pipelines, descriptor sets
(uniform/storage buffers, sampled/storage images, texel buffers, separate textures
and samplers), push constants, draw/draw-indexed/indirect/indirect-count/dispatch (incl.
primitive restart), atomics, workgroup shared memory + barriers,
buffer↔image copies (mip-level/array-layer addressing, sample-aware strides),
fills, clears, queries (timestamps),
events, fences, binary + timeline semaphores, secondary command buffers via
`vkCmdExecuteCommands`, MSAA rasterisation + resolve, stencil operations,
`gl_FragDepth`, fractional tessellation spacing, quad inner levels, physical
storage buffers, cooperative matrices, ray query + ray tracing pipelines
(BLAS/TLAS build, SBT, payloads, procedural AABB hits), mesh shading (task+mesh, indirect), cross-process
external memory/semaphore/fence sharing, video object lifecycle (no decode).

Not covered — this is a software implementation of the core 1.4 rendering surface,
**not** a Khronos-conformance-certified driver. Certification is a process, not a
feature: it requires running the full Khronos CTS (thousands of tests across every
extension and edge case) against the driver and submitting results to Khronos; our
guest-ABI tests exercise the paths above but are not the CTS, and no CTS claim is
made. Remaining gaps beyond the advertised set: ray tracing extras (motion blur,
opacity micromaps), video
bitstream decoding (lifecycle only), extensions beyond the advertised list
(fragment density/shading-rate maps, multiview, conditional rendering, transform
feedback, descriptor buffering/indexing beyond the core model), and protected
memory.
Unknown extension requests fail cleanly with `VK_ERROR_EXTENSION_NOT_PRESENT` and
unsupported feature bits stay 0, so well-behaved apps fall back instead of crashing.

### Tests

- `crates/loos-winrt/tests/vk.rs` — full guest-ABI runs: version/extensions discovery,
  surface+swapchain over a real `Win32k` window, a SPIR-V triangle (`tests/win/shaders/
  tri.vert|frag`, compiled with `glslc`) with an identity MVP push constant, presented
  and pixel-checked (triangle interior vs sRGB clear colour), buffer-copy readback,
  texture sampling (2×2 texture, NEAREST/CLAMP, all four texels verified), a two-subpass
  MSAA render pass (resolve blending on the diagonal, stencil REPLACE→EQUAL gating the
  second subpass, `gl_FragDepth` verified via depth readback), a geometry shader
  expanding a point into a triangle, a 2× tessellated patch with barycentric
  interpolation, analytic derivatives + implicit-LOD mip selection, wide lines,
  large points, per-vertex GS array colours, instance divisors, unequal tessellation
  levels (1,3,2), fractional-even spacing + quad inner levels, sparse/external/
  debug-utils entry points, cooperative-matrix multiply-accumulate, physical
  storage-buffer dereference, ray query (t/barycentric readback), a trace-rays
  pipeline (closest-hit and miss payloads), task+mesh shading, two-process external
  memory/semaphore sharing, and the video object lifecycle. Unit tests in
  `vk.rs` pin the fractional-spacing subdivision formulas.
- `crates/loos-winrt/tests/rt_proc.rs` — procedural geometry in a trace-rays pipeline,
  run straight on the SPIR-V interpreter: an intersection shader (`tests/win/shaders/
  proc.rint`) reports three hits out of order, any-hit ignores one by hit kind at report
  time, and closest-hit must see the nearest survivor's `gl_HitTEXT`, `gl_HitKindEXT`
  and `hitAttributeEXT` value. Each accepted `reportIntersectionEXT` narrows tmax;
  any-hit's verdict is the call's return value; a box with no intersection shader
  yields no hit.
- `tests/win/vktest.c` (+ checked-in `vktest.exe`, built like the other `tests/win/*.exe`:
  `x86_64-w64-mingw32-gcc -O2 -nostdlib -Wl,-e,start -o vktest.exe vktest.c -lkernel32 -luser32 -lgdi32`) —
  the same triangle as a real PE program using the loader pattern
  (`LoadLibraryA("vulkan-1.dll")` + `GetProcAddress`), the direct analogue of `gltest.c`.

Run the Rust test with:

```bash
cargo test -p loos-winrt --test vk
```

#### Two-VM comparison against real Mesa

`tests/win/vkcmp.c` is one C program (Vulkan loaded dynamically) built twice:
as a `-nostdlib` PE for LoOS and as a Linux binary for a minimal real-Linux VM.
It prints normalised `VKTEST nn name value` lines; spec-variable fields (exact
heap sizes, device names, timestamps) are bucketed so the two runs are directly
comparable. The Linux side boots the host kernel with a tiny initramfs carrying
the host's real `libvulkan` loader + Mesa lavapipe ICD; the LoOS side boots the
normal BIOS image with the PE in the `winroot` module (`loos.gui=vkcmp.exe`).

```bash
boot/vkcmp_linuxvm.sh /tmp/opencode/linux-vkcmp   # oracle: extracted VKTEST lines
boot/vkcmp_test.sh     /tmp/opencode/loos-vkcmp   # LoOS: extracted VKTEST lines
python3 tests/win/vkcmp_compare.py \
    /tmp/opencode/linux-vkcmp/vkcmp_linuxvm.txt \
    /tmp/opencode/loos-vkcmp/vkcmp_loos.txt
```

80 checks run: API/memory discovery, mapping, clears, triangles, push
constants, compute, texturing, `gl_FragDepth`, derivatives, wide lines, large
points, MSAA resolve, ray query, physical buffer dereference, buffer copy/fill,
indexed/instanced draws, geometry shaders, tessellation, depth ordering,
stencil replace/equal, alpha blending, dynamic scissor, dynamic rendering,
secondary command buffers, timeline semaphores, fence status, timestamp
queries, uniform buffers, multiple render targets, storage images, vertex
buffer offsets and triangle strips, `vkQueueSubmit2` timeline chains, indirect
and indirect-count draws, command-buffer events, dynamic viewport offsets,
backface culling, line strips, triangle fans, primitive restart, atomic adds,
workgroup-shared-memory reduction, fragment-stage uniform buffers, separate
texture/sampler descriptors, texel fetch, storage-image load-after-store,
physical-address offsets, cube textures, vertex pulling from storage buffers,
fragment discard, explicit mip LOD, border-color sampling, timestamp ordering,
fence reset/reuse, command-buffer event reset, renderpass LOAD_OP_LOAD
preservation, linear filtering, repeat/mirrored-repeat addressing, texture
gather, texture-size queries, texel buffers, descriptor arrays, polygon-offset
depth bias, color logic ops and occlusion queries. **78/78 required
checks match lavapipe** (tests 23 cooperative matrix and 24 mesh shaders are
bonus: lavapipe returns only the first element for the hand-encoded KHR
cooperative-matrix shader — LoOS computes the full dense 8×8 product, 2080 —
and faults executing the mesh pipeline, while LoOS completes both). This
functional comparison found and fixed real bugs: several Win64 stack-argument
errors (`vkMapMemory`, `vkGetQueryPoolResults`, `vkCmdCopyBufferToImage`,
`vkCmdDrawIndirectCount`, ray-tracing pipeline creation), `vkCreateEvent`'s
out-pointer, `VkFormatProperties` field widths, SSBO writeback for
Uniform-class storage blocks, trace-rays-indirect device addresses,
mip-level/array-layer addressing in buffer↔image copies, a mapped-memory sync
that could clobber device-written data on the next submit, and missing
atomics, workgroup barriers/shared memory, recorded events, primitive
restart, polygon-offset depth bias, color logic ops, occlusion queries,
descriptor-array storage buffers and the `OpImageGather` component operand.

### Host (Wine) Vulkan

Unchanged and still the path for real games: `tools/wine-runtime.sh` stages host Wine +
Mesa's Vulkan loader/ICDs (`libvulkan.so.1`, lavapipe) and optional DXVK/vkd3d-proton
bundles, so a Windows D3D/Vulkan program under Wine gets the host's newest loader
(1.4.363 on the current dev host) and whatever ICD matches the machine/QEMU virtio-gpu
(venus). The native device above exists so PE programs running **without** Wine — the
`loos-winrt` path used by our own apps and bring-up tests — have a Vulkan driver at all.

### Linux layer (Lin)

Linux ELF apps get Vulkan and OpenGL from their own Mesa stack in the rootfs, the same
way they get glibc: the unmodified loader (`libvulkan.so.1`), ICDs (`lavapipe` for
software Vulkan, `llvmpipe` for GL/EGL) and EGL/GLX run on the LoOS kernel, presenting
through the Wayland `wl_shm` path. To make Mesa's driver discovery succeed there, the
kernel synthesises a minimal DRM render node — `/dev/dri/card0` and
`/dev/dri/renderD128` (major 226) with just enough ioctls for libdrm probing
(`DRM_IOCTL_VERSION` as "LoOS", `GET_CAP`, `GET_MAGIC`, master/auth no-ops; GEM and
modeset ioctls answer `ENODEV` so Mesa selects its software drivers). `boot/lin_app_test.sh`
has runnable entries: `vkcube`, `vulkaninfo` (Vulkan + lavapipe) and `eglinfo`
(OpenGL/EGL surfaceless, llvmpipe).
