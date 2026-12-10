# CircleCraft requirements

- Origin: new LoOS app; no vendor source or binary.
- Target: x86-64 PE GUI app, built as `CircleCraft.exe` by the Linux
  MinGW-w64 preset.
- Imports:
  - `user32` — window class/create, message pump (`PeekMessageW`,
    `TranslateMessage`, `DispatchMessageW`), `SetCapture`/`ReleaseCapture`,
    `SetWindowTextW`, `MessageBoxW`, `AdjustWindowRect`, `SetFocus`,
    `BeginPaint`/`EndPaint`, `LoadCursorW`, `GetModuleHandleW`.
  - `gdi32` — `GetDC`/`ReleaseDC`, `CreateSolidBrush`, pixel-format calls.
  - `opengl32` — `wglCreateContext`/`wglMakeCurrent`/`wglDeleteContext`,
    `ChoosePixelFormat`/`SetPixelFormat`, `SwapBuffers`, and the OpenGL 1.x
    subset: `glViewport`, `glClearColor`, `glClear`, `glEnable`/`glDisable`
    (depth test only), `glMatrixMode`, `glLoadIdentity`, `glFrustum`,
    `glRotatef`, `glTranslatef`, `glBegin`/`glEnd`, `glVertex2f`/`glVertex3f`,
    `glColor3f`, `glOrtho`, `glLineWidth`.
  - `kernel32` — `GetTickCount`, `Sleep`, CRT start-up.
- Not used (and not needed): `glu32` (perspective comes from `glFrustum`),
  textures, blending, culling, lighting, display lists, Direct3D, audio,
  threads.
- Graphics: 1024x720 fixed client area, double-buffered RGBA + 24-bit depth;
  per-vertex Gouraud shading stands in for the missing lighting model.
- Files/system: none — the world is procedural and in memory. No registry keys,
  no paths, no services.
- Network: none. No sockets, no update checks, no telemetry.
- Behavior notes: fixed-size window (no resize/maximize) because the LoOS GL
  framebuffer is allocated once per context; pointer capture is used instead of
  `ClipCursor` so no extra import is required.
- Compatibility profile: Windows 10 manifest; per-monitor DPI and long-path
  flags are app metadata and do not add network or filesystem behavior.
