"""FModeller adapter script: exact attached text (emboss or engrave) on one whole object.

Whole mode only. The modeller has already laid the text out from the declared font file,
measured its strokes and gaps, kept it clear of protected faces and probed that it sits on the
surface. It sends:

  attachments font.ttf        the exact font bytes (sha256 = args.font_sha256)
              footprint.json  the NonZero union of the glyph contours in the text plane (mm):
                              outer boundaries counter-clockwise, holes clockwise
  args operation              "union" (emboss) or "difference" (engrave)
       frame                  {origin, u, v, n}: world point = origin + u*a + v*b + n*t
       t_min_mm, t_max_mm     the solid spans t_min..t_max along n
       glyph_check            [{character, native_area_units2}] for the FreeType cross-check
       expected_operand_volume_mm3   reported beside the measured operand volume

This script:
1. builds the glyph solid from the footprint: one vertex ring per contour at t_min and at t_max,
   side walls along every contour edge, the top cap from bmesh.ops.triangle_fill (Blender's
   scanline fill, which nests holes and islands) and the bottom cap mirrored from it; it measures
   the solid's volume and checks that every edge has exactly two faces;
2. marks the solid's vertices and faces as having no parent (ID -1), applies an Exact Boolean
   modifier (union or difference) to the target, and triangulates the faces the Boolean merged
   into polygons;
3. clears every parent vertex ID whose vertex no longer sits at its parent's float32 position, so
   only untouched vertices are restored to their float64 input bits;
4. measures every glyph of glyph_check with Blender's own FreeType reader (a FONT curve of size 1
   filled flat), reported in Blender units for the modeller to compare.

The modeller decides acceptance: protected faces bit-exact, glyph areas, operand volume, volume
change, glyph-top area, shell count and all eight FM04 checks.
"""
import hashlib
import json
import math
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import adapter_io  # noqa: E402

import bmesh  # noqa: E402
import bpy  # noqa: E402
import numpy as np  # noqa: E402
from mathutils import Vector  # noqa: E402


def finite(value, name):
    if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value):
        raise ValueError(f'{name} must be a finite number')
    return float(value)


def vector3(value, name):
    if not isinstance(value, list) or len(value) != 3:
        raise ValueError(f'{name} must be three numbers')
    return Vector([finite(v, name) for v in value])


def build_operand(paths, frame, t_min, t_max):
    """Closed prism over the footprint paths between t_min and t_max."""
    origin, u, v, n = frame

    def world(a, b, t):
        return origin + u * a + v * b + n * t

    bm = bmesh.new()
    rings = []
    for path in paths:
        if len(path) < 3:
            raise ValueError('footprint path with fewer than three points')
        bottom = [bm.verts.new(world(a, b, t_min)) for a, b in path]
        top = [bm.verts.new(world(a, b, t_max)) for a, b in path]
        rings.append((bottom, top))
        k = len(path)
        for i in range(k):
            j = (i + 1) % k
            # Quad (a0, b0, b1, a1) faces outward for a counter-clockwise outer boundary and
            # for a clockwise hole alike.
            bm.faces.new((bottom[i], bottom[j], top[j]))
            bm.faces.new((bottom[i], top[j], top[i]))
    # Top cap: Blender's scanline fill of every top ring at once (holes and islands by
    # even-odd nesting); the bottom cap mirrors it on the bottom rings.
    below = {}
    cap_edges = []
    for bottom, top in rings:
        k = len(top)
        for i in range(k):
            below[top[i]] = bottom[i]
            edge = bm.edges.get((top[i], top[(i + 1) % k]))
            if edge is None:
                raise ValueError('a top ring edge is missing')
            cap_edges.append(edge)
    filled = bmesh.ops.triangle_fill(bm, use_beauty=True, use_dissolve=False, edges=cap_edges, normal=n)
    caps = [g for g in filled['geom'] if isinstance(g, bmesh.types.BMFace)]
    if not caps:
        raise ValueError('the footprint did not fill')
    cap_area = 0.0
    for face in caps:
        face.normal_update()
        if face.normal.dot(n) < 0.0:
            face.normal_flip()
        cap_area += face.calc_area()
        bm.faces.new([below[vtx] for vtx in reversed(face.verts)])
    bm.edges.ensure_lookup_table()
    nonmanifold = sum(1 for e in bm.edges if len(e.link_faces) != 2)
    volume = bm.calc_volume(signed=True)
    mesh = bpy.data.meshes.new('fm_text_operand')
    bm.to_mesh(mesh)
    bm.free()
    return mesh, {'faces': len(mesh.polygons), 'vertices': len(mesh.vertices), 'volume_mm3': volume,
                  'cap_area_mm2': cap_area, 'nonmanifold_edges': nonmanifold,
                  'closed': nonmanifold == 0 and volume > 0.0}


def freetype_areas(font_path, characters):
    font = bpy.data.fonts.load(str(font_path))
    out = []
    for item in characters:
        ch = item.get('character')
        if not isinstance(ch, str) or len(ch) != 1:
            raise ValueError('glyph_check characters must be single characters')
        curve = bpy.data.curves.new('fm_glyph', 'FONT')
        curve.body = ch
        curve.font = font
        curve.size = 1.0
        curve.fill_mode = 'BOTH'
        curve.resolution_u = 64
        obj = bpy.data.objects.new('fm_glyph', curve)
        bpy.context.collection.objects.link(obj)
        bpy.context.view_layer.update()
        mesh = bpy.data.meshes.new_from_object(obj.evaluated_get(bpy.context.evaluated_depsgraph_get()))
        out.append({'character': ch, 'area': sum(p.area for p in mesh.polygons),
                    'faces': len(mesh.polygons)})
        bpy.data.objects.remove(obj)
        bpy.data.meshes.remove(mesh)
    return out


