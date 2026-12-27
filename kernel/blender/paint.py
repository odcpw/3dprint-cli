"""Transfer generated colours onto a printable solid and snap them to a filament palette.

Run headless:
  blender --factory-startup -b --python kernel/blender/paint.py -- \
      --solid body.stl --source coloured.glb --solidify-report report.json \
      --palette "pink:#E68CAA,purple:#833BCC,glow:#D7ED8C,white:#F5F5F2" \
      --out-3mf painted.3mf --out-blend painted.blend --report paint.json --renders renders/

The source is the generated mesh WITH colour (vertex colours or a UV texture), the solid is what
kernel/blender/solidify.py made from the geometry of the SAME generation. The solidify report
supplies the scale factor and floor cut so the source is put into the solid's frame exactly.
Every solid face gets the colour of the nearest source surface point, converted to Lab and snapped
to the nearest palette entry; labels are then majority-smoothed over face adjacency and regions
smaller than --min-region-faces are absorbed. Outputs: a painted 3MF (per-triangle paint_color for
multi-filament slicing), a .blend with one material per filament, renders, and a JSON report.
"""
import argparse
import json
import math
import os
import struct
import sys
import time
import zipfile
from xml.sax.saxutils import escape

import bpy
import bmesh
import numpy as np
from mathutils import Vector
from mathutils.bvhtree import BVHTree

# Bambu/Orca/QIDI 3MF per-triangle paint codes for extruders 1..8.
PAINT_CODES = ["4", "8", "0C", "1C", "2C", "3C", "4C", "5C"]


def parse_args():
    argv = sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--solid", required=True)
    p.add_argument("--source", required=True)
    p.add_argument("--solidify-report", required=True)
    p.add_argument("--palette", required=True, help="name:#RRGGBB,name:#RRGGBB,... in extruder order")
    p.add_argument("--out-3mf", required=True)
    p.add_argument("--out-blend", default="")
    p.add_argument("--report", required=True)
    p.add_argument("--renders", default="")
    p.add_argument("--smooth-iterations", type=int, default=6)
    p.add_argument("--min-region-faces", type=int, default=400)
    p.add_argument("--force", action="store_true")
    return p.parse_args(argv)


def log(msg):
    print(f"[paint] {msg}", file=sys.stderr, flush=True)


def select_only(obj):
    bpy.ops.object.select_all(action="DESELECT")
    obj.select_set(True)
    bpy.context.view_layer.objects.active = obj


def import_any(path):
    before = set(bpy.context.scene.objects)
    ext = os.path.splitext(path)[1].lower()
    if ext in (".glb", ".gltf"):
        bpy.ops.import_scene.gltf(filepath=path)
    elif ext == ".stl":
        bpy.ops.wm.stl_import(filepath=path)
    elif ext == ".obj":
        bpy.ops.wm.obj_import(filepath=path)
    else:
        raise ValueError(f"unsupported: {ext}")
    new = [o for o in bpy.context.scene.objects if o not in before]
    meshes = [o for o in new if o.type == "MESH"]
    for o in new:
        if o.type != "MESH":
            bpy.data.objects.remove(o, do_unlink=True)
    if not meshes:
        raise ValueError(f"no mesh in {path}")
    select_only(meshes[0])
    for o in meshes:
        o.select_set(True)
    if len(meshes) > 1:
        bpy.ops.object.join()
    obj = bpy.context.view_layer.objects.active
    select_only(obj)
    bpy.ops.object.transform_apply(location=True, rotation=True, scale=True)
    return obj


def hex_to_rgb(h):
    h = h.lstrip("#")
    return tuple(int(h[i:i + 2], 16) / 255.0 for i in (0, 2, 4))


