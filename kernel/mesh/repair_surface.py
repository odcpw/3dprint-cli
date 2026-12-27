"""Close cracked surfaces using bounded unsigned voxel occupancy.

Run in a mesh Python environment (numpy, scipy, trimesh). This deliberately
changes geometry. It creates a closed-surface candidate; it does not approve
likeness, minimum thickness, self-intersections or a print job. Run the process
with an external memory/time limit; the voxel grid also has an internal budget.
"""
import argparse
import hashlib
import importlib.metadata
import json
import math
import os
from pathlib import Path
import sys
import time
import tomllib

import numpy as np
from scipy import ndimage
import trimesh


def surface_occupancy(mesh, pitch, padding, max_cells=64_000_000, chunk_faces=1000):
    if not math.isfinite(pitch) or pitch<=0 or chunk_faces<1 or padding<2:
        raise ValueError('Positive pitch/chunk size and padding >=2 required')
    origin=(np.floor(mesh.bounds[0]/pitch)-padding)*pitch
    shape=np.ceil((mesh.bounds[1]-origin)/pitch).astype(np.int64)+padding+1
    if any(n<=0 for n in shape) or math.prod(int(n) for n in shape)>max_cells:
        raise ValueError('Surface grid exceeds memory budget; increase --pitch-mm or reduce height')
    matrix=np.zeros(tuple(shape),dtype=bool)
    triangles=mesh.triangles
    for start in range(0,len(triangles),chunk_faces):
        batch=triangles[start:start+chunk_faces]
        chunk=trimesh.Trimesh(batch.reshape(-1,3),np.arange(len(batch)*3).reshape(-1,3),process=False)
        points=chunk.voxelized(pitch,method='subdivide').points
        indices=np.rint((points-origin)/pitch).astype(np.int64)
        if np.any(indices<0) or np.any(indices>=shape):
            raise ValueError('Voxelizer returned a point outside the reserved grid')
        matrix[tuple(indices.T)]=True
    return matrix,origin


def winding_field(mesh,pitch,max_cells=16_000_000,chunk=250_000,*,distance=False,padding=2,distance_band=None):
    """Bounded generalized winding field; positive outward winding defines interior.

    Retains oriented cavities and exterior-connected bores. It is an explicit
    inference for imperfect triangle soups, not proof of intended construction.
    """
    # The wheel's nested parallel loops can exceed the bounded worker's task
    # limit on real meshes. Keep this inference deterministic and single-threaded.
    os.environ['IGL_NUM_THREADS']='1'
    import igl
    if not math.isfinite(pitch) or pitch<=0 or chunk<1:raise ValueError('Invalid winding grid policy')
    origin=(np.floor(mesh.bounds[0]/pitch)-padding)*pitch
    shape=np.ceil((mesh.bounds[1]-origin)/pitch).astype(np.int64)+padding+1
    count=math.prod(int(n) for n in shape)
    if count>max_cells:raise ValueError('Winding grid exceeds budget; increase pitch')
    field=np.empty(count,dtype=np.float32)
    print(json.dumps({'stage':'distance-field' if distance else 'winding-field','grid_cells':count,'query_chunk':chunk}),file=sys.stderr,flush=True)
    vertices=np.asarray(mesh.vertices,dtype=np.float64);faces=np.asarray(mesh.faces,dtype=np.int64)
    if distance_band is not None:
        if not distance or not math.isfinite(distance_band) or distance_band<=0:raise ValueError('Invalid distance band')
        from scipy.spatial import cKDTree
        longest_edge=float(np.max(mesh.edges_unique_length))
        cover_vertices=vertices
        if longest_edge>8*pitch:
            # Boolean cuts introduce very long triangles. Using their longest
            # edge around every original vertex makes the narrow band almost
            # the whole grid. Exact midpoint samples tighten the conservative
            # covering bound without changing the queried surface.
            cover_vertices,cover_faces=trimesh.remesh.subdivide_to_size(vertices,faces,max_edge=4*pitch,max_iter=12)
            if len(cover_vertices)>2_000_000:raise ValueError('Distance cover exceeds vertex budget')
            cover=trimesh.Trimesh(cover_vertices,cover_faces,process=False)
            longest_edge=float(np.max(cover.edges_unique_length))
            print(json.dumps({'stage':'distance-cover','vertices':len(cover_vertices),'cover_radius_mm':longest_edge}),file=sys.stderr,flush=True)
        vertex_tree=cKDTree(cover_vertices)
    for start in range(0,count,chunk):
        indices=np.column_stack(np.unravel_index(np.arange(start,min(start+chunk,count)),tuple(shape)))
        queries=origin+indices*pitch
        values=igl.fast_winding_number(vertices,faces,queries)
        if not np.isfinite(values).all():raise ValueError('Nonfinite winding field')
        if distance:
            near=np.ones(len(queries),dtype=bool) if distance_band is None else np.isfinite(vertex_tree.query(queries,distance_upper_bound=distance_band+longest_edge)[0])
            distances=np.full(len(queries),distance_band+pitch if distance_band is not None else 0.)
            if near.any():
                squared,_,_=igl.point_mesh_squared_distance(queries[near],vertices,faces)
                distances[near]=np.sqrt(np.maximum(squared,0))
            # Every triangle point is within its longest edge of a vertex.
            # This conservative lower bound only skips queries beyond the
            # contour + full Gaussian support; it cannot omit nearby faces.
            values=np.where(values>.5,-1.,1.)*distances
        field[start:start+len(values)]=values
    field=field.reshape(tuple(shape))
    interior=field<0 if distance else field>.5
    if not np.any(interior):raise ValueError('No positive solid interior; inspect winding/orientation')
    if any(np.any(np.take(interior,i,axis=a)) for a in range(3) for i in (0,-1)):
        raise ValueError('Inferred interior touches grid boundary')
    return field,origin


