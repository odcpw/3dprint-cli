"""FModeller live view: load a `3dp model view-export` GLB into a running or headless Blender.

VIEWING ONLY. The GLB is a non-checked picture of one revision for a person to look at. Nothing
here is an observation artefact, a pick source or evidence about geometry checks or printability.

Pinned: `3dp model view-export` records this file's sha256 (rust-port/src/modeller/view_export.rs,
LOADER) in every sidecar, and refuses to export when the bytes differ. Change both together.

Two ways to run it:

* Headless (verification): blender --factory-startup -b --python-exit-code 1 \
      --python kernel/blender/live_view_load.py -- --sidecar A.view.json [--sidecar B.view.json ...] \
      [--report OUT.json]
  Each sidecar is loaded in order into the same session; the report holds one entry per load.
* In a GUI Blender, after inspecting the scene, use the pin-checked blender_python snippet
  returned by view-export. This is optional and requires no add-on.

What a load does:
  1. reads the sidecar (schema 3dp/model-view-export/1, viewing_only true) and verifies the GLB's
     sha256 and byte length against it before Blender sees the file;
  2. imports the GLB into a NEW collection "fm-view <document id prefix> <revision>" tagged with
     the document id, revision and sha256;
  3. checks every imported material against the sidecar (feature id, colour, face count) and the
     world bounds against the sidecar bounds; on any mismatch the new collection is removed again,
     the previous view stays, and LiveViewRefused is raised;
  4. removes every earlier collection of the same document (a second load replaces, never
     duplicates), purging their now-unused meshes and materials;
  5. frames the new objects in every 3D viewport when there is one (none exist headless).
It never saves, never writes the user's .blend and writes no file except the optional --report.
"""
import hashlib
import json
import sys
import time
from pathlib import Path

import bpy
import numpy as np

SIDECAR_SCHEMA = '3dp/model-view-export/1'
REPORT_SCHEMA = '3dp/model-live-view-load/1'
PROP_VIEW = 'fmodeller_view'
PROP_DOC = 'fmodeller_view_document_id'
PROP_REV = 'fmodeller_view_revision'
PROP_REV_SHA = 'fmodeller_view_revision_sha256'
PROP_GROUP = 'fm_view_group'
COLOUR_TOLERANCE = 1e-4


class LiveViewRefused(Exception):
    """The sidecar, the GLB or the imported scene disagree; the previous view is unchanged."""


def _sha256(path):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        for chunk in iter(lambda: f.read(1 << 20), b''):
            h.update(chunk)
    return h.hexdigest()


def read_sidecar(sidecar_path):
    sidecar_path = Path(sidecar_path).resolve()
    sidecar = json.loads(sidecar_path.read_text())
    if sidecar.get('schema') != SIDECAR_SCHEMA:
        raise LiveViewRefused(f'{sidecar_path}: schema {sidecar.get("schema")!r}, expected {SIDECAR_SCHEMA}')
    if sidecar.get('viewing_only') is not True or sidecar.get('manufacturing_artifact') is not False:
        raise LiveViewRefused(f'{sidecar_path}: not a viewing-only view export')
    glb = sidecar_path.parent / sidecar['glb']['file']
    if glb.parent != sidecar_path.parent:
        raise LiveViewRefused('the GLB must sit beside its sidecar')
    size = glb.stat().st_size
    if size != sidecar['glb']['bytes']:
        raise LiveViewRefused(f'{glb}: {size} bytes, sidecar records {sidecar["glb"]["bytes"]}')
    actual = _sha256(glb)
    if actual != sidecar['glb']['sha256']:
        raise LiveViewRefused(f'{glb}: sha256 {actual}, sidecar records {sidecar["glb"]["sha256"]}')
    return sidecar, glb


def collection_name(sidecar):
    model = sidecar['model']
    return f'fm-view {model["document_id"][:8]} {model["revision"]}'


def _layer_collection(layer, name):
    if layer.collection.name == name:
        return layer
    for child in layer.children:
        found = _layer_collection(child, name)
        if found is not None:
            return found
    return None


def _remove_collection(coll):
    meshes, materials = set(), set()
    for obj in list(coll.all_objects):
        if obj.type == 'MESH' and obj.data is not None:
            meshes.add(obj.data.name)
            for slot in obj.material_slots:
                if slot.material is not None:
                    materials.add(slot.material.name)
        bpy.data.objects.remove(obj, do_unlink=True)
    for child in list(coll.children_recursive):
        bpy.data.collections.remove(child)
    bpy.data.collections.remove(coll)
    for name in meshes:
        mesh = bpy.data.meshes.get(name)
        if mesh is not None and mesh.users == 0:
            bpy.data.meshes.remove(mesh)
    for name in materials:
        mat = bpy.data.materials.get(name)
        if mat is not None and mat.users == 0:
            bpy.data.materials.remove(mat)


