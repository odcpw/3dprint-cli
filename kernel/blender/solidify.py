"""Turn a generated mesh (GLB/OBJ/STL) into one printable solid and report on it.

Run headless:
  blender --factory-startup -b --python kernel/blender/solidify.py -- \
      --in mesh.glb --out-stl body.stl --height-mm 100 --voxel-mm 0.22 \
      --target-faces 500000 --floor-mm 0.4 --report report.json --renders renders/

Steps: import, join, keep the largest connected piece, scale to the target height,
voxel remesh (one closed manifold shell), keep largest again, decimate, cut a flat floor,
check (non-manifold edges, islands, volume, bbox, thickness samples), export STL in
millimetres, render orthographic views. Prints one JSON report to stdout and to --report.
Blender units are treated as millimetres throughout.
"""
import argparse
import bisect
import json
import math
import os
import random
import sys
import time
import tomllib
from pathlib import Path

import bpy
import bmesh
from mathutils import Vector
from mathutils.bvhtree import BVHTree


def parse_args():
    argv = sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else []
    p = argparse.ArgumentParser()
    p.add_argument("--in", dest="inp", required=True)
    p.add_argument("--out-stl", required=True)
    p.add_argument("--height-mm", type=float, required=True)
    p.add_argument("--voxel-mm", type=float, default=0.22)
    p.add_argument("--skip-remesh", action="store_true",
                   help="Preserve an already closed, consistently wound surface; reject open input")
    p.add_argument("--target-faces", type=int, default=500000)
    p.add_argument("--floor-mm", type=float, default=0, help="Explicit floor cut; shortens the object by this amount")
    p.add_argument('--components', choices=['preserve', 'largest'], default='preserve')
    p.add_argument('--preserve-coordinates', action='store_true', help='Keep existing millimetre coordinates; no rescaling or grounding')
    p.add_argument('--fill-enclosed', action='store_true', help='Acknowledge that voxel reconstruction may fill cavities')
    p.add_argument("--report", required=True)
    p.add_argument("--renders", default="")
    p.add_argument("--thickness-samples", type=int, help='Override the estimator count in the threshold profile')
    p.add_argument("--force", action="store_true")
    p.add_argument("--thresholds", default=str(Path(__file__).resolve().parents[2] / "profiles/thresholds-default.toml"))
    return p.parse_args(argv)


def log(msg):
    print(f"[solidify] {msg}", file=sys.stderr, flush=True)


def select_only(obj):
    bpy.ops.object.select_all(action="DESELECT")
    obj.select_set(True)
    bpy.context.view_layer.objects.active = obj


def import_mesh(path):
    ext = os.path.splitext(path)[1].lower()
    if ext in (".glb", ".gltf"):
        bpy.ops.import_scene.gltf(filepath=path)
    elif ext == ".obj":
        bpy.ops.wm.obj_import(filepath=path)
    elif ext == ".stl":
        bpy.ops.wm.stl_import(filepath=path)
    else:
        raise ValueError(f"unsupported input format: {ext}")
    meshes = [o for o in bpy.context.scene.objects if o.type == "MESH"]
    if not meshes:
        raise ValueError("no mesh objects imported")
    for o in bpy.context.scene.objects:
        if o.type != "MESH":
            bpy.data.objects.remove(o, do_unlink=True)
    select_only(meshes[0])
    for o in meshes:
        o.select_set(True)
    if len(meshes) > 1:
        bpy.ops.object.join()
    obj = bpy.context.view_layer.objects.active
    select_only(obj)
    bpy.ops.object.transform_apply(location=True, rotation=True, scale=True)
    return obj


def weld_seams(obj, relative_tolerance):
    lo, hi = dims(obj)
    tolerance = (hi.z - lo.z) * relative_tolerance
    bm = bmesh.new()
    bm.from_mesh(obj.data)
    before = len(bm.verts)
    bmesh.ops.remove_doubles(bm, verts=list(bm.verts), dist=tolerance)
    removed = before - len(bm.verts)
    bm.to_mesh(obj.data)
    bm.free()
    obj.data.update()
    return removed


