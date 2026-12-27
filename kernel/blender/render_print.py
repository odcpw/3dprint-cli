"""Photographic render of a simulated print (`3dp/print-mesh/1`), beside the design, same camera.

    blender --factory-startup -b --python kernel/blender/render_print.py -- \
        --mesh OUT/print.mesh --output-dir OUT/photo [--design part.stl|coloured.glb] [--views iso,detail,side,top,under]
        [--size 1600] [--samples 64] [--colour-mode filament|risk] [--light raking|studio] [--no-floor]

`3dp simulate render` runs this under the conductor's limits. Cycles on the CPU (no GPU or EGL
needed). Units: the mesh is millimetres; it is scaled to metres so lights and subsurface
scattering use physical sizes. The material is extruded PLA: the filament colour, a glossy skin
with anisotropic sheen along each bead (the vertex attribute `tangent`), slight subsurface
translucency, and rougher where a support was torn off (`scar`). A raking key light at low
elevation shows layer lines and top-surface lines as a person holding the part sees them.

With --design, an STL uses the simulated PLA material; a GLB retains its authored materials.
The design is aligned to the printed paths by its bounding box when needed. Each view is written as
`<view>-design.png`, `<view>-printed.png` and `<view>-compare.png` (side by side).
"""
import argparse
import json
import math
import sys
from pathlib import Path

import bpy
import numpy as np
from mathutils import Matrix, Vector

MAGIC = b'3DPMESH1'
SCALE = 0.001                                      # mm -> m
VIEWS = ('iso', 'detail', 'side', 'top', 'under')


def arguments():
    argv = sys.argv[sys.argv.index('--') + 1:] if '--' in sys.argv else sys.argv[1:]
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument('--mesh', required=True, type=Path)
    p.add_argument('--frame-mesh', type=Path, help='shared bounds for matching support-state cameras and lights')
    p.add_argument('--output-dir', required=True, type=Path)
    p.add_argument('--design', type=Path)
    p.add_argument('--views', default='iso,detail,side')
    p.add_argument('--size', type=int, default=1600)
    p.add_argument('--samples', type=int, default=64)
    p.add_argument('--colour-mode', choices=('filament', 'risk', 'heat'), default='filament')
    p.add_argument('--light', choices=('raking', 'studio'), default='raking')
    p.add_argument('--detail-mm', type=float, default=0., help='width of the detail view (0 = a quarter of the part)')
    p.add_argument('--focus', help='x,y,z in printer mm the detail view looks at (default: part centre, top)')
    p.add_argument('--direction', help='dx,dy,dz: the detail view looks along -direction (camera placed at focus + '
                                       'direction), to match a photograph; default the preset detail direction')
    p.add_argument('--no-floor', action='store_true')
    p.add_argument('--subsurface', type=float, help='override the subsurface weight of the PLA (0 = opaque)')
    p.add_argument('--design-remesh-mm', type=float, default=0.,
                   help='voxel-remesh the design first (unions overlapping shells of a hand-made STL); 0 = off')
    a = p.parse_args(argv)
    a.views = [v for v in a.views.split(',') if v]
    bad = sorted(set(a.views) - set(VIEWS))
    if bad or not a.views:
        p.error(f'unknown views {bad}; choose from {", ".join(VIEWS)}')
    if not 64 <= a.size <= 4096 or not 1 <= a.samples <= 4096:
        p.error('--size in [64, 4096] and --samples in [1, 4096]')
    return a


def read_mesh(path):
    raw = path.read_bytes()
    if raw[:8] != MAGIC:
        raise SystemExit(f'{path} is not a 3dp print mesh')
    size = int.from_bytes(raw[8:12], 'little')
    header = json.loads(raw[12:12 + size])
    offset = 12 + size
    nv, nt = header['vertices'], header['triangles']
    pos = np.frombuffer(raw, '<f4', nv * 3, offset).reshape(nv, 3)
    offset += nv * 12
    tris = np.frombuffer(raw, '<i4', nt * 3, offset).reshape(nt, 3)
    offset += nt * 12
    attrs = {}
    for spec in header['attributes']:
        count = nv * spec['size']
        attrs[spec['name']] = np.frombuffer(raw, '<f4', count, offset).reshape(nv, spec['size'])
        offset += count * 4
    return header, pos, tris, attrs


