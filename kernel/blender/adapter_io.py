"""Raw exchange for the FModeller headless-Blender adapter (rust-port/src/modeller/adapters/blender.rs).

Pinned: the adapter hashes this file with every script that imports it and runs only the verified
copy it placed in the attempt directory. Change it only together with the pin table in blender.rs.

Bytes in and out are little-endian arrays without headers, named by request.json:
  positions.f64      vertex_count x 3 float64, mesh-local millimetres
  triangles.u32      face_count x 3 uint32 indices into this exchange's vertices
  vertex_ids.u32     parent vertex index, 0xFFFFFFFF for none
  vertex_pinned.u8   1 where the vertex must not move (input only)
  face_ids.u32       parent face index, 0xFFFFFFFF for none
  face_role.u8       1 for a selected face, 2 for a halo (context) face (input only; optional,
                     all 1 when the request names no such file)

Blender stores coordinates as float32. A vertex whose float32 coordinate still equals the
float32 rounding of its original input position (found through its parent vertex ID, which is
looked up in vertex_ids.u32 of the input) is written back with the original float64 bits,
so an untouched vertex survives the round trip exactly even when its input was not float32-exact.
A moved vertex is written with its float32 coordinate. The modeller, not this file, decides
whether the result is acceptable.
"""
import json
import sys
from pathlib import Path

import numpy as np

NONE = 0xFFFFFFFF
REQUEST_SCHEMA = '3dp/model-blender-adapter-request/1'
RESULT_SCHEMA = '3dp/model-blender-adapter-result/1'
VERTEX_ID = 'fm_vertex_id'
FACE_ID = 'fm_face_id'
PINNED = 'fm_pinned'


class Exchange:
    """One loaded request: the modeller's arrays plus the script arguments."""

    def __init__(self, root, request, positions, triangles, vertex_ids, pinned, face_ids,
                 face_role):
        self.root = root
        self.request = request
        self.mode = request['mode']
        self.args = request.get('args') or {}
        self.positions = positions
        self.triangles = triangles
        self.vertex_ids = vertex_ids
        self.pinned = pinned
        self.face_ids = face_ids
        self.face_role = face_role


def _array(root, spec, name, dtype, count):
    path = root / spec[name]
    values = np.fromfile(path, dtype=dtype)
    if values.size != count:
        raise ValueError(f'{name}: {values.size} values in {path}, expected {count}')
    return values


def load():
    """Read the request named after `--` on the Blender command line."""
    argv = sys.argv[sys.argv.index('--') + 1:] if '--' in sys.argv else []
    if len(argv) != 1:
        raise SystemExit('usage: blender --factory-startup -b --python SCRIPT -- request.json')
    path = Path(argv[0]).resolve()
    request = json.loads(path.read_text())
    if request.get('schema') != REQUEST_SCHEMA:
        raise ValueError(f'request schema {request.get("schema")!r} is not {REQUEST_SCHEMA}')
    if request.get('mode') not in ('window', 'whole'):
        raise ValueError(f'unknown mode {request.get("mode")!r}')
    if not isinstance(request.get('args', {}), dict):
        raise ValueError('args must be an object')
    root = path.parent
    spec = request['input']
    n = int(spec['vertex_count'])
    m = int(spec['face_count'])
    positions = _array(root, spec, 'positions', '<f8', 3 * n).reshape(n, 3)
    triangles = _array(root, spec, 'triangles', '<u4', 3 * m).reshape(m, 3)
    vertex_ids = _array(root, spec, 'vertex_ids', '<u4', n)
    pinned = _array(root, spec, 'vertex_pinned', 'u1', n)
    face_ids = _array(root, spec, 'face_ids', '<u4', m)
    if 'face_role' in spec:
        face_role = _array(root, spec, 'face_role', 'u1', m)
        if m and not np.isin(face_role, (1, 2)).all():
            raise ValueError('face_role values must be 1 (selected) or 2 (halo)')
    else:
        face_role = np.ones(m, np.uint8)
    if not np.isfinite(positions).all():
        raise ValueError('nonfinite input position')
    if m and int(triangles.max()) >= n:
        raise ValueError('triangle index out of range')
    if pinned.size and int(pinned.max()) > 1:
        raise ValueError('vertex_pinned values must be 0 or 1')
    return Exchange(root, request, positions, triangles, vertex_ids, pinned.astype(bool), face_ids,
                    face_role)


