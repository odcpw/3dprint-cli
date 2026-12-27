"""Inspect a mesh and optionally create its explicit millimetre source frame."""
import argparse
import hashlib
import json
from pathlib import Path
import sys
import tomllib

import bpy
sys.path.insert(0, str(Path(__file__).resolve().parent))
import solidify


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--source', type=Path, required=True)
    parser.add_argument('--height-mm', type=float, required=True)
    parser.add_argument('--out-dir', type=Path, required=True)
    parser.add_argument('--normalize', action='store_true')
    args = parser.parse_args(sys.argv[sys.argv.index('--') + 1:])
    args.out_dir.mkdir(parents=True, exist_ok=False)
    bpy.ops.wm.read_factory_settings(use_empty=True)
    with (Path(__file__).resolve().parents[2] / 'profiles/thresholds-default.toml').open('rb') as f:
        thresholds = tomllib.load(f)
    obj = solidify.import_mesh(str(args.source))
    transform = {'scale': 1., 'translation_mm': [0., 0., 0.]}
    if args.normalize:
        solidify.weld_seams(obj, thresholds['geometry']['weld_relative_tolerance'])
        scale, translation = solidify.scale_and_ground(obj, args.height_mm)
        transform = {'scale': scale, 'translation_mm': translation}
        solidify.triangulate_for_export(obj, thresholds['geometry']['weld_relative_tolerance'])
        solidify.export_stl(obj, str(args.out_dir / 'normalized.stl'))
    checks = solidify.check(obj, thresholds['thickness_estimator']['samples'],thresholds['thickness_estimator'],thresholds['gates'])
    gates = solidify.evaluate_gates(checks, args.height_mm, thresholds['gates'])
    report = {'schema': '3dp/1', 'command': 'inspect', 'ok': all(gates.values()),
              'source': str(args.source), 'source_sha256': hashlib.sha256(args.source.read_bytes()).hexdigest(),
              'source_transform': transform, 'checks': checks, 'gates': gates,
              'thresholds':thresholds,
              'scope': 'Sampled geometry checks; appearance and self-intersection checks are separate'}
    with (args.out_dir / 'inspection.json').open('x') as f:
        json.dump(report, f, indent=2)
    # Diagnostic markers are deliberately separate from printable geometry.
    thin = [p for p in checks['thickness_diagnostics']['thinnest_samples']
            if p['thickness_mm'] < thresholds['gates']['thickness_min_mm']]
    if thin:
        grey = bpy.data.materials.new('inspected surface'); grey.diffuse_color = (.55, .55, .55, 1.)
        obj.data.materials.clear(); obj.data.materials.append(grey)
        for face in obj.data.polygons: face.material_index = 0
        red = bpy.data.materials.new('thin sample marker'); red.diffuse_color = (1., .015, .015, 1.)
        for index, point in enumerate(thin):
            bpy.ops.mesh.primitive_uv_sphere_add(segments=12, ring_count=6, radius=args.height_mm*.008,
                                                location=point['position_mm'])
            marker = bpy.context.object; marker.name = f'Thin sample {index + 1}'
            marker.data.materials.append(red)
        bpy.ops.object.select_all(action='SELECT')
        bpy.ops.export_scene.gltf(filepath=str(args.out_dir / 'thin-spots.glb'), export_format='GLB', use_selection=True)
    print(json.dumps(report))


if __name__ == '__main__':
    main()