def mesh_bounds(path):
    """Read just the positions; framing needs no triangles, attributes or Blender object."""
    with path.open('rb') as stream:
        if stream.read(8) != MAGIC:
            raise ValueError(f'{path} is not a 3dp print mesh')
        size = int.from_bytes(stream.read(4), 'little')
        header = json.loads(stream.read(size))
        count = header['vertices'] * 3
        positions = np.fromfile(stream, dtype='<f4', count=count)
    if not count or len(positions) != count or not np.isfinite(positions).all():
        raise ValueError(f'{path} has missing or invalid positions')
    positions = positions.reshape(-1, 3)
    return Vector(positions.min(axis=0)) * SCALE, Vector(positions.max(axis=0)) * SCALE


def build_object(name, pos, tris, attrs):
    mesh = bpy.data.meshes.new(name)
    mesh.vertices.add(len(pos))
    mesh.vertices.foreach_set('co', (pos * SCALE).astype(np.float32).ravel())
    mesh.loops.add(len(tris) * 3)
    mesh.loops.foreach_set('vertex_index', tris.astype(np.int32).ravel())
    mesh.polygons.add(len(tris))
    mesh.polygons.foreach_set('loop_start', np.arange(0, len(tris) * 3, 3, dtype=np.int32))
    mesh.update(calc_edges=True)
    # The exporter winds every face counter-clockwise seen from outside, so normals are used as
    # written; recomputing them per connected piece guesses wrong on short corner pieces.
    mesh.polygons.foreach_set('use_smooth', np.ones(len(tris), dtype=bool))
    if hasattr(mesh, 'set_sharp_from_angle'):          # flat bead tops stay flat, rounded sides stay round
        mesh.set_sharp_from_angle(angle=math.radians(38))
    for key, (kind, prop) in {'colour': ('FLOAT_COLOR', 'color'), 'risk': ('FLOAT_COLOR', 'color'),
                              'tangent': ('FLOAT_VECTOR', 'vector'), 'across': ('FLOAT', 'value'),
                              'part': ('FLOAT', 'value'), 'scar': ('FLOAT', 'value'), 'heat': ('FLOAT', 'value')}.items():
        if key not in attrs:
            continue
        data = attrs[key]
        layer = mesh.attributes.new(key, kind, 'POINT')
        if kind == 'FLOAT_COLOR':
            rgba = np.concatenate([data, np.ones((len(data), 1), np.float32)], axis=1)
            layer.data.foreach_set('color', rgba.astype(np.float32).ravel())
        else:
            layer.data.foreach_set(prop, data.astype(np.float32).ravel())
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.scene.collection.objects.link(obj)
    return obj


