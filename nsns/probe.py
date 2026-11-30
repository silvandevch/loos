import bpy
sc=bpy.context.scene
print("SCENE COMP PROPS", [p for p in dir(sc) if 'node' in p.lower() or 'compos' in p.lower()])
print("use_nodes", sc.use_nodes)
print("scene props", [p for p in sc.bl_rna.properties.keys() if 'node' in p or 'compos' in p])
print("nodes types", [n for n in dir(bpy.types) if 'CompositorNode' in n and ('Output' in n or 'Composite' in n or 'RLayers' in n)])
