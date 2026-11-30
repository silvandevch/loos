import bpy, os
bpy.ops.wm.open_mainfile(filepath='/tmp/opencode/loosv/loos_film.blend')
sc=bpy.context.scene
sc.render.resolution_x=320; sc.render.resolution_y=200; sc.eevee.taa_render_samples=1
bpy.ops.mesh.primitive_plane_add(size=2, location=(0,0,0)); ob=bpy.context.object
bpy.ops.object.camera_add(location=(0,0,2)); sc.camera=bpy.context.object
mat=bpy.data.materials.new('T'); mat.use_nodes=True; nt=mat.node_tree
for n in list(nt.nodes): nt.nodes.remove(n)
out=nt.nodes.new('ShaderNodeOutputMaterial'); em=nt.nodes.new('ShaderNodeEmission'); tex=nt.nodes.new('ShaderNodeTexImage')
img=bpy.data.images.load('/tmp/opencode/loosv/ui/p1_telemetry/f0001.png'); img.source='SEQUENCE'
tex.image=img
nt.links.new(tex.outputs['Color'], em.inputs[0]); nt.links.new(em.outputs[0], out.inputs[0])
ob.data.materials.append(mat)
iu=tex.image_user
# Case A: frame_start = section start
iu.frame_start=281; iu.frame_offset=0; iu.frame_duration=169; iu.use_auto_refresh=True
for f in [280,281,282,290,449]:
    sc.frame_set(f)
    sc.render.filepath=f'/tmp/opencode/loosv/sp2_A_{f}.png'
    bpy.ops.render.render(write_still=True)
    print('A',f)
# Case B: offset only
iu.frame_start=1; iu.frame_offset=-280; iu.frame_duration=169
for f in [280,281,282,290,449]:
    sc.frame_set(f)
    sc.render.filepath=f'/tmp/opencode/loosv/sp2_B_{f}.png'
    bpy.ops.render.render(write_still=True)
    print('B',f)
