# CircleCraft

A LoOS-native first-person sandbox: **Minecraft, but every block is a circle**.
The world is a procedural 96x48x96 grid of shaded balls — hills, lakes, snow
caps and trees made of circles — that you can walk through, fly over, mine and
build in.

- **Circles, not cubes.** Each cell renders as a camera-facing disc with a
  per-vertex light gradient, so the terrain reads as a field of balls from any
  angle.
- **LoOS OpenGL 1.x subset only**: immediate mode (`GL_TRIANGLE_FAN`,
  `GL_LINE_LOOP`, `GL_QUADS`), per-vertex colour, depth test, `SwapBuffers`.
  No textures, lighting, shaders or extensions — everything the native
  `opengl32`/`wgl` path implements.
- **Local only.** The world lives in memory: no file, registry, network,
  update or account code, and no telemetry.

## Controls

| Input | Action |
|---|---|
| mouse | look around (click once to capture the pointer) |
| LMB / `K` | mine the targeted circle (hold) |
| RMB / `J` | place the selected circle (hold repeats) |
| arrow keys | look (keyboard fallback) |
| `W` `A` `S` `D` | move |
| `Space` | jump / swim up / fly up |
| `Shift` | fly down |
| `F` | toggle fly mode |
| `1`..`8` | pick block (grass, dirt, stone, sand, wood, leaf, brick, snow) |
| `R` | generate a new world |
| `Esc` | release the pointer; press again to quit |

The hotbar at the bottom shows the eight placeable circles; the title bar
shows the selected circle, walk/fly mode and the frame rate.

## Build

```bash
./loos source-build windows-mingw      # or: cmake --build --preset windows-mingw --target locirclecraft
```

The result is `OUT_ROOT/cmake/windows-mingw/apps/CircleCraft.exe`, a 64-bit PE
GUI app that links `user32`, `gdi32` and `opengl32`.

## Requirements

See [`REQUIREMENTS.md`](REQUIREMENTS.md). The window is a fixed 1024x720
client area (the LoOS GL context is sized once at creation), and the game needs
no sound, no files and no network.