def _base_colour(mat):
    if mat.node_tree is not None:
        for node in mat.node_tree.nodes:
            if node.type == 'BSDF_PRINCIPLED':
                return list(node.inputs['Base Color'].default_value)
    return list(mat.diffuse_color)


def _imported_groups(objects):
    """Per view group (feature id or 'unassigned'): faces, material names and colours."""
    groups = {}
    for obj in objects:
        if obj.type != 'MESH':
            continue
        mesh = obj.data
        idx = np.zeros(len(mesh.polygons), dtype=np.int32)
        mesh.polygons.foreach_get('material_index', idx)
        counts = np.bincount(idx, minlength=max(1, len(mesh.materials))).tolist()
        for slot, mat in enumerate(mesh.materials):
            if mat is None:
                continue
            group = mat.get(PROP_GROUP)
            if group is None:
                raise LiveViewRefused(f'material {mat.name} carries no {PROP_GROUP} property')
            entry = groups.setdefault(group, {'faces': 0, 'materials': set(), 'colours': []})
            entry['faces'] += counts[slot]
            entry['materials'].add(mat.name)
            entry['colours'].append(_base_colour(mat))
    return groups


def _world_bounds_mm(objects):
    lo, hi = np.full(3, np.inf), np.full(3, -np.inf)
    for obj in objects:
        if obj.type != 'MESH' or len(obj.data.vertices) == 0:
            continue
        co = np.zeros(3 * len(obj.data.vertices), dtype=np.float64)
        obj.data.vertices.foreach_get('co', co)
        co = co.reshape(-1, 3)
        mw = np.array(obj.matrix_world, dtype=np.float64)
        world = (co @ mw[:3, :3].T + mw[:3, 3]) * 1000.0
        lo = np.minimum(lo, world.min(axis=0))
        hi = np.maximum(hi, world.max(axis=0))
    return lo.tolist(), hi.tolist()


def _verify(sidecar, objects):
    """Mismatches between the imported scene and the sidecar (empty list when they agree)."""
    problems = []
    groups = _imported_groups(objects)
    expected = {g['group']: g for g in sidecar['groups'] if g['faces'] > 0}
    if set(groups) != set(expected):
        problems.append(f'material groups {sorted(groups)} != sidecar {sorted(expected)}')
    for key in sorted(set(groups) & set(expected)):
        got, want = groups[key], expected[key]
        if got['faces'] != want['faces']:
            problems.append(f'{key}: {got["faces"]} faces imported, sidecar {want["faces"]}')
        for colour in got['colours']:
            if any(abs(a - b) > COLOUR_TOLERANCE for a, b in zip(colour, want['rgba_linear'])):
                problems.append(f'{key}: colour {colour} != sidecar {want["rgba_linear"]}')
    total = sum(g['faces'] for g in groups.values())
    if total != sidecar['faces']['written']:
        problems.append(f'{total} faces imported, sidecar wrote {sidecar["faces"]["written"]}')
    lo, hi = _world_bounds_mm(objects)
    tol = sidecar['bounds_mm']['tolerance_mm']
    for a in range(3):
        if abs(lo[a] - sidecar['bounds_mm']['min'][a]) > tol or abs(hi[a] - sidecar['bounds_mm']['max'][a]) > tol:
            problems.append(f'bounds axis {a}: [{lo[a]:.4f}, {hi[a]:.4f}] mm != sidecar '
                            f'[{sidecar["bounds_mm"]["min"][a]}, {sidecar["bounds_mm"]["max"][a]}]')
            break
    summary = {key: {'faces': g['faces'], 'materials': sorted(g['materials']),
                     'rgba_linear': [round(c, 6) for c in g['colours'][0]] if g['colours'] else None}
               for key, g in sorted(groups.items())}
    return problems, summary, [lo, hi]


def _frame(objects):
    """Frame the new objects in every 3D viewport; returns the number of viewports framed."""
    wm = bpy.context.window_manager
    if wm is None or not wm.windows:
        return 0
    for obj in bpy.context.view_layer.objects:
        obj.select_set(False)
    for obj in objects:
        obj.select_set(True)
    if objects:
        bpy.context.view_layer.objects.active = objects[0]
    framed = 0
    for window in wm.windows:
        for area in window.screen.areas:
            if area.type != 'VIEW_3D':
                continue
            region = next((r for r in area.regions if r.type == 'WINDOW'), None)
            if region is None:
                continue
            with bpy.context.temp_override(window=window, area=area, region=region):
                bpy.ops.view3d.view_selected()
            framed += 1
    return framed


