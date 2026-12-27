"""Fit a shallow quadratic cap to an explicit front-facing elliptical surface window.

The rim and every vertex outside the window remain unchanged. This is a bounded
geometry proposal, never an automatic acceptance of likeness or printability.
"""
import argparse
import json
import os
from pathlib import Path
import sys
import tomllib
import numpy as np
import trimesh

ROOT=Path(__file__).resolve().parents[2]
sys.path.insert(0,str(ROOT))
from kernel.shared.evidence import artifact,read_json,write_json,verify


def conform(mesh,target,limit,blend):
    if not np.isfinite([limit,blend]).all() or limit<=0 or not 0<blend<=1:
        raise ValueError('Conformance needs positive displacement and blend in (0,1]')
    os.environ['IGL_NUM_THREADS']='1'
    import igl
    before=mesh.vertices.copy()
    closest=np.empty_like(before)
    for start in range(0,len(before),100000):
        _,_,closest[start:start+100000]=igl.point_mesh_squared_distance(
            np.asarray(before[start:start+100000],dtype=np.float64),
            np.asarray(target.vertices,dtype=np.float64),np.asarray(target.faces,dtype=np.int64))
    displacement=(closest-before)*blend
    movement=np.linalg.norm(displacement,axis=1)
    if not np.isfinite(displacement).all() or movement.max()>limit:
        raise ValueError('Conformance exceeds displacement budget; inspect the source or reduce blend')
    mesh.vertices=before+displacement
    return {'max_displacement_mm':float(movement.max()),'p99_displacement_mm':float(np.quantile(movement,.99)),
            'topology_unchanged':True,'blend':blend,'method':'Nearest source triangle; intersection checks remain mandatory'}


def resize(mesh,request):
    axis=request['axis']
    size=float(request['size_mm']);limit=float(request['max_scale_change'])
    if axis not in ('X','Y','Z') or not np.isfinite([size,limit]).all() or size<=0 or not 0<limit<1:
        raise ValueError('Resize needs X/Y/Z, positive size and a fractional scale-change budget in (0,1)')
    extent=float(mesh.extents[('X','Y','Z').index(axis)])
    if not np.isfinite(extent) or extent<=0:raise ValueError('Resize axis has no finite extent')
    factor=size/extent
    if abs(factor-1)>limit:raise ValueError('Resize exceeds scale-change budget')
    transform=np.diag([factor,factor,factor,1.])
    mesh.apply_transform(transform)
    return {'axis':axis,'input_size_mm':extent,'output_size_mm':size,'scale_factor':factor,
            'source_to_output_matrix':transform.tolist(),'topology_unchanged':True,
            'method':'Uniform scale about the world origin; independent job-height checks still apply'}


def plaque(mesh,request):
    frame=np.asarray(request['frame'],dtype=float)
    dimensions=np.asarray(request['dimensions_mm'],dtype=float)
    bevel=float(request['rounding_mm']);maximum=float(request['max_added_volume_mm3'])
    if (frame.shape!=(4,4) or not np.isfinite(frame).all() or
        not np.allclose(frame[3],[0,0,0,1]) or
        not np.allclose(frame[:3,:3].T@frame[:3,:3],np.eye(3),atol=1e-6) or
        np.linalg.det(frame[:3,:3])<.99):raise ValueError('Plaque frame must be rigid and right handed')
    if (dimensions.shape!=(3,) or not np.isfinite(dimensions).all() or
        np.any(dimensions<=0) or np.any(dimensions>200) or
        not np.isfinite([bevel,maximum]).all() or not 0<bevel<dimensions.min()/2 or maximum<=0):
        raise ValueError('Invalid plaque dimensions, rounding or added-volume budget')
    # A revolved chamfered disc, scaled in-plane, gives an oval with a flat text face.
    half=dimensions[2]/2;inset=2*bevel/min(dimensions[:2])
    profile=[[0,-half],[1-inset,-half],[1,-half+bevel],[1,half-bevel],[1-inset,half],[0,half]]
    plate=trimesh.creation.revolve(profile,sections=128)
    plate.apply_scale([dimensions[0]/2,dimensions[1]/2,1]);plate.apply_transform(frame)
    before=mesh.volume;count=len(mesh.split(only_watertight=False))
    merged=trimesh.boolean.union([mesh,plate],engine='manifold',check_volume=True)
    added=float(merged.volume-before)
    if not merged.is_volume or len(merged.split(only_watertight=False))!=count or not 0<added<=maximum:
        raise ValueError('Plaque is detached, adds no volume or exceeds explicit volume limit')
    return merged,{'added_volume_mm3':added,'dimensions_mm':dimensions.tolist(),
        'rounding_mm':bevel,'outline':'ellipse','boolean_engine':'manifold',
        'attachment':'Closed Boolean union with unchanged component count'}


