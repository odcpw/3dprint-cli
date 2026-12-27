"""Render named views of a mesh file with headless Blender (Workbench engine, no GPU needed).

Two uses:
  * verify a generated GLB visually (smoke test):  front/left/back/right/top turntable PNGs
  * fallback multi-view INPUTS when no reference sheet is available: render the four
    canonical views of an existing mesh on a neutral background at 1024x1024.

Usage:
  blender --factory-startup -b --python render-views.py -- --mesh FILE --out-dir DIR
          [--prefix NAME] [--size 1024] [--views front,left,back,right,top]
          [--bg 0.5,0.5,0.5] [--transparent] [--ortho]

Views are named in glTF terms (+Y up, "front" = the +Z face) and expressed in
Blender's Z-up world, because Blender's glTF importer maps glTF (x, y, z) to
Blender (x, -z, y): "front" looks at the mesh from Blender -Y (= glTF +Z),
"back" from +Y, "left" from -X, "right" from +X, "top" from +Z (= glTF +Y).
OBJ/PLY/STL files are imported as they are (Blender's own Z-up convention).
Output: <out-dir>/<prefix>-<view>.png and <out-dir>/<prefix>-views.json.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import sys
from pathlib import Path

import bpy
from mathutils import Matrix, Vector
from bpy_extras.object_utils import world_to_camera_view

CAMERA_FIELDS = ('ortho_scale', 'lens', 'sensor_width', 'sensor_height', 'shift_x', 'shift_y',
                 'clip_start', 'clip_end', 'sensor_fit', 'type')


def affine(value):
    if (not isinstance(value, list) or len(value) != 4
            or any(not isinstance(row, list) or len(row) != 4 for row in value)
            or any(type(x) not in (int, float) or not math.isfinite(x) for row in value for x in row)
            or value[3] != [0, 0, 0, 1]):
        raise ValueError('Expected a finite affine 4x4 matrix')
    result = Matrix(value)
    if abs(result.determinant()) < 1e-12:
        raise ValueError('Singular coordinate transform')
    return result


def read_settings(path):
    with open(path, encoding='utf-8') as stream:
        raw = stream.read(1024 * 1024 + 1)
    if len(raw) > 1024 * 1024:
        raise ValueError('Settings file exceeds 1 MiB')
    try:
        return json.loads(raw)
    except json.JSONDecodeError as exc:
        raise ValueError(f'Invalid settings JSON: {path}: {exc.msg}') from exc


def load_cameras(path, size, views, units):
    data = read_settings(path)
    if (not isinstance(data, dict) or data.get('schema') != '3dp/cameras/1'
            or data.get('frame') != 'blender-z-up' or data.get('units') not in ('mm', 'model')
            or data.get('image_size') != [size, size] or data.get('pixel_aspect') != [1, 1]
            or (units is not None and units != data['units'])):
        raise ValueError('Camera schema, frame, units or image dimensions disagree')
    for view in views:
        if not isinstance(data.get('views'), dict):
            raise ValueError('Expected named cameras')
        item = data.get('views', {}).get(view)
        if not isinstance(item, dict) or any(field not in item for field in CAMERA_FIELDS):
            raise ValueError('Missing camera for ' + view)
        pose = affine(item.get('matrix_world'))
        if item.get('direction') != list(VIEW_DIRS[view]):
            raise ValueError('Named view direction disagrees')
        rotation = pose.to_3x3()
        if any(abs((rotation.transposed() @ rotation)[i][j] - int(i == j)) > 1e-5
               for i in range(3) for j in range(3)) or rotation.determinant() < 0:
            raise ValueError('Camera pose must be rigid and right-handed')
        if item['type'] not in ('ORTHO', 'PERSP') or item['sensor_fit'] not in ('AUTO', 'HORIZONTAL', 'VERTICAL'):
            raise ValueError('Invalid camera projection')
        for key in CAMERA_FIELDS[:-2]:
            value = item[key]
            if type(value) not in (float, int) or not math.isfinite(value):
                raise ValueError('Non-finite camera parameter: ' + key)
            if key not in ('shift_x', 'shift_y') and value <= 0:
                raise ValueError('Camera parameter must be positive: ' + key)
            prop = bpy.types.Camera.bl_rna.properties[key]
            if not prop.hard_min <= value <= prop.hard_max:
                raise ValueError('Camera parameter outside renderer range: ' + key)
        if item['clip_end'] <= item['clip_start']:
            raise ValueError('Invalid clipping range')
    return data


def camera_state(cam):
    return {'matrix_world': [list(row) for row in cam.matrix_world],
            **{field: getattr(cam.data, field) for field in CAMERA_FIELDS}}


def clipping(scene, cam, objs):
    projected = [world_to_camera_view(scene, cam, obj.matrix_world @ Vector(corner))
                 for obj in objs for corner in obj.bound_box]
    outside = sum(not (0 <= p.x <= 1 and 0 <= p.y <= 1
                       and cam.data.clip_start <= p.z <= cam.data.clip_end) for p in projected)
    return {'possible_clipping': bool(outside), 'outside_bbox_corners': outside,
            'method': 'conservative object bounding boxes; not visible-surface coverage'}

VIEW_DIRS = {
    # camera position direction from the bbox centre, in Blender's Z-up world
    "front": Vector((0.0, -1.0, 0.0)),
    "back": Vector((0.0, 1.0, 0.0)),
    "left": Vector((-1.0, 0.0, 0.0)),
    "right": Vector((1.0, 0.0, 0.0)),
    "top": Vector((0.0, 0.0, 1.0)),
    "three_quarter": Vector((1.0, -1.0, 0.6)).normalized(),
}


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else []
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--mesh", required=True)
    ap.add_argument("--out-dir", required=True)
    ap.add_argument("--prefix", default=None)
    ap.add_argument("--size", type=int, default=1024)
    ap.add_argument("--views", default="front,left,back,right,top")
    ap.add_argument("--bg", default="0.5,0.5,0.5", help="world/background colour r,g,b in 0..1")
    ap.add_argument("--transparent", action="store_true", help="RGBA output with transparent background")
    ap.add_argument("--ortho", action="store_true", help="orthographic camera (default perspective 35 mm)")
    ap.add_argument("--fill", type=float, default=0.85, help="object's longest side as a fraction of the frame")
    ap.add_argument("--color", default="single", choices=["single", "vertex", "texture", "material"],
                    help="Workbench colour source: single (clay), vertex (colour attribute), texture (material image), material")
    ap.add_argument("--lighting", default="studio", choices=["studio", "flat"],
                    help="flat disables studio shading and cavity effects for colour inspection")
    ap.add_argument("--surface-normals", default="source", choices=["source", "flat", "smooth"],
                    help="Display normals only; use the same setting when comparing GLB with STL")
    ap.add_argument('--cameras-in', help='Reuse saved cameras without fitting this mesh')
    ap.add_argument('--units', choices=['mm', 'model'], default=None)
    ap.add_argument('--mesh-transform', help='Explicit 4x4 affine JSON applied after mesh import')
    args = ap.parse_args(argv)
    if not 16 <= args.size <= 4096 or not 0 < args.fill <= 1:
        ap.error('Size must be 16..4096 and fill must be in (0,1]')
    unknown = set(args.views.split(',')) - set(VIEW_DIRS)
    if unknown:
        ap.error('Unknown views: ' + ', '.join(sorted(unknown)) + '; use ' + ', '.join(VIEW_DIRS))
    return args


def import_mesh(path: str) -> list:
    ext = os.path.splitext(path)[1].lower()
    before = set(bpy.data.objects)
    if ext in (".glb", ".gltf"):
        bpy.ops.import_scene.gltf(filepath=path)
    elif ext == ".obj":
        bpy.ops.wm.obj_import(filepath=path)
    elif ext == ".ply":
        bpy.ops.wm.ply_import(filepath=path)
    elif ext == ".stl":
        bpy.ops.wm.stl_import(filepath=path)
    else:
        raise SystemExit(f"unsupported mesh format: {ext}")
    new = [o for o in bpy.data.objects if o not in before and o.type == "MESH"]
    if not new:
        raise SystemExit("no mesh objects imported")
    return new


def world_bbox(objs: list) -> tuple[Vector, Vector]:
    lo = Vector((math.inf,) * 3)
    hi = Vector((-math.inf,) * 3)
    for o in objs:
        for c in o.bound_box:
            w = o.matrix_world @ Vector(c)
            lo = Vector(min(a, b) for a, b in zip(lo, w))
            hi = Vector(max(a, b) for a, b in zip(hi, w))
    return lo, hi


def main() -> None:
    args = parse_args()
    mesh_sha256 = hashlib.sha256(Path(args.mesh).read_bytes()).hexdigest()
    prefix = args.prefix or os.path.splitext(os.path.basename(args.mesh))[0]
    if Path(prefix).name != prefix or prefix in ('.', '..'):
        raise ValueError('Prefix must be a filename')
    views = args.views.split(',')
    if len(views) != len(set(views)):
        raise ValueError('Duplicate views')
    cameras = load_cameras(args.cameras_in, args.size, views, args.units) if args.cameras_in else None
    transform = None
    if args.mesh_transform:
        transform = affine(read_settings(args.mesh_transform))
    for suffix in [*(v+'.png' for v in views), 'views.json', 'cameras.json']:
        if (Path(args.out_dir)/(prefix+'-'+suffix)).exists():
            raise FileExistsError('Render output already exists: '+prefix+'-'+suffix)
    os.makedirs(args.out_dir, exist_ok=True)

    # clean factory scene
    bpy.ops.wm.read_factory_settings(use_empty=True)
    scene = bpy.context.scene
    objs = import_mesh(args.mesh)
    if transform is not None:
        for obj in objs:
            obj.matrix_world = transform @ obj.matrix_world
    bpy.context.view_layer.update()
    if args.surface_normals != "source":
        for obj in objs:
            obj.data.polygons.foreach_set('use_smooth', [args.surface_normals == "smooth"] * len(obj.data.polygons))
    lo, hi = world_bbox(objs)
    centre = (lo + hi) / 2
    extent = hi - lo
    radius = extent.length / 2 if extent.length > 0 else 1.0
    if not all(math.isfinite(v) for v in (*lo, *hi)):
        raise ValueError('Non-finite mesh bounds')
    n_verts = sum(len(o.data.vertices) for o in objs)
    n_faces = sum(len(o.data.polygons) for o in objs)

    # render settings: Workbench (CPU-safe), studio light, flat grey material colour
    scene.render.engine = "BLENDER_WORKBENCH"
    scene.display.shading.light = args.lighting.upper()
    scene.display.shading.color_type = args.color.upper()
    scene.display.shading.single_color = (0.75, 0.72, 0.68)
    if args.color == "vertex":
        for o in objs:
            if o.data.color_attributes and not o.data.color_attributes.active_color:
                o.data.color_attributes.active_color = o.data.color_attributes[0]
    scene.display.shading.show_cavity = args.lighting == "studio"
    scene.display.shading.cavity_type = "BOTH"
    scene.display.shading.show_shadows = False
    scene.render.resolution_x = args.size
    scene.render.resolution_y = args.size
    scene.render.resolution_percentage = 100
    scene.render.image_settings.file_format = "PNG"
    scene.render.image_settings.color_mode = "RGBA" if args.transparent else "RGB"
    scene.render.film_transparent = bool(args.transparent)
    r, g, b = (float(v) for v in args.bg.split(","))
    world = bpy.data.worlds.new("smoke_world")
    scene.world = world
    world.color = (r, g, b)
    try:
        scene.view_settings.view_transform = "Standard"
    except TypeError:
        pass

    cam_data = bpy.data.cameras.new("smoke_cam")
    cam = bpy.data.objects.new("smoke_cam", cam_data)
    scene.collection.objects.link(cam)
    scene.camera = cam
    if args.ortho:
        cam_data.type = "ORTHO"
        cam_data.ortho_scale = (2 * radius) / args.fill
        distance = radius * 4
    else:
        cam_data.type = "PERSP"
        cam_data.lens = 50.0
        fov = 2 * math.atan(cam_data.sensor_width / (2 * cam_data.lens))
        distance = (radius / args.fill) / math.tan(fov / 2)
    cam_data.clip_start = distance * 0.01
    cam_data.clip_end = distance * 10

    results = []
    saved = {'schema': '3dp/cameras/1', 'frame': 'blender-z-up',
             'units': cameras['units'] if cameras else (args.units or 'model'),
             'image_size': [args.size, args.size], 'pixel_aspect': [1, 1], 'views': {}}
    for name in [v.strip() for v in args.views.split(",") if v.strip()]:
        direction = VIEW_DIRS[name]
        cam.location = centre + direction * distance
        look = (centre - cam.location).normalized()
        if name == "top":
            # straight down along world -Z: track-to is degenerate there, and the default
            # camera already looks along its local -Z with image-up = world +Y.
            cam.rotation_euler = (0.0, 0.0, 0.0)
        else:
            # track local -Z onto the target, keep the camera's local Y aligned with world +Z (up)
            cam.rotation_euler = look.to_track_quat("-Z", "Y").to_euler()
        if cameras:
            state = cameras['views'][name]
            cam.matrix_world = Matrix(state['matrix_world'])
            for field in CAMERA_FIELDS:
                setattr(cam_data, field, state[field])
        bpy.context.view_layer.update()
        saved['views'][name] = camera_state(cam)
        saved['views'][name]['direction'] = list(direction)
        out = os.path.join(args.out_dir, f"{prefix}-{name}.png")
        scene.render.filepath = out
        bpy.ops.render.render(write_still=True)
        results.append({"view": name, "file": out, "camera_location": list(cam.location),
                        'sha256': hashlib.sha256(Path(out).read_bytes()).hexdigest(),
                        **clipping(scene, cam, objs)})
        print(json.dumps(results[-1]))

    if hashlib.sha256(Path(args.mesh).read_bytes()).hexdigest() != mesh_sha256:
        raise ValueError('Mesh changed during render; images cannot be bound to this source')
    sidecar = {
        "mesh": args.mesh, "mesh_sha256": mesh_sha256,
        "vertices": n_verts, "faces": n_faces,
        "bbox_min": [round(v, 5) for v in lo], "bbox_max": [round(v, 5) for v in hi],
        "extents": [round(v, 5) for v in extent], "size": args.size, "views": results,
        "colour_source": args.color, "lighting": args.lighting,
        "surface_normals": args.surface_normals,
        'cameras_reused': bool(cameras), 'cameras': saved,
        'mesh_transform': [list(row) for row in transform] if transform is not None else None,
    }
    with open(os.path.join(args.out_dir, f"{prefix}-cameras.json"), "x", encoding='utf-8') as fh:
        json.dump(saved, fh, indent=2, allow_nan=False)
    with open(os.path.join(args.out_dir, f"{prefix}-views.json"), "x", encoding='utf-8') as fh:
        json.dump(sidecar, fh, indent=2)
    print(json.dumps({"ok": True, "vertices": n_verts, "faces": n_faces, "extents": sidecar["extents"], "renders": len(results)}))


if __name__ == "__main__":
    main()
