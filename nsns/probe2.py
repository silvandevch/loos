import bpy
sc=bpy.context.scene
ng = bpy.data.node_groups.new("Comp", "CompositorNodeTree")
print("NG", ng)
ng.interface.new_socket("Image", in_out='OUTPUT', socket_type='NodeSocketColor')
out = ng.nodes.new("NodeGroupOutput")
print("out inputs", [s.name for s in out.inputs])
rl = ng.nodes.new("CompositorNodeRLayers")
gl = ng.nodes.new("CompositorNodeGlare")
print("glare props", [p for p in dir(gl) if not p.startswith('_')][:30])
print("glare inputs", [s.name for s in gl.inputs])
print("rl outputs", [s.name for s in rl.outputs][:6])
ld = ng.nodes.new("CompositorNodeLensdist")
print("lens inputs", [s.name for s in ld.inputs])
ng.links.new(rl.outputs['Image'], gl.inputs['Image'])
ng.links.new(gl.outputs['Image'], ld.inputs['Image'])
ng.links.new(ld.outputs['Image'], out.inputs[0])
sc.compositing_node_group = ng
print("SET", sc.compositing_node_group)
print("compositor effects", [p for p in dir(sc.compositor_effects) if not p.startswith('_')])
sc.render.resolution_x=200; sc.render.resolution_y=200
sc.render.filepath='/tmp/opencode/loosv/test_comp.png'
sc.eevee.taa_render_samples=4
bpy.ops.render.render(write_still=True)
print("RENDER OK")