def keep_largest_component(obj, max_removed_fraction=1.0):
    """Delete every connected component except the one with most faces. Returns (kept_faces, removed_components, removed_faces)."""
    bm = bmesh.new()
    bm.from_mesh(obj.data)
    bm.faces.ensure_lookup_table()
    seen = [False] * len(bm.faces)
    comps = []
    for f in bm.faces:
        if seen[f.index]:
            continue
        stack = [f]
        seen[f.index] = True
        comp = []
        while stack:
            cur = stack.pop()
            comp.append(cur)
            for e in cur.edges:
                for lf in e.link_faces:
                    if not seen[lf.index]:
                        seen[lf.index] = True
                        stack.append(lf)
        comps.append(comp)
    comps.sort(key=len, reverse=True)
    removed_faces = sum(len(c) for c in comps[1:])
    if removed_faces > len(bm.faces) * max_removed_fraction:
        bm.free()
        raise ValueError("Removing disconnected regions would discard too much geometry; inspect the input or explicitly change the geometry threshold")
    if len(comps) > 1:
        doomed = [f for c in comps[1:] for f in c]
        bmesh.ops.delete(bm, geom=doomed, context="FACES")
        bm.to_mesh(obj.data)
    kept = len(comps[0]) if comps else 0
    bm.free()
    obj.data.update()
    return kept, len(comps) - 1, removed_faces


def dims(obj):
    xs = [v.co.x for v in obj.data.vertices]
    ys = [v.co.y for v in obj.data.vertices]
    zs = [v.co.z for v in obj.data.vertices]
    lo = Vector((min(xs), min(ys), min(zs)))
    hi = Vector((max(xs), max(ys), max(zs)))
    return lo, hi


def scale_and_ground(obj, height_mm):
    lo, hi = dims(obj)
    h = hi.z - lo.z
    if h <= 0:
        raise ValueError("mesh has zero height")
    factor = height_mm / h
    for v in obj.data.vertices:
        v.co = v.co * factor
    lo, hi = dims(obj)
    center = Vector(((lo.x + hi.x) / 2, (lo.y + hi.y) / 2, lo.z))
    for v in obj.data.vertices:
        v.co = v.co - center
    obj.data.update()
    return factor, list(-center)


def apply_modifier(obj, mod):
    select_only(obj)
    bpy.ops.object.modifier_apply(modifier=mod.name)


def voxel_remesh(obj, voxel_mm):
    mod = obj.modifiers.new("Voxel remesh", "REMESH")
    mod.mode = "VOXEL"
    mod.voxel_size = voxel_mm
    mod.use_smooth_shade = True
    apply_modifier(obj, mod)


def require_closed_surface(obj):
    bm = bmesh.new()
    try:
        bm.from_mesh(obj.data)
        if (not bm.faces or any(not e.is_manifold or not e.is_contiguous for e in bm.edges)
                or bm.calc_volume(signed=True) <= 0):
            raise ValueError('--skip-remesh requires a closed surface with consistent outward winding')
    finally:
        bm.free()


def decimate(obj, target_faces):
    # Collapse ratio is defined in triangles, even when the input is mostly quads.
    # Count the representation that STL exports, not editable polygon containers.
    obj.data.calc_loop_triangles()
    n = len(obj.data.loop_triangles)
    if n <= target_faces:
        return 1.0
    ratio = target_faces / n
    mod = obj.modifiers.new("Decimate", "DECIMATE")
    mod.ratio = ratio
    apply_modifier(obj, mod)
    return ratio


