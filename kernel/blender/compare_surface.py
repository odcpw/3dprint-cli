"""Deterministic, bidirectional sampled surface distances for millimetre STL pairs."""
import argparse
import hashlib
import json
from pathlib import Path
import sys

import bpy
import numpy as np
from mathutils.bvhtree import BVHTree

def geometry(obj):
    obj.data.calc_loop_triangles()
    vertices=np.asarray([obj.matrix_world @ v.co for v in obj.data.vertices],dtype=np.float64)
    faces=np.asarray([t.vertices[:] for t in obj.data.loop_triangles],dtype=np.int32)
    triangles=vertices[faces]
    area=np.linalg.norm(np.cross(triangles[:,1]-triangles[:,0],triangles[:,2]-triangles[:,0]),axis=1)/2
    if not np.isfinite(vertices).all() or not np.isfinite(area).all() or area.sum()<=0:
        raise ValueError('Surface must have finite vertices and positive area')
    tree=BVHTree.FromPolygons(vertices.tolist(),faces.tolist(),all_triangles=True)
    return triangles,area,tree,vertices


def directed(source,target,samples,seed):
    triangles,area,_,vertices=source
    rng=np.random.default_rng(seed)
    ids=rng.choice(len(triangles),size=samples,p=area/area.sum())
    chosen=triangles[ids]
    u=np.sqrt(rng.random(samples));v=rng.random(samples)
    points=(1-u[:,None])*chosen[:,0]+(u*(1-v))[:,None]*chosen[:,1]+(u*v)[:,None]*chosen[:,2]
    hits=[target[2].find_nearest(point) for point in points]
    if any(hit[2] is None for hit in hits): raise ValueError('No nearest surface found')
    distance=np.asarray([hit[3] for hit in hits])
    if not np.isfinite(distance).all(): raise ValueError('Non-finite distance result')
    worst=np.argsort(distance)[-min(20,samples):][::-1]
    return {'samples':samples,'seed':seed,'mean_mm':float(distance.mean()),
            'p95_mm':float(np.quantile(distance,.95)),'sampled_max_mm':float(distance.max()),
            'worst_samples':[{'distance_mm':float(distance[i]),'source_point_mm':points[i].tolist(),
                              'nearest_point_mm':list(hits[i][0])} for i in worst]}


def compare(a,b,samples=5000):
    if not 4<=samples<=50000: raise ValueError('Use 4..50000 samples per direction')
    aa,bb=geometry(a),geometry(b)
    return {'source_to_candidate':directed(aa,bb,samples,0),'candidate_to_source':directed(bb,aa,samples,1),
            'source_bbox_mm':np.ptp(aa[3],axis=0).tolist(),'candidate_bbox_mm':np.ptp(bb[3],axis=0).tolist(),
            'scope':'Area-weighted deterministic samples to nearest triangles. Not exact Hausdorff distance, correspondence, wall thickness or topology proof.'}


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--source',type=Path,required=True)
    parser.add_argument('--candidate',type=Path,required=True)
    parser.add_argument('--report',type=Path,required=True)
    parser.add_argument('--samples',type=int,default=5000)
    args=parser.parse_args(sys.argv[sys.argv.index('--')+1:])
    if args.report.exists(): raise FileExistsError(args.report)
    if args.source.suffix.lower()!='.stl' or args.candidate.suffix.lower()!='.stl':
        raise ValueError('Use already registered millimetre Z-up STL files')
    bpy.ops.wm.read_factory_settings(use_empty=True)
    bpy.ops.wm.stl_import(filepath=str(args.source));source=bpy.context.object
    bpy.ops.wm.stl_import(filepath=str(args.candidate));candidate=bpy.context.object
    data={'schema':'3dp/surface-comparison/1',**compare(source,candidate,args.samples),
          'source_sha256':hashlib.sha256(args.source.read_bytes()).hexdigest(),
          'candidate_sha256':hashlib.sha256(args.candidate.read_bytes()).hexdigest()}
    with args.report.open('x',encoding='utf-8') as stream: json.dump(data,stream,indent=2,allow_nan=False)
    print(json.dumps({'schema':'3dp/1','command':'compare-surface','ok':True,'report':str(args.report)}))


if __name__=='__main__': main()
