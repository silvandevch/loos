import bpy, sys, os
ROOT = "/tmp/opencode/loosv"
bpy.ops.wm.open_mainfile(filepath=os.path.join(ROOT, "loos_film.blend"))
sc = bpy.context.scene

STARTS = {"SyncUI": (1, 168), "BootUI": (239, 50),
          "PanelUI0": (281, 169), "PanelUI1": (450, 169), "PanelUI2": (619, 169),
          "PanelUI3": (788, 169), "PanelUI4": (956, 169)}
for name, (st, cnt) in STARTS.items():
    m = bpy.data.materials.get(name)
    if not m:
        continue
    for nd in m.node_tree.nodes:
        if nd.type != "TEX_IMAGE" or not nd.image:
            continue
        im = nd.image
        u = nd.image_user
        if im.source != "SEQUENCE":
            im.source = "SEQUENCE"
        im.reload()
        u.frame_start = st
        u.frame_offset = 0
        u.frame_duration = cnt
        u.use_auto_refresh = True

sc.render.resolution_x = 480
sc.render.resolution_y = 854
sc.eevee.taa_render_samples = 8
sc.render.image_settings.file_format = "PNG"
sc.render.image_settings.color_mode = "RGB"
os.makedirs(os.path.join(ROOT, "fprev"), exist_ok=True)
frames = [int(x) for x in sys.argv[sys.argv.index("--") + 1:]] if "--" in sys.argv else \
    [1, 40, 100, 160, 175, 200, 214, 224, 240, 250, 265, 280, 290, 320,
     430, 448, 460, 530, 640, 700, 760, 800, 870, 940, 960, 1040, 1110, 1123,
     1135, 1180, 1235, 1250, 1300, 1345]
for f in frames:
    sc.frame_set(f)
    sc.render.filepath = os.path.join(ROOT, "fprev", f"f{f:04d}.png")
    bpy.ops.render.render(write_still=True)
    print("STILL", f, flush=True)
print("DONE")