def pla_material(name, header, colour_mode, heat_ramp=False, design=False):
    look = header.get('material', {}) if header else {}
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    nt = mat.node_tree
    bsdf = nt.nodes.get('Principled BSDF')
    if design:
        colour = header.get('colour_linear', (0.8, 0.78, 0.72)) if header else (0.8, 0.78, 0.72)
        bsdf.inputs['Base Color'].default_value = (*colour, 1)
    else:
        attr = nt.nodes.new('ShaderNodeAttribute')
        attr.attribute_name = {'filament': 'colour', 'risk': 'risk', 'heat': 'heat'}[colour_mode]
        if colour_mode == 'heat':
            ramp = nt.nodes.new('ShaderNodeValToRGB')
            ramp.color_ramp.elements[0].color = (0.05, 0.1, 0.6, 1)
            ramp.color_ramp.elements[1].color = (0.9, 0.1, 0.05, 1)
            nt.links.new(attr.outputs['Fac'], ramp.inputs['Fac'])
            nt.links.new(ramp.outputs['Color'], bsdf.inputs['Base Color'])
        else:
            nt.links.new(attr.outputs['Color'], bsdf.inputs['Base Color'])
        tangent = nt.nodes.new('ShaderNodeAttribute')
        tangent.attribute_name = 'tangent'
        nt.links.new(tangent.outputs['Vector'], bsdf.inputs['Tangent'])
        bsdf.inputs['Anisotropic'].default_value = look.get('anisotropy', 0.45)
        scar = nt.nodes.new('ShaderNodeAttribute')
        scar.attribute_name = 'scar'
        rough = nt.nodes.new('ShaderNodeMath')
        rough.operation = 'MULTIPLY_ADD'
        nt.links.new(scar.outputs['Fac'], rough.inputs[0])
        rough.inputs[1].default_value = 0.45
        rough.inputs[2].default_value = look.get('roughness', 0.32)
        nt.links.new(rough.outputs['Value'], bsdf.inputs['Roughness'])
    if design:
        bsdf.inputs['Roughness'].default_value = look.get('roughness', 0.32)
    bsdf.inputs['IOR'].default_value = 1.46
    weight = look.get('subsurface_weight', 0.15)
    for key in ('Subsurface Weight',):
        if key in bsdf.inputs:
            bsdf.inputs[key].default_value = weight
    if 'Subsurface Radius' in bsdf.inputs:           # PLA scatters nearly neutrally; the default is skin-red
        bsdf.inputs['Subsurface Radius'].default_value = (1.0, 0.95, 0.9)
    if 'Subsurface Scale' in bsdf.inputs:
        bsdf.inputs['Subsurface Scale'].default_value = look.get('subsurface_radius_mm', 0.6) * SCALE
    if not design:
        # Overlapping beads are one fused body. Where two overlap, a ray leaving one bead meets the
        # other's surface from inside, often at zero distance (coplanar tops); that boundary is not
        # there in the plastic, so the ray passes through it instead of shadowing the bead black.
        geometry = nt.nodes.new('ShaderNodeNewGeometry')
        clear = nt.nodes.new('ShaderNodeBsdfTransparent')
        mix = nt.nodes.new('ShaderNodeMixShader')
        out = nt.nodes.get('Material Output')
        nt.links.new(geometry.outputs['Backfacing'], mix.inputs['Fac'])
        nt.links.new(bsdf.outputs['BSDF'], mix.inputs[1])
        nt.links.new(clear.outputs['BSDF'], mix.inputs[2])
        nt.links.new(mix.outputs['Shader'], out.inputs['Surface'])
    return mat


def bounds(objects):
    lo = Vector((math.inf,) * 3)
    hi = Vector((-math.inf,) * 3)
    for obj in objects:
        for c in obj.bound_box:
            w = obj.matrix_world @ Vector(c)
            lo = Vector((min(lo.x, w.x), min(lo.y, w.y), min(lo.z, w.z)))
            hi = Vector((max(hi.x, w.x), max(hi.y, w.y), max(hi.z, w.z)))
    return lo, hi


