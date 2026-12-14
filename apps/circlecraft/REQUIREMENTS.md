# CircleCraft requirements

- Origin: new LoOS app; no vendor source or binary. Written in Rust (single
  file, no external crates); an earlier C version was replaced by this rewrite.
- Target: x86-64 PE GUI app, built as `CircleCraft.exe` by the Linux
  MinGW-w64 preset. Build needs `rustc` with the `x86_64-pc-windows-gnu`
  target installed (the repo pins its toolchain in `rust-toolchain.toml`; the
  CMake custom command runs from the repo root so the pin applies) plus
  `x86_64-w64-mingw32-windres` for the resources.
- Imports:
  - `user32` — window class/create, message pump (`PeekMessageW`,
    `TranslateMessage`, `DispatchMessageW`), `SetCapture`/`ReleaseCapture`,
    `SetWindowTextW`, `MessageBoxW`, `AdjustWindowRect`, `SetFocus`,
    `BeginPaint`/`EndPaint`, `LoadCursorW`, `GetModuleHandleW`.
  - `gdi32` — `GetDC`/`ReleaseDC`, `CreateSolidBrush`, pixel-format calls.
  - `opengl32` (1.x entry points linked directly) — context creation
    (`wglCreateContext`/`wglMakeCurrent`/`wglDeleteContext`,
    `ChoosePixelFormat`/`SetPixelFormat`, `SwapBuffers`, `glGetString`,
    `wglGetProcAddress`) and the immediate-mode subset: `glViewport`,
    `glClearColor`, `glClear`, `glEnable`/`glDisable` (depth test, cull face,
    blend, fog), `glMatrixMode`, `glLoadIdentity`, `glFrustum`, `glRotatef`,
    `glTranslatef`, `glBegin`/`glEnd`, `glVertex2f`/`glVertex3f`,
    `glColor3f`/`glColor4f`, `glOrtho`, `glLineWidth`, `glCullFace`,
    `glFrontFace`, `glBlendFunc`, `glDepthMask`, `glFogf`, `glFogfv`,
    `glDrawArrays` (1.1, linked directly).
  - Modern GL (1.5+/2.0/3.0: buffers, VAOs, `glDrawArrays` batches, shaders,
    programs, uniforms) is resolved at runtime through `wglGetProcAddress`
    and used only when the host provides it (version string non-null). On the
    LoOS software runtime the same visuals are produced with the
    immediate-mode path instead.
  - `kernel32` — `GetTickCount`, `Sleep`, CRT start-up.
- Graphics: 1024x720 fixed client area, double-buffered RGBA + 24-bit depth.
  Blocks are low-poly spheres with per-vertex wrapped diffuse + specular
  shading computed in the vertex stage (GLSL) or identically on the CPU
  (immediate fallback); distance fog matches the sky colour; water, clouds,
  sun, tracers and the crafting overlay use alpha blending.
- Files/system: none — the infinite world is procedural (pure functions of
  seed + coordinates) and player edits live in an in-memory hash map. No
  registry keys, no paths, no services, no saves.
- Network: none. No sockets, no update checks, no telemetry.
- Behavior notes: fixed-size window (no resize/maximize) because the LoOS GL
  framebuffer is allocated once per context; pointer capture is used instead
  of `ClipCursor` so no extra import is required; survival mode adds item
  drops, inventory counts, crafting, health/hunger/air entirely in memory.
- Compatibility profile: Windows 10 manifest; per-monitor DPI and long-path
  flags are app metadata and do not add network or filesystem behavior.
