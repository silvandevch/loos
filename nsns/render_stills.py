import bpy, sys, os, json
ROOT = "/tmp/opencode/loosv"
bpy.ops.wm.open_mainfile(filepath=os.path.join(ROOT, "loos_promo.blend"))
sc = bpy.context.scene

# compositor (new API)
scene = sc
scene.use_nodes = True
ng = bpy.data.node_groups.new("LoOSComp", "CompositorNodeTree")
ng.interface.new_socket("Image", in_out="OUTPUT", socket_type="NodeSocketColor")
out = ng.nodes.new("NodeGroupOutput")
rl = ng.nodes.new("CompositorNodeRLayers")
glare = ng.nodes.new("CompositorNodeGlare")
glare.inputs["Type"].default_value = "Fog Glow"
glare.inputs["Quality"].default_value = "High"
glare.inputs["Threshold"].default_value = 1.05
glare.inputs["Strength"].default_value = 0.85
glare.inputs["Size"].default_value = 0.72
lens = ng.nodes.new("CompositorNodeLensdist")
lens.inputs["Distortion"].default_value = 0.0
lens.inputs["Dispersion"].default_value = 0.006
ng.links.new(rl.outputs["Image"], glare.inputs["Image"])
ng.links.new(glare.outputs["Image"], lens.inputs["Image"])
ng.links.new(lens.outputs["Image"], out.inputs[0])
scene.compositing_node_group = ng

sc.render.resolution_x = 540
sc.render.resolution_y = 960
sc.eevee.taa_render_samples = 8
sc.render.image_settings.file_format = "PNG"
sc.render.image_settings.color_mode = "RGB"
os.makedirs(os.path.join(ROOT, "preview"), exist_ok=True)

frames = [int(x) for x in sys.argv[sys.argv.index("--") + 1:]] if "--" in sys.argv else \
    [1, 24, 48, 66, 96, 140, 162, 180, 200, 210, 220, 240, 258, 280, 330, 370, 380, 420, 480]

for f in frames:
    sc.frame_set(f)
    sc.render.filepath = os.path.join(ROOT, "preview", f"f{f:04d}.png")
    bpy.ops.render.render(write_still=True)
    print("STILL", f)
print("DONE")
