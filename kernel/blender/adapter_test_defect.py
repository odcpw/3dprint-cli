"""FModeller adapter TEST script: deliberately returns a defective or late result.

Its only purpose is to prove that the modeller's native re-verification and resource bounds
refuse bad adapter output. It is not an editing operation and must never be used as one.

  defect = "open_boundary"      delete the face with the highest centroid
  defect = "self_intersection"  move the highest vertex below the lowest point, so its fan
                                crosses the far surface
  defect = "stall"              sleep `seconds` before writing an unchanged result
"""
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import adapter_io  # noqa: E402

import bmesh  # noqa: E402


def main():
    x = adapter_io.load()
    adapter_io.require_args(x.args, ('defect', 'seconds'))
    defect = x.args.get('defect')
    mesh = adapter_io.build_mesh(x)
    bm = bmesh.new()
    bm.from_mesh(mesh)
    bm.verts.ensure_lookup_table()
    bm.faces.ensure_lookup_table()
    report = {'operation': 'test_defect', 'defect': defect}
    if defect == 'open_boundary':
        face = max(bm.faces, key=lambda f: f.calc_center_median().z)
        report['deleted_face_id'] = int(x.face_ids[face.index])
        bmesh.ops.delete(bm, geom=[face], context='FACES_ONLY')
    elif defect == 'self_intersection':
        top = max(bm.verts, key=lambda v: v.co.z)
        low = min(v.co.z for v in bm.verts)
        high = top.co.z
        top.co.z = low - 0.05 * (high - low)
        report['moved_vertex_id'] = int(x.vertex_ids[top.index])
    elif defect == 'stall':
        seconds = x.args.get('seconds')
        if not isinstance(seconds, (int, float)) or not 0 < seconds <= 3600:
            raise ValueError('stall needs seconds in (0, 3600]')
        time.sleep(float(seconds))
    else:
        raise ValueError('defect must be open_boundary, self_intersection or stall')
    bm.to_mesh(mesh)
    bm.free()
    adapter_io.write_result(x, mesh, report)


main()