def main():
    x = adapter_io.load()
    if x.mode != 'whole':
        raise ValueError('adapter_text_relief runs in whole mode only')
    adapter_io.require_args(x.args, ('operation', 'frame', 't_min_mm', 't_max_mm', 'font_sha256',
                                     'glyph_check', 'expected_operand_volume_mm3'))
    operation = x.args['operation']
    if operation not in ('union', 'difference'):
        raise ValueError('operation must be union or difference')
    frame_arg = x.args['frame']
    frame = tuple(vector3(frame_arg.get(k), f'frame.{k}') for k in ('origin', 'u', 'v', 'n'))
    t_min = finite(x.args['t_min_mm'], 't_min_mm')
    t_max = finite(x.args['t_max_mm'], 't_max_mm')
    if not t_min < t_max:
        raise ValueError('t_min_mm must be below t_max_mm')
    attachments = x.request.get('attachments') or {}
    font_path = x.root / attachments['font.ttf']
    digest = hashlib.sha256(font_path.read_bytes()).hexdigest()
    if digest != x.args['font_sha256']:
        raise ValueError(f'font attachment sha256 {digest} differs from {x.args["font_sha256"]}')
    footprint = json.loads((x.root / attachments['footprint.json']).read_text())
    if footprint.get('schema') != '3dp/model-text-footprint/1':
        raise ValueError('footprint.json has the wrong schema')
    paths = [[(finite(a, 'path'), finite(b, 'path')) for a, b in path] for path in footprint['paths']]

    target_mesh = adapter_io.build_mesh(x)
    target = bpy.data.objects.new('fm_target', target_mesh)
    bpy.context.collection.objects.link(target)
    faces_before = len(target_mesh.polygons)

    operand_mesh, operand = build_operand(paths, frame, t_min, t_max)
    operand['expected_volume_mm3'] = x.args['expected_operand_volume_mm3']
    nv, nf = len(operand_mesh.vertices), len(operand_mesh.polygons)
    operand_mesh.attributes.new(adapter_io.VERTEX_ID, 'INT', 'POINT').data.foreach_set(
        'value', np.full(nv, -1, np.int32))
    operand_mesh.attributes.new(adapter_io.FACE_ID, 'INT', 'FACE').data.foreach_set(
        'value', np.full(nf, -1, np.int32))
    cutter = bpy.data.objects.new('fm_text_operand', operand_mesh)
    bpy.context.collection.objects.link(cutter)

    started = time.monotonic()
    modifier = target.modifiers.new('fm_text', 'BOOLEAN')
    modifier.operation = 'UNION' if operation == 'union' else 'DIFFERENCE'
    modifier.solver = 'EXACT'
    modifier.object = cutter
    bpy.context.view_layer.objects.active = target
    bpy.ops.object.modifier_apply(modifier=modifier.name)
    boolean_s = time.monotonic() - started
    mesh = target.data

    bm = bmesh.new()
    bm.from_mesh(mesh)
    polygons = [f for f in bm.faces if len(f.verts) > 3]
    if polygons:
        bmesh.ops.triangulate(bm, faces=polygons, quad_method='BEAUTY', ngon_method='BEAUTY')
    bm.to_mesh(mesh)
    bm.free()

    # Keep a parent vertex ID only where the vertex still sits at its parent's float32 position.
    n = len(mesh.vertices)
    ids = np.empty(n, np.int32)
    mesh.attributes[adapter_io.VERTEX_ID].data.foreach_get('value', ids)
    co = np.empty(3 * n, np.float32)
    mesh.vertices.foreach_get('co', co)
    co = co.reshape(n, 3)
    parents = x.vertex_ids
    order = np.argsort(parents, kind='stable')
    sorted_parents = parents[order]
    as_u32 = ids.view(np.uint32)
    slot = np.minimum(np.searchsorted(sorted_parents, as_u32), max(len(parents) - 1, 0))
    known = (ids >= 0) & (sorted_parents[slot] == as_u32)
    rows = order[slot]
    same = np.zeros(n, bool)
    same[known] = (x.positions[rows[known]].astype(np.float32) == co[known]).all(axis=1)
    cleared = int(((ids >= 0) & ~same).sum())
    ids[~same] = -1
    mesh.attributes[adapter_io.VERTEX_ID].data.foreach_set('value', ids)

    glyphs = freetype_areas(font_path, x.args['glyph_check'])
    adapter_io.write_result(x, mesh, {
        'operation': operation,
        'operand': operand,
        'boolean': {'solver': 'EXACT', 'seconds': boolean_s, 'faces_before': faces_before,
                    'faces_after_triangulation': len(mesh.polygons), 'polygons_triangulated': len(polygons)},
        'vertex_ids': {'kept': int(same.sum()), 'cleared': cleared},
        'freetype': {'glyphs': glyphs, 'size': 1.0, 'resolution_u': 64,
                     'scale': 'Blender FONT size 1 = 1 / (head.yMax - head.yMin) per font unit'},
    })


main()
