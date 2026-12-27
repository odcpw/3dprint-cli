"""Create editable fixed-palette face regions before print preparation.

This is an appearance candidate, not a printability gate. It retains geometry,
uses a single constant material when supplied one colour, and otherwise fits
generated base colours with reduced sensitivity to shading. Confident small
details are frozen during adjacency smoothing; no region is deleted by size.
"""
import argparse
import hashlib
import json
from pathlib import Path
import sys
import tomllib

import bpy
import numpy as np
from mathutils import Matrix
from mathutils.bvhtree import BVHTree
from mathutils.kdtree import KDTree
from mathutils.geometry import closest_point_on_tri

sys.path.insert(0, str(Path(__file__).resolve().parent))
import paint
import region_registry as registry


def classify(colours, palette_rgb, pairs, lightness_weight=0.35, regularization=25., iterations=4, supported=None):
    n, k = len(colours), len(palette_rgb)
    supported=np.ones(n,dtype=bool) if supported is None else np.asarray(supported,dtype=bool)
    if k == 1:
        return np.zeros(n, dtype=np.int32), {'locked_faces': int(supported.sum()), 'changed_faces': 0, 'ambiguous_faces': int((~supported).sum())}
    lab = np.stack([paint.srgb_to_lab(rgb) for rgb in colours])
    palette = np.stack([paint.srgb_to_lab(rgb) for rgb in palette_rgb])
    delta = lab[:, None, :] - palette[None, :, :]
    # Retain luminance discrimination between black/white; discount it only
    # when matching chromatic colours, whose shading is not another filament.
    chromatic = np.linalg.norm(palette[:, 1:], axis=1) > 12
    delta[:, chromatic, 0] *= lightness_weight
    unary = np.sum(delta * delta, axis=2)
    initial = np.argmin(unary, axis=1).astype(np.int32)
    ordered = np.sort(unary, axis=1)
    margin = ordered[:, 1] - ordered[:, 0]
    locked = (margin > regularization * 3) & supported
    labels = initial.copy()
    if len(pairs):
        pairs=pairs[supported[pairs[:,0]] & supported[pairs[:,1]]]
        src = np.concatenate([pairs[:, 0], pairs[:, 1]])
        dst = np.concatenate([pairs[:, 1], pairs[:, 0]])
        degrees = np.bincount(src, minlength=n)
        for _ in range(iterations):
            cost = unary.copy()
            for label in range(k):
                disagreement = np.bincount(src, weights=(labels[dst] != label), minlength=n)
                cost[:, label] += regularization * disagreement / np.maximum(degrees, 1)
            updated = np.argmin(cost, axis=1).astype(np.int32)
            updated[locked] = initial[locked]
            if np.array_equal(updated, labels):
                break
            labels = updated
    return labels, {'locked_faces': int(locked.sum()), 'changed_faces': int((labels != initial).sum()),
                    'ambiguous_faces': int(((margin <= regularization * 3) | ~supported).sum()),
                    'lightness_weight': lightness_weight, 'regularization': regularization,
                    'small_region_deletion': False}


def face_pairs(mesh):
    mesh.calc_loop_triangles()
    triangles = np.array([tuple(t.vertices) for t in mesh.loop_triangles], dtype=np.int64)
    faces = np.array([t.polygon_index for t in mesh.loop_triangles], dtype=np.int64)
    edges = np.concatenate([triangles[:,[0,1]], triangles[:,[1,2]], triangles[:,[2,0]]])
    owner = np.tile(faces, 3)
    edges.sort(axis=1)
    keys = edges[:,0] * (len(mesh.vertices)+1) + edges[:,1]
    order = np.argsort(keys)
    adjacent = keys[order[1:]] == keys[order[:-1]]
    pairs = np.stack([owner[order[:-1][adjacent]], owner[order[1:][adjacent]]], axis=1)
    return pairs[pairs[:,0] != pairs[:,1]]


