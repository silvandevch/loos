#!/usr/bin/env python3
"""Build the LoOS 9:16 promo scene inside Blender (v2)."""
import bpy, math, os, random
from mathutils import Vector

ROOT = "/tmp/opencode/loosv"
TEX = os.path.join(ROOT, "tex")
FONT_BOLD = "/run/media/silvan/DATA/LoOS/branding/assets/fonts/Inter-Bold.ttf"
FPS = 30
F_END = 1350
S2,S3,S4,S5,S6,S7,S8,S9 = 169,281,450,619,788,956,1125,1238
BLUE = "#3B82F6"
random.seed(7)

# ----------------------------------------------------------------- utils
def srgb(h):
    h = h.lstrip("#")
    c = [int(h[i:i + 2], 16) / 255 for i in (0, 2, 4)]
    return tuple((x / 12.92) if x <= 0.04045 else ((x + 0.055) / 1.055) ** 2.4 for x in c)


def clamp(x, a=0.0, b=1.0):
    return max(a, min(b, x))


def smooth(t):
    t = clamp(t)
    return t * t * (3 - 2 * t)


def ease_out(t, p=3):
    t = clamp(t)
    return 1 - (1 - t) ** p


def ease_in(t, p=3):
    t = clamp(t)
    return t ** p


def lerp(a, b, t):
    return a + (b - a) * t


def vlerp(a, b, t):
    return Vector(a).lerp(Vector(b), t)


def link(ob):
    bpy.context.scene.collection.objects.link(ob)
    return ob


def activate(ob):
    bpy.ops.object.select_all(action="DESELECT")
    ob.select_set(True)
    bpy.context.view_layer.objects.active = ob


# ----------------------------------------------------------------- reset / render
bpy.ops.wm.read_factory_settings(use_empty=True)
scene = bpy.context.scene
scene.render.engine = "BLENDER_EEVEE"
scene.render.resolution_x = 1080
scene.render.resolution_y = 1920
scene.render.resolution_percentage = 100
scene.render.fps = FPS
scene.frame_start = 1
scene.frame_end = F_END
scene.render.image_settings.file_format = "PNG"
scene.render.image_settings.color_mode = "RGB"
scene.render.image_settings.compression = 20
scene.render.film_transparent = False
scene.render.use_motion_blur = False
scene.render.filter_size = 1.3
scene.eevee.taa_render_samples = 16
scene.eevee.use_shadows = True
try:
    scene.eevee.use_raytracing = False
except Exception:
    pass
scene.view_settings.view_transform = "AgX"
scene.view_settings.exposure = 0.25

world = bpy.data.worlds.new("World")
scene.world = world
world.use_nodes = True
wbg = world.node_tree.nodes["Background"]
wbg.inputs[0].default_value = (*srgb("#02040A"), 1)
wbg.inputs[1].default_value = 1.0

# ----------------------------------------------------------------- materials
def mat_pbr(name, color, metal=0.0, rough=0.5, emit=None, estr=0.0):
    m = bpy.data.materials.new(name)
    m.use_nodes = True
    b = m.node_tree.nodes["Principled BSDF"]
    b.inputs["Base Color"].default_value = (*color, 1)
    b.inputs["Metallic"].default_value = metal
    b.inputs["Roughness"].default_value = rough
    if emit is not None:
        b.inputs["Emission Color"].default_value = (*emit, 1)
        b.inputs["Emission Strength"].default_value = estr
    return m, b


def mat_emit(name, color, strength):
    m = bpy.data.materials.new(name)
    m.use_nodes = True
    nt = m.node_tree
    for n in list(nt.nodes):
        nt.nodes.remove(n)
    out = nt.nodes.new("ShaderNodeOutputMaterial")
    em = nt.nodes.new("ShaderNodeEmission")
    em.inputs[0].default_value = (*color, 1)
    em.inputs[1].default_value = strength
    nt.links.new(em.outputs[0], out.inputs[0])
    return m, em


def mat_tex(name, path, strength=1.0):
    m = bpy.data.materials.new(name)
    m.use_nodes = True
    nt = m.node_tree
    for n in list(nt.nodes):
        nt.nodes.remove(n)
    out = nt.nodes.new("ShaderNodeOutputMaterial")
    bsdf = nt.nodes.new("ShaderNodeBsdfPrincipled")
    tex = nt.nodes.new("ShaderNodeTexImage")
    tex.image = bpy.data.images.load(path)
    tex.interpolation = "Linear"
    nt.links.new(tex.outputs["Color"], bsdf.inputs["Base Color"])
    nt.links.new(tex.outputs["Color"], bsdf.inputs["Emission Color"])
    bsdf.inputs["Emission Strength"].default_value = strength
    bsdf.inputs["Roughness"].default_value = 0.45
    nt.links.new(bsdf.outputs[0], out.inputs[0])
    return m, tex, bsdf


M_BLUE, EM_BLUE = mat_emit("BlueEmit", srgb("#3B82F6"), 1.4)
M_EDGE, EM_EDGE = mat_emit("EdgeEmit", srgb(BLUE), 3.4)
M_WHITE, EM_WHITE = mat_emit("WhiteEmit", srgb("#DCEBFF"), 3.4)
M_IRIS, EM_IRIS = mat_emit("Iris", srgb("#BFE0FF"), 3.2)
M_DARK, _ = mat_pbr("DarkMetal", srgb("#0A0E16"), metal=0.75, rough=0.32)
M_DARKER, _ = mat_pbr("Black", srgb("#05070C"), metal=0.4, rough=0.42)
M_ALUM, _ = mat_pbr("Aluminium", srgb("#171D2A"), metal=0.9, rough=0.26)
M_KEY, _ = mat_pbr("KeyDark", srgb("#11151E"), metal=0.2, rough=0.55)
M_CLOUD, CLOUD_BSDF = mat_pbr("Cloud", srgb("#7186A3"), 0.0, 0.62,
                              emit=srgb("#2C5C9E"), estr=0.5)
M_PUPIL, _ = mat_pbr("Pupil", srgb("#03060C"), metal=0.6, rough=0.08)
M_DISC, _ = mat_pbr("LogoDisc", srgb("#86AEDF"), metal=0.35, rough=0.32,
                    emit=srgb("#2E6DBE"), estr=0.9)
M_WORD, _ = mat_pbr("Wordmark", srgb("#F2F6FF"), metal=0.12, rough=0.3,
                    emit=srgb("#DCE9FF"), estr=1.05)
M_TILE, _ = mat_pbr("Tile", srgb("#0B1018"), metal=0.5, rough=0.3)
M_BEAM, EM_BEAM = mat_emit("BeamCore", srgb("#D8E9FF"), 1.8)


def mat_glow(name, color, strength, alpha):
    m = bpy.data.materials.new(name)
    m.use_nodes = True
    b = m.node_tree.nodes["Principled BSDF"]
    b.inputs["Base Color"].default_value = (0, 0, 0, 1)
    b.inputs["Emission Color"].default_value = (*color, 1)
    b.inputs["Emission Strength"].default_value = strength
    b.inputs["Alpha"].default_value = alpha
    b.inputs["Roughness"].default_value = 0.4
    m.blend_method = "BLEND"
    m.use_backface_culling = False
    try:
        m.show_transparent_back = False
    except Exception:
        pass
    return m, b.inputs["Emission Strength"]