def apply(mesh,request):
    frame=np.asarray(request['frame'],dtype=float)
    radii=np.asarray(request['radii_mm'],dtype=float)
    depth=float(request['depth_mm']);limit=float(request['max_displacement_mm'])
    window=np.asarray(request['depth_window_mm'],dtype=float)
    if (frame.shape!=(4,4) or not np.isfinite(frame).all() or
        not np.allclose(frame[3],[0,0,0,1]) or
        not np.allclose(frame[:3,:3].T@frame[:3,:3],np.eye(3),atol=1e-6) or
        np.linalg.det(frame[:3,:3])<.99):raise ValueError('Frame must be rigid, right handed, millimetres')
    if (radii.shape!=(2,) or window.shape!=(2,) or not np.isfinite(radii).all() or
        not np.isfinite(window).all() or np.any(radii<=0) or window[0]>=window[1] or
        not np.isfinite([depth,limit]).all() or depth<0 or limit<=0):raise ValueError('Invalid physical cap parameters')
    original=mesh.vertices.copy()
    local=(original-frame[:3,3])@frame[:3,:3]
    radius=np.linalg.norm(local[:,:2]/radii,axis=1)
    selected=(radius<1)&(local[:,2]>=window[0])&(local[:,2]<=window[1])
    selected &= mesh.vertex_normals@frame[:3,2]>.2
    edges=mesh.edges_unique
    boundary=np.unique(edges[selected[edges[:,0]]!=selected[edges[:,1]]])
    rim=boundary[selected[boundary]]
    if len(rim)<8 or selected.sum()<20:raise ValueError('Surface window has insufficient connected rim support')
    # Never move a triangle corner incident to an unselected vertex across the rim.
    movable=selected.copy();movable[boundary]=False
    basis=np.column_stack([local[:,0],local[:,1],np.ones(len(local))])
    plane,_,rank,_=np.linalg.lstsq(basis[rim],local[rim,2],rcond=None)
    if rank!=3:raise ValueError('Rim plane is underconstrained')
    target=basis@plane+depth*np.maximum(0,1-radius**2)
    feather=np.clip((1-radius)/.2,0,1);feather=feather*feather*(3-2*feather)
    delta=np.where(movable,(target-local[:,2])*feather,0)
    if np.max(np.abs(delta))>limit:raise ValueError('Cap exceeds maximum displacement; adjust explicit window or depth')
    mesh.vertices=original+delta[:,None]*frame[:3,2]
    if not np.array_equal(mesh.vertices[~movable],original[~movable]):raise ValueError('Protected vertices changed')
    return {'selected_vertices':int(selected.sum()),'moved_vertices':int(np.count_nonzero(delta)),
            'rim_vertices':len(rim),'fitted_plane':plane.tolist(),
            'rim_rms_mm':float(np.sqrt(np.mean((basis[rim]@plane-local[rim,2])**2))),
            'max_displacement_mm':float(np.max(np.abs(delta))),
            'protected_vertices_unchanged':True,'topology_unchanged':True}


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--source',type=Path,required=True)
    parser.add_argument('--request',type=Path,required=True)
    parser.add_argument('--output',type=Path,required=True)
    args=parser.parse_args();source=artifact(args.source);request=read_json(args.request)
    if request.get('schema')!='3dp/primitive-patch/1' or request.get('geometry_sha256')!=source['sha256']:
        raise ValueError('Request must bind this exact source geometry')
    mesh=trimesh.load(args.source,force='mesh',process=True)
    if request.get('kind','cap')=='cap':details=apply(mesh,request)
    elif request['kind']=='curve-assembly':
        from curve_assembly import assemble
        mesh,details=assemble(mesh,request)
    elif request['kind']=='resize':details=resize(mesh,request)
    elif request['kind']=='plaque':mesh,details=plaque(mesh,request)
    elif request['kind']=='conform':
        target_path=verify(request['target'])
        if target_path.suffix.lower()!='.stl':raise ValueError('Conformance target must be an STL in the same millimetre Z-up frame')
        target=trimesh.load(target_path,force='mesh',process=True)
        details=conform(mesh,target,float(request['max_displacement_mm']),float(request['blend']))
    elif request['kind']=='subdivide':
        with (ROOT/'profiles/thresholds-default.toml').open('rb') as f:maximum=tomllib.load(f)['gates']['faces_max']
        if len(mesh.faces)*4>maximum:raise ValueError('One exact subdivision would exceed the face budget')
        before=len(mesh.faces);mesh=mesh.subdivide()
        details={'input_faces':before,'output_faces':len(mesh.faces),'surface_preserved':True,
                 'method':'One midpoint split per edge; no smoothing or displacement'}
    elif request['kind']=='ground':
        tolerance=float(request['tolerance_mm'])
        if not np.isfinite(tolerance) or not 0<tolerance<=.01:raise ValueError('Grounding tolerance must be in (0,0.01] mm')
        bottom=float(mesh.bounds[0,2]);vertices=mesh.vertices.copy()
        original=vertices.copy()
        selected=vertices[:,2]<=bottom+tolerance
        vertices[selected,2]=bottom
        from scipy.spatial import cKDTree
        indices=np.flatnonzero(selected);parent=np.arange(len(indices))
        def find(i):
            while parent[i]!=i:parent[i]=parent[parent[i]];i=parent[i]
            return i
        for a,b in cKDTree(vertices[indices]).query_pairs(tolerance):parent[find(a)]=find(b)
        groups={}
        for i in range(len(indices)):groups.setdefault(find(i),[]).append(indices[i])
        for group in groups.values():vertices[group]=vertices[group].mean(axis=0)
        actual=float(np.linalg.norm(vertices-original,axis=1).max())
        if actual>tolerance:raise ValueError('Ground seam cluster exceeds displacement limit')
        mesh.vertices=vertices
        mesh.merge_vertices(digits_vertex=8)
        mesh.update_faces(mesh.nondegenerate_faces()&mesh.unique_faces());mesh.remove_unreferenced_vertices()
        details={'grounded_vertices':int(selected.sum()),'max_displacement_mm':actual,'plane_z_mm':bottom,'floor_seam_groups':len(groups)}
    elif request['kind']=='fill-cavities':
        os.environ['IGL_NUM_THREADS']='1'
        import igl
        components=list(mesh.split(only_watertight=False))
        if any(not c.is_watertight for c in components):raise ValueError('Cavity fill requires closed components')
        positive=[c for c in components if c.volume>0];negative=[c for c in components if c.volume<0]
        if not positive or not negative:raise ValueError('No closed inward cavity surfaces to fill')
        outer=trimesh.util.concatenate(positive)
        for cavity in negative:
            # All cavity vertices must be enclosed by the retained outward solid.
            values=igl.fast_winding_number(np.asarray(outer.vertices,dtype=np.float64),np.asarray(outer.faces,dtype=np.int64),np.asarray(cavity.vertices,dtype=np.float64))
            if np.any(values<.99):raise ValueError('Inward component is not entirely enclosed')
        filled=-sum(c.volume for c in negative)
        maximum=float(request['max_fill_volume_mm3'])
        if not np.isfinite(maximum) or maximum<=0 or filled>maximum:raise ValueError('Cavity fill exceeds explicit volume limit')
        mesh=outer;details={'filled_cavities':len(negative),'filled_volume_mm3':float(filled),
                            'max_fill_volume_mm3':maximum,'outer_surface_unchanged':True}
    else:raise ValueError('Unknown patch kind')
    args.output.mkdir();mesh.export(args.output/'patched.stl')
    write_json(args.output/'patch.json',{'schema':'3dp/primitive-patch-result/1',
        'source':source,'request':artifact(args.request),'mesh':artifact(args.output/'patched.stl'),**details,
        'kind':request.get('kind','cap'),
        'scope':'Bounded geometry proposal; likeness, colour boundaries and manufacturing remain unchecked.'})


if __name__=='__main__':main()