def edit_labels(centres, labels, names, rules, reviewed=None):
    """Apply explicit spatial selections; object-specific choices live in recipes.

    centres are in [0,1] within the source mesh bounding box, in Blender XYZ
    (Z up, front -Y). Bounds select face centres, not clipped sub-triangles.
    """
    result=labels.copy()
    reports=[]
    for rule in rules:
        if not isinstance(rule,dict) or set(rule)-{'name','filament','box','from_filaments'}:
            raise ValueError('Each edit accepts name, filament, box and optional from_filaments')
        name=rule.get('name')
        if not isinstance(name,str) or not name.strip() or rule.get('filament') not in names:
            raise ValueError('Each edit needs a name and an existing target filament')
        bounds=np.asarray(rule.get('box'),dtype=float)
        if (bounds.shape!=(2,3) or not np.isfinite(bounds).all() or
                np.any(bounds<0) or np.any(bounds>1) or np.any(bounds[0]>=bounds[1])):
            raise ValueError('Edit box must be [[minX,minY,minZ],[maxX,maxY,maxZ]] within 0..1')
        selected=np.all((centres>=bounds[0]) & (centres<=bounds[1]),axis=1)
        if 'from_filaments' in rule:
            allowed=rule['from_filaments']
            if not isinstance(allowed,list) or not allowed or any(n not in names for n in allowed):
                raise ValueError('from_filaments must list existing palette names')
            selected &= np.isin(result,[names.index(n) for n in allowed])
        matched=int(selected.sum())
        if not matched:
            raise ValueError('Edit matched no faces: '+name)
        target=names.index(rule['filament'])
        changed=int(np.count_nonzero(result[selected]!=target))
        result[selected]=target
        if reviewed is not None:reviewed[selected]=True
        reports.append({'name':name,'filament':rule['filament'],'selected_faces':matched,
                        'changed_faces':changed,'box':bounds.tolist()})
    return result,reports


def transfer_colours(source,target,colours,policy):
    """Bounded normal-compatible surface search; this does not establish visibility."""
    distance=policy['max_distance_mm'];dot_min=policy['min_normal_dot'];limit=policy['candidate_faces']
    if not np.isfinite([distance,dot_min]).all() or distance<=0 or not -1<=dot_min<=1 or type(limit) is not int or not 1<=limit<=64:
        raise ValueError('Invalid colour transfer distance/normal/candidate policy')
    mesh=source.data;mesh.update();target.data.update()
    tree=BVHTree.FromPolygons([v.co for v in mesh.vertices],[list(p.vertices) for p in mesh.polygons],all_triangles=False)
    centres=None
    n=len(target.data.polygons)
    transferred=np.zeros((n,3),dtype=np.float32)
    selected=np.full(n,-1,dtype=np.int32);distances=np.full(n,np.inf,dtype=np.float32)
    normal_dots=np.full(n,-1,dtype=np.float32);supported=np.zeros(n,dtype=bool)
    rescued=0
    for face in target.data.polygons:
        hit=tree.find_nearest(face.center)
        if hit[2] is None:continue
        nearest=hit[2];chosen=nearest;gap=hit[3]
        dot=face.normal.dot(mesh.polygons[nearest].normal)
        valid=gap<=distance and dot>=dot_min and face.normal.length_squared>0
        if not valid and gap<=distance:
            if centres is None:
                centres=KDTree(len(mesh.polygons))
                for p in mesh.polygons:centres.insert(p.center,p.index)
                centres.balance()
            best=None
            for _,index,_ in centres.find_n(face.center,min(limit,len(mesh.polygons))):
                p=mesh.polygons[index];alignment=face.normal.dot(p.normal)
                if alignment<dot_min or face.normal.length_squared==0:continue
                vertices=[mesh.vertices[i].co for i in p.vertices]
                if not 3<=len(vertices)<=64:raise ValueError('Transfer search accepts faces with 3–64 vertices')
                separation=min((closest_point_on_tri(face.center,vertices[0],vertices[j],vertices[j+1])-face.center).length
                               for j in range(1,len(vertices)-1))
                if separation<=distance and (best is None or (separation,index)<best[:2]):best=(separation,index,alignment)
            if best is not None:
                gap,chosen,dot=best;valid=True;rescued+=1
        i=face.index;transferred[i]=colours[chosen];selected[i]=chosen
        distances[i]=gap;normal_dots[i]=dot;supported[i]=valid
    finite=distances[np.isfinite(distances)]
    report={'policy':policy,'target_faces':n,'compatible_faces':int(supported.sum()),
            'unresolved_faces':int((~supported).sum()),'rescued_opposing_or_incompatible_nearest_faces':rescued,
            'unique_source_faces_sampled':int(len(np.unique(selected[selected>=0]))),
            'source_faces':len(mesh.polygons),'source_face_sampling_fraction':float(len(np.unique(selected[selected>=0]))/max(1,len(mesh.polygons))),
            'distance_mm':{'p95':float(np.quantile(finite,.95)) if len(finite) else None,'max':float(finite.max()) if len(finite) else None},
            'normal_dot':{'min':float(normal_dots.min()) if n else None,'p05':float(np.quantile(normal_dots,.05)) if n else None},
            'fallback':'nearest-source colour retained as evidence; unsupported faces receive an unresolved region and cannot be sliced',
            'scope':'Bounded centroid-candidate normal/separation heuristic. Not camera visibility or a full correspondence proof.'}
    return transferred,supported,distances,normal_dots,report