M_BEAMG, BEAMG_STR = mat_glow("BeamGlow", srgb("#3B82F6"), 2.0, 0.16)
M_SHOCK, EM_SHOCK = mat_emit("Shock", srgb("#3B82F6"), 2.2)
M_BLADEH, EM_BLADEH = mat_emit("BladeHalo", srgb("#2F7BFF"), 1.6)
M_PW, _ = mat_emit("PacketW", srgb("#E8F3FF"), 2.8)
M_PB, _ = mat_emit("PacketB", srgb("#4B93FF"), 2.8)


def make_grid_mat(name, line_strength=0.55):
    m = bpy.data.materials.new(name)
    m.use_nodes = True
    nt = m.node_tree
    for n in list(nt.nodes):
        nt.nodes.remove(n)
    out = nt.nodes.new("ShaderNodeOutputMaterial")
    bsdf = nt.nodes.new("ShaderNodeBsdfPrincipled")
    bsdf.inputs["Base Color"].default_value = (*srgb("#04060B"), 1)
    bsdf.inputs["Metallic"].default_value = 0.2
    bsdf.inputs["Roughness"].default_value = 0.35
    coord = nt.nodes.new("ShaderNodeTexCoord")
    wx = nt.nodes.new("ShaderNodeTexWave")
    wx.wave_type = "BANDS"
    wx.bands_direction = "X"
    wx.wave_profile = "SAW"
    wx.inputs["Scale"].default_value = 2.0
    wx.inputs["Distortion"].default_value = 0.0
    wy = nt.nodes.new("ShaderNodeTexWave")
    wy.wave_type = "BANDS"
    wy.bands_direction = "Y"
    wy.wave_profile = "SAW"
    wy.inputs["Scale"].default_value = 2.0
    wy.inputs["Distortion"].default_value = 0.0
    nt.links.new(coord.outputs["Object"], wx.inputs["Vector"])
    nt.links.new(coord.outputs["Object"], wy.inputs["Vector"])
    lx = nt.nodes.new("ShaderNodeMath")
    lx.operation = "LESS_THAN"
    lx.inputs[1].default_value = 0.008
    ly = nt.nodes.new("ShaderNodeMath")
    ly.operation = "LESS_THAN"
    ly.inputs[1].default_value = 0.008
    nt.links.new(wx.outputs["Fac"], lx.inputs[0])
    nt.links.new(wy.outputs["Fac"], ly.inputs[0])
    mx = nt.nodes.new("ShaderNodeMath")
    mx.operation = "MAXIMUM"
    nt.links.new(lx.outputs[0], mx.inputs[0])
    nt.links.new(ly.outputs[0], mx.inputs[1])
    ln = nt.nodes.new("ShaderNodeVectorMath")
    ln.operation = "LENGTH"
    nt.links.new(coord.outputs["Object"], ln.inputs[0])
    mr = nt.nodes.new("ShaderNodeMapRange")
    mr.inputs["From Min"].default_value = 2.5
    mr.inputs["From Max"].default_value = 11.0
    mr.inputs["To Min"].default_value = 1.0
    mr.inputs["To Max"].default_value = 0.0
    nt.links.new(ln.outputs["Value"], mr.inputs["Value"])
    mul = nt.nodes.new("ShaderNodeMath")
    mul.operation = "MULTIPLY"
    nt.links.new(mx.outputs[0], mul.inputs[0])
    nt.links.new(mr.outputs[0], mul.inputs[1])
    col = nt.nodes.new("ShaderNodeMixRGB")
    col.blend_type = "MIX"
    col.inputs[1].default_value = (0, 0, 0, 1)
    col.inputs[2].default_value = (*srgb("#2A5A9E"), 1)
    nt.links.new(mul.outputs[0], col.inputs[0])
    nt.links.new(col.outputs[0], bsdf.inputs["Emission Color"])
    bsdf.inputs["Emission Strength"].default_value = line_strength
    nt.links.new(bsdf.outputs[0], out.inputs[0])
    return m


M_GRID = make_grid_mat("Grid")


# ----------------------------------------------------------------- geo helpers
def cube(name, dims, loc, mat, bevel=0.0, rot=(0, 0, 0), parent=None):
    bpy.ops.mesh.primitive_cube_add(size=1, location=loc)
    ob = bpy.context.object
    ob.name = name
    ob.scale = dims
    bpy.ops.object.transform_apply(location=False, rotation=False, scale=True)
    if bevel > 0:
        md = ob.modifiers.new("bev", "BEVEL")
        md.width = bevel
        md.segments = 3
        md.limit_method = "ANGLE"
        bpy.ops.object.modifier_apply(modifier=md.name)
        try:
            bpy.ops.object.shade_smooth_by_angle(angle=math.radians(35))
        except Exception:
            bpy.ops.object.shade_smooth()
    ob.rotation_euler = rot
    ob.data.materials.append(mat)
    if parent:
        ob.parent = parent
    return ob


def sphere(name, r, loc, mat, seg=32, ring=16, scale=(1, 1, 1)):
    bpy.ops.mesh.primitive_uv_sphere_add(radius=r, segments=seg, ring_count=ring, location=loc)
    ob = bpy.context.object
    ob.name = name
    ob.scale = scale
    bpy.ops.object.transform_apply(location=False, rotation=False, scale=True)
    bpy.ops.object.shade_smooth()
    ob.data.materials.append(mat)
    return ob


def torus(name, R, r, loc, mat, rot=(0, 0, 0), maj=96, mnr=12):
    bpy.ops.mesh.primitive_torus_add(major_radius=R, minor_radius=r,
                                     major_segments=maj, minor_segments=mnr,
                                     location=loc, rotation=rot)
    ob = bpy.context.object
    ob.name = name
    bpy.ops.object.shade_smooth()
    ob.data.materials.append(mat)
    return ob


def plane(name, w, h, loc, mat, rot=(0, 0, 0)):
    bpy.ops.mesh.primitive_plane_add(size=1, location=loc, rotation=rot)
    ob = bpy.context.object
    ob.name = name
    ob.scale = (w, h, 1)
    bpy.ops.object.transform_apply(location=False, rotation=False, scale=True)
    ob.data.materials.append(mat)
    return ob


def look_at(ob, target):
    d = Vector(target) - Vector(ob.location)
    ob.rotation_euler = d.to_track_quat("-Z", "Y").to_euler()


def point_light(name, loc, energy, color, radius=0.1):
    bpy.ops.object.light_add(type="POINT", location=loc)
    l = bpy.context.object
    l.name = name
    l.data.energy = energy
    l.data.color = color
    l.data.shadow_soft_size = radius
    return l


def area_light(name, loc, size, energy, color, target, size_y=None):
    bpy.ops.object.light_add(type="AREA", location=loc)
    l = bpy.context.object
    l.name = name
    l.data.shape = "RECTANGLE" if size_y else "SQUARE"
    l.data.size = size
    if size_y:
        l.data.size_y = size_y
    l.data.energy = energy
    l.data.color = color
    look_at(l, target)
    return l


# ----------------------------------------------------------------- stage
stage_floor = plane("Floor", 80, 80, (0, 0, -0.004), M_GRID)
dust_mat, _ = mat_emit("Dust", srgb("#69A8FF"), 3.0)


def build_dust(name, count, center, spread, size=0.006):
    parts = []
    for i in range(count):
        p = (random.uniform(-spread[0], spread[0]) + center[0],
             random.uniform(-spread[1], spread[1]) + center[1],
             random.uniform(-spread[2], spread[2]) + center[2])
        r = size * random.uniform(0.4, 1.6)
        bpy.ops.mesh.primitive_ico_sphere_add(subdivisions=1, radius=r, location=p)
        o = bpy.context.object
        o.data.materials.append(dust_mat)
        parts.append(o)
    bpy.ops.object.select_all(action="DESELECT")
    for o in parts:
        o.select_set(True)
    bpy.context.view_layer.objects.active = parts[0]
    bpy.ops.object.join()
    ob = bpy.context.object
    ob.name = name
    return ob


