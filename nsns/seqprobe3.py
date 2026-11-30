import bpy
bpy.ops.wm.read_factory_settings(use_empty=True)
sc=bpy.context.scene
sc.render.engine='BLENDER_EEVEE'; sc.render.resolution_x=320; sc.render.resolution_y=400
sc.eevee.taa_render_samples=1; sc.frame_start=1; sc.frame_end=500
w=bpy.data.worlds.new('W'); sc.world=w; w.use_nodes=True
w.node_tree.nodes['Background'].inputs[0].default_value=(0,0,0,1)
bpy.ops.mesh.primitive_plane_add(size=2); ob=bpy.context.object
bpy.ops.object.camera_add(location=(0,0,2)); sc.camera=bpy.context.object
mat=bpy.data.materials.new('T'); mat.use_nodes=True; nt=mat.node_tree
for n in list(nt.nodes): nt.nodes.remove(n)
out=nt.nodes.new('ShaderNodeOutputMaterial'); em=nt.nodes.new('ShaderNodeEmission'); tex=nt.nodes.new('ShaderNodeTexImage')
img=bpy.data.images.load('/tmp/opencode/loosv/ui/p1_telemetry/f0001.png'); img.source='SEQUENCE'
tex.image=img
nt.links.new(tex.outputs['Color'], em.inputs[0]); nt.links.new(em.outputs[0], out.inputs[0])
ob.data.materials.append(mat)
iu=tex.image_user
def shot(tag, frames):
    for f in frames:
        sc.frame_set(f)
        sc.render.filepath=f'/tmp/opencode/loosv/sp3_{tag}_{f}.png'
        bpy.ops.render.render(write_still=True)
        print('SHOT', tag, f)
iu.frame_start=281; iu.frame_offset=0; iu.frame_duration=169; iu.use_auto_refresh=True
shot('A',[281,282,290,449])
iu.frame_start=1; iu.frame_offset=-280; iu.frame_duration=169
shot('B',[281,282,290,449])
iu.frame_start=1; iu.frame_offset=0; iu.frame_duration=169
shot('C',[1,2,10,169])