def floor_cut(obj, floor_mm):
    if floor_mm <= 0:
        return 0, 0
    lo, _ = dims(obj)
    z = lo.z + floor_mm
    select_only(obj)
    bpy.ops.object.mode_set(mode="EDIT")
    bpy.ops.mesh.select_all(action="SELECT")
    bpy.ops.mesh.bisect(plane_co=(0.0, 0.0, z), plane_no=(0.0, 0.0, 1.0), clear_inner=True, use_fill=True)
    bpy.ops.object.mode_set(mode="OBJECT")
    lo, _ = dims(obj)
    for v in obj.data.vertices:
        v.co.z -= lo.z
    obj.data.update()
    return floor_mm, lo.z


def contact_area(obj, tol=0.05):
    area = 0.0
    for p in obj.data.polygons:
        if all(abs(obj.data.vertices[i].co.z) <= tol for i in p.vertices):
            area += p.area
    return area


def sample_thickness(obj,samples,policy,target_limit):
    """Area-weighted normal chords, with separate targeted diagnostics and coverage."""
    if type(samples) is not int or not 1<=samples<=100000:raise ValueError('Thickness samples must be 1–100000')
    for key in ('origin_offset_mm','self_hit_tolerance_mm','targeted_radius_mm'):
        if type(policy[key]) not in (int,float) or not math.isfinite(policy[key]) or policy[key]<=0:
            raise ValueError('Invalid thickness estimator tolerance: '+key)
    if not 0<policy['min_valid_fraction']<=1 or not 0<=policy['min_exit_normal_dot']<=1:
        raise ValueError('Invalid thickness evidence fraction or grazing tolerance')
    for key,maximum in [('seed',2**32-1),('min_valid_samples',100000),('targeted_seed_count',32),('targeted_samples_per_seed',64)]:
        if type(policy[key]) is not int or not 0<=policy[key]<=maximum:raise ValueError('Invalid thickness estimator count: '+key)
    mesh=obj.data;mesh.calc_loop_triangles()
    triangles=list(mesh.loop_triangles);vertices=[v.co.copy() for v in mesh.vertices]
    cumulative=[];area=0.
    for triangle in triangles:
        area+=max(0.,triangle.area);cumulative.append(area)
    tree=BVHTree.FromPolygons(vertices,[tuple(t.vertices) for t in triangles],all_triangles=True)
    lo,hi=dims(obj);max_distance=(hi-lo).length+2*policy['origin_offset_mm']
    rng=random.Random(policy['seed']);measurements=[];failures=[]
    counts={'base':{},'targeted':{}}
    offset=policy['origin_offset_mm'];tolerance=policy['self_hit_tolerance_mm']

    def cast(point,normal,index,phase):
        status='degenerate_normal';value=None;hit=(None,None,None,None)
        if normal.length_squared>0:
            normal=normal.normalized()
            hit=tree.ray_cast(point-normal*offset,-normal,max_distance)
            if hit[0] is None:status='ray_miss'
            elif hit[2]==index or hit[3]<=tolerance:status='self_or_near_hit'
            elif hit[1].dot(-normal)<policy['min_exit_normal_dot']:status='grazing_or_wrong_winding'
            else:status='valid';value=hit[3]+offset
        counts[phase][status]=counts[phase].get(status,0)+1
        item={'triangle_index':index,'face_index':triangles[index].polygon_index,
              'position_mm':list(point),'normal':list(normal),'phase':phase}
        if value is not None:
            item.update(thickness_mm=value,opposite_mm=list(hit[0]));measurements.append(item)
        elif len(failures)<12:
            failures.append({**item,'status':status})

    if area>0:
        for _ in range(samples):
            index=min(len(triangles)-1,bisect.bisect_right(cumulative,rng.random()*area))
            triangle=triangles[index];a,b,c=(vertices[i] for i in triangle.vertices)
            u=math.sqrt(rng.random());v=rng.random()
            point=a*(1-u)+b*(u*(1-v))+c*(u*v)
            cast(point,triangle.normal,index,'base')
    base=[m for m in measurements if m['phase']=='base']
    seeds=sorted((m for m in base if m['thickness_mm']<target_limit),key=lambda m:m['thickness_mm'])[:policy['targeted_seed_count']]
    radius=policy['targeted_radius_mm']
    for sample in seeds:
        index=sample['triangle_index'];triangle=triangles[index]
        a,b,_=(vertices[i] for i in triangle.vertices)
        tangent=(b-a).normalized();side=triangle.normal.cross(tangent).normalized()
        for _ in range(policy['targeted_samples_per_seed']):
            point=Vector(sample['position_mm'])+tangent*rng.uniform(-radius,radius)+side*rng.uniform(-radius,radius)
            hit=tree.find_nearest(point,radius)
            if hit[0] is None:counts['targeted']['projection_miss']=counts['targeted'].get('projection_miss',0)+1
            else:cast(hit[0],hit[1],hit[2],'targeted')
    attempted=sum(counts['base'].values());valid=counts['base'].get('valid',0)
    targeted=sum(counts['targeted'].values());target_valid=counts['targeted'].get('valid',0)
    fraction=valid/attempted if attempted else 0.
    sufficient=(valid>=policy['min_valid_samples'] and fraction>=policy['min_valid_fraction']
                and (not targeted or target_valid/targeted>=policy['min_valid_fraction']))
    values=sorted(m['thickness_mm'] for m in base)
    def percentile(q):return values[min(len(values)-1,int(q*len(values)))] if values else None
    minimum=min((m['thickness_mm'] for m in measurements),default=None)
    summary={'samples':valid,'min':round(minimum,3) if minimum is not None else None,
             'raw_min':minimum,'raw_p1':percentile(.01),
             'p1':round(percentile(.01),3) if values else None,'p5':round(percentile(.05),3) if values else None,
             'median':round(percentile(.5),3) if values else None,'evidence':'sufficient' if sufficient else 'unknown'}
    diagnostics={'estimator':'seeded area-weighted triangle samples; inward normal chords',
                 'policy':policy,'requested_samples':samples,'surface_area_mm2':area,'max_ray_distance_mm':max_distance,
                 'attempted_rays':attempted,'valid_hits':valid,'missed_rays':counts['base'].get('ray_miss',0),
                 'ambiguous_rays':attempted-valid-counts['base'].get('ray_miss',0),'valid_fraction':fraction,
                 'counts':counts,'targeted_attempts':targeted,'targeted_valid_hits':target_valid,
                 'coverage_status':summary['evidence'],'sample_density_per_mm2':samples/area if area else None,
                 'thinnest_samples':sorted(measurements,key=lambda m:m['thickness_mm'])[:12],
                 'failed_samples':failures,'base_sample_examples':base[:12],
                 'scope':'Sampled estimator, not exact minimum thickness. Targeted samples affect minimum/diagnostics, not area-weighted percentiles. Valid-ray fraction is diagnostic coverage, not proof every feature was sampled.'}
    return summary,diagnostics


