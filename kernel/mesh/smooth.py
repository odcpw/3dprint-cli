"""Bounded local Taubin smoothing, with a protected bed and explicit selection."""
import argparse
import hashlib
import json
from pathlib import Path

import numpy as np
import trimesh


def smooth(mesh, bounds, iterations, max_move,bed_band=.5):
    if not np.isfinite(bed_band) or bed_band<0:raise ValueError('Bed band must be finite and nonnegative')
    before = np.array(mesh.vertices)
    low, span = before.min(axis=0), np.ptp(before, axis=0)
    normalized = np.divide(before-low, span, out=np.full_like(before, .5), where=span>0)
    selected = np.all((normalized >= bounds[0]) & (normalized <= bounds[1]), axis=1)
    # Preserve the bed and selection boundary. Surface motion stays measurable.
    selected[before[:, 2] <= low[2]+bed_band] = False
    edges = mesh.edges_unique
    boundary = edges[selected[edges[:, 0]] != selected[edges[:, 1]]].ravel()
    selected[boundary] = False
    if not selected.any(): raise ValueError('Selection contains no movable vertices')
    operator = trimesh.smoothing.laplacian_calculation(mesh, pinned_vertices=np.flatnonzero(~selected))
    trimesh.smoothing.filter_taubin(mesh, lamb=.5, nu=.53, iterations=iterations, laplacian_operator=operator)
    movement = np.linalg.norm(mesh.vertices-before, axis=1)
    if movement.max() > max_move:
        raise ValueError(f'Smoothing moved a vertex {movement.max():.4f} mm, exceeding {max_move} mm; reduce iterations')
    return {'selected_vertices': int(selected.sum()), 'max_displacement_mm': float(movement.max()),
            'p99_displacement_mm': float(np.quantile(movement, .99)), 'iterations': iterations,'protected_bed_band_mm':bed_band}


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--source', type=Path, required=True); p.add_argument('--out-dir', type=Path, required=True)
    p.add_argument('--box', type=float, nargs=6, required=True)
    p.add_argument('--iterations', type=int, default=10); p.add_argument('--max-move-mm', type=float, default=.5)
    p.add_argument('--bed-band-mm',type=float,default=.5)
    a=p.parse_args(); bounds=np.array(a.box).reshape(2, 3)
    if (not np.isfinite(bounds).all() or np.any(bounds<0) or np.any(bounds>1) or np.any(bounds[0]>=bounds[1])
            or not 1<=a.iterations<=100 or not np.isfinite(a.max_move_mm) or a.max_move_mm<=0):
        raise ValueError('Use an increasing 0..1 box, 1..100 iterations and a positive movement budget')
    a.out_dir.mkdir(parents=True, exist_ok=False)
    mesh=trimesh.load(a.source, force='mesh', process=True)
    details=smooth(mesh, bounds, a.iterations, a.max_move_mm,a.bed_band_mm)
    out=a.out_dir/'smoothed.stl'; mesh.export(out)
    report={'schema':'3dp/1','command':'smooth','ok':True,'source_sha256':hashlib.sha256(a.source.read_bytes()).hexdigest(),
            'output_sha256':hashlib.sha256(out.read_bytes()).hexdigest(), 'box':bounds.tolist(), **details,
            'scope':'Bounded geometry edit only; run inspection and appearance comparison before slicing'}
    with (a.out_dir/'smooth.json').open('x') as f:json.dump(report,f,indent=2)
    print(json.dumps(report))


if __name__ == '__main__': main()