dust = build_dust("DustStage", 70, (0, 0, 1.4), (2.6, 1.4, 1.5), size=0.0045)

# backdrop gradient dome
bpy.ops.mesh.primitive_uv_sphere_add(radius=42, segments=32, ring_count=16, location=(0, 0, 0))
backdrop = bpy.context.object
backdrop.name = "Backdrop"
bmat = bpy.data.materials.new("BackdropMat")
bmat.use_nodes = True
bnt = bmat.node_tree
for n in list(bnt.nodes):
    bnt.nodes.remove(n)
bout = bnt.nodes.new("ShaderNodeOutputMaterial")
bem = bnt.nodes.new("ShaderNodeEmission")
bgeo = bnt.nodes.new("ShaderNodeNewGeometry")
bsep = bnt.nodes.new("ShaderNodeSeparateXYZ")
bmap = bnt.nodes.new("ShaderNodeMapRange")
bmap.inputs["From Min"].default_value = -6.0
bmap.inputs["From Max"].default_value = 14.0
bramp = bnt.nodes.new("ShaderNodeValToRGB")
bramp.color_ramp.elements[0].position = 0.0
bramp.color_ramp.elements[0].color = (*srgb("#0C1C3A"), 1)
bramp.color_ramp.elements[1].position = 1.0
bramp.color_ramp.elements[1].color = (*srgb("#010207"), 1)
mid = bramp.color_ramp.elements.new(0.38)
mid.color = (*srgb("#06101F"), 1)
bnt.links.new(bgeo.outputs["Position"], bsep.inputs[0])
bnt.links.new(bsep.outputs["Z"], bmap.inputs["Value"])
bnt.links.new(bmap.outputs["Result"], bramp.inputs["Fac"])
bnt.links.new(bramp.outputs["Color"], bem.inputs[0])
bem.inputs[1].default_value = 1.0
bnt.links.new(bem.outputs[0], bout.inputs[0])
backdrop.data.materials.append(bmat)
backdrop.visible_shadow = False

key = area_light("Key", (1.7, -2.0, 2.2), 1.6, 110, (0.82, 0.9, 1.0), (0, 0, 0.5), size_y=2.4)
rim = area_light("RimBlue", (-1.9, 1.4, 1.9), 1.4, 320, (0.10, 0.30, 1.0), (0, 0, 1.0), size_y=2.6)
rim.data.use_shadow = False
top = area_light("TopCyan", (0.3, -0.4, 3.8), 2.6, 150, (0.28, 0.52, 1.0), (0, 0, 2.7))
top.data.use_shadow = False
front = area_light("FrontFill", (0, -3.2, 1.0), 2.2, 50, (0.75, 0.85, 1.0), (0, 0, 0.9))
front.data.use_shadow = False

# ----------------------------------------------------------------- laptop
laptop = link(bpy.data.objects.new("Laptop", None))
base = cube("Base", (0.36, 0.25, 0.021), (0, 0, 0.0105), M_ALUM, bevel=0.005, parent=laptop)
deck = plane("Deck", 0.33, 0.225, (0, 0, 0.0215), M_KEY)
deck.parent = laptop
edge = cube("EdgeGlow", (0.355, 0.0025, 0.0022), (0, -0.124, 0.0105), M_EDGE, bevel=0.0008, parent=laptop)
kmat, ktex, kbsdf = mat_tex("KeyboardTex", os.path.join(TEX, "keyboard.png"), strength=0.22)
kbd = plane("Keyboard", 0.275, 0.102, (0, -0.018, 0.0220), kmat)
kbd.parent = laptop
tp = cube("Trackpad", (0.098, 0.066, 0.0012), (0, 0.072, 0.0222), M_DARKER, bevel=0.002, parent=laptop)

hinge = link(bpy.data.objects.new("Hinge", None))
hinge.parent = laptop
hinge.location = (0, 0.118, 0.022)
hinge.rotation_euler = (math.radians(-10), 0, 0)

lid = cube("Lid", (0.36, 0.0085, 0.235), (0, 0, 0.1175), M_ALUM, bevel=0.004, parent=hinge)
smat, stex, sbsdf = mat_tex("ScreenTex", os.path.join(TEX, "screen.png"), strength=1.15)
screen = plane("Screen", 0.318, 0.198, (0, -0.0046, 0.1175), smat, rot=(math.radians(90), 0, 0))
screen.parent = hinge

bpy.ops.object.light_add(type="AREA", location=(0, 0, 0))
screen_light = bpy.context.object
screen_light.name = "ScreenGlow"
screen_light.data.size = 0.22
screen_light.data.energy = 2.2
screen_light.data.color = (0.35, 0.6, 1.0)
screen_light.parent = hinge
screen_light.location = (-0.06, -0.075, 0.13)
screen_light.rotation_euler = (math.radians(-62), 0, 0)

bpy.ops.mesh.primitive_cylinder_add(radius=0.006, depth=0.34, location=(0, 0.118, 0.019),
                                    rotation=(0, math.radians(90), 0))
hz = bpy.context.object
hz.name = "HingeBar"
bpy.ops.object.shade_smooth()
hz.data.materials.append(M_DARK)
hz.parent = laptop

# ----------------------------------------------------------------- cloud
CLOUD_C = Vector((0, 0.02, 2.72))
cloud_parts = []
for i in range(17):
    a = random.uniform(0, math.tau)
    rad = random.uniform(0.0, 0.66)
    z = random.uniform(-0.14, 0.20)
    r = random.uniform(0.18, 0.31)
    p = (CLOUD_C.x + math.cos(a) * rad, CLOUD_C.y + math.sin(a) * rad * 0.55, CLOUD_C.z + z)
    o = sphere(f"CloudPart{i}", r, p, M_CLOUD, seg=24, ring=12, scale=(1, 0.9, 0.8))
    cloud_parts.append(o)
bpy.ops.object.select_all(action="DESELECT")
for o in cloud_parts:
    o.select_set(True)
bpy.context.view_layer.objects.active = cloud_parts[0]
bpy.ops.object.join()
cloud = bpy.context.object
cloud.name = "Cloud"
cloud.visible_shadow = False
ctex = bpy.data.textures.new("CloudNoise", type="CLOUDS")
ctex.noise_scale = 0.35
dm = cloud.modifiers.new("disp", "DISPLACE")
dm.texture = ctex
dm.strength = 0.055
dm.mid_level = 0.5
activate(cloud)
bpy.ops.object.modifier_apply(modifier=dm.name)

M_COREG, EM_COREG = mat_emit("CloudCore", srgb("#4C90FF"), 3.0)
cloud_core = sphere("CloudCore", 0.30, (0, -0.18, CLOUD_C.z - 0.08), M_COREG, seg=24, ring=12,
                    scale=(1.1, 0.7, 0.85))
cloud_core.visible_shadow = False

# ----------------------------------------------------------------- beam
bpy.ops.mesh.primitive_cylinder_add(radius=0.016, depth=1.0, location=(0, 0, 0))
beam = bpy.context.object
beam.name = "Beam"
for v in beam.data.vertices:
    v.co.z += 0.5
bpy.ops.object.shade_smooth()
beam.data.materials.append(M_BEAM)
beam.location = (0, 0.22, 0.055)
beam.rotation_euler = (math.radians(1.5), 0, 0)
beam.scale = (1, 1, 2.56)
beam.visible_shadow = False

