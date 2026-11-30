import bpy
bpy.ops.wm.open_mainfile(filepath='/tmp/opencode/loosv/loos_film.blend')
for m in bpy.data.materials:
    if not m.use_nodes: continue
    for n in m.node_tree.nodes:
        if n.type == 'TEX_IMAGE' and n.image:
            img=n.image; iu=n.image_user
            print('MAT', m.name, '| src', img.source, '| fdur', img.frame_duration,
                  '| iu', iu.frame_start, iu.frame_offset, iu.frame_duration,
                  '| size', tuple(img.size), '| path', img.filepath)