def check(obj, samples, estimator=None, gates=None):
    if estimator is None or gates is None:
        with (Path(__file__).resolve().parents[2]/'profiles/thresholds-default.toml').open('rb') as stream:defaults=tomllib.load(stream)
        estimator=estimator or defaults['thickness_estimator'];gates=gates or defaults['gates']
    bm = bmesh.new()
    bm.from_mesh(obj.data)
    bm.faces.ensure_lookup_table()
    bm.edges.ensure_lookup_table()
    nonmanifold = sum(1 for e in bm.edges if not e.is_manifold)
    volume = bm.calc_volume(signed=False)
    # components
    seen = [False] * len(bm.faces)
    comps = 0
    for f in bm.faces:
        if seen[f.index]:
            continue
        comps += 1
        stack = [f]
        seen[f.index] = True
        while stack:
            cur = stack.pop()
            for e in cur.edges:
                for lf in e.link_faces:
                    if not seen[lf.index]:
                        seen[lf.index] = True
                        stack.append(lf)
    topology={'faces':len(bm.faces),'triangles':sum(len(face.verts)-2 for face in bm.faces),'vertices':len(bm.verts)}
    bm.free()
    thickness,diagnostics=sample_thickness(obj,samples,estimator,gates['thickness_p1_mm'])
    lo, hi = dims(obj)
    overhang = 0.0
    total = 0.0
    for p in obj.data.polygons:
        total += p.area
        if p.normal.z < -math.cos(math.radians(45)):
            overhang += p.area
    out = {
        **topology,
        "nonmanifold_edges": nonmanifold,
        "islands": comps,
        "volume_mm3": round(volume, 1),
        "bbox_mm": [round(hi.x - lo.x, 2), round(hi.y - lo.y, 2), round(hi.z - lo.z, 2)],
        "thickness_mm": thickness,
        "thickness_diagnostics": diagnostics,
        "overhang_area_pct_over_45deg": round(100 * overhang / total, 1) if total else None,
        "floor_contact_mm2": round(contact_area(obj), 1),
    }
    return out