def validate_source_map(data, source_digest, geometry_digest):
    if not isinstance(data,dict) or data.get('schema')!='3dp/source-map/1' or data.get('frame')!='blender-z-up':
        raise ValueError('Source map requires schema 3dp/source-map/1 and frame blender-z-up')
    if data.get('source_sha256')!=source_digest or data.get('geometry_sha256')!=geometry_digest:
        raise ValueError('Source map hashes do not match these source/geometry files; regenerate the map')
    matrix=np.asarray(data.get('matrix'),dtype=float)
    if (matrix.shape!=(4,4) or not np.isfinite(matrix).all() or
        not np.allclose(matrix[3],[0,0,0,1]) or abs(np.linalg.det(matrix[:3,:3]))<1e-12):
        raise ValueError('Source map needs a finite, invertible affine 4x4 matrix')
    return matrix


def display_regions(obj,data,labels):
    palette=[(m['id'],m['hex']) for m in data['materials']]
    paint.assign_materials(obj,registry.material_labels(data,labels),palette)
    for material,(_,colour) in zip(obj.data.materials,palette):
        rgb=np.asarray(paint.hex_to_rgb(colour))
        linear=np.where(rgb<=.04045,rgb/12.92,((rgb+.055)/1.055)**2.4)
        material.diffuse_color=(*linear,1.);material.use_nodes=True
        bsdf=material.node_tree.nodes.get('Principled BSDF')
        bsdf.inputs['Base Color'].default_value=(*linear,1.);bsdf.inputs['Roughness'].default_value=.7
    registry.save(obj,data,labels)
    compiled,names=registry.filament_labels(data,labels)
    attribute=obj.data.attributes.get('filament_region') or obj.data.attributes.new('filament_region','INT','FACE')
    attribute.data.foreach_set('value',compiled)
    return compiled,names


def registry_report(data,labels):
    compiled,names=registry.filament_labels(data,labels)
    return {'region_registry':data,'region_labels_sha256':hashlib.sha256(labels.astype('<i4').tobytes()).hexdigest(),
            'faces_per_region':dict(zip(data['storage_index'],np.bincount(labels,minlength=len(data['storage_index'])).tolist())),
            'filament_names':names,'faces_per_filament':np.bincount(compiled,minlength=len(names)).tolist(),
            'unresolved_region_faces':int(np.isin(labels,[data['storage_index'].index(r['id']) for r in data['regions'] if r['origin']=='unresolved-transfer']).sum()),
            'q2_single_box_palette_capacity_ok':len(names)<=4}


