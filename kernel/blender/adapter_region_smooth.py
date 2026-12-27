"""FModeller adapter script: Blender vertex smoothing of a selected window, boundary pinned.

Window mode only. bmesh.ops.smooth_vert moves every unpinned vertex toward the mean of its
neighbours, `iterations` times with `factor`, and pulls any vertex that strays further than
`max_displacement_mm` from its input position back onto that radius (mesh-local millimetres).
`pin_boundary` defaults to true. Setting it to false smooths pinned vertices too; the modeller
then refuses the result because the window boundary moved. It exists so that refusal can be
driven with this real script.

The modeller decides acceptance: exact boundary, unchanged protected faces, FM04 checks.
"""
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import adapter_io  # noqa: E402

import bmesh  # noqa: E402
import numpy as np  # noqa: E402
from mathutils import Vector  # noqa: E402


def main():
    x = adapter_io.load()
    if x.mode != 'window':
        raise ValueError('adapter_region_smooth runs in window mode only')
    adapter_io.require_args(x.args, ('iterations', 'factor', 'max_displacement_mm', 'pin_boundary'))
    iterations = x.args.get('iterations', 1)
    factor = float(x.args.get('factor', 0.5))
    limit = x.args.get('max_displacement_mm')
    pin = x.args.get('pin_boundary', True)
    if not isinstance(iterations, int) or isinstance(iterations, bool) or not 1 <= iterations <= 100:
        raise ValueError('iterations must be an integer in 1..100')
    if not 0.0 < factor <= 1.0:
        raise ValueError('factor must be in (0, 1]')
    if not isinstance(limit, (int, float)) or isinstance(limit, bool) or not 0.0 < float(limit) < 1e6:
        raise ValueError('max_displacement_mm is required and positive')
    if not isinstance(pin, bool):
        raise ValueError('pin_boundary must be true or false')
    limit = float(limit)
    mesh = adapter_io.build_mesh(x)
    bm = bmesh.new()
    bm.from_mesh(mesh)
    bm.verts.ensure_lookup_table()
    movable = [v for v in bm.verts if not (pin and x.pinned[v.index])]
    origin = [Vector(p) for p in x.positions]
    clamped = 0
    for _ in range(iterations):
        bmesh.ops.smooth_vert(bm, verts=movable, factor=factor,
                              use_axis_x=True, use_axis_y=True, use_axis_z=True)
        for v in movable:
            delta = v.co - origin[v.index]
            if delta.length > limit:
                v.co = origin[v.index] + delta * (limit / delta.length)
                clamped += 1
    bm.to_mesh(mesh)
    bm.free()
    co = np.empty(3 * len(mesh.vertices), np.float32)
    mesh.vertices.foreach_get('co', co)
    co = co.reshape(-1, 3)
    changed = (co != x.positions.astype(np.float32)).any(axis=1)
    moved = np.linalg.norm(co.astype(np.float64) - x.positions, axis=1)[changed]
    adapter_io.write_result(x, mesh, {
        'operation': 'bmesh.ops.smooth_vert',
        'iterations': iterations, 'factor': factor, 'pin_boundary': pin,
        'max_displacement_mm_limit': limit, 'clamped_steps': clamped,
        'movable_vertices': len(movable), 'pinned_vertices': int(x.pinned.sum()),
        'vertices_moved': int(changed.sum()),
        'max_displacement_mm_float32': float(moved.max()) if moved.size else 0.0,
    })


main()