def close_occupancy(matrix, dilation_steps, fill_enclosed, max_removed_fraction,
                    closing_steps=0, components='preserve'):
    if dilation_steps<0 or closing_steps<0 or components not in ('preserve','largest') or not 0<=max_removed_fraction<1:
        raise ValueError('Invalid dilation or removal limit')
    before=matrix
    if closing_steps:
        matrix=ndimage.binary_closing(matrix,iterations=closing_steps)
    closing_added=int(np.count_nonzero(matrix & ~before))
    closing_removed=int(np.count_nonzero(before & ~matrix))
    before=int(matrix.sum())
    if dilation_steps:
        matrix=ndimage.binary_dilation(matrix,iterations=dilation_steps)
    dilation_added=int(matrix.sum())-before
    filled=0
    if fill_enclosed:
        before=int(matrix.sum())
        matrix=ndimage.binary_fill_holes(matrix)
        filled=int(matrix.sum())-before
    labels,count=ndimage.label(matrix)
    sizes=np.bincount(labels.ravel())
    sizes[0]=0
    total=int(sizes.sum())
    if not total:
        raise ValueError('Repair produced no occupied volume')
    keep=int(sizes.argmax())
    removed=1-float(sizes[keep])/total if components=='largest' else 0
    if removed>max_removed_fraction:
        raise ValueError(f'Repair would discard {removed:.2%} of occupied volume; limit is {max_removed_fraction:.2%}')
    return (labels==keep if components=='largest' else matrix),{
        'components_before_filter':int(count),'components_after_filter':1 if components=='largest' else int(count),
        'component_policy':components,'removed_voxel_fraction':removed,
        'closing_added_voxels':closing_added,'closing_removed_voxels':closing_removed,
        'dilation_added_voxels':dilation_added,'filled_enclosed_voxels':filled}


def source_to_print_frame(mesh, suffix, height, rescale=True):
    if not rescale and suffix.lower()!='.stl':
        raise ValueError('Preserving physical coordinates requires an STL already in millimetres')
    transform=np.eye(4)
    if suffix.lower() in ('.glb','.gltf'):
        transform[:3,:3]=[[1,0,0],[0,0,-1],[0,1,0]]
    elif suffix.lower()!='.stl':
        raise ValueError('Use GLB/glTF (Y up) or STL (Z up); other input frames are not inferred')
    mesh.apply_transform(transform)
    if not np.isfinite(mesh.vertices).all() or mesh.extents[2]<=0:
        raise ValueError('Input must have finite vertices and nonzero height')
    scale=height/mesh.extents[2] if rescale else 1
    mesh.apply_scale(scale)
    transform[:3,:]*=scale
    return transform