bpy.ops.mesh.primitive_cylinder_add(radius=0.016, depth=1.0, location=(0, 0, 0))
beam_glow = bpy.context.object
for v in beam_glow.data.vertices:
    v.co.z += 0.5
bpy.ops.object.shade_smooth()
beam_glow.data.materials.append(M_BEAMG)
beam_glow.name = "BeamGlow"
beam_glow.location = (0, 0.22, 0.055)
beam_glow.rotation_euler = (math.radians(1.5), 0, 0)
beam_glow.scale = (5.0, 5.0, 2.56)
beam_glow.visible_shadow = False

PACKETS = []
for i in range(26):
    sz = random.uniform(0.014, 0.036)
    if i % 7 == 0:
        o = cube(f"Pack{i}", (sz * 2.4, 0.002, sz * 3.2), (0, 0, 0),
                 M_PW if i % 2 else M_PB, bevel=0.001)
    else:
        o = cube(f"Pack{i}", (sz, sz * 0.55, sz), (0, 0, 0),
                 M_PW if i % 3 else M_PB, bevel=0.0015)
    o["phase"] = random.uniform(0, 1)
    o["speed"] = random.uniform(0.32, 0.62)
    o["rad"] = random.uniform(0.10, 0.30)
    o["spin"] = random.uniform(-2.5, 2.5)
    PACKETS.append(o)

# ----------------------------------------------------------------- brand ring
ring_rig = link(bpy.data.objects.new("RingRig", None))
RING_R = 2.45
ring = torus("Ring", RING_R, 0.05, (0, 0, 0), M_BLUE, maj=160, mnr=10)
ring.parent = ring_rig
ring_slash = cube("RingSlash", (0.045, RING_R * 1.92, 0.045), (0, 0, 0), M_BLUE, bevel=0.02)
ring_slash.rotation_euler = (0, 0, math.radians(-45))
ring_slash.parent = ring_rig

blade = cube("Blade", (0.032, 3.2, 0.032), (0, 0, 2.38), M_WHITE, bevel=0.022)
blade_halo = cube("BladeHalo", (0.09, 3.2, 0.09), (0, 0, 2.38), M_BLADEH, bevel=0.04)
flash = sphere("CutFlash", 0.12, (0, -0.12, 2.38), M_WHITE, seg=24, ring=12)
shock = torus("Shock", 0.4, 0.02, (0, 0, 0.03), M_SHOCK, maj=96, mnr=8)
shock2 = torus("ShockCut", 0.3, 0.012, (0, -0.1, 2.38), M_WHITE, maj=64, mnr=8,
               rot=(math.radians(90), 0, 0))

# ----------------------------------------------------------------- logo
logo = link(bpy.data.objects.new("LogoRig", None))
logo.location = (0, 0, 2.55)

LOGO_R = 0.44
logo_ring = torus("LogoRing", LOGO_R, 0.045, (0, 0, 0), M_BLUE, maj=160, mnr=14,
                  rot=(math.radians(90), 0, 0))
logo_ring.parent = logo

bpy.ops.mesh.primitive_cylinder_add(radius=0.255, depth=0.02, location=(0, 0.02, 0),
                                    rotation=(math.radians(90), 0, 0), vertices=64)
ld = bpy.context.object
ld.name = "LogoDisc"
ld.data.materials.append(M_DISC)
bpy.ops.object.shade_smooth()
ld.parent = logo

p1 = Vector((-0.285 * LOGO_R * 2.0, 0, -0.315 * LOGO_R * 2.0))
p2 = Vector((0.285 * LOGO_R * 2.0, 0, 0.315 * LOGO_R * 2.0))
mid = (p1 + p2) / 2
ln = (p2 - p1).length
ang = math.atan2(p2.x - p1.x, p2.z - p1.z)
M_SLASH, _EM_SLASH = mat_emit("LogoSlashMat", srgb("#9CC8FF"), 1.9)
slash = cube("LogoSlash", (0.075, 0.05, ln + 0.05), (mid.x, -0.028, mid.z), M_SLASH, bevel=0.026)
slash.rotation_euler = (0, ang, 0)
slash.parent = logo

cu = bpy.data.curves.new("WordCurve", "FONT")
cu.body = "LoOS"
cu.font = bpy.data.fonts.load(FONT_BOLD)
cu.size = 0.62
cu.align_x = "CENTER"
cu.align_y = "CENTER"
cu.extrude = 0.03
cu.bevel_depth = 0.006
cu.bevel_resolution = 3
cu.space_character = 1.03
word = link(bpy.data.objects.new("Wordmark", cu))
word.data.materials.append(M_WORD)
word.parent = logo
word.location = (0, 0.06, -0.82)
word.rotation_euler = (math.radians(90), 0, 0)

bg_rings = []
for i, (rr, st) in enumerate([(0.68, 0.7), (0.9, 0.45), (1.16, 0.28)]):
    m, em = mat_emit(f"BgRing{i}", srgb("#1D4E9E"), st)
    t = torus(f"BgRing{i}", rr, 0.006, (0, 0.55, 0), m, maj=128, mnr=6,
              rot=(math.radians(90), 0, 0))
    t.parent = logo
    bg_rings.append((t, em, i))

logo_dust = build_dust("DustLogo", 80, (0, 0, 2.0), (2.2, 0.6, 1.6), size=0.005)

logo_key = area_light("LogoKey", (1.6, -2.4, 3.2), 1.4, 60, (0.8, 0.88, 1.0), (0, 0, 2.55))
logo_rim = area_light("LogoRim", (-1.5, 1.0, 2.9), 1.2, 180, (0.15, 0.35, 1.0), (0, 0, 2.55))

# ============================================================================
# PART 2 — 45s film: tour tunnel, UI panels, hero reveal, logo, animation
# ============================================================================
S_P = [281, 450, 619, 788, 956]          # panel section starts
P_LEN = 169
TOUR_END = 1124
REV_A, REV_B = 1125, 1237
LOGO_A, LOGO_B = 1238, 1350
F_END = 1350
scene.frame_end = F_END

CLIP_DIR = os.path.join(ROOT, "ui")
PANEL_W, PANEL_H = 1.10, 1.375

M_SLAB, _ = mat_pbr("PanelSlab", srgb("#080C14"), metal=0.65, rough=0.31)
M_EDGEDIM, EM_EDGEDIM = mat_emit("PanelEdge", srgb("#2F7BFF"), 1.9)
M_PED, _ = mat_pbr("Pedestal", srgb("#101725"), metal=0.85, rough=0.24)


def mat_seq(name, first, count, start, strength=1.25):
    m = bpy.data.materials.new(name)
    m.use_nodes = True
    nt = m.node_tree
    for n in list(nt.nodes):
        nt.nodes.remove(n)
    out = nt.nodes.new("ShaderNodeOutputMaterial")
    bsdf = nt.nodes.new("ShaderNodeBsdfPrincipled")
    tex = nt.nodes.new("ShaderNodeTexImage")
    img = bpy.data.images.load(first, check_existing=False)
    img.source = "SEQUENCE"
    img.colorspace_settings.name = "sRGB"
    tex.image = img
    tex.extension = "CLIP"
    tex.interpolation = "Linear"
    iu = tex.image_user
    iu.frame_start = start
    iu.frame_offset = 0
    iu.frame_duration = count
    iu.use_auto_refresh = True
    iu.use_cyclic = False
    bsdf.inputs["Base Color"].default_value = (0, 0, 0, 1)
    nt.links.new(tex.outputs["Color"], bsdf.inputs["Emission Color"])
    nt.links.new(tex.outputs["Alpha"], bsdf.inputs["Alpha"])
    bsdf.inputs["Emission Strength"].default_value = strength
    bsdf.inputs["Roughness"].default_value = 0.85
    bsdf.inputs["Metallic"].default_value = 0.0
    nt.links.new(bsdf.outputs[0], out.inputs[0])
    m.blend_method = "BLEND"
    m.use_backface_culling = False
    try:
        m.show_transparent_back = False
    except Exception:
        pass
    return m, bsdf