def design_objects(path, printed_lo, printed_hi, header, colour_mode, remesh_mm):
    before = set(bpy.context.scene.objects)
    extension = path.suffix.lower()
    if extension == '.stl':
        bpy.ops.wm.stl_import(filepath=str(path))
    elif extension == '.glb':
        if remesh_mm:
            raise ValueError('--design-remesh-mm requires STL; remeshing a GLB loses authored materials')
        bpy.ops.import_scene.gltf(filepath=str(path))
    else:
        raise ValueError('--design accepts STL or GLB')
    new = [obj for obj in bpy.context.scene.objects if obj not in before]
    meshes = [obj for obj in new if obj.type == 'MESH' and not obj.hide_render]
    if not meshes:
        raise ValueError(f'{path} contains no visible mesh')
    for obj in new:
        if obj.type in ('CAMERA', 'LIGHT'):
            bpy.data.objects.remove(obj, do_unlink=True)
    bpy.context.view_layer.update()
    raw_lo, raw_hi = bounds(meshes)
    printed_span = printed_hi - printed_lo
    raw_span = raw_hi - raw_lo
    if extension == '.stl':
        scale = SCALE
    else:
        # Region GLBs are exported in Blender millimetres; other GLBs may already be metres.
        # Choose the unit convention nearest the retained toolpath size, without fitting shape.
        def size_error(candidate):
            return sum(abs(math.log(raw_span[i] * candidate / printed_span[i]))
                       for i in range(3) if raw_span[i] > 0 and printed_span[i] > 0)
        scale = min((1.0, SCALE), key=size_error)
    scaling = Matrix.Scale(scale, 4)
    worlds = {obj: obj.matrix_world.copy() for obj in meshes}
    for obj in meshes:
        obj.parent = None
        obj.matrix_world = scaling @ worlds[obj]
        if extension == '.stl':
            obj.data.materials.append(pla_material('PLA design', header, colour_mode, design=True))
            for poly in obj.data.polygons:
                poly.use_smooth = False
        elif not obj.data.materials:
            obj.data.materials.append(pla_material('Unpainted design', header, colour_mode, design=True))
    bpy.context.view_layer.update()
    if extension == '.stl' and remesh_mm > 0:
        obj = meshes[0]
        remesh = obj.modifiers.new('union', 'REMESH')
        remesh.mode = 'VOXEL'
        remesh.voxel_size = remesh_mm  # modifier uses unscaled mesh object units (mm)
        bpy.context.view_layer.objects.active = obj
        bpy.ops.object.modifier_apply(modifier='union')
    design_lo, design_hi = bounds(meshes)
    design_span = design_hi - design_lo
    extent_ratios = [max(design_span[i] / printed_span[i], printed_span[i] / design_span[i])
                     if design_span[i] > 0 and printed_span[i] > 0 else None for i in range(3)]
    extent_mismatch = any(ratio is not None and ratio > 1.8 for ratio in extent_ratios)
    aligned = all(printed_lo[i] - 0.002 <= design_lo[i] and design_hi[i] <= printed_hi[i] + 0.002
                  for i in range(2))
    translation = Vector((0, 0, 0))
    if not aligned:
        translation = Vector(((printed_lo.x + printed_hi.x - design_lo.x - design_hi.x) / 2,
                              (printed_lo.y + printed_hi.y - design_lo.y - design_hi.y) / 2,
                              printed_lo.z - design_lo.z))
        for obj in meshes:
            obj.location += translation
    bpy.context.view_layer.update()
    return meshes, {'kind': extension[1:], 'objects': len(meshes), 'unit_scale': scale,
                    'translation_m': list(translation), 'authored_materials': extension == '.glb',
                    'extent_ratios': extent_ratios, 'extent_mismatch': extent_mismatch}


def scene_setup(size, samples):
    s = bpy.context.scene
    s.render.engine = 'CYCLES'
    s.cycles.device = 'CPU'
    s.cycles.samples = samples
    s.cycles.use_denoising = True
    try:
        s.cycles.denoiser = 'OPENIMAGEDENOISE'
    except TypeError:
        pass
    s.cycles.max_bounces = 6
    s.cycles.transparent_max_bounces = 16         # rays crossing the internal faces of overlapping beads
    s.render.resolution_x = size
    s.render.resolution_y = int(size * 0.75)
    s.render.film_transparent = False
    s.view_settings.exposure = -0.3
    s.view_settings.view_transform = 'AgX' if 'AgX' in [i.name for i in s.view_settings.bl_rna.properties['view_transform'].enum_items] else 'Filmic'
    world = bpy.data.worlds.new('studio')
    world.use_nodes = True
    bg = world.node_tree.nodes['Background']
    bg.inputs['Color'].default_value = (0.62, 0.64, 0.68, 1)
    bg.inputs['Strength'].default_value = 0.18
    s.world = world
    return s