def triangulate_for_export(obj, relative_tolerance=1e-7):
    """Check and export the same surface; n-gon centres need not lie on it."""
    bm = bmesh.new()
    bm.from_mesh(obj.data)
    # Floor cutting/decimation can create coincident vertices after the initial
    # import weld. Weld again at the configured microscopic tolerance before
    # triangulation so zero-area triangles cannot pass topology checks then
    # disappear when another program reopens the STL.
    lo, hi = dims(obj)
    before = len(bm.verts)
    bmesh.ops.remove_doubles(bm, verts=list(bm.verts), dist=(hi.z-lo.z)*relative_tolerance)
    removed = before-len(bm.verts)
    bmesh.ops.triangulate(bm, faces=list(bm.faces))
    bm.normal_update()
    bm.to_mesh(obj.data)
    bm.free()
    obj.data.update()
    return removed


def export_stl(obj, path):
    select_only(obj)
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    bpy.ops.wm.stl_export(filepath=path, export_selected_objects=True, global_scale=1.0, apply_modifiers=True, ascii_format=False)


def render_views(obj, outdir):
    os.makedirs(outdir, exist_ok=True)
    scene = bpy.context.scene
    scene.render.engine = "BLENDER_WORKBENCH"
    scene.display.shading.light = "STUDIO"
    scene.display.shading.color_type = "SINGLE"
    scene.display.shading.single_color = (0.62, 0.64, 0.68)
    scene.display.shading.show_cavity = True
    scene.render.resolution_x = 1024
    scene.render.resolution_y = 1024
    scene.render.film_transparent = False
    world = bpy.data.worlds.new("bg") if not scene.world else scene.world
    scene.world = world
    world.color = (0.85, 0.85, 0.85)
    lo, hi = dims(obj)
    center = (lo + hi) / 2
    size = max(hi - lo) * 1.25
    cam_data = bpy.data.cameras.new("cam")
    cam_data.type = "ORTHO"
    cam_data.ortho_scale = size
    cam_data.clip_end = 10000
    cam = bpy.data.objects.new("cam", cam_data)
    scene.collection.objects.link(cam)
    scene.camera = cam
    views = {
        "front": Vector((0, -1, 0)), "back": Vector((0, 1, 0)), "left": Vector((-1, 0, 0)), "right": Vector((1, 0, 0)),
        "three_quarter": Vector((-1, -1, 0.6)).normalized(), "top": Vector((0, 0, 1)),
    }
    out = {}
    for name, d in views.items():
        cam.location = center + d * size * 3
        up = Vector((0, 1, 0)) if name == "top" else Vector((0, 0, 1))
        cam.rotation_euler = (center - cam.location).to_track_quat("-Z", "Y").to_euler()
        if name == "top":
            cam.rotation_euler = (center - cam.location).to_track_quat("-Z", "Y").to_euler()
        scene.render.filepath = os.path.join(outdir, f"{name}.png")
        bpy.ops.render.render(write_still=True)
        out[name] = scene.render.filepath
    return out