def surface_from_occupancy(matrix, pitch, smooth_mm=0):
    """Optional sub-voxel contour smoothing before meshing, in physical units.

    A binary contour stair-steps diagonal surfaces. Smoothing the occupancy
    field avoids baking those steps into the mesh. It can erase small features,
    so callers must explicitly choose a nonzero physical smoothing scale.
    """
    if not math.isfinite(smooth_mm) or smooth_mm < 0:
        raise ValueError('Smoothing must be finite and nonnegative')
    if smooth_mm == 0:
        return trimesh.voxel.ops.matrix_to_marching_cubes(matrix, pitch=pitch)
    from skimage.measure import marching_cubes
    field=ndimage.gaussian_filter(matrix.astype(np.float32),sigma=smooth_mm/pitch,
                                  mode='constant',cval=0)
    if field.max() <= .5:
        raise ValueError('Smoothing erased the occupied surface; reduce --smooth-mm')
    vertices,faces,_,_=marching_cubes(field,level=.5,spacing=(pitch,)*3,
                                     allow_degenerate=False,method='lewiner')
    mesh=trimesh.Trimesh(vertices,faces,process=True)
    # skimage's face convention can be inward for an occupancy field. Preserve
    # consistent face adjacency while orienting the occupied solid outward.
    if mesh.volume < 0:
        mesh.invert()
    return mesh


def parse_args():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--source',type=Path,required=True)
    parser.add_argument('--out-dir',type=Path,required=True)
    parser.add_argument('--height-mm',type=float,required=True)
    parser.add_argument('--pitch-mm',type=float,default=.25)
    parser.add_argument('--dilate-mm',type=float,required=True,
                        help='Explicit outward dilation; rounds up to whole voxel steps and changes the shape')
    parser.add_argument('--fill-enclosed',action='store_true',
                        help='Fill enclosed voids; exterior-connected openings remain unless dilation closes them')
    parser.add_argument('--closing-steps',type=int,default=0)
    parser.add_argument('--interior',choices=['surface','winding','distance'],default='surface',
                        help='Explicit generalized winding interior inference; preserves oriented cavities')
    parser.add_argument('--components',choices=['preserve','largest'],default='preserve')
    parser.add_argument('--offset-mm',type=float,default=0,help='Explicit outward signed-distance offset; thickens features and shrinks openings')
    parser.add_argument('--fit-height',action='store_true',help='Explicit uniform final scaling to the requested height')
    parser.add_argument('--preserve-coordinates',action='store_true',help='Input STL is already in millimetres; no scaling or grounding')
    parser.add_argument('--smooth-mm',type=float,default=0,
                        help='Explicit Gaussian contour smoothing scale; zero preserves the binary contour')
    parser.add_argument('--max-grid-cells',type=int,default=64_000_000)
    parser.add_argument('--thresholds',type=Path,default=Path(__file__).resolve().parents[2]/'profiles/thresholds-default.toml')
    return parser.parse_args()