def spring(t):
    t = clamp(t, 0, 1.4)
    return 1 - math.exp(-5.5 * t) * math.cos(11.0 * t)


def bake_loc(ob, frames, fn):
    for f in frames:
        ob.location = fn(f)
        ob.keyframe_insert("location", frame=f)


def bake_rot(ob, frames, fn):
    prev = None
    for f in frames:
        e = fn(f)
        if prev is not None:
            for i in range(3):
                while e[i] - prev[i] > math.pi:
                    e[i] -= 2 * math.pi
                while e[i] - prev[i] < -math.pi:
                    e[i] += 2 * math.pi
        ob.rotation_euler = e
        ob.keyframe_insert("rotation_euler", frame=f)
        prev = e


def bake_scale(ob, frames, fn):
    for f in frames:
        s = fn(f)
        if not isinstance(s, (tuple, list)):
            s = (s, s, s)
        ob.scale = s
        ob.keyframe_insert("scale", frame=f)


def bake_socket(sock, frames, fn):
    for f in frames:
        sock.default_value = fn(f)
        sock.keyframe_insert("default_value", frame=f)


def bake_val(ob, path, frames, fn):
    for f in frames:
        setattr(ob, path, fn(f))
        ob.keyframe_insert(path, frame=f)

# ---------------------------------------------------------------- laptop screens
def screen_plate(name, mat, yoff=-0.0052, w=0.317, h=0.1975):
    p = plane(name, w, h, (0, yoff, 0.1175), mat, rot=(math.radians(90), 0, 0))
    p.parent = hinge
    return p


M_SYNC, _ = mat_seq("SyncUI", os.path.join(CLIP_DIR, "sync", "f0001.png"), 168, 1, 1.3)
M_BOOT, _ = mat_seq("BootUI", os.path.join(CLIP_DIR, "boot", "f0001.png"), 50, 239, 1.25)
M_HERO, _t, _b = mat_tex("HeroDesktop", os.path.join(CLIP_DIR, "desktop.png"), strength=1.2)
SYNC_P = screen_plate("ScreenSync", M_SYNC)
BOOT_P = screen_plate("ScreenBoot", M_BOOT, yoff=-0.0053)
HERO_P = screen_plate("ScreenHero", M_HERO, yoff=-0.0054)

# ---------------------------------------------------------------- tour tunnel
tour = link(bpy.data.objects.new("TourRig", None))
tour.location = (0, 0, 0)
tunnel_mat, tunnel_em = mat_emit("TourRing", srgb("#1E5CB8"), 1.1)
TOUR_RINGS = []
for i in range(13):
    t = torus(f"TourRing{i}", 2.02, 0.0105, (0, 3.4 - i * 1.0, 1.45), tunnel_mat,
              rot=(math.radians(90), 0, 0), maj=96, mnr=6)
    t.parent = tour
    TOUR_RINGS.append(t)
# inner thin rings for depth
tunnel_mat2, tunnel_em2 = mat_emit("TourRing2", srgb("#3B82F6"), 0.7)
for i in range(7):
    t = torus(f"TourRingB{i}", 1.30, 0.006, (0, 3.0 - i * 2.0, 1.45), tunnel_mat2,
              rot=(math.radians(90), 0, 0), maj=72, mnr=5)
    t.parent = tour
    TOUR_RINGS.append(t)

# ---------------------------------------------------------------- UI panels
PANELS = []
PANEL_SPECS = [("p1_telemetry", "Telemetry"), ("p2_apps", "Apps"),
               ("p3_packages", "Packages"), ("p4_snapshots", "Snapshots"),
               ("p5_privacy", "Privacy")]
for k, (clip, label) in enumerate(PANEL_SPECS):
    start = S_P[k]
    rig = link(bpy.data.objects.new(f"PanelRig{k}", None))
    rig.location = (0, 0, 1.45)
    slab = cube(f"PanelSlab{k}", (1.19, 0.058, 1.455), (0, 0, 0), M_SLAB, bevel=0.030, parent=rig)
    mat, bsdf = mat_seq(f"PanelUI{k}", os.path.join(CLIP_DIR, clip, "f0001.png"),
                        P_LEN, start, 1.10)
    scr = plane(f"PanelScreen{k}", PANEL_W, PANEL_H, (0, -0.0345, 0), mat,
                rot=(math.radians(90), 0, 0))
    scr.parent = rig
    for nm, dims, loc in [("T", (1.175, 0.016, 0.010), (0, -0.028, 0.723)),
                          ("B", (1.175, 0.016, 0.010), (0, -0.028, -0.723)),
                          ("L", (0.010, 0.016, 1.44), (-0.584, -0.028, 0)),
                          ("R", (0.010, 0.016, 1.44), (0.584, -0.028, 0))]:
        e = cube(f"PanelEdge{k}{nm}", dims, loc, M_EDGEDIM, bevel=0.0, parent=rig)
    # small status dot
    dot = sphere(f"PanelDot{k}", 0.016, (0.52, -0.05, -0.66), M_WHITE, seg=16, ring=8)
    dot.parent = rig
    PANELS.append((rig, start, clip))

# ---------------------------------------------------------------- vault / reveal
vault_floor = plane("VaultFloor", 60, 60, (0, -0.5, -1.85), M_GRID)
cage_mat, cage_em = mat_emit("Cage", srgb("#2A6FD8"), 0.35)
CAGE = 1.75
for sx in (-1, 1):
    for sy in (-1, 1):
        e = cube(f"CageZ{sx}{sy}", (0.012, 0.012, 5.4), (sx * CAGE, sy * CAGE + 0.4, 0.7), cage_mat)
for sz in (-1, 1):
    for sy in (-1, 1):
        e = cube(f"CageX{sz}{sy}", (3.5, 0.012, 0.012), (0, sy * CAGE + 0.4, sz * CAGE + 0.7), cage_mat)
    for sx in (-1, 1):
        e = cube(f"CageY{sz}{sx}", (0.012, 5.4, 0.012), (sx * CAGE, 0.4, sz * CAGE + 0.7), cage_mat)

core = cube("VaultCore", (0.22, 0.22, 0.22), (0, -2.55, 0.55), M_WHITE, bevel=0.05)
core_ring = torus("CoreRing", 0.34, 0.010, (0, -2.55, 0.55), M_BLUE,
                  rot=(math.radians(90), 0, 0), maj=64, mnr=8)
core_light = point_light("CoreLight", (0, -2.5, 0.55), 26, (0.45, 0.7, 1.0), radius=0.5)
REVEAL_DUST = build_dust("DustReveal", 90, (0, 0, 0.8), (2.6, 2.0, 1.6), size=0.0045)

pedestal = cube("Pedestal", (1.15, 1.15, 0.10), (0, 0, -0.06), M_PED, bevel=0.02)
ped_ring = torus("PedRing", 0.82, 0.008, (0, 0, -0.005), M_BLUE, rot=(0, 0, 0), maj=96, mnr=6)