def srgb_to_lab(rgb):
    def lin(c):
        return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4
    r, g, b = (lin(c) for c in rgb)
    x = (0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047
    y = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 1.0
    z = (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.08883
    def f(t):
        return t ** (1 / 3) if t > 0.008856 else 7.787 * t + 16 / 116
    fx, fy, fz = f(x), f(y), f(z)
    return np.array([116 * fy - 16, 500 * (fx - fy), 200 * (fy - fz)])


def sampling_diagnostics(src):
    """Bounded diagnostics; a face-centre sample is not texture coverage proof."""
    mesh=src.data
    ids=np.linspace(0,len(mesh.polygons)-1,min(128,len(mesh.polygons)),dtype=int)
    samples=[]
    if mesh.color_attributes:
        attribute=mesh.color_attributes.active_color or mesh.color_attributes[0]
        if attribute.domain not in ('POINT','CORNER'):raise ValueError('Vertex colour sampling requires POINT or CORNER data')
        for index in ids:
            face=mesh.polygons[int(index)]
            indices=face.loop_indices if attribute.domain=='CORNER' else face.vertices
            values=np.asarray([attribute.data[i].color_srgb[:3] for i in indices])
            samples.append({'face':int(index),'within_face_channel_span':np.ptp(values,axis=0).tolist()})
        return {'method':'mean source face corner/vertex RGB','source_faces':len(mesh.polygons),
                'sampled_faces':len(samples),'samples':samples,
                'coverage':'All source face means are sampled; subface vertex features are averaged, not preserved exactly.'}
    uv=mesh.uv_layers.active
    if uv:
        for index in ids:
            face=mesh.polygons[int(index)]
            values=np.asarray([uv.data[i].uv[:] for i in face.loop_indices])
            samples.append({'face':int(index),'mean_uv':values.mean(axis=0).tolist(),
                            'uv_span':np.ptp(values,axis=0).tolist(),'material_slot':face.material_index})
    return {'method':'one texel at mean loop UV per source face (or constant material)',
            'source_faces':len(mesh.polygons),'sampled_faces':len(samples),'samples':samples,
            'coverage':'Point samples only; no camera visibility or within-face texture coverage claim. Wide UV spans may hide detail.'}


def source_face_colours(src, expected=None, diagnostics=None):
    """Per-face sRGB colour of the source mesh from vertex colours or a base-colour texture."""
    me = src.data
    if diagnostics is not None:diagnostics.update(sampling_diagnostics(src))
    n = len(me.polygons)
    out = np.zeros((n, 3), dtype=np.float32)
    if me.color_attributes:
        if expected=='textured':
            raise ValueError('Expected texture sampling, but this source has vertex colours that take precedence')
        ca = me.color_attributes.active_color or me.color_attributes[0]
        if ca.domain not in ('POINT','CORNER'):raise ValueError('Vertex colour sampling requires POINT or CORNER data')
        vals = np.zeros(len(ca.data) * 4, dtype=np.float32)
        ca.data.foreach_get("color_srgb", vals)
        vals = vals.reshape(-1, 4)[:, :3]
        if ca.domain == "CORNER":
            for p in me.polygons:
                out[p.index] = vals[p.loop_start:p.loop_start + p.loop_total].mean(axis=0)
        else:
            for p in me.polygons:
                out[p.index] = vals[list(p.vertices)].mean(axis=0)
        return out, f"vertex colours ({ca.name}, {ca.domain})"
    if expected=='vertexcolour':
        raise ValueError('Expected vertex colours, but the source has no colour attribute')
    # texture path
    material_sources = {}
    for index, mat in enumerate(me.materials):
        if mat is None or not mat.use_nodes:
            raise ValueError("Source needs node-based materials or vertex colours")
        outputs = [node for node in mat.node_tree.nodes if node.type == 'OUTPUT_MATERIAL' and node.is_active_output]
        if len(outputs) != 1 or not outputs[0].inputs['Surface'].is_linked:
            raise ValueError(f"Material {mat.name} has no active surface shader")
        shader = outputs[0].inputs['Surface'].links[0].from_node
        if shader.type != 'BSDF_PRINCIPLED':
            raise ValueError(f"Unsupported surface shader in {mat.name}; bake a base-colour texture first")
        base = shader.inputs['Base Color']
        if not base.is_linked:
            linear = np.array(base.default_value[:3])
            rgb = np.where(linear <= .0031308, linear * 12.92, 1.055 * linear ** (1 / 2.4) - .055)
            material_sources[index] = (rgb, None)
            continue
        node = base.links[0].from_node
        if node.type != 'TEX_IMAGE' or node.image is None or base.links[0].from_socket.name != 'Color':
            raise ValueError(f"Unsupported Base Color link in {mat.name}; bake a base-colour texture first")
        if node.projection != 'FLAT' or node.extension != 'REPEAT' or node.inputs['Vector'].is_linked:
            raise ValueError(f"Unsupported UV mapping in {mat.name}; bake with default UV mapping first")
        if me.uv_layers.active is None:
            raise ValueError(f"Missing UV coordinates for {mat.name}")
        img = node.image
        w, h = img.size
        if not w or not h:
            raise ValueError(f"Missing image pixels for {mat.name}")
        px = np.empty(w * h * 4, dtype=np.float32)
        img.pixels.foreach_get(px)
        material_sources[index] = (px.reshape(h, w, 4)[:, :, :3], me.uv_layers.active.data)
    if expected=='textured' and not any(uv is not None for px,uv in material_sources.values()):
        raise ValueError('Expected a texture image, but the source has only constant materials')
    for p in me.polygons:
        if p.material_index not in material_sources:
            raise ValueError("Face references a missing material")
        px, uv = material_sources[p.material_index]
        if uv is None:
            out[p.index] = px
            continue
        h, w = px.shape[:2]
        u = v = 0.0
        for li in range(p.loop_start, p.loop_start + p.loop_total):
            u += uv[li].uv.x
            v += uv[li].uv.y
        u = (u / p.loop_total) % 1.0
        v = (v / p.loop_total) % 1.0
        out[p.index] = px[min(h - 1, int(v * h)), min(w - 1, int(u * w))]
    return out, f"base colour from {len(material_sources)} face materials"


def align_source_to_solid(src, transform):
    """Use the recorded affine transform; discarded floaters must not move the source."""
    for v in src.data.vertices:
        v.co = v.co * transform['scale'] + Vector(transform['translation_mm'])
    src.data.update()


def smooth_labels(bm, labels, iterations, k):
    faces = bm.faces
    faces.ensure_lookup_table()
    neigh = [[lf.index for e in f.edges for lf in e.link_faces if lf is not f] for f in faces]
    lab = labels.copy()
    for _ in range(iterations):
        new = lab.copy()
        for i, nb in enumerate(neigh):
            if not nb:
                continue
            counts = np.bincount(lab[nb], minlength=k)
            counts[lab[i]] += 1
            new[i] = int(np.argmax(counts))
        if np.array_equal(new, lab):
            break
        lab = new
    return lab, neigh


def absorb_small_regions(lab, neigh, min_faces, k):
    n = len(lab)
    seen = np.zeros(n, dtype=bool)
    absorbed = 0
    for start in range(n):
        if seen[start]:
            continue
        stack = [start]
        seen[start] = True
        region = []
        while stack:
            i = stack.pop()
            region.append(i)
            for j in neigh[i]:
                if not seen[j] and lab[j] == lab[start]:
                    seen[j] = True
                    stack.append(j)
        if len(region) < min_faces:
            border = np.zeros(k, dtype=int)
            for i in region:
                for j in neigh[i]:
                    if lab[j] != lab[start]:
                        border[lab[j]] += 1
            if border.sum() > 0:
                target = int(np.argmax(border))
                for i in region:
                    lab[i] = target
                absorbed += 1
    return lab, absorbed


def write_3mf(obj, labels, palette_names, path, region_metadata=None, coordinate_decimals=5):
    """Minimal 3MF with one object whose triangles carry paint_color codes (QIDI/Bambu convention)."""
    if type(coordinate_decimals) is not int or not 5<=coordinate_decimals<=9:
        raise ValueError('3MF coordinate_decimals must be 5..9')
    me = obj.data
    me.calc_loop_triangles()
    verts = me.vertices
    if len(labels)!=len(me.polygons) or not 1<=len(palette_names)<=len(PAINT_CODES):
        raise ValueError('Face labels or palette do not match export mesh')
    if any(int(label)<0 or int(label)>=len(palette_names) for label in labels):raise ValueError('Invalid export slot')
    parts = ["<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
             "<model unit=\"millimeter\" xml:lang=\"en-US\" xmlns=\"http://schemas.microsoft.com/3dmanufacturing/core/2015/02\">\n",
             " <metadata name=\"Application\">3dprint-cli paint.py</metadata>\n",
             " <resources>\n  <object id=\"1\" type=\"model\">\n   <mesh>\n    <vertices>\n"]
    for v in verts:
        world=obj.matrix_world @ v.co
        if not all(math.isfinite(value) for value in world):raise ValueError('Nonfinite exported coordinate')
        parts.append(f"     <vertex x=\"{world.x:.{coordinate_decimals}f}\" y=\"{world.y:.{coordinate_decimals}f}\" z=\"{world.z:.{coordinate_decimals}f}\"/>\n")
    parts.append("    </vertices>\n    <triangles>\n")
    counts = [0] * len(palette_names)
    for t in me.loop_triangles:
        code = PAINT_CODES[int(labels[t.polygon_index])]
        counts[int(labels[t.polygon_index])] += 1
        a, b, c = t.vertices
        parts.append(f"     <triangle v1=\"{a}\" v2=\"{b}\" v3=\"{c}\" paint_color=\"{code}\"/>\n")
    parts.append("    </triangles>\n   </mesh>\n  </object>\n </resources>\n <build>\n  <item objectid=\"1\"/>\n </build>\n</model>\n")
    content_types = ("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">"
                     "<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>"
                     "<Default Extension=\"model\" ContentType=\"application/vnd.ms-package.3dmanufacturing-3dmodel+xml\"/>"
                     "<Default Extension=\"json\" ContentType=\"application/json\"/></Types>")
    rels = ("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">"
            "<Relationship Target=\"/3D/3dmodel.model\" Id=\"rel0\" Type=\"http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel\"/></Relationships>")
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    with zipfile.ZipFile(path, "x", compression=zipfile.ZIP_DEFLATED) as z:
        z.writestr("[Content_Types].xml", content_types)
        z.writestr("_rels/.rels", rels)
        z.writestr("3D/3dmodel.model", "".join(parts))
        if region_metadata is not None:
            z.writestr('Metadata/3dp-regions.json',json.dumps(region_metadata,separators=(',',':'),allow_nan=False))
    return counts


def assign_materials(obj, labels, palette):
    obj.data.materials.clear()
    for name, hexcol in palette:
        mat = bpy.data.materials.new(name)
        r, g, b = hex_to_rgb(hexcol)
        mat.diffuse_color = (r, g, b, 1.0)
        obj.data.materials.append(mat)
    for p in obj.data.polygons:
        p.material_index = int(labels[p.index])
        p.use_smooth = True


def render_views(obj, outdir):
    os.makedirs(outdir, exist_ok=True)
    scene = bpy.context.scene
    scene.render.engine = "BLENDER_WORKBENCH"
    scene.display.shading.light = "STUDIO"
    scene.display.shading.color_type = "MATERIAL"
    scene.display.shading.show_cavity = True
    scene.render.resolution_x = 1024
    scene.render.resolution_y = 1024
    world = scene.world or bpy.data.worlds.new("bg")
    scene.world = world
    world.color = (0.85, 0.85, 0.85)
    xs = [v.co.x for v in obj.data.vertices]
    ys = [v.co.y for v in obj.data.vertices]
    zs = [v.co.z for v in obj.data.vertices]
    lo, hi = Vector((min(xs), min(ys), min(zs))), Vector((max(xs), max(ys), max(zs)))
    center = (lo + hi) / 2
    size = max(hi - lo) * 1.25
    cam_data = bpy.data.cameras.new("cam")
    cam_data.type = "ORTHO"
    cam_data.ortho_scale = size
    cam_data.clip_end = 10000
    cam = bpy.data.objects.new("cam", cam_data)
    scene.collection.objects.link(cam)
    scene.camera = cam
    views = {"front": Vector((0, -1, 0)), "back": Vector((0, 1, 0)), "left": Vector((-1, 0, 0)),
             "right": Vector((1, 0, 0)), "three_quarter": Vector((-1, -1, 0.6)).normalized()}
    out = {}
    for name, d in views.items():
        cam.location = center + d * size * 3
        cam.rotation_euler = (center - cam.location).to_track_quat("-Z", "Y").to_euler()
        scene.render.filepath = os.path.join(outdir, f"{name}.png")
        bpy.ops.render.render(write_still=True)
        out[name] = scene.render.filepath
    return out


def main():
    a = parse_args()
    t0 = time.time()
    for path in [a.out_3mf, a.report] + ([a.out_blend] if a.out_blend else []) + ([os.path.join(a.renders, v+'.png') for v in ['front','back','left','right','three_quarter']] if a.renders else []):
        if os.path.exists(path) and not a.force:
            raise FileExistsError(f"refusing to overwrite {path} (use --force)")
    palette = []
    for item in a.palette.split(","):
        name, hexcol = item.split(":")
        palette.append((name.strip(), hexcol.strip()))
    if len(palette) > len(PAINT_CODES):
        raise ValueError("at most 8 palette entries")
    pal_lab = np.stack([srgb_to_lab(hex_to_rgb(h)) for _, h in palette])
    with open(a.solidify_report, encoding="utf-8") as fh:
        rep = json.load(fh)
    if not rep.get('ok'):
        raise ValueError("Solidify report failed preparation checks; repair before painting")
    if 'source_transform' not in rep:
        raise ValueError("Solidify report lacks source_transform; regenerate it with the current solidify script")

    bpy.ops.wm.read_factory_settings(use_empty=True)
    scene = bpy.context.scene
    scene.unit_settings.system = "METRIC"
    scene.unit_settings.length_unit = "MILLIMETERS"
    scene.unit_settings.scale_length = 0.001
    solid = import_any(a.solid)
    solid.name = "solid"
    src = import_any(a.source)
    src.name = "source"
    align_source_to_solid(src, rep['source_transform'])
    colours, colour_kind = source_face_colours(src)
    log(f"source colours from {colour_kind}; {len(colours)} faces")

    # nearest source face for every solid face centre
    src_bm = bmesh.new()
    src_bm.from_mesh(src.data)
    tree = BVHTree.FromBMesh(src_bm)
    n = len(solid.data.polygons)
    labels = np.zeros(n, dtype=np.int64)
    dists = np.zeros(n, dtype=np.float32)
    raw_lab = np.zeros((n, 3), dtype=np.float32)
    for p in solid.data.polygons:
        hit = tree.find_nearest(p.center)
        if hit[0] is None:
            continue
        rgb = colours[hit[2]]
        lab = srgb_to_lab(tuple(float(c) for c in rgb))
        raw_lab[p.index] = lab
        labels[p.index] = int(np.argmin(((pal_lab - lab) ** 2).sum(axis=1)))
        dists[p.index] = hit[3]
    src_bm.free()
    raw_counts = np.bincount(labels, minlength=len(palette)).tolist()
    log(f"nearest-surface transfer done; median distance {float(np.median(dists)):.3f} mm; raw counts {raw_counts}")

    bm = bmesh.new()
    bm.from_mesh(solid.data)
    labels, neigh = smooth_labels(bm, labels, a.smooth_iterations, len(palette))
    labels, absorbed = absorb_small_regions(labels, neigh, a.min_region_faces, len(palette))
    bm.free()
    final_counts = np.bincount(labels, minlength=len(palette)).tolist()
    log(f"smoothed; absorbed {absorbed} small regions; final counts {final_counts}")

    assign_materials(solid, labels, palette)
    tri_counts = write_3mf(solid, labels, [p[0] for p in palette], a.out_3mf)
    bpy.data.objects.remove(src, do_unlink=True)
    renders = render_views(solid, a.renders) if a.renders else {}
    if a.out_blend:
        bpy.ops.wm.save_as_mainfile(filepath=a.out_blend)

    report = {
        "schema": "3dp/1", "command": "paint",
        "inputs": [{"path": a.solid}, {"path": a.source}, {"path": a.solidify_report}],
        "source_colour_kind": colour_kind,
        "palette": [{"extruder": i + 1, "name": nm, "hex": hx, "paint_code": PAINT_CODES[i]} for i, (nm, hx) in enumerate(palette)],
        "transfer": {"median_distance_mm": round(float(np.median(dists)), 3), "p95_distance_mm": round(float(np.percentile(dists, 95)), 3)},
        "faces_per_label_raw": raw_counts, "faces_per_label_final": final_counts,
        "triangles_per_extruder_3mf": tri_counts, "absorbed_regions": absorbed,
        "artifacts": [{"kind": "threemf_painted", "path": os.path.abspath(a.out_3mf)}] + ([{"kind": "blend", "path": os.path.abspath(a.out_blend)}] if a.out_blend else []) + [{"kind": "render", "view": k, "path": v} for k, v in renders.items()],
        "seconds": round(time.time() - t0, 1), "ok": True,
    }
    os.makedirs(os.path.dirname(os.path.abspath(a.report)), exist_ok=True)
    with open(a.report, "w", encoding="utf-8") as fh:
        json.dump(report, fh, indent=2)
    print(json.dumps(report))


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        print(json.dumps({'schema': '3dp/1', 'command': 'paint', 'ok': False,
                          'errors': [{'code': type(exc).__name__, 'message': str(exc)}]}))
        sys.stdout.flush()
        sys.stderr.flush()
        os._exit(4)