def floor(lo, hi):
    extent = max(hi.x - lo.x, hi.y - lo.y) * 6
    bpy.ops.mesh.primitive_plane_add(size=extent, location=((lo.x + hi.x) / 2, (lo.y + hi.y) / 2, lo.z - 0.00002))
    plane = bpy.context.active_object
    mat = bpy.data.materials.new('build plate')
    mat.use_nodes = True
    b = mat.node_tree.nodes['Principled BSDF']
    b.inputs['Base Color'].default_value = (0.03, 0.03, 0.035, 1)
    b.inputs['Roughness'].default_value = 0.55
    plane.data.materials.append(mat)
    return plane


def lights(centre, radius, style, camera_direction):
    made = []
    azimuth = math.atan2(camera_direction.y, camera_direction.x)
    specs = ([(azimuth + math.radians(75), math.radians(18), 1.0, 0.35), (azimuth - math.radians(80), math.radians(35), 0.25, 0.8),
              (azimuth + math.pi, math.radians(55), 0.35, 0.6)] if style == 'raking'
             else [(azimuth + math.radians(40), math.radians(45), 1.0, 1.0), (azimuth - math.radians(60), math.radians(30), 0.5, 1.2),
                   (azimuth + math.pi, math.radians(60), 0.4, 1.0)])
    for az, el, share, size in specs:
        data = bpy.data.lights.new('light', 'AREA')
        distance = radius * 4
        data.size = radius * size
        data.energy = 5 * share * (distance / 0.3) ** 2
        light = bpy.data.objects.new('light', data)
        bpy.context.scene.collection.objects.link(light)
        light.location = centre + Vector((math.cos(az) * math.cos(el), math.sin(az) * math.cos(el), math.sin(el))) * distance
        light.rotation_euler = (centre - light.location).to_track_quat('-Z', 'Y').to_euler()
        made.append(light)
    return made


def camera(view, lo, hi, detail_mm, focus, detail_direction=None):
    centre = (lo + hi) / 2
    radius = max((hi - lo).length / 2, 1e-3)
    directions = {'iso': (-1.0, -1.3, 0.9), 'detail': detail_direction or (-0.6, -1.0, 0.75), 'side': (0.0, -1.0, 0.08),
                  'top': (0.0, -0.05, 1.0), 'under': (-1.0, -1.3, -0.7)}
    direction = Vector(directions[view]).normalized()
    data = bpy.data.cameras.new(view)
    cam = bpy.data.objects.new(view, data)
    bpy.context.scene.collection.objects.link(cam)
    data.sensor_width = 36
    target, frame = centre, radius * 2.2
    if view == 'detail':
        target = focus if focus is not None else Vector((centre.x, centre.y, hi.z))
        frame = (detail_mm * SCALE) if detail_mm > 0 else max(hi.x - lo.x, hi.y - lo.y) / 4
    distance = max(frame * 1.8, 0.02) if view == 'detail' else radius * 3.2
    data.lens = 36 * distance / frame
    cam.location = target + direction * distance
    cam.rotation_euler = (target - cam.location).to_track_quat('-Z', 'Y').to_euler()
    data.clip_start, data.clip_end = distance * 0.01, distance * 20
    bpy.context.scene.camera = cam
    return cam, direction, target