def saved_selections(obj,operations,geometry_sha256):
    import select_region
    selections={}
    for i,operation in enumerate(operations):
        if operation.get('op')!='assign' or 'selection' not in operation:continue
        selected=select_region.load_selection(obj,select_region.verify(operation['selection']),geometry_sha256)
        obj.data.calc_loop_triangles();polygons=np.array([t.polygon_index for t in obj.data.loop_triangles],dtype=np.int32)
        all_counts=np.bincount(polygons,minlength=len(obj.data.polygons))
        selected_counts=np.bincount(polygons[selected],minlength=len(obj.data.polygons))
        if np.any((selected_counts>0)&(selected_counts!=all_counts)):
            raise ValueError('Selection covers only part of a polygon; triangulate before selecting rather than widening the selection')
        selections[i]=selected_counts>0
    return selections


def edit_saved(args):
    if not args.previous_report or not args.region_ops:raise ValueError('Saved edits require previous report and operations')
    with args.previous_report.open(encoding='utf-8') as stream:previous=json.load(stream)
    with args.region_ops.open(encoding='utf-8') as stream:operations=json.load(stream)
    if not isinstance(operations,dict) or set(operations)!={'schema','operations'} or operations['schema']!='3dp/region-operations/1':
        raise ValueError('Expected 3dp/region-operations/1 with operations list')
    bpy.ops.wm.open_mainfile(filepath=str(args.input_blend))
    objects=[obj for obj in bpy.context.scene.objects if obj.type=='MESH']
    if len(objects)!=1:raise ValueError('Expected one saved region mesh')
    obj=objects[0]
    data,labels=registry.load(obj,[(p['name'],p['hex']) for p in previous['palette']] if args.import_legacy else None)
    vertices=np.array([v.co[:] for v in obj.data.vertices]);centres=np.array([p.center[:] for p in obj.data.polygons])
    span=np.ptp(vertices,axis=0)
    centres=np.divide(centres-vertices.min(axis=0),span,out=np.full_like(centres,.5),where=span>0)
    selections=saved_selections(obj,operations['operations'],previous['geometry_sha256'])
    data,labels,reports=registry.apply(data,labels,centres,operations['operations'],selections)
    display_regions(obj,data,labels)
    args.out_dir.mkdir(parents=True,exist_ok=False)
    blend=args.out_dir/'regions.blend';glb=args.out_dir/'regions.glb'
    paint.select_only(obj)
    bpy.ops.wm.save_as_mainfile(filepath=str(blend))
    bpy.ops.export_scene.gltf(filepath=str(glb),export_format='GLB',use_selection=True)
    report={**previous,**registry_report(data,labels),'classification_ran':False,
            'region_operations':reports,'parent_blend_sha256':hashlib.sha256(args.input_blend.read_bytes()).hexdigest(),
            'palette':[{'name':m['id'],'hex':m['hex']} for m in data['materials']],
            'outputs':{'blend':str(blend),'glb':str(glb)}}
    compiled,_=registry.filament_labels(data,labels)
    for sample in report.get('assignment_samples',[]):
        sample['filament_index']=int(compiled[sample['face']])+1
        sample['region_id']=data['storage_index'][int(labels[sample['face']])]
    with (args.out_dir/'regions.json').open('x',encoding='utf-8') as stream:json.dump(report,stream,indent=2)
    print(json.dumps(report))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--source', type=Path)
    parser.add_argument('--input-blend',type=Path)
    parser.add_argument('--previous-report',type=Path)
    parser.add_argument('--region-ops',type=Path)
    parser.add_argument('--import-legacy',action='store_true')
    parser.add_argument('--geometry', type=Path, help='Optional reconstructed geometry in the same source frame')
    parser.add_argument('--palette', help='name:#RRGGBB,...; initial display material order')
    parser.add_argument('--base-colour', help='Start all faces with this palette name instead of transferring a generated texture')
    parser.add_argument('--expected-source-kind',choices=['vertexcolour','textured'])
    parser.add_argument('--transfer-policy',type=Path,default=Path(__file__).resolve().parents[2]/'profiles/colour-transfer.toml')
    parser.add_argument('--out-dir', type=Path, required=True)
    parser.add_argument('--edits', type=Path, help='JSON list of explicit normalized XYZ selection boxes and target filament names')
    parser.add_argument('--source-map', type=Path, help='Hash-bound affine map from imported source coordinates to repaired geometry coordinates')
    args = parser.parse_args(sys.argv[sys.argv.index('--')+1:] if '--' in sys.argv else [])
    if args.input_blend:
        if args.source or args.geometry or args.palette or args.edits or args.base_colour or args.source_map or args.expected_source_kind:
            raise ValueError('Saved region edits cannot also reclassify a source')
        return edit_saved(args)
    if not args.source or not args.palette:raise ValueError('Classification requires source and palette')
    palette = [tuple(item.split(':')) for item in args.palette.split(',')]
    if not palette or len(palette) > 8 or len({p[0] for p in palette}) != len(palette):
        raise ValueError('Expected 1–8 distinct named palette entries')
    rgb = np.array([paint.hex_to_rgb(h) for _,h in palette])
    if args.base_colour and args.base_colour not in [n for n,_ in palette]:
        raise ValueError('--base-colour must name a palette entry')
    source_digest=hashlib.sha256(args.source.read_bytes()).hexdigest()
    geometry_digest=hashlib.sha256((args.geometry or args.source).read_bytes()).hexdigest()
    source_map=None
    if args.source_map:
        if not args.geometry:
            raise ValueError('--source-map requires --geometry')
        with args.source_map.open(encoding='utf-8') as stream:
            source_map=json.load(stream)
        matrix=validate_source_map(source_map,source_digest,geometry_digest)
    elif args.geometry and args.geometry.suffix.lower()=='.stl' and len(palette)>1:
        raise ValueError('Colour transfer to a repaired STL requires --source-map; scales are not guessed')
    args.out_dir.mkdir(parents=True, exist_ok=False)
    bpy.ops.wm.read_factory_settings(use_empty=True)
    obj = paint.import_any(str(args.source))
    source = obj
    if args.geometry:
        obj = paint.import_any(str(args.geometry))
    if source_map:
        paint.select_only(source)
        source.matrix_world=Matrix(matrix.tolist()) @ source.matrix_world
        bpy.ops.object.transform_apply(location=True,rotation=True,scale=True)
        source.data.update()
        paint.select_only(obj)
    geometry_before = (len(obj.data.vertices), len(obj.data.polygons))
    source_sampling={}
    sampled=paint.source_face_colours(source,expected=args.expected_source_kind,diagnostics=source_sampling) if args.expected_source_kind else None
    supported=np.ones(len(obj.data.polygons),dtype=bool);transfer_report=None
    if len(palette) == 1 or args.base_colour:
        base_index = [n for n,_ in palette].index(args.base_colour) if args.base_colour else 0
        colours = np.tile(rgb[base_index], (len(obj.data.polygons), 1))
        source_kind = 'explicit base filament; generated texture ignored'
        pairs = np.empty((0,2), dtype=np.int64)
    else:
        colours, source_kind = sampled or paint.source_face_colours(source,diagnostics=source_sampling)
        if args.geometry:
            if args.geometry.suffix.lower()!='.stl':raise ValueError('Bounded colour transfer requires an explicit millimetre STL target')
            with args.transfer_policy.open('rb') as stream:policy=tomllib.load(stream)
            colours,supported,transfer_distances,normal_dots,transfer_report=transfer_colours(source,obj,colours,policy)
        pairs = face_pairs(obj.data)
    if source is not obj:
        bpy.data.objects.remove(source, do_unlink=True)
    if args.base_colour:
        labels = np.full(len(obj.data.polygons), base_index, dtype=np.int32)
        diagnostics = {'base_colour':args.base_colour,'changed_faces':0,'ambiguous_faces':0}
    else:
        labels, diagnostics = classify(colours, rgb, pairs,supported=supported)
    edit_report=[]
    reviewed=np.zeros(len(labels),dtype=bool)
    if args.edits:
        with args.edits.open(encoding='utf-8') as stream:
            rules=json.load(stream)
        if not isinstance(rules,list) or not rules:
            raise ValueError('Edits file must contain a nonempty JSON list')
        vertices=np.array([v.co[:] for v in obj.data.vertices])
        centres=np.array([p.center[:] for p in obj.data.polygons])
        span=np.ptp(vertices,axis=0)
        centres=np.divide(centres-vertices.min(axis=0),span,
                          out=np.full_like(centres,.5),where=span>0)
        labels,edit_report=edit_labels(centres,labels,[name for name,_ in palette],rules,reviewed=reviewed)
    data,named_labels=registry.from_palette(obj,palette,labels)
    unresolved=~supported & ~reviewed
    if unresolved.any():
        data['regions'].append({'id':'transfer:unresolved','name':'Unresolved source transfer',
                                'material':palette[0][0],'origin':'unresolved-transfer'})
        data['storage_index'].append('transfer:unresolved');data['filament_mapping']['transfer:unresolved']=palette[0][0]
        named_labels[unresolved]=len(data['storage_index'])-1
    display_regions(obj,data,named_labels)
    if obj.data.color_attributes:
        for attribute in list(obj.data.color_attributes):
            obj.data.color_attributes.remove(attribute)
    obj.name = args.source.parent.name + '-regions'
    if geometry_before != (len(obj.data.vertices), len(obj.data.polygons)):
        raise RuntimeError('Region assignment unexpectedly changed geometry')
    blend = args.out_dir/'regions.blend'
    glb = args.out_dir/'regions.glb'
    bpy.ops.wm.save_as_mainfile(filepath=str(blend))
    bpy.ops.export_scene.gltf(filepath=str(glb), export_format='GLB', use_selection=True)
    report = {'schema':'3dp/1','command':'regions','ok':True,'stage':'region_candidate',
              'validation_scope':'palette assignment only; likeness, region accuracy and printability require verification',
              'source':str(args.source),'source_sha256':source_digest,
              'geometry_source':str(args.geometry or args.source),
              'geometry_sha256':geometry_digest,
              'source_map':source_map,
              'source_colour_kind':source_kind,'base_colour':args.base_colour,'palette':[{'filament':i+1,'name':n,'hex':h} for i,(n,h) in enumerate(palette)],
              'faces_per_filament':np.bincount(labels,minlength=len(palette)).tolist(),
              'geometry_changed':False,'classification':diagnostics,
              'edits':edit_report,
              'edits_source':str(args.edits) if args.edits else None,
              'edits_sha256':hashlib.sha256(args.edits.read_bytes()).hexdigest() if args.edits else None,
              'q2_single_box_palette_capacity_ok':len(palette)<=4,
              'outputs':{'blend':str(blend),'glb':str(glb)}}
    report.update(registry_report(data,named_labels),classification_ran=True,source_sampling=source_sampling,transfer=transfer_report)
    # Bounded samples expose input colour, assignment and physical location without
    # retaining another million-face mesh. Full assignments remain in the blend/GLB.
    sample_ids=np.linspace(0,len(labels)-1,min(512,len(labels)),dtype=int)
    compiled_labels,_=registry.filament_labels(data,named_labels)
    report['assignment_samples']=[{'face':int(i),'position_mm':list(obj.data.polygons[int(i)].center),
        'source_srgb':colours[int(i)].tolist(),'filament_index':int(compiled_labels[int(i)])+1,
        'transfer_supported':bool(supported[int(i)]),'region_id':data['storage_index'][int(named_labels[int(i)])]} for i in sample_ids]
    if args.geometry and len(palette)>1 and not args.base_colour:
        report['transfer_distance_in_geometry_units']={'max':transfer_report['distance_mm']['max'],
             'p95':transfer_report['distance_mm']['p95'],
             'units':'millimetres (STL)' if args.geometry.suffix.lower()=='.stl' else 'imported geometry units'}
    with (args.out_dir/'regions.json').open('x') as stream:
        json.dump(report, stream, indent=2)
    print(json.dumps(report))


if __name__ == '__main__':
    try:
        main()
    except Exception as exc:
        print(json.dumps({'schema':'3dp/1','command':'regions','ok':False,'error':str(exc)}))
        sys.exit(4)