mini_rig = link(bpy.data.objects.new("MiniRig", None))
mini_rig.location = (0, 0, 0.27)
MINIS = []
for k, (clip, label) in enumerate(PANEL_SPECS):
    m, _t, _b = mat_tex(f"MiniMat{k}", os.path.join(CLIP_DIR, f"mini_{clip}.png"), strength=1.1)
    a = -0.92 + k * 0.46
    p = plane(f"Mini{k}", 0.355, 0.444,
              (math.sin(a) * 0.82, 0.62 + math.cos(a) * 0.12,
               0.30 + math.cos(a) * 0.30 - 0.06),
              m, rot=(math.radians(90), 0, a * 0.5))
    p.parent = mini_rig
    MINIS.append((p, k))

TOUR_DUST = build_dust("DustTour", 80, (0, -1.2, 1.45), (2.6, 3.2, 1.9), size=0.0045)

# ---------------------------------------------------------------- lights
tour_key = area_light("TourKey", (1.9, -2.4, 2.7), 1.8, 130, (0.80, 0.88, 1.0), (0, 0, 1.45), size_y=2.6)
tour_rim = area_light("TourRim", (-2.1, 1.5, 2.1), 1.5, 260, (0.12, 0.32, 1.0), (0, 0, 1.45), size_y=2.6)
tour_fill = area_light("TourFill", (0, -3.4, 0.55), 2.4, 45, (0.70, 0.82, 1.0), (0, 0, 1.45))
rev_key = area_light("RevealKey", (1.7, -2.4, 2.4), 1.6, 150, (0.80, 0.88, 1.0), (0, 0, 0.7), size_y=2.2)
rev_rim = area_light("RevealRim", (-2.0, 1.6, 1.4), 1.4, 230, (0.12, 0.32, 1.0), (0, 0, 0.7), size_y=2.2)
rev_fill = area_light("RevealFill", (0, -3.8, 0.9), 2.6, 55, (0.72, 0.84, 1.0), (0, 0, 0.7))

# ---------------------------------------------------------------- cameras
def make_cam(name, loc, target, lens):
    bpy.ops.object.camera_add(location=loc)
    c = bpy.context.object
    c.name = name
    c.data.lens = lens
    c.data.sensor_fit = "AUTO"
    look_at(c, target)
    return c


cam1 = make_cam("Cam1_Hook", (0.30, -0.62, 0.36), (0, -0.02, 0.26), 50)
cam2 = make_cam("Cam2_Cut", (2.0, -3.2, 1.15), (0, 0, 1.2), 32)
cam3 = make_cam("Cam3_Telemetry", (0.9, -3.6, 1.2), (0, 0, 1.45), 42)
cam4 = make_cam("Cam4_Apps", (1.7, -3.4, 1.75), (0, 0, 1.45), 45)
cam5 = make_cam("Cam5_Packages", (0.4, -3.4, 0.6), (0, 0, 1.45), 42)
cam6 = make_cam("Cam6_Snapshots", (0, -3.2, 2.25), (0, 0, 1.45), 44)
cam7 = make_cam("Cam7_Privacy", (0, -2.7, 1.45), (0, 0, 1.45), 40)
cam8 = make_cam("Cam8_Reveal", (0, -4.8, 0.30), (0, 0, 0.72), 40)
cam9 = make_cam("Cam9_Logo", (0, -4.35, 2.50), (0, 0, 2.50), 58)

for cam, fr in [(cam1, 1), (cam2, 169), (cam3, 281), (cam4, 450), (cam5, 619),
                (cam6, 788), (cam7, 956), (cam8, 1125), (cam9, 1238)]:
    m = scene.timeline_markers.new(cam.name, frame=fr)
    m.camera = cam
scene.camera = cam1

# ---------------------------------------------------------------- visibility
def with_children(objs):
    out = set()
    for o in objs:
        out.add(o)
        for c in o.children_recursive:
            out.add(c)
    return list(out)


def vis(objs, intervals):
    for ob in objs:
        for f in range(1, F_END + 1):
            on = any(a <= f <= b for a, b in intervals)
            ob.hide_render = not on
            ob.keyframe_insert("hide_render", frame=f)


for _o in bpy.data.objects:
    if _o.name.startswith("Cage"):
        _o.hide_render = True
beam_glow.hide_render = True
stage_objs = with_children([laptop, beam, cloud, cloud_core,
                            shock, shock2, dust, key, rim, top, front, flash])
stage_objs += [stage_floor, backdrop]
vis(stage_objs, [(1, 280)])
vis(with_children([laptop]), [(1, 280), (REV_A, REV_B)])
vis([stage_floor, backdrop, pedestal, ped_ring], [(1, 280), (REV_A, REV_B)])
vis(with_children([ring_rig]), [(1, 280)])
vis(with_children([vault_floor]), [(REV_A, REV_B)])
vis(with_children([pedestal, ped_ring]), [(REV_A, REV_B)])
for _o in (core, core_ring, core_light):
    _o.hide_render = True
vis([REVEAL_DUST], [(REV_A, REV_B)])
vis([TOUR_DUST], [(281, TOUR_END)])
vis(with_children([tour]), [(281, TOUR_END)])
vis([tour_key, tour_rim, tour_fill], [(281, TOUR_END)])
vis([rev_key, rev_rim, rev_fill], [(REV_A, REV_B)])
vis(with_children([mini_rig]), [(REV_A, REV_B)])
vis(with_children([logo]) + [logo_dust], [(LOGO_A, LOGO_B)])
vis([logo_key, logo_rim], [(LOGO_A, LOGO_B)])
vis([blade, blade_halo], [(216, 232)])
vis([backdrop], [(1, F_END)])
vis(PACKETS, [(12, 270)])
for k, (rig, start, clip) in enumerate(PANELS):
    vis(with_children([rig]), [(start, start + P_LEN - 1)])

# screen overlays last (override laptop children visibility)
vis([SYNC_P], [(1, 238)])
vis([BOOT_P], [(239, 280)])
vis([HERO_P], [(REV_A, REV_B)])
# static laptop screen stays behind overlays
for f in range(1, F_END + 1):
    screen.hide_render = True
    screen.keyframe_insert("hide_render", frame=f)

# ---------------------------------------------------------------- animation
def shake(f, amp=0.006, seed=1.0):
    return (amp * math.sin(f * 1.73 + seed), amp * math.sin(f * 2.31 + seed * 2.1),
            amp * math.sin(f * 1.19 + seed * 3.3))


# laptop powers on / edge glow
bake_socket(sbsdf.inputs["Emission Strength"], range(1, 12), lambda f: [
    0.0, 1.3, 0.15, 0.9, 0.35, 1.3, 1.15, 1.15, 1.15, 1.15, 1.15][min(f - 1, 10)])
bake_socket(EM_EDGE.inputs[1], range(1, 14),
            lambda f: 0.0 if f == 1 else (2.5 if f in (2, 3) else 9.0))

# beam ignition + cut
bake_scale(beam, range(1, 20), lambda f: (1, 1, lerp(0.02, 2.56, ease_out((f - 1) / 15))))
bake_scale(beam_glow, range(1, 20), lambda f: (5.0, 5.0, lerp(0.02, 2.56, ease_out((f - 1) / 15))))
bake_socket(EM_BEAM.inputs[1], range(1, 20), lambda f: lerp(0, 2.6, smooth((f - 1) / 11)))
bake_socket(BEAMG_STR, range(1, 20), lambda f: lerp(0, 1.05, smooth((f - 1) / 11)))
bake_scale(beam, range(221, 248), lambda f: (1, 1, lerp(2.56, 0.06, ease_in((f - 221) / 27))))
bake_scale(beam_glow, range(221, 248), lambda f: (5.0, 5.0, lerp(2.56, 0.06, ease_in((f - 221) / 27))))
bake_socket(EM_BEAM.inputs[1], range(221, 248), lambda f: lerp(2.6, 0, smooth((f - 221) / 27)))
bake_socket(BEAMG_STR, range(221, 248), lambda f: lerp(1.05, 0, smooth((f - 221) / 27)))

