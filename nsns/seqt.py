import bpy, os
from PIL import Image
os.makedirs('/tmp/opencode/loosv/seqtest', exist_ok=True)
cols=[(255,0,0),(0,255,0),(0,0,255),(255,255,0),(255,0,255)]
for i,c in enumerate(cols):
    Image.new('RGB',(64,64),c).save(f'/tmp/opencode/loosv/seqtest/s{i+1:04d}.png')
bpy.ops.wm.read_factory_settings(use_empty=True)
sc=bpy.context.scene; sc.render.engine='BLENDER_EEVEE'; sc.render.resolution_x=64; sc.render.resolution_y=64
sc.eevee.taa_render_samples=1
sc.frame_start=1; sc.frame_end=5
# world black
w=bpy.data.worlds.new('W'); sc.world=w; w.use_nodes=True
w.node_tree.nodes['Background'].inputs[0].default_value=(0,0,0,1)
bpy.ops.mesh.primitive_plane_add(size=2, location=(0,0,0))
ob=bpy.context.object
bpy.ops.object.camera_add(location=(0,0,2)); cam=bpy.context.object; sc.camera=cam
m=bpy.data.materials.new('M'); m.use_nodes=True; nt=m.node_tree
for n in list(nt.nodes): nt.nodes.remove(n)
out=nt.nodes.new('ShaderNodeOutputMaterial'); em=nt.nodes.new('ShaderNodeEmission'); tx=nt.nodes.new('ShaderNodeTexImage')
img=bpy.data.images.load('/tmp/opencode/loosv/seqtest/s0001.png')
img.source='SEQUENCE'
print('SRC',img.source,'dur',img.frame_duration)
tx.image=img
iu=tx.image_user
iu.frame_start=1; iu.frame_offset=0; iu.frame_duration=5; iu.use_auto_refresh=True
nt.links.new(tx.outputs['Color'],em.inputs[0]); nt.links.new(em.outputs[0],out.inputs[0])
ob.data.materials.append(m)
for f in range(1,6):
    sc.frame_set(f)
    sc.render.filepath=f'/tmp/opencode/loosv/seqtest/out{f}.png'
    bpy.ops.render.render(write_still=True)
    im=Image.open(sc.render.filepath); print('FRAME',f,'PX',im.getpixel((32,32)))