def build_mesh(x, name='fm_adapter_input'):
    """A Blender mesh with the exchange's triangles and its ID/pin attributes."""
    import bpy
    n = len(x.positions)
    m = len(x.triangles)
    mesh = bpy.data.meshes.new(name)
    mesh.vertices.add(n)
    mesh.vertices.foreach_set('co', x.positions.astype(np.float32).ravel())
    mesh.loops.add(3 * m)
    mesh.loops.foreach_set('vertex_index', x.triangles.astype(np.int32).ravel())
    mesh.polygons.add(m)
    mesh.polygons.foreach_set('loop_start', np.arange(0, 3 * m, 3, dtype=np.int32))
    mesh.update(calc_edges=True)
    mesh.attributes.new(VERTEX_ID, 'INT', 'POINT').data.foreach_set(
        'value', x.vertex_ids.view(np.int32))
    mesh.attributes.new(PINNED, 'BOOLEAN', 'POINT').data.foreach_set('value', x.pinned)
    mesh.attributes.new(FACE_ID, 'INT', 'FACE').data.foreach_set('value', x.face_ids.view(np.int32))
    totals = np.empty(m, np.int32)
    mesh.polygons.foreach_get('loop_total', totals)
    if m and (totals != 3).any():
        raise ValueError('Blender did not rebuild the exchange as triangles')
    return mesh


def _ids(mesh, name, count):
    values = np.full(count, -1, np.int32)
    attribute = mesh.attributes.get(name)
    if attribute is not None and count:
        attribute.data.foreach_get('value', values)
    return values.view(np.uint32)


def write_result(x, mesh, report):
    """Write the mesh as the result arrays plus result.json; refuses non-triangles."""
    n = len(mesh.vertices)
    m = len(mesh.polygons)
    totals = np.empty(m, np.int32)
    starts = np.empty(m, np.int32)
    mesh.polygons.foreach_get('loop_total', totals)
    mesh.polygons.foreach_get('loop_start', starts)
    if m and (totals != 3).any():
        raise ValueError('result contains non-triangle faces; triangulate before writing')
    loops = np.empty(len(mesh.loops), np.int32)
    mesh.loops.foreach_get('vertex_index', loops)
    triangles = loops[starts[:, None] + np.arange(3, dtype=np.int32)].astype(np.uint32)
    co32 = np.empty(3 * n, np.float32)
    mesh.vertices.foreach_get('co', co32)
    co32 = co32.reshape(n, 3)
    positions = co32.astype(np.float64)
    vertex_ids = _ids(mesh, VERTEX_ID, n)
    face_ids = _ids(mesh, FACE_ID, m)
    # vertex_ids carry PARENT vertex indices; restoration needs the exchange row of that parent.
    parents = x.vertex_ids
    order = np.argsort(parents, kind='stable')
    sorted_parents = parents[order]
    slot = np.searchsorted(sorted_parents, vertex_ids)
    slot = np.minimum(slot, max(len(parents) - 1, 0))
    known = np.nonzero((vertex_ids != NONE) & (len(parents) > 0)
                       & (sorted_parents[slot] == vertex_ids))[0] if len(parents) else np.zeros(0, np.int64)
    rows = order[slot[known]]
    original = x.positions[rows]
    same = (original.astype(np.float32) == co32[known]).all(axis=1)
    restored = known[same]
    positions[restored] = original[same]
    if not np.isfinite(positions).all():
        raise ValueError('nonfinite result position')
    out = x.root / x.request['output_dir']
    out.mkdir(parents=False, exist_ok=False)
    files = {'positions': 'positions.f64', 'triangles': 'triangles.u32',
             'vertex_ids': 'vertex_ids.u32', 'face_ids': 'face_ids.u32'}
    positions.astype('<f8').tofile(out / files['positions'])
    triangles.astype('<u4').tofile(out / files['triangles'])
    vertex_ids.astype('<u4').tofile(out / files['vertex_ids'])
    face_ids.astype('<u4').tofile(out / files['face_ids'])
    result = {'schema': RESULT_SCHEMA, 'vertex_count': n, 'face_count': m, 'files': files,
              'exchange': {'identified_vertices': int(known.size),
                           'restored_float64_vertices': int(restored.size),
                           'float32_vertices': int(n - restored.size)},
              'report': report}
    with (out / 'result.json').open('x') as f:
        json.dump(result, f, indent=1, sort_keys=True)


def require_args(args, allowed):
    unknown = sorted(set(args) - set(allowed))
    if unknown:
        raise ValueError(f'unknown script arguments {unknown}; accepted {sorted(allowed)}')