# cloud breathing then collapse
bake_socket(CLOUD_BSDF.inputs["Emission Strength"], range(1, 281),
            lambda f: (0.75 + 0.22 * math.sin(f * 0.11) + 0.08 * math.sin(f * 0.031)) *
            (1 - smooth((f - 230) / 28)))
for ob in (cloud, cloud_core):
    bake_scale(ob, range(230, 281),
               lambda f: max(0.001, 1 - ease_in((f - 230) / 30, 2)))

# packets
FREEZE = 222
for o in PACKETS:
    ph, sp, rad, spin = o["phase"], o["speed"], o["rad"], o["spin"]

    def pkt_loc(f, ph=ph, sp=sp, rad=rad):
        tf = min(f, FREEZE)
        t = (tf - 12) / FPS * sp + ph
        z = 0.12 + (t % 1.0) * 2.50
        ang = t * 2.0 + ph * 6.28
        x = rad * math.cos(ang)
        y = rad * math.sin(ang) - 0.06 + 0.22
        if f > FREEZE:
            z -= 0.0024 * (f - FREEZE) ** 2
        return (x, y, z)

    bake_loc(o, range(12, 271), pkt_loc)

    def pkt_rot(f, spin=spin, ph=ph):
        tf = min(f, FREEZE)
        t = (tf - 12) / FPS
        return (t * spin, t * spin * 0.7 + ph * 6.28, t * spin * 0.4)

    bake_rot(o, range(12, 271), pkt_rot)
    bake_scale(o, range(12, 271),
               lambda f: clamp((f - 12) / 6) * (1 - smooth((f - 224) / 30)))

# ring slam
def ring_z(f):
    if f < 176:
        return 7.5
    if f < 206:
        return lerp(7.5, 0.03, ease_in((f - 176) / 30, 3.2))
    if f < 212:
        return lerp(0.03, 0.22, ease_out((f - 206) / 6, 2))
    if f < 220:
        return lerp(0.22, 0.03, ease_in((f - 212) / 8, 2))
    if f < 244:
        return lerp(0.03, 1.45, smooth((f - 220) / 24))
    return 1.45


bake_loc(ring_rig, range(1, 281), lambda f: (0, 0, ring_z(f)))
bake_rot(ring_rig, range(1, 281), lambda f: (
    math.radians(90) * smooth((f - 222) / 20) if f >= 222 else 0.0,
    0,
    math.radians(10) * smooth((f - 224) / 24) if f >= 224 else 0.0,
))
def portal_s(f):
    if f < 236:
        return 0.60
    if f < 250:
        return lerp(0.60, 0.20, ease_in((f - 236) / 14, 2))
    return lerp(0.20, 0.34, smooth((f - 250) / 30))

bake_scale(ring_rig, range(1, 281), lambda f: (portal_s(f), portal_s(f), portal_s(f)))
bake_scale(ring_slash, range(1, 281),
           lambda f: 0.001 if f < 246 else lerp(0.001, 1.0, smooth((f - 246) / 8)))

# blade sweep
bake_rot(blade, range(216, 232),
         lambda f: (0, math.radians(35), math.radians(lerp(-58, 50, ease_out((f - 218) / 8)))))
bake_rot(blade_halo, range(216, 232),
         lambda f: (0, math.radians(35), math.radians(lerp(-58, 50, ease_out((f - 218) / 8)))))
bake_loc(blade, range(216, 232), lambda f: (0, 0, 2.30 if f < 228 else lerp(2.30, 4.6, ease_in((f - 228) / 4))))
bake_loc(blade_halo, range(216, 232), lambda f: (0, 0, 2.30 if f < 228 else lerp(2.30, 4.6, ease_in((f - 228) / 4))))

# cut flash / shockwaves
bake_scale(flash, range(206, 244), lambda f: max(0.001, (1 - smooth((f - 216) / 16)) *
                                                lerp(0.3, 2.6, smooth((f - 216) / 5))) if f >= 216 else 0.001)
bake_scale(shock, range(200, 252),
           lambda f: max(0.001, lerp(0.2, 4.8, ease_out((f - 206) / 30))) if f >= 206 else 0.001)
bake_scale(shock2, range(210, 252),
           lambda f: max(0.001, lerp(0.2, 3.2, ease_out((f - 216) / 24))) if f >= 216 else 0.001)
bake_socket(EM_SHOCK.inputs[1], range(200, 252),
            lambda f: 3 * (1 - smooth((f - 206) / 38)) if f >= 206 else 3)
bake_scale(shock, range(236, 281), lambda f: max(0.001, 4.8 * (1 - smooth((f - 236) / 8))))
bake_scale(shock2, range(232, 281), lambda f: max(0.001, 3.2 * (1 - smooth((f - 232) / 8))))

# tunnel scroll
bake_loc(tour, range(281, TOUR_END + 1),
         lambda f: (0, -(((f - 281) * 0.018) % 12.0), 0))
bake_rot(tour, range(281, TOUR_END + 1), lambda f: (0, 0, math.radians(2.2) * math.sin((f - 281) * 0.006)))

# panels: pop in, breathe, fly out
for k, (rig, start, clip) in enumerate(PANELS):
    end = start + P_LEN - 1
    for f in range(start - 2, end + 3):
        t = (f - start) / 9.0
        s = 0.80 + 0.20 * spring(t) if f >= start else 0.001
        if f < start:
            s = 0.001
        if f > end - 12:
            s *= 1 + 0.10 * smooth((f - (end - 12)) / 12)
        rig.scale = (s, s, s)
        rig.keyframe_insert("scale", frame=f)
        yaw = math.radians([-7, 8, -5, 6, -8][k]) * (0.4 + 0.6 * smooth((f - start) / 18))
        roll = math.radians([2.2, -2.6, 1.8, -2.0, 2.4][k]) * smooth((f - start) / 20)
        pitch = math.radians(1.4) * math.sin((f - start) * 0.02 + k)
        rig.rotation_euler = (pitch, roll, yaw)
        rig.keyframe_insert("rotation_euler", frame=f)

# reveal: laptop grows, ring becomes a halo, cards + pedestal
bake_scale(laptop, list(range(REV_A - 1, REV_B + 1)),
           lambda f: 1.0 if f < REV_A else lerp(1.0, 1.5, ease_out((f - REV_A) / 16)))
bake_rot(mini_rig, range(REV_A, REV_B + 1), lambda f: (0, 0, math.radians(3) * math.sin((f - REV_A) * 0.012)))
for p, k in MINIS:
    base = p.scale.copy()
    for f in range(REV_A, REV_B + 1):
        t = clamp((f - REV_A - 4 - k * 5) / 12)
        s = 0.001 if t <= 0 else 0.7 + 0.3 * spring(t)
        p.scale = (s, s, s)
        p.keyframe_insert("scale", frame=f)
bake_rot(core, range(REV_A, REV_B + 1), lambda f: (f * 0.02, f * 0.03, 0))
bake_scale(ped_ring, range(REV_A, REV_B + 1), lambda f: 1 + 0.03 * math.sin(f * 0.08))
bake_rot(REVEAL_DUST, range(REV_A, REV_B + 1), lambda f: (0, 0, math.radians(6) * math.sin((f - REV_A) * 0.02)))

