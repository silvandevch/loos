import bpy, sys, os
ROOT = "/tmp/opencode/loosv"
bpy.ops.wm.open_mainfile(filepath=os.path.join(ROOT, "loos_film.blend"))
sc = bpy.context.scene
sc.render.resolution_x = 480
sc.render.resolution_y = 854
sc.eevee.taa_render_samples = 8
sc.render.image_settings.file_format = "PNG"
sc.render.image_settings.color_mode = "RGB"
os.makedirs(os.path.join(ROOT, "fprev"), exist_ok=True)
frames = [int(x) for x in sys.argv[sys.argv.index("--") + 1:]] if "--" in sys.argv else \
    [1, 40, 110, 165, 185, 210, 222, 240, 262, 278, 288, 360, 448,
     470, 560, 617, 640, 740, 786, 820, 915, 954, 980, 1080, 1123,
     1135, 1180, 1235, 1250, 1300, 1345]
for f in frames:
    sc.frame_set(f)
    sc.render.filepath = os.path.join(ROOT, "fprev", f"f{f:04d}.png")
    bpy.ops.render.render(write_still=True)
    print("STILL", f, flush=True)
print("DONE")