def compose(left, right, target):
    a = bpy.data.images.load(str(left))
    b = bpy.data.images.load(str(right))
    w, h = a.size
    pa = np.array(a.pixels[:], np.float32).reshape(h, w, 4)
    pb = np.array(b.pixels[:], np.float32).reshape(h, w, 4)
    gap = np.ones((h, max(w // 100, 4), 4), np.float32)
    joined = np.concatenate([pa, gap, pb], axis=1)
    out = bpy.data.images.new('compare', joined.shape[1], h, alpha=False)
    out.pixels[:] = joined.ravel()
    out.filepath_raw = str(target)
    out.file_format = 'PNG'
    out.save()


def main():
    args = arguments()
    bpy.ops.wm.read_factory_settings(use_empty=True)
    header, pos, tris, attrs = read_mesh(args.mesh)
    if args.subsurface is not None:
        header.setdefault('material', {})['subsurface_weight'] = args.subsurface
    printed = build_object('printed', pos, tris, attrs)
    printed.data.materials.append(pla_material('PLA printed', header, args.colour_mode))
    lo, hi = bounds([printed])
    if args.frame_mesh:
        lo, hi = mesh_bounds(args.frame_mesh)
    alignment_lo, alignment_hi = lo, hi
    alignment_frame = 'simulated mesh'
    report_path = args.mesh.parent / 'simulation.json'
    if report_path.is_file():
        report = json.loads(report_path.read_text())
        model_bounds = report.get('analysis', {}).get('model_path_bounds_mm')
        if (isinstance(model_bounds, list) and len(model_bounds) == 2
                and all(isinstance(row, list) and len(row) == 3 for row in model_bounds)
                and all(isinstance(v, (int, float)) and math.isfinite(v) for row in model_bounds for v in row)
                and all(model_bounds[0][i] <= model_bounds[1][i] for i in range(3))):
            alignment_lo = Vector(model_bounds[0]) * SCALE
            alignment_hi = Vector(model_bounds[1]) * SCALE
            alignment_frame = 'full model toolpath'
    design = []
    design_alignment = None
    if args.design:
        design, design_alignment = design_objects(args.design, alignment_lo, alignment_hi,
                                                  header, args.colour_mode,
                                                  args.design_remesh_mm)
        design_alignment['frame'] = alignment_frame
    s = scene_setup(args.size, args.samples)
    if not args.no_floor:
        floor(lo, hi)
    focus = None
    if args.focus:
        x, y, z = (float(v) * SCALE for v in args.focus.split(','))
        focus = Vector((x, y, z))
    args.output_dir.mkdir(parents=True, exist_ok=True)
    written = []
    cameras = {}
    for view in args.views:
        for obj in list(bpy.context.scene.objects):
            if obj.type in ('CAMERA', 'LIGHT'):
                bpy.data.objects.remove(obj)
        cam, direction, target = camera(view, lo, hi, args.detail_mm, focus,
                                        tuple(float(v) for v in args.direction.split(',')) if args.direction else None)
        cameras[view] = {'position_mm': [v / SCALE for v in cam.location],
                         'rotation_euler': list(cam.rotation_euler), 'lens_mm': cam.data.lens,
                         'clip_mm': [cam.data.clip_start / SCALE, cam.data.clip_end / SCALE]}
        lights(target, max((hi - lo).length / 2, 1e-3) if view != 'detail' else cam.data.clip_start * 60, args.light, direction)
        plate = bpy.context.scene.objects.get('Plane')
        if plate is not None:
            plate.hide_render = view == 'under'
        renders = []
        for label, shown in (('printed', [printed]), ('design', design)):
            if not shown:
                continue
            printed.hide_render = label != 'printed'
            for obj in design:
                obj.hide_render = label != 'design'
            target_png = args.output_dir / f'{view}-{label}.png'
            if target_png.exists():
                raise SystemExit(f'{target_png} exists; render into a fresh directory')
            s.render.filepath = str(target_png)
            bpy.ops.render.render(write_still=True)
            renders.append(target_png)
            written.append({'view': view, 'kind': label, 'path': str(target_png)})
        printed.hide_render = False
        if len(renders) == 2:
            composite = args.output_dir / f'{view}-compare.png'
            compose(renders[1], renders[0], composite)
            written.append({'view': view, 'kind': 'compare', 'path': str(composite)})
    (args.output_dir / 'render.json').write_text(json.dumps(
        {'schema': '3dp/sim-photo/1', 'mesh': str(args.mesh), 'design': str(args.design) if args.design else None,
         'images': written, 'samples': args.samples, 'light': args.light, 'colour_mode': args.colour_mode,
         'frame_mesh': str(args.frame_mesh or args.mesh),
         'frame_bounds_mm': [[v / SCALE for v in corner] for corner in (lo, hi)], 'cameras': cameras,
         'design_alignment': design_alignment,
         'blender': bpy.app.version_string}, indent=2) + '\n')
    print(json.dumps({'images': [w['path'] for w in written]}))


if __name__ == '__main__':
    main()