def main():
    args=parse_args()
    if not all(math.isfinite(v) and v>0 for v in [args.height_mm,args.pitch_mm]):
        raise ValueError('--height-mm and --pitch-mm must be finite and positive')
    if (not math.isfinite(args.dilate_mm) or args.dilate_mm<0 or args.max_grid_cells<1 or
            not math.isfinite(args.smooth_mm) or args.smooth_mm<0 or args.closing_steps<0):
        raise ValueError('--dilate-mm and --smooth-mm must be finite/nonnegative; --max-grid-cells must be positive')
    with args.thresholds.open('rb') as stream:
        limit=tomllib.load(stream)['geometry']['max_removed_voxel_fraction']
    if args.preserve_coordinates and args.source.suffix.lower()!='.stl':
        raise ValueError('--preserve-coordinates requires an STL in millimetres')
    args.out_dir.mkdir(parents=True,exist_ok=False)
    start=time.monotonic()
    mesh=trimesh.load(str(args.source),force='mesh',process=True)
    if not len(mesh.faces):
        raise ValueError('Input has no faces')
    transform=source_to_print_frame(mesh,args.source.suffix,args.height_mm,not args.preserve_coordinates)
    input_bounds=mesh.bounds.copy()
    steps=math.ceil(args.dilate_mm/args.pitch_mm)
    field=None
    if not math.isfinite(args.offset_mm) or args.offset_mm<0 or (args.offset_mm and args.interior!='distance'):
        raise ValueError('Nonnegative offset requires distance reconstruction')
    if args.interior in ('winding','distance'):
        if steps or args.closing_steps or args.fill_enclosed:
            raise ValueError('Winding inference does not combine with dilation, closing or cavity filling')
        padding=math.ceil((args.offset_mm+4*args.smooth_mm)/args.pitch_mm)+2
        field,origin=winding_field(mesh,args.pitch_mm,min(args.max_grid_cells,16_000_000),
                                  distance=args.interior=='distance',padding=padding,
                                  distance_band=args.offset_mm+4*args.smooth_mm+2*args.pitch_mm if args.interior=='distance' else None)
        matrix=field<args.offset_mm if args.interior=='distance' else field>.5
    else:
        matrix,origin=surface_occupancy(mesh,args.pitch_mm,steps+args.closing_steps+2,args.max_grid_cells)
    occupied=int(matrix.sum())
    grid=list(matrix.shape)
    matrix,repair=close_occupancy(matrix,steps,args.fill_enclosed,limit,args.closing_steps,args.components)
    if field is None:result=surface_from_occupancy(matrix,args.pitch_mm,args.smooth_mm)
    else:
        from skimage.measure import marching_cubes
        if args.interior=='distance':field[(field<args.offset_mm)&~matrix]=args.offset_mm+args.pitch_mm
        else:field[(field>.5)&~matrix]=0
        if args.smooth_mm:field=ndimage.gaussian_filter(field,args.smooth_mm/args.pitch_mm)
        level=args.offset_mm if args.interior=='distance' else .5
        vertices,faces,_,_=marching_cubes(field,level=level,spacing=(args.pitch_mm,)*3,allow_degenerate=False)
        result=trimesh.Trimesh(vertices=vertices,faces=faces,process=True)
        if result.volume<0:result.invert()
    result.apply_translation(origin)
    final_scale=args.height_mm/result.extents[2] if args.fit_height else 1.
    result.apply_scale(final_scale);transform[:3,:]*=final_scale
    # Marching-cubes ambiguities can duplicate triangles. Remove only duplicate
    # or zero-area faces before independent export checks.
    before=len(result.faces)
    result.update_faces(result.nondegenerate_faces() & result.unique_faces())
    result.remove_unreferenced_vertices()
    removed_faces=before-len(result.faces)
    output=args.out_dir/'surface.stl'
    result.export(str(output))
    restored=trimesh.load(str(output),force='mesh',process=True)
    closed=bool(restored.is_watertight and restored.is_winding_consistent)
    report={'schema':'3dp/1','command':'repair-surface','stage':'surface_candidate','ok':closed,
            'source':str(args.source),'source_sha256':hashlib.sha256(args.source.read_bytes()).hexdigest(),
            'output':str(output),'output_sha256':hashlib.sha256(output.read_bytes()).hexdigest(),
            'source_to_stl_matrix':transform.tolist(),
            'transform_scope':'source GLB world coordinates (Y up) or source STL coordinates (Z up) to output STL millimetres (Z up)',
            'height_mm':args.height_mm,'pitch_mm':args.pitch_mm,'requested_dilation_mm':args.dilate_mm,
            'actual_dilation_steps':steps,'smooth_mm':args.smooth_mm,
            'offset_mm':args.offset_mm,'fit_height':args.fit_height,'final_scale':final_scale,
            'closing_steps':args.closing_steps,'preserve_coordinates':args.preserve_coordinates,
            'input_bbox_mm':(input_bounds[1]-input_bounds[0]).tolist(),
            'dimension_delta_mm':(restored.extents-(input_bounds[1]-input_bounds[0])).tolist(),
            'grid_shape':[int(n) for n in grid],'input_surface_voxels':occupied,
            'fill_enclosed':args.fill_enclosed,'max_removed_voxel_fraction':limit,**repair,
            'removed_duplicate_or_degenerate_faces':removed_faces,'faces':len(restored.faces),
            'watertight':restored.is_watertight,'winding_consistent':restored.is_winding_consistent,
            'bbox_mm':restored.extents.tolist(),'seconds':round(time.monotonic()-start,1),
            'validation_scope':'closed export only; morphology changes shape, and likeness/thickness/intersections/slicing remain unchecked'}
    report['interior_method']=args.interior
    if field is not None:
        report['winding_backend']={'distribution':'libigl','version':importlib.metadata.version('libigl'),
                                   'threshold':.5,'threads':1,'max_grid_cells':min(args.max_grid_cells,16_000_000)}
    report['occupancy_semantics']=('metric nearest-triangle distance signed by positive winding; explicit outward offset'
        if args.interior=='distance' else 'positive generalized winding >0.5; inferred solid, oriented cavities retained'
        if field is not None else 'unsigned surface shell; without fill-enclosed, interior occupancy is not inferred')
    with (args.out_dir/'repair.json').open('x',encoding='utf-8') as stream:
        json.dump(report,stream,indent=2)
    print(json.dumps(report))
    return 0 if closed else 1


if __name__=='__main__':
    try:
        sys.exit(main())
    except Exception as exc:
        print(json.dumps({'schema':'3dp/1','command':'repair-surface','ok':False,
                          'errors':[{'code':type(exc).__name__,'message':str(exc)}]}))
        sys.exit(4)