def load_live_view(sidecar_path):
    """Load one view export, replacing this document's earlier view. Returns a report dict."""
    started = time.monotonic()
    sidecar, glb = read_sidecar(sidecar_path)
    model = sidecar['model']
    scene = bpy.context.scene
    final_name = collection_name(sidecar)
    previous = [c for c in bpy.data.collections if c.get(PROP_DOC) == model['document_id']]
    staging = bpy.data.collections.new(final_name + ' (loading)')
    scene.collection.children.link(staging)
    layer = _layer_collection(bpy.context.view_layer.layer_collection, staging.name)
    prior_active = bpy.context.view_layer.active_layer_collection
    bpy.context.view_layer.active_layer_collection = layer
    before = set(bpy.data.objects)
    try:
        bpy.ops.import_scene.gltf(filepath=str(glb))
    except Exception:
        _remove_collection(staging)
        raise
    finally:
        if prior_active is not None and prior_active.collection.name in bpy.data.collections:
            bpy.context.view_layer.active_layer_collection = prior_active
    imported = [o for o in bpy.data.objects if o not in before]
    stray = [o.name for o in imported if staging not in o.users_collection]
    objects = [o for o in staging.all_objects]
    problems, groups, bounds = _verify(sidecar, objects)
    if stray:
        problems.append(f'objects imported outside the view collection: {stray}')
    if problems:
        _remove_collection(staging)
        raise LiveViewRefused('; '.join(problems))
    replaced = [c.name for c in previous]
    for coll in previous:
        _remove_collection(coll)
    staging.name = final_name
    by_group = {g['group']: g for g in sidecar['groups']}
    for obj in objects:
        for mat in getattr(obj.data, 'materials', []):
            if mat is not None and mat.get(PROP_GROUP) in by_group:
                mat.name = by_group[mat[PROP_GROUP]]['material']
    names = {}
    for obj in objects:
        for mat in getattr(obj.data, 'materials', []):
            if mat is not None:
                names.setdefault(mat.get(PROP_GROUP), set()).add(mat.name)
    for key, entry in groups.items():
        entry['materials'] = sorted(names.get(key, ()))
    staging[PROP_VIEW] = True
    staging[PROP_DOC] = model['document_id']
    staging[PROP_REV] = model['revision']
    staging[PROP_REV_SHA] = model['revision_sha256']
    for obj in objects:
        obj[PROP_VIEW] = True
    framed = _frame(objects)
    views = sorted(c.name for c in bpy.data.collections if c.get(PROP_DOC) == model['document_id'])
    return {
        'schema': REPORT_SCHEMA,
        'viewing_only': True,
        'collection': staging.name,
        'model': model,
        'glb_sha256': sidecar['glb']['sha256'],
        'objects': len(objects),
        'faces': sum(g['faces'] for g in groups.values()),
        'groups': groups,
        'bounds_mm': [[round(v, 4) for v in b] for b in bounds],
        'replaced': replaced,
        'document_view_collections': views,
        'framed_viewports': framed,
        'data_counts': {'objects': len(bpy.data.objects), 'meshes': len(bpy.data.meshes),
                        'materials': len(bpy.data.materials), 'collections': len(bpy.data.collections)},
        'blend_file': bpy.data.filepath,
        'elapsed_s': round(time.monotonic() - started, 3),
    }


def _main(argv):
    import argparse
    parser = argparse.ArgumentParser(prog='live_view_load.py')
    parser.add_argument('--sidecar', action='append', required=True)
    parser.add_argument('--report')
    args = parser.parse_args(argv)
    loads, status = [], 0
    for path in args.sidecar:
        try:
            loads.append({'sidecar': path, 'ok': True, **load_live_view(path)})
        except LiveViewRefused as e:
            views = sorted(c.name for c in bpy.data.collections if c.get(PROP_VIEW))
            loads.append({'sidecar': path, 'ok': False, 'refused': str(e), 'view_collections': views})
            status = 1
    report = {'schema': REPORT_SCHEMA, 'viewing_only': True, 'blender': bpy.app.version_string,
              'loads': loads, 'saved': False, 'blend_file': bpy.data.filepath}
    text = json.dumps(report, indent=1)
    if args.report:
        Path(args.report).write_text(text)
    print(text)
    return status


if __name__ == '__main__':
    argv = sys.argv[sys.argv.index('--') + 1:] if '--' in sys.argv else []
    sys.exit(_main(argv))
