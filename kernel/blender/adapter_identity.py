"""FModeller adapter script: round-trip the exchange through Blender unchanged.

Whole or window mode. The mesh is built in Blender and, unless `through_bmesh` is false, also
passed through bmesh.from_mesh/to_mesh, the path every editing script takes. Nothing is edited.
It proves that the exchange and the modeller's correspondence mapping are exact.
"""
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import adapter_io  # noqa: E402

import bmesh  # noqa: E402


def main():
    x = adapter_io.load()
    adapter_io.require_args(x.args, ('through_bmesh',))
    through = x.args.get('through_bmesh', True)
    if not isinstance(through, bool):
        raise ValueError('through_bmesh must be true or false')
    mesh = adapter_io.build_mesh(x)
    if through:
        bm = bmesh.new()
        bm.from_mesh(mesh)
        bm.to_mesh(mesh)
        bm.free()
    adapter_io.write_result(x, mesh, {'operation': 'identity', 'through_bmesh': through})


main()
