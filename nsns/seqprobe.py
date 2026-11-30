import bpy, os
from PIL import Image
bpy.ops.wm.open_mainfile(filepath='/tmp/opencode/loosv/loos_film.blend')
sc=bpy.context.scene
sc.render.resolution_x=240; sc.render.resolution_y=240; sc.eevee.taa_render_samples=1
bpy.ops.mesh.primitive_plane_add(size=2, location=(0,0,0))
ob=bpy.context.object
bpy.ops.object.camera_add(location=(0,0,2)); sc.camera=bpy.context.object
mat=bpy.data.materials.new('T'); mat.use_nodes=True; nt=mat.node_tree
for n in list(nt.nodes): nt.nodes.remove(n)
out=nt.nodes.new('ShaderNodeOutputMaterial'); em=nt.nodes.new('ShaderNodeEmission'); tex=nt.nodes.new('ShaderNodeTexImage')
img=bpy.data.images.load('/tmp/opencode/loosv/ui/sync/f0001.png')
img.source='SEQUENCE'
print('AFTER SRC:', img.source, 'dur', img.frame_duration, 'path', img.filepath)
tex.image=img
iu=tex.image_user
print('IU', iu.frame_start, iu.frame_offset, iu.frame_duration)
iu.frame_start=1; iu.frame_offset=0; iu.frame_duration=168; iu.use_auto_refresh=True
print('SET IU', iu.frame_start, iu.frame_offset, iu.frame_duration, 'imgdur', img.frame_duration)
nt.links.new(tex.outputs['Color'], em.inputs[0]); nt.links.new(em.outputs[0], out.inputs[0])
ob.data.materials.append(mat)
for f in [1,2,5,40]:
    sc.frame_set(f)
    print('FRAME', f, 'evaluated size', img.size[:], 'has_data', img.has_data, 'filepath', img.filepath)
    sc.render.filepath=f'/tmp/opencode/loosv/seqprobe_{f}.png'
    bpy.ops.render.render(write_still=True)
    px=Image.open(sc.render.filepath).getpixel((120,120))
    print('  PX', px)
