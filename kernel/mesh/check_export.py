"""Reopen exact STL triangles and check topology plus bounded Open3D intersections."""
import argparse
from functools import lru_cache
import hashlib
import json
import math
from pathlib import Path
import time
import tomllib

import numpy as np
import trimesh


def exactly_separated(first, second):
    """Certify disjointness, never discard an uncertain/touching candidate.

    Floats are dyadic rationals. A common power-of-two scale gives exact
    integer coordinates, so strict projection separation needs no epsilon.
    Open3D can report disjoint triangles on nearly coplanar tilted faces.
    This only rejects its positives with a separating-axis certificate; it
    does not replace the backend's candidate search or prove its completeness.
    """
    ratios=[float(v).as_integer_ratio() for tri in (first,second) for p in tri for v in p]
    scale=max(d for _,d in ratios)
    values=[n*(scale//d) for n,d in ratios]
    points=[tuple(values[i:i+3]) for i in range(0,18,3)]
    def sub(a,b):return tuple(x-y for x,y in zip(a,b))
    def cross(a,b):return (a[1]*b[2]-a[2]*b[1],a[2]*b[0]-a[0]*b[2],a[0]*b[1]-a[1]*b[0])
    def dot(a,b):return sum(x*y for x,y in zip(a,b))
    points=[sub(p,points[0]) for p in points]
    a,b=points[:3],points[3:]
    ea=[sub(a[(i+1)%3],a[i]) for i in range(3)]
    eb=[sub(b[(i+1)%3],b[i]) for i in range(3)]
    na,nb=cross(ea[0],ea[1]),cross(eb[0],eb[1])
    axes=[na,nb]+[cross(x,y) for x in ea for y in eb]
    axes += [cross(n,e) for n in (na,nb) for e in ea+eb]
    for axis in axes:
        if not any(axis):continue
        pa,pb=[dot(axis,p) for p in a],[dot(axis,p) for p in b]
        if max(pa)<min(pb) or max(pb)<min(pa):return True
    return False


def validate_policy(policy):
    integer_fields=('leaf_faces','max_leaf_faces','max_processed_factor','diagnostic_pairs','max_faces')
    if set(policy)!=set(integer_fields)|{'timeout_s','degenerate_height_mm'}:
        raise ValueError('Invalid intersection policy fields')
    for key in integer_fields:
        if type(policy[key]) is not int or policy[key]<1:
            raise ValueError(f'{key} must be a positive integer')
    for key in ('timeout_s','degenerate_height_mm'):
        if type(policy[key]) not in (int,float) or not math.isfinite(policy[key]) or policy[key]<=0:
            raise ValueError(f'{key} must be positive and finite')
    if policy['leaf_faces']>policy['max_leaf_faces']:
        raise ValueError('leaf_faces exceeds max_leaf_faces')


def intersections(mesh,policy):
    validate_policy(policy)
    started=time.monotonic();pairs=set();leaves=0;processed=0;separated_candidates=0
    report={'backend':'Open3D','version':None,'status':'unchecked','complete':False,
            'policy':policy,'pairs':[],
            'predicate':'Open3D 0.19 candidate query, with exact integer separating-axis rejection; no tolerance changes',
            'scope':'Non-neighbour triangle intersections. Backend excludes pairs sharing a vertex. Only positive-candidate rejection is exact; backend completeness is not an exact-arithmetic proof.'}
    try:
        import open3d as o3d
        report['version']=o3d.__version__
        if o3d.__version__!='0.19.0':raise ValueError('Unverified Open3D version; rerun backend fixtures before enabling it')
        count=len(mesh.faces)
        if count>policy['max_faces']:raise ValueError('Intersection face budget exceeded')
        triangles=mesh.vertices[mesh.faces]
        @lru_cache(maxsize=8192)
        def separated(pair):return exactly_separated(triangles[pair[0]],triangles[pair[1]])
        lower=triangles.min(axis=1);upper=triangles.max(axis=1);centres=(lower+upper)*.5
        pending=[np.arange(count,dtype=np.int64)]
        while pending:
            if time.monotonic()-started>policy['timeout_s']:raise ValueError('Intersection time budget exceeded')
            indices=pending.pop();processed+=len(indices)
            if processed>policy['max_processed_factor']*max(1,count):raise ValueError('Intersection partition work budget exceeded')
            if len(indices)<2:continue
            if len(indices)>policy['leaf_faces']:
                split=None
                for axis in np.argsort(np.ptp(centres[indices],axis=0))[::-1]:
                    plane=float(np.median(centres[indices,axis]))
                    left=indices[lower[indices,axis]<=plane];right=indices[upper[indices,axis]>=plane]
                    # Inclusive children retain every box touching the split plane.
                    # Any intersecting pair therefore coexists in at least one child.
                    if max(len(left),len(right))<.95*len(indices):
                        split=(left,right);break
                if split is not None:
                    pending.extend(split);continue
                if len(indices)>policy['max_leaf_faces']:raise ValueError('Unsplit intersection leaf exceeds budget')
            used,inverse=np.unique(mesh.faces[indices],return_inverse=True)
            local=o3d.geometry.TriangleMesh(o3d.utility.Vector3dVector(mesh.vertices[used]),
                                            o3d.utility.Vector3iVector(inverse.reshape(-1,3)))
            # This API is quadratic. Bounded overlapping spatial leaves avoid an
            # all-pairs scan of a million-face artwork without changing its predicate.
            collisions=np.asarray(local.get_self_intersecting_triangles())
            leaves+=1
            for a,b in collisions:
                if time.monotonic()-started>policy['timeout_s']:raise ValueError('Intersection time budget exceeded')
                pair=tuple(sorted((int(indices[a]),int(indices[b]))))
                if separated(pair):
                    separated_candidates+=1
                    continue
                pairs.add(pair)
                if len(pairs)>=policy['diagnostic_pairs']:break
            if len(pairs)>=policy['diagnostic_pairs']:break
        report.update(status='intersecting' if pairs else 'clear',complete=not pending)
        if len(pairs)>=policy['diagnostic_pairs']:report['complete']=False
    except Exception as exc:
        report.update(status='intersecting' if pairs else 'unchecked',error=str(exc))
    report.update(seconds=round(time.monotonic()-started,3),leaf_queries=leaves,processed_face_entries=processed,
                  exactly_separated_candidate_occurrences=separated_candidates,
                  pair_count_lower_bound=len(pairs),
                  pairs=[{'faces':list(pair),'triangle_centroids_mm':mesh.triangles_center[list(pair)].tolist()}
                         for pair in sorted(pairs)[:policy['diagnostic_pairs']]])
    return report


def inspect(source,policy):
    validate_policy(policy)
    before=hashlib.sha256(source.read_bytes()).hexdigest()
    raw=trimesh.load(source,force='mesh',process=False)
    finite=bool(np.isfinite(raw.vertices).all())
    if not finite:
        return {'schema':'3dp/1','command':'check-export','ok':False,'source_sha256':before,
                'gates':{'finite':False,'self_intersections':False},
                'intersections':{'status':'unchecked','error':'Nonfinite source coordinates'},
                'faces':len(raw.faces),'scope':'Input rejected before topology or backend processing'}
    # STL has triangle-local vertices. Exact coordinate indexing derives adjacency
    # without moving points, dropping faces, welding by tolerance or repairing winding.
    vertices,inverse=np.unique(np.asarray(raw.vertices),axis=0,return_inverse=True)
    faces=inverse[np.asarray(raw.faces)]
    mesh=trimesh.Trimesh(vertices=vertices,faces=faces,process=False,validate=False)
    degenerate=int((~mesh.nondegenerate_faces(height=policy['degenerate_height_mm'])).sum())
    duplicates=len(faces)-len(np.unique(np.sort(faces,axis=1),axis=0))
    collisions=intersections(mesh,policy) if len(faces) and not degenerate else {'status':'unchecked','error':'Empty or degenerate triangles'}
    intersections_gate = (None if collisions['status']=='unchecked' else
                          collisions['status']=='clear' and collisions['complete'])
    gates={'watertight':bool(mesh.is_watertight),'outward_winding':bool(mesh.is_winding_consistent and mesh.volume>0),
           'nondegenerate':degenerate==0,'duplicate_faces':duplicates==0,'finite':finite,
           'self_intersections':intersections_gate}
    if hashlib.sha256(source.read_bytes()).hexdigest()!=before:raise ValueError('Source changed during export check')
    return {'schema':'3dp/1','command':'check-export','ok':all(gates.values()),'gates':gates,
            'source_sha256':before,'faces':len(faces),'degenerate_faces':degenerate,'duplicate_faces':duplicates,
            'bbox_mm':mesh.extents.tolist(),'intersections':collisions,
            'topology_indexing':'Exact coordinate equality only; triangle order and winding retained; no repair',
            'scope':'Independent export topology and bounded non-neighbour intersection query. Appearance and physical quality remain unverified.'}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--source', type=Path, required=True)
    parser.add_argument('--report', type=Path, required=True)
    parser.add_argument('--thresholds',type=Path,default=Path(__file__).resolve().parents[2]/'profiles/thresholds-default.toml')
    args = parser.parse_args()
    with args.thresholds.open('rb') as stream:policy=tomllib.load(stream)['intersection_checker']
    report=inspect(args.source,policy)
    with args.report.open('x') as f: json.dump(report, f, indent=2,allow_nan=False)
    print(json.dumps(report))


if __name__ == '__main__': main()