# logo reveal
bake_loc(logo, range(LOGO_A, F_END + 1), lambda f: (0, 0, 2.55 + 0.010 * math.sin((f - LOGO_A) * 0.06)))
bake_rot(logo, range(LOGO_A, F_END + 1), lambda f: (0, math.radians(7) * math.sin((f - LOGO_A) * 0.035), 0))
ld.scale = (0.001, 0.001, 0.001)
for ob, d in [(logo_ring, 0), (slash, 6)]:
    bake_scale(ob, range(LOGO_A, F_END + 1),
               lambda f, d=d: max(0.001, ease_out(clamp((f - LOGO_A - d) / 14), 2)))
bake_scale(word, range(LOGO_A, F_END + 1),
           lambda f: max(0.001, ease_out(clamp((f - LOGO_A - 12) / 16), 2)))
bake_loc(word, range(LOGO_A, F_END + 1),
         lambda f: (0, 0.06, -0.82 + 0.012 * math.sin((f - LOGO_A) * 0.05)))
for (t, em, i) in bg_rings:
    bake_rot(t, range(LOGO_A, F_END + 1),
             lambda f, i=i: (math.radians(90), math.radians(16 + i * 5), f * 0.004 * (i + 1)))
bake_rot(logo_dust, range(LOGO_A, F_END + 1), lambda f: (0, 0, f * 0.0008))
bake_rot(dust, range(1, 281), lambda f: (0, 0, f * 0.0006))
bake_rot(TOUR_DUST, range(281, TOUR_END + 1), lambda f: (0, 0, math.radians(6) * math.sin((f - 281) * 0.01)))

# ---------------------------------------------------------------- camera moves
HOLD_END = 58
for f in range(1, 169):
    if f <= HOLD_END:
        t = smooth((f - 1) / (HOLD_END - 1))
        loc = vlerp((0.090, -0.395, 0.185), (0.062, -0.360, 0.172), t)
        tgt = vlerp((-0.050, 0.128, 0.140), (-0.058, 0.128, 0.138), t)
        lens = lerp(54, 57, t)
    else:
        t = ease_in((f - HOLD_END) / (168 - HOLD_END), 1.7)
        loc = vlerp((0.062, -0.360, 0.172), (1.04, -2.46, 1.30), t)
        tgt = vlerp((-0.058, 0.128, 0.138), (0, -0.02, 1.46), smooth(t * 1.25))
        lens = lerp(57, 32, t)
    loc = Vector(loc) + Vector(shake(f, 0.0035, 1.0)) * (1 - t * 0.6)
    cam1.location = loc
    look_at(cam1, tgt)
    cam1.data.lens = lens
    cam1.keyframe_insert("location", frame=f)
    cam1.keyframe_insert("rotation_euler", frame=f)
    cam1.data.keyframe_insert("lens", frame=f)

for f in range(169, 281):
    t = smooth((f - 169) / 111)
    loc = vlerp((2.05, -3.3, 1.10), (0.42, -1.95, 1.46), ease_out(t, 2))
    loc = Vector(loc) + Vector(shake(f, 0.010, 2.3)) * (1 - t)
    cam2.location = loc
    look_at(cam2, vlerp((0, 0, 1.05), (0, 0, 1.45), smooth(t * 1.3)))
    cam2.data.lens = lerp(32, 36, t)
    cam2.keyframe_insert("location", frame=f)
    cam2.keyframe_insert("rotation_euler", frame=f)
    cam2.data.keyframe_insert("lens", frame=f)

CAM_MOVES = [
    (cam3, 281, (0.85, -2.95, 1.15), (0.12, -2.32, 1.50), (0, 0, 1.45), 43, 40),
    (cam4, 450, (1.35, -2.95, 1.78), (-0.42, -2.34, 1.36), (0, 0, 1.45), 44, 40),
    (cam5, 619, (0.40, -2.92, 0.62), (0.10, -2.40, 1.58), (0, 0, 1.45), 42, 40),
    (cam6, 788, (0.02, -2.85, 2.10), (0.16, -2.42, 1.40), (0, 0, 1.45), 43, 41),
    (cam7, 956, (0.02, -2.25, 1.45), (0.02, -3.45, 1.48), (0, 0, 1.45), 39, 36),
]
for cam, start, a, b, tgt, l0, l1 in CAM_MOVES:
    for f in range(start, start + P_LEN):
        t = smooth((f - start) / (P_LEN - 1))
        loc = Vector(vlerp(a, b, t)) + Vector(shake(f, 0.004, 3.0 + start))
        cam.location = loc
        look_at(cam, tgt)
        cam.data.lens = lerp(l0, l1, t)
        cam.keyframe_insert("location", frame=f)
        cam.keyframe_insert("rotation_euler", frame=f)
        cam.data.keyframe_insert("lens", frame=f)

for f in range(REV_A, REV_B + 1):
    t = smooth((f - REV_A) / (REV_B - REV_A))
    cam8.location = (0, lerp(-1.90, -1.48, t), lerp(0.46, 0.86, ease_out(t, 1.5)))
    look_at(cam8, (0, 0, lerp(0.38, 0.54, t)))
    cam8.data.lens = lerp(44, 50, t)
    cam8.keyframe_insert("location", frame=f)
    cam8.keyframe_insert("rotation_euler", frame=f)
    cam8.data.keyframe_insert("lens", frame=f)

for f in range(LOGO_A, F_END + 1):
    t = smooth((f - LOGO_A) / (F_END - LOGO_A))
    cam9.location = (0, lerp(-4.70, -4.42, t), 2.30)
    look_at(cam9, (0, 0, 2.30))
    cam9.keyframe_insert("location", frame=f)
    cam9.keyframe_insert("rotation_euler", frame=f)

# ---------------------------------------------------------------- linearize
try:
    n = 0
    for act in bpy.data.actions:
        for layer in act.layers:
            for strip in layer.strips:
                for slot in act.slots:
                    cb = strip.channelbag(slot)
                    if cb:
                        for fc in cb.fcurves:
                            for kp in fc.keyframe_points:
                                kp.interpolation = "LINEAR"
                                n += 1
    print("linearized keys", n)
except Exception as e:
    print("linearize fail", e)

# ---------------------------------------------------------------- compositor
try:
    scene.use_nodes = True
    ng = bpy.data.node_groups.new("LoOSComp", "CompositorNodeTree")
    ng.interface.new_socket("Image", in_out="OUTPUT", socket_type="NodeSocketColor")
    out = ng.nodes.new("NodeGroupOutput")
    rl = ng.nodes.new("CompositorNodeRLayers")
    glare = ng.nodes.new("CompositorNodeGlare")
    glare.inputs["Type"].default_value = "Fog Glow"
    glare.inputs["Quality"].default_value = "High"
    glare.inputs["Threshold"].default_value = 1.25
    glare.inputs["Strength"].default_value = 0.55
    glare.inputs["Size"].default_value = 0.55
    lens = ng.nodes.new("CompositorNodeLensdist")
    lens.inputs["Distortion"].default_value = 0.0
    lens.inputs["Dispersion"].default_value = 0.005
    ng.links.new(rl.outputs["Image"], glare.inputs["Image"])
    ng.links.new(glare.outputs["Image"], lens.inputs["Image"])
    ng.links.new(lens.outputs["Image"], out.inputs[0])
    scene.compositing_node_group = ng
    print("compositor ok")
except Exception as e:
    print("compositor fail", e)

scene.frame_set(1)
out = os.path.join(ROOT, "loos_film.blend")
bpy.ops.wm.save_as_mainfile(filepath=out)
print("SAVED", out, "objects", len(bpy.data.objects))
