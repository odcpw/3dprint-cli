"""Closed round strands along explicit cubic paths, with bounded cuts and union."""
import math
import numpy as np
import trimesh
import manifold3d as manifold


def solid(mesh):
    result=manifold.Manifold(manifold.Mesh64(np.asarray(mesh.vertices,dtype=np.float64),
                                           np.asarray(mesh.faces,dtype=np.uint64)))
    if result.status()!=manifold.Error.NoError:raise ValueError('Input is not an oriented manifold')
    return result


def sample_curve(curve):
    radius=float(curve['radius_mm']);segments=np.asarray(curve['segments_mm'],dtype=float)
    if (not np.isfinite(radius) or not .4<=radius<=10 or segments.ndim!=3 or
        segments.shape[1:]!=(4,3) or not 1<=len(segments)<=128 or not np.isfinite(segments).all()):
        raise ValueError('Curves require radius 0.4–10 mm and 1–128 finite cubic segments')
    if any(np.linalg.norm(a[3]-b[0])>1e-6 for a,b in zip(segments,segments[1:])):
        raise ValueError('Cubic segments must meet exactly')
    points=[]
    for segment in segments:
        count=max(8,math.ceil(np.linalg.norm(np.diff(segment,axis=0),axis=1).sum()/.6))
        if len(points)+count>2000:raise ValueError('Curve sampling budget exceeded')
        t=np.linspace(0,1,count+1)[:-1,None]
        points.extend((1-t)**3*segment[0]+3*(1-t)**2*t*segment[1]+3*(1-t)*t**2*segment[2]+t**3*segment[3])
    points.append(segments[-1,3]);return np.asarray(points),radius


def tube(points,radius):
    parts=[manifold.Manifold.sphere(radius,24).translate(p) for p in points]
    for a,b in zip(points,points[1:]):
        length=float(np.linalg.norm(b-a))
        if length<1e-8:continue
        frame=trimesh.geometry.align_vectors([0,0,1],b-a);frame[:3,3]=a
        parts.append(manifold.Manifold.cylinder(length,radius,circular_segments=24).transform(frame[:3,:]))
    return manifold.Manifold.batch_boolean(parts,manifold.OpType.Add)


def assemble(mesh,request):
    curves=request['curves'];boxes=request.get('clear_boxes_mm',[])
    if not isinstance(curves,list) or not 1<=len(curves)<=32 or not isinstance(boxes,list) or len(boxes)>8:
        raise ValueError('Assembly requires 1–32 curves and at most eight explicit clearance boxes')
    prepared=[sample_curve(c) for c in curves]
    if sum(len(p) for p,_ in prepared)>2000:raise ValueError('Total curve sampling budget exceeded')
    maximum_removed=float(request['max_removed_volume_mm3']);maximum_added=float(request['max_added_volume_mm3'])
    tolerance=float(request['simplify_mm'])
    if not np.isfinite(tolerance) or not 0<tolerance<=.05:raise ValueError('Explicit simplification tolerance must be in (0,0.05] mm')
    if not np.isfinite([maximum_removed,maximum_added]).all() or maximum_removed<0 or maximum_added<=0:
        raise ValueError('Explicit nonnegative removal and positive addition budgets required')
    base=solid(mesh);before=base.volume()
    for box in boxes:
        bounds=np.asarray(box,dtype=float)
        if bounds.shape!=(2,3) or not np.isfinite(bounds).all() or np.any(bounds[1]<=bounds[0]):
            raise ValueError('Clearance box needs finite lower/upper XYZ millimetres')
        base-=manifold.Manifold.cube(bounds[1]-bounds[0]).translate(bounds[0])
    removed=before-base.volume()
    if removed>maximum_removed:raise ValueError(f'Clearance removed {removed:.3f} mm3, above {maximum_removed}')
    anchors=[]
    for curve,(points,radius) in zip(curves,prepared):
        if 'anchor_end' not in curve:continue
        if curve['anchor_end'] not in ('first','last'):raise ValueError('Anchor end must be first or last')
        point=points[0 if curve['anchor_end']=='first' else -1]
        overlap=(base ^ manifold.Manifold.sphere(radius,24).translate(point)).volume()
        if overlap<.25:raise ValueError(f'Curve anchor does not overlap the retained base: {overlap:.4f} mm3')
        anchors.append({'name':curve.get('name','curve'),'overlap_mm3':overlap})
    strands=[tube(points,radius) for points,radius in prepared]
    result=manifold.Manifold.batch_boolean([base,*strands],manifold.OpType.Add)
    added=result.volume()-base.volume();parts=result.decompose()
    if result.status()!=manifold.Error.NoError or len(parts)!=1 or not 0<added<=maximum_added:
        raise ValueError(f'Assembly is not one attached solid: components={len(parts)}, added={added:.3f} mm3')
    result=result.simplify(tolerance)
    data=result.to_mesh64()
    # STL stores float32 positions. Clean triangles that collapse during that
    # conversion before export; never ask the checker to ignore them.
    positions=np.asarray(data.vert_properties)[:,:3].astype(np.float32).astype(np.float64)
    output=trimesh.Trimesh(positions,np.asarray(data.tri_verts),process=True)
    before_cleanup=len(output.faces)
    output.update_faces(output.nondegenerate_faces(height=1e-8)&output.unique_faces())
    output.remove_unreferenced_vertices()
    if not output.is_volume:raise ValueError('STL precision conversion left an open or inverted assembly')
    return output,{'removed_volume_mm3':removed,'added_volume_mm3':added,'curve_count':len(curves),
        'sampled_points':sum(len(p) for p,_ in prepared),'minimum_curve_diameter_mm':2*min(r for _,r in prepared),
        'collapsed_or_duplicate_export_faces_removed':before_cleanup-len(output.faces),
        'boolean_engine':'Manifold 3.5.3 Mesh64','simplification_tolerance_mm':tolerance,'anchors':anchors,
        'attachment':'One closed material component after union; independent exported-surface checks remain mandatory'}
