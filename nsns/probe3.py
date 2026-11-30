import bpy
ng = bpy.data.node_groups.new("Comp", "CompositorNodeTree")
g = ng.nodes.new("CompositorNodeGlare")
for s in g.inputs:
    print("GLARE", s.name, s.type, getattr(s,'default_value',None), [e.identifier for e in s.bl_rna.properties['default_value'].enum_items] if s.type=='MENU' else '')
l = ng.nodes.new("CompositorNodeLensdist")
for s in l.inputs:
    print("LENS", s.name, s.type, getattr(s,'default_value',None))
