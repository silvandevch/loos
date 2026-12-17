# CircleCraft

A LoOS-native first-person sandbox in **Rust**: Minecraft, but every block is a
**ball**. The world is **infinite** — terrain height, surface type and trees
are pure functions of the coordinates and the world seed, generated on the fly
around you; only your own edits (mined/placed blocks) are stored, in memory.

- **Spheres, not cubes.** Each cell renders as a true 3D low-poly sphere
  (not a billboard), with wrapped diffuse + specular shading, distance fog and
  small filler spheres sealing the saddles between neighbours — no more
  see-through holes in the ground.
- **Gunplay.** A Minecraft-style held pixel gun (bottom right, with walk bob,
  recoil and muzzle flash). LMB fires: hits damage blocks (stone/brick take 3
  shots), tracers and impact particles included. RMB places blocks.
- **Two modes** (`M` toggles):
  - *Creative*: fly, unlimited blocks and ammo.
  - *Survival* (default): block drops you pick up, a 9-slot inventory with
    counts, health/hunger/air, fall and drowning damage, death with item
    drop and respawn at spawn. Shots consume crafted **bullets**; apples drop
    from leaves and are eaten with `Q`.
- **Crafting** (`E`): planks, sticks, bricks, torches (they glow), bullets for
  the gun — and **TNT** that explodes with knockback, screen shake and chain
  reactions between neighbouring charges.
- **Day/night cycle**: moving square sun and moon, sunset colours, stars at
  night — bring the flashlight (`T`). Underground you'll find coal veins
  (mine them for bullets) and rare gold (+score). Balloon targets drift by
  for score and combo multipliers, and loot crates spawn out in the world.
- **Rendering paths:** on hosts with modern GL (Windows/Wine) the sphere
  template is uploaded once as a VBO/VAO and drawn with a small GLSL shader
  (~60 fps in Wine). On the LoOS runtime — where `glGetString` returns null —
  it falls back to the same math in immediate mode. Fog, blending and face
  culling come from the LoOS OpenGL runtime (`crates/loos-winrt/src/gl.rs`),
  which now also implements buffer objects, VAOs, shaders/programs/uniforms,
  textures and framebuffers in the 4.6 style.
- **Local only.** The world lives in memory: no file, registry, network,
  update or account code, and no telemetry.

## Controls

| Input | Action |
|---|---|
| mouse | look around (click once to capture the pointer) |
| LMB / `K` | fire the gun (hold) |
| RMB / `J` | place the selected block (hold repeats) |
| arrow keys | look (keyboard fallback) |
| `W` `A` `S` `D` | move |
| `G` | throw grenade (crafted, explodes on impact) |
| `C` | toggle rainbow fire mode |
| `L` | toggle low gravity |
| `N` | skip time of day (day → sunset → night) |
| `T` | flashlight on/off |
| `Space` | jump / swim up / fly up (again mid-air: double jump) |
| `Shift` | fly down / sprint on ground (FOV kick) |
| `F` | toggle fly mode |
| `1`..`9` | pick block (grass, dirt, stone, wood, planks, brick, snow, torch, TNT) |
| `E` | crafting panel (`1`..`6` craft while open) |
| `Q` | eat an apple |
| `M` | toggle Creative / Survival |
| `R` | generate a new world seed |
| `Esc` | close panel / release pointer; press again to quit |

## Build

```bash
./loos source-build windows-mingw      # or: cmake --build --preset windows-mingw --target locirclecraft
```

The game is a single dependency-free Rust file (`circlecraft.rs`) compiled
directly with `rustc --target x86_64-pc-windows-gnu`; `circlecraft.rc` is
compiled with `windres` and linked in for the manifest/version info. The
result is `OUT_ROOT/cmake/windows-mingw/apps/CircleCraft.exe`, a 64-bit PE
GUI app linking `user32`, `gdi32` and `opengl32` (modern GL entry points are
resolved via `wglGetProcAddress`).

## Requirements

See [`REQUIREMENTS.md`](REQUIREMENTS.md). The window is a fixed 1024x720
client area (the LoOS GL context is sized once at creation), and the game
needs no sound, no files and no network.
