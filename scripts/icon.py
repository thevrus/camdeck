"""Camdeck icon: the face of a premium webcam. Satin graphite body, brushed aluminium lens bezel,
coated glass lens, amber status LED as the glint. Rendered with Blender 5.x and the maquette skill.

Icon Composer layer (full bleed; macOS masks it to its squircle):
    blender -b --python-exit-code 1 -P scripts/icon.py -- $PWD/scripts/Camdeck.icon/Assets/camdeck.png 1024 512 bleed=true
README/site icon (body at 824/1024 with transparent margin):
    blender -b --python-exit-code 1 -P scripts/icon.py -- /tmp/icon-1024.png 1024 512
"""
import os, sys, math, bpy
sys.dont_write_bytecode = True
SKILL = os.environ.get("MAQUETTE_SKILL", os.path.expanduser("~/.claude/skills/maquette"))
sys.path.insert(0, os.path.join(SKILL, "scripts"))
from iconlib import *

OUT, RES, SAMPLES = args()
O = opts(lens=2.45, gloss=650, film=420, bleed=False)
setup()

TILT, THICK = VIEW["relief"]
body = plate(n=5.0, thickness=THICK)
R = O["lens"]                        # bezel outer radius
LX, LY = 0.0, -0.15                  # lens centre
EX, EY = 2.72, 2.72                  # LED centre

def circle(r, cx=0.0, cy=0.0, pts=128):
    return [(cx + r * math.cos(2 * math.pi * i / pts), cy + r * math.sin(2 * math.pi * i / pts)) for i in range(pts)]

def disc(name, r, z0, z1, material, bevel=0.0, cx=LX, cy=LY):
    d = slab(name, circle(r, cx, cy), z0, z1, bevel, segs=6)
    d.data.materials.append(material); return d

# seat milled into the body around the lens, a deep lens bore, and a pocket for the LED
cut(body, slab("seat", circle(R + 0.14, LX, LY), TOP - 0.12, TOP + 1))
cut(body, slab("bore", circle(R - 0.42, LX, LY), TOP - 0.45, TOP + 1))
cut(body, slab("ledpocket", circle(0.58, EX, EY), TOP - 0.10, TOP + 1))
# no soften on the body: its bevel saw-toothed the seat rim
body.data.materials.append(plastic("graphite", (0.032, 0.034, 0.04, 1), finish="satin"))

# brushed aluminium bezel ring
ALU = metal("alu", (0.55, 0.57, 0.62, 1), rough=0.32, aniso=0.5, brushed=True, wear=0.3)
bez = disc("bezel", R, TOP - 0.12, TOP + 0.2, ALU, bevel=0.07)
cut(bez, slab("bez_in", circle(R - 0.42, LX, LY), TOP - 0.2, TOP + 1)); soften(bez, 0.05, 4)

# black barrel stepping down into the bore
BLACK = plastic("barrel", (0.012, 0.012, 0.014, 1), finish="satin")
barrel = disc("barrel", R - 0.42, TOP - 0.44, TOP - 0.04, BLACK)
cut(barrel, slab("step1", circle(R - 0.6, LX, LY), TOP - 0.14, TOP + 1))
cut(barrel, slab("step2", circle(R - 0.82, LX, LY), TOP - 0.26, TOP + 1)); soften(barrel, 0.015, 3)

# coated inner element and dark pupil at the bottom of the bore
COAT = metal("coat", (0.22, 0.18, 0.62, 1), rough=0.14)
disc("coat", R - 0.82, TOP - 0.3, TOP - 0.26, COAT)
disc("ring", R - 1.35, TOP - 0.26, TOP - 0.255, metal("ring", (0.06, 0.06, 0.07, 1), rough=0.35))
disc("pupil", R - 1.5, TOP - 0.255, TOP - 0.25, plastic("pupil", (0.004, 0.004, 0.006, 1), finish="gloss"))

# domed front glass with a thin-film coating
LENS = glass("lens", (0.9, 0.92, 1.0, 1), ior=1.52)
b = LENS.node_tree.nodes["Principled BSDF"]
if "Thin Film Thickness" in b.inputs:
    b.inputs["Thin Film Thickness"].default_value = O["film"]; b.inputs["Thin Film IOR"].default_value = 1.38
bpy.ops.mesh.primitive_uv_sphere_add(segments=96, ring_count=48, radius=R - 0.64, location=(LX, LY, TOP - 0.2))
dome = smooth(bpy.context.active_object); dome.scale.z = 0.3; dome.data.materials.append(LENS)

# amber status LED: the glint
disc("ledbezel", 0.54, TOP - 0.10, TOP + 0.04, metal("ledbez", (0.1, 0.1, 0.11, 1), rough=0.25), 0.02, EX, EY)
bpy.ops.mesh.primitive_uv_sphere_add(segments=64, ring_count=32, radius=0.42, location=(EX, EY, TOP + 0.02))
led = smooth(bpy.context.active_object); led.scale.z = 0.55
led.data.materials.append(glass("led", (1.0, 0.32, 0.0, 1), ior=1.5, glow=(1.0, 0.36, 0.0, 1), glow_strength=0.6))
point("ledglow", (EX, EY, TOP - 0.02), 0.3, (1.0, 0.6, 0.15))

cam = camera(tilt=TILT)
studio(cam, finish="satin", gloss=O["gloss"], gloss_at=(-1.6, 1.4), gloss_size=5, world=0.1)
fit(cam, body, grid=1.0 if O["bleed"] else GRID)
render(OUT, RES, SAMPLES)
