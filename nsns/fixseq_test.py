import bpy
bpy.ops.wm.open_mainfile(filepath='/tmp/opencode/loosv/loos_film.blend')
sc=bpy.context.scene
sc.render.resolution_x=540; sc.render.resolution_y=960; sc.eevee.taa_render_samples=4
sc.render.image_settings.file_format='PNG'

def sync_img():
    m=bpy.data.materials['SyncUI']
    for n in m.node_tree.nodes:
        if n.type=='TEX_IMAGE': return n, n.image

def panel_img(i):
    m=bpy.data.materials[f'PanelUI{i}']
    for n in m.node_tree.nodes:
        if n.type=='TEX_IMAGE': return n, n.image

n,img=sync_img(); iu=n.image_user
print('BEFORE', img.source, img.size[:], img.has_data, iu.frame_start, iu.frame_offset, iu.frame_duration)
sc.frame_set(40)
sc.render.filepath='/tmp/opencode/loosv/fix_before.png'; bpy.ops.render.render(write_still=True)
print('AFTER EVAL', img.size[:], img.has_data)
# re-init all sequences
starts={'SyncUI':1,'BootUI':239,'PanelUI0':281,'PanelUI1':450,'PanelUI2':619,'PanelUI3':788,'PanelUI4':956}
lengths={'SyncUI':168,'BootUI':50}
for name,st in starts.items():
    m=bpy.data.materials[name]
    for nd in m.node_tree.nodes:
        if nd.type!='TEX_IMAGE': continue
        im=nd.image; u=nd.image_user
        im.source='FILE'
        im.source='SEQUENCE'
        im.reload()
        u.frame_start=st; u.frame_offset=0; u.frame_duration=lengths.get(name,169); u.use_auto_refresh=True
        print('FIXED', name, im.source, u.frame_start, u.frame_offset, u.frame_duration)
sc.frame_set(40)
sc.render.filepath='/tmp/opencode/loosv/fix_after40.png'; bpy.ops.render.render(write_still=True)
sc.frame_set(300)
sc.render.filepath='/tmp/opencode/loosv/fix_after300.png'; bpy.ops.render.render(write_still=True)
sc.frame_set(470)
sc.render.filepath='/tmp/opencode/loosv/fix_after470.png'; bpy.ops.render.render(write_still=True)
print('DONE')