def main():
    a = parse_args()
    t0 = time.time()
    if not a.skip_remesh and not a.fill_enclosed:
        raise ValueError('Voxel reconstruction may fill cavities; explicitly supply --fill-enclosed or use --skip-remesh')
    if (not all(math.isfinite(v) and v > 0 for v in (a.height_mm, a.voxel_mm))
            or a.target_faces < 4
            or (a.thickness_samples is not None and a.thickness_samples < 1)):
        raise ValueError("height, voxel size and sample count must be positive; target faces must be >=4")
    if not math.isfinite(a.floor_mm) or not 0 <= a.floor_mm < a.height_mm:
        raise ValueError("floor cut must be nonnegative and smaller than target height")
    for path in [a.out_stl, a.report] + ([str(Path(a.renders) / (v + '.png')) for v in ['front','back','left','right','three_quarter','top']] if a.renders else []):
        if os.path.exists(path) and not a.force:
            raise FileExistsError(f"refusing to overwrite {path} (use --force)")
    with open(a.thresholds, 'rb') as fh:
        thresholds = tomllib.load(fh)
    geometry = thresholds['geometry']
    bpy.ops.wm.read_factory_settings(use_empty=True)
    scene = bpy.context.scene
    scene.unit_settings.system = "METRIC"
    scene.unit_settings.length_unit = "MILLIMETERS"
    scene.unit_settings.scale_length = 0.001
    obj = import_mesh(a.inp)
    report = {"schema": "3dp/1", "command": "solidify", "inputs": [{"path": a.inp}], "steps": []}
    report["steps"].append({"step": "import", "faces": len(obj.data.polygons), "vertices": len(obj.data.vertices)})
    log(f"imported {len(obj.data.polygons)} faces")

    welded = weld_seams(obj, geometry['weld_relative_tolerance'])
    report['steps'].append({'step': 'weld_seams', 'removed_duplicate_vertices': welded})
    kept, removed, removed_faces = (keep_largest_component(obj, geometry['max_removed_face_fraction'])
                                   if a.components == 'largest' else (len(obj.data.polygons), 0, 0))
    report["steps"].append({"step": "component_policy", "policy": a.components, "kept_faces": kept, "removed_islands": removed, "removed_faces": removed_faces})
    log(f"component policy {a.components}: {kept} faces, removed {removed} islands ({removed_faces} faces)")

    factor, translation = ((1.0, [0.0, 0.0, 0.0]) if a.preserve_coordinates else scale_and_ground(obj, a.height_mm))
    report['policies'] = {'components': a.components, 'preserve_coordinates': a.preserve_coordinates,
                          'floor_mm': a.floor_mm}
    input_lo, input_hi = dims(obj)
    lo, hi = dims(obj)
    report["steps"].append({"step": "scale", "factor": factor, "bbox_mm": [round(hi.x - lo.x, 2), round(hi.y - lo.y, 2), round(hi.z - lo.z, 2)]})
    log(f"scale factor {factor:.3f}; measured height {hi.z-lo.z:.3f} mm, requested {a.height_mm} mm")

    t = time.time()
    if a.skip_remesh:
        require_closed_surface(obj)
        report['steps'].append({'step':'preserve_closed_surface','voxel_remesh':False})
    else:
        voxel_remesh(obj, a.voxel_mm)
        report["steps"].append({"step": "voxel_remesh", "voxel_mm": a.voxel_mm, "faces": len(obj.data.polygons), "seconds": round(time.time() - t, 1)})
        log(f"remeshed at {a.voxel_mm} mm: {len(obj.data.polygons)} faces in {time.time() - t:.1f}s")

    kept, removed, removed_faces = (keep_largest_component(obj, geometry['max_removed_face_fraction'])
                                   if a.components == 'largest' else (len(obj.data.polygons), 0, 0))
    report["steps"].append({"step": "component_policy_after_remesh", "policy": a.components, "kept_faces": kept, "removed_islands": removed, "removed_faces": removed_faces})

    t = time.time()
    ratio = decimate(obj, a.target_faces)
    report["steps"].append({"step": "decimate", "ratio": round(ratio, 4), "faces": len(obj.data.polygons), "seconds": round(time.time() - t, 1)})
    log(f"decimated to {len(obj.data.polygons)} faces")

    cut, floor_shift = floor_cut(obj, a.floor_mm)
    translation[2] -= floor_shift
    report['source_transform'] = {'scale': factor, 'translation_mm': translation}
    report["steps"].append({"step": "floor_cut", "removed_mm": cut, "faces": len(obj.data.polygons)})

    removed = triangulate_for_export(obj, geometry['weld_relative_tolerance'])
    report['steps'].append({'step':'triangulate_for_export','triangles':len(obj.data.polygons),
                            'removed_duplicate_vertices':removed})
    sample_count=a.thickness_samples if a.thickness_samples is not None else thresholds['thickness_estimator']['samples']
    checks = check(obj, sample_count,thresholds['thickness_estimator'],thresholds['gates'])
    report["checks"] = checks
    output_lo, output_hi = dims(obj)
    report['dimension_delta_mm'] = list((output_hi-output_lo)-(input_hi-input_lo))
    log(f"checks: {json.dumps(checks)}")

    export_stl(obj, a.out_stl)
    report["artifacts"] = [{"kind": "stl", "path": os.path.abspath(a.out_stl), "bytes": os.path.getsize(a.out_stl)}]
    if a.renders:
        rend = render_views(obj, a.renders)
        report["artifacts"] += [{"kind": "render", "view": k, "path": v} for k, v in rend.items()]
    gates = evaluate_gates(checks, a.height_mm, thresholds['gates'])
    report['thresholds'] = thresholds
    report['validation_scope'] = 'preparation checks only; exported-mesh intersection checks, slicing and physical fit remain separate'
    report["gates"] = gates
    report["ok"] = all(gates.values())
    report["seconds"] = round(time.time() - t0, 1)
    os.makedirs(os.path.dirname(os.path.abspath(a.report)), exist_ok=True)
    with open(a.report, "w", encoding="utf-8") as fh:
        json.dump(report, fh, indent=2)
    print(json.dumps(report))
    sys.stdout.flush()
    sys.stderr.flush()
    return 0 if report['ok'] else 1


def evaluate_gates(checks, target_height, limits):
    thickness = checks['thickness_mm']
    minimum=thickness.get('raw_min',thickness['min']);p1=thickness.get('raw_p1',thickness['p1'])
    return {
        'thickness_evidence':thickness.get('evidence')=='sufficient',
        'nonmanifold_edges': checks['nonmanifold_edges'] <= limits['nonmanifold_edges_max'],
        'islands': checks['islands'] == limits['islands'],
        'height': abs(checks['bbox_mm'][2] - target_height) <= limits['height_tolerance_mm'],
        'thickness_min': minimum is not None and minimum >= limits['thickness_min_mm'],
        'thickness_p1': p1 is not None and p1 >= limits['thickness_p1_mm'],
        'faces': checks['triangles'] <= limits['faces_max'],
    }


if __name__ == "__main__":
    try:
        rc = main()
    except Exception as exc:
        print(json.dumps({'schema': '3dp/1', 'command': 'solidify', 'ok': False,
                          'errors': [{'code': type(exc).__name__, 'message': str(exc)}]}))
        rc = 4
    # Blender otherwise reports Python failures/gate failures as process success.
    sys.stdout.flush()
    sys.stderr.flush()
    if rc:
        os._exit(rc)
