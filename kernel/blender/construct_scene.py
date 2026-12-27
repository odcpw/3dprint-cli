"""Copy-only, bounded Blender construction with explicit surface-shell materials."""
import json
import copy
import hashlib
import math
import struct
import sys
import xml.etree.ElementTree as ET
import zipfile
from collections import Counter
from pathlib import Path

import bpy
import bmesh
from mathutils import Matrix, Vector
from mathutils.bvhtree import BVHTree

sys.path.insert(0, str(Path(__file__).resolve().parent))
import export_regions
import paint
import region_registry as registry


def bounds(obj):
    points = [obj.matrix_world @ Vector(corner) for corner in obj.bound_box]
    return [[round(min(p[i] for p in points), 5) for i in range(3)],
            [round(max(p[i] for p in points), 5) for i in range(3)]]


def topology(obj):
    mesh = obj.data
    mesh.calc_loop_triangles()
    bm = bmesh.new()
    bm.from_mesh(mesh)
    unseen = set(bm.verts)
    components = 0
    component_details = []
    while unseen:
        components += 1
        seed=unseen.pop()
        members=[seed]
        stack = [seed]
        while stack:
            for edge in stack.pop().link_edges:
                for vertex in edge.verts:
                    if vertex in unseen:
                        unseen.remove(vertex)
                        stack.append(vertex)
                        members.append(vertex)
        if len(component_details)<32:
            points=[obj.matrix_world @ vertex.co for vertex in members]
            component_details.append({
                'vertices':len(members),
                'bounds_mm':[[round(min(p[i] for p in points),5) for i in range(3)],
                             [round(max(p[i] for p in points),5) for i in range(3)]]})
    report = {'vertices': len(mesh.vertices), 'triangles': len(mesh.loop_triangles),
              'components': components,
              'component_details':sorted(component_details,key=lambda item:item['vertices'],reverse=True),
              'boundary_edges': sum(len(edge.link_faces) == 1 for edge in bm.edges),
              'nonmanifold_edges': sum(len(edge.link_faces) != 2 for edge in bm.edges),
              'nonmanifold_examples':[
                  {'midpoint_mm':[round(value,5) for value in
                                  obj.matrix_world @ ((edge.verts[0].co+edge.verts[1].co)/2)],
                   'linked_faces':len(edge.link_faces)}
                  for edge in bm.edges if len(edge.link_faces)!=2][:16]}
    bm.free()
    return report


def world_bvh(obj):
    mesh=obj.data
    return BVHTree.FromPolygons(
        [obj.matrix_world @ vertex.co for vertex in mesh.vertices],
        [tuple(poly.vertices) for poly in mesh.polygons],
        all_triangles=False)


def deviation(source, target, maximum, box=None, target_tree=None):
    tree = target_tree if target_tree is not None else world_bvh(target)
    mesh = source.data
    mesh.calc_loop_triangles()
    stride = max(1, math.ceil(len(mesh.loop_triangles) / maximum)) if box is None else 1
    distances = []
    worst = None
    for index in range(0, len(mesh.loop_triangles), stride):
        triangle = mesh.loop_triangles[index]
        centre = source.matrix_world @ (sum((mesh.vertices[i].co for i in triangle.vertices), Vector()) / 3)
        if box is not None and not all(box[0][axis]<=centre[axis]<=box[1][axis] for axis in range(3)):
            continue
        nearest = tree.find_nearest(centre)
        if nearest[0] is None:
            continue
        distance = float(nearest[3])
        distances.append(distance)
        if worst is None or distance > worst['distance_mm']:
            worst = {'source_mm': [round(v, 5) for v in centre],
                     'target_mm': [round(v, 5) for v in nearest[0]],
                     'distance_mm': round(distance, 5)}
    return {'sample_count': len(distances), 'max_mm': round(max(distances), 5) if distances else None,
            'rms_mm': round(math.sqrt(sum(d*d for d in distances)/len(distances)), 5) if distances else None,
            'worst': worst,
            'method': ('all source triangle centres inside declared box to nearest derivative surface'
                       if box is not None else
                       'deterministic source triangle-centre stride to nearest derivative surface; hidden removed faces remain counted')}


def contact(a, b, tolerance):
    ab, bb = bounds(a), bounds(b)
    gap = math.sqrt(sum(max(ab[0][i]-bb[1][i], bb[0][i]-ab[1][i], 0)**2 for i in range(3)))
    focus = [round((max(ab[0][i], bb[0][i]) + min(ab[1][i], bb[1][i]))/2, 5) for i in range(3)]
    if gap > tolerance:
        relation, count = 'float_by_bounds', 0
    else:
        hits = world_bvh(a).overlap(world_bvh(b))
        relation, count = ('surface_intersection' if hits else 'near_touch_or_nested'), len(hits)
    return {'a': a.name, 'b': b.name, 'relation': relation,
            'bbox_gap_mm': round(gap, 5), 'overlapping_triangle_pairs': count, 'focus_mm': focus}


def bounds_gap(a, b):
    return math.sqrt(sum(max(a[0][i]-b[1][i],b[0][i]-a[1][i],0)**2 for i in range(3)))


def remove_declared_islands(obj, policy):
    """Remove only explicitly budgeted small Boolean islands; retain exact locations."""
    if not policy:
        return []
    bm=bmesh.new()
    bm.from_mesh(obj.data)
    unseen=set(bm.verts)
    groups=[]
    while unseen:
        seed=unseen.pop()
        members=[seed]
        stack=[seed]
        while stack:
            for edge in stack.pop().link_edges:
                for vertex in edge.verts:
                    if vertex in unseen:
                        unseen.remove(vertex)
                        stack.append(vertex)
                        members.append(vertex)
        groups.append(members)
    groups.sort(key=len,reverse=True)
    removed=[]
    for group in groups[1:]:
        points=[obj.matrix_world @ vertex.co for vertex in group]
        box=[[min(point[i] for point in points) for i in range(3)],
             [max(point[i] for point in points) for i in range(3)]]
        diagonal=math.dist(box[0],box[1])
        faces={face for vertex in group for face in vertex.link_faces}
        area=sum(face.calc_area() for face in faces)
        record={'vertices':len(group),'faces':len(faces),'bounds_mm':[
            [round(value,5) for value in side] for side in box],
            'diagonal_mm':round(diagonal,6),'surface_area_scene_units2':round(area,8),
            'reason':policy['reason']}
        if (len(removed)>=policy['max_removed_components'] or
                diagonal>policy['max_removed_diagonal_mm'] or
                area>policy['max_removed_surface_area_mm2']):
            bm.free()
            raise ValueError('Disconnected Boolean island exceeds declared cleanup budget: '+str(record))
        removed.append(record)
        bmesh.ops.delete(bm,geom=group,context='VERTS')
    if removed:
        bm.to_mesh(obj.data)
        obj.data.update()
    bm.free()
    return removed


def precision_cleanup(obj, policy):
    if not policy:
        return None
    bm=bmesh.new()
    bm.from_mesh(obj.data)
    before_vertices=len(bm.verts)
    before_faces=len(bm.faces)
    bmesh.ops.remove_doubles(bm,verts=list(bm.verts),dist=policy['distance_mm'])
    bmesh.ops.dissolve_degenerate(bm,edges=list(bm.edges),dist=policy['distance_mm'])
    removed_vertices=before_vertices-len(bm.verts)
    removed_faces=before_faces-len(bm.faces)
    report={'reason':policy['reason'],'distance_mm':policy['distance_mm'],
            'removed_vertices':removed_vertices,'removed_faces':removed_faces}
    if (removed_vertices>policy['max_welded_vertices'] or
            removed_faces>policy['max_removed_faces']):
        bm.free()
        raise ValueError('Precision cleanup exceeds declared budget: '+str(report))
    bm.to_mesh(obj.data)
    obj.data.update()
    bm.free()
    return report


def triangulate_explicitly(obj, method):
    if method is None:
        return None
    bm=bmesh.new()
    bm.from_mesh(obj.data)
    before=len(bm.faces)
    bmesh.ops.triangulate(bm,faces=list(bm.faces),quad_method=method,ngon_method='BEAUTY')
    bm.to_mesh(obj.data)
    obj.data.update()
    after=len(bm.faces)
    bm.free()
    return {'quad_method':method,'ngon_method':'BEAUTY','faces_before':before,'triangles_after':after}


def remove_opposed_face_pairs(obj, policy):
    """Remove declared zero-volume, oppositely wound triangle pairs only.

    A pair must use the same three vertices and semantic material. Every declared
    box must contain exactly one pair; unrelated overlapping faces are untouched.
    """
    if not policy:
        return None
    bm=bmesh.new()
    bm.from_mesh(obj.data)
    bm.normal_update()
    bm.verts.ensure_lookup_table()
    bm.verts.index_update()
    groups={}
    for face in bm.faces:
        if len(face.verts)==3:
            key=tuple(sorted(vertex.index for vertex in face.verts))
            groups.setdefault(key,[]).append(face)
    selected=[]
    records=[]
    for region in policy['regions']:
        candidates=[]
        box=region['box_mm']
        for faces in groups.values():
            if len(faces)!=2 or faces[0].material_index!=faces[1].material_index:
                continue
            if faces[0].normal.dot(faces[1].normal)>-0.999999:
                continue
            vertices=[obj.matrix_world @ vertex.co for vertex in faces[0].verts]
            if not all(box[0][axis]<=point[axis]<=box[1][axis]
                       for point in vertices for axis in range(3)):
                continue
            area=((vertices[1]-vertices[0]).cross(vertices[2]-vertices[0])).length/2
            if area>region['max_pair_area_mm2']:
                bm.free()
                raise ValueError('Opposed face pair exceeds declared area budget: '+region['name'])
            candidates.append((faces,vertices,area))
        if len(candidates)!=1:
            bm.free()
            raise ValueError(f"Expected exactly one opposed face pair in {region['name']}; found {len(candidates)}")
        faces,vertices,area=candidates[0]
        if any(face in selected for face in faces):
            bm.free()
            raise ValueError('Repair regions select the same opposed face pair')
        selected.extend(faces)
        records.append({'name':region['name'],'centroid_mm':[
            round(sum(point[axis] for point in vertices)/3,8) for axis in range(3)],
            'area_mm2':round(area,12),'material_index':faces[0].material_index,
            'removed_faces':2})
    bmesh.ops.delete(bm,geom=selected,context='FACES')
    orphaned=[vertex for vertex in bm.verts if not vertex.link_faces]
    if orphaned:
        bmesh.ops.delete(bm,geom=orphaned,context='VERTS')
    bm.to_mesh(obj.data)
    obj.data.update()
    bm.free()
    return {'reason':policy['reason'],'pairs':records,
            'removed_faces':len(selected),'orphaned_vertices':len(orphaned)}


def mesh_volume_mm3(obj):
    bm=bmesh.new()
    bm.from_mesh(obj.data)
    bmesh.ops.transform(bm,matrix=obj.matrix_world,verts=list(bm.verts))
    volume=abs(bm.calc_volume(signed=True))
    bm.free()
    return volume


def volume_boolean(base, operands, operation, name, batch_size=None,batch_faces=None):
    """Bounded Exact Boolean on disposable objects in the same world frame."""
    clone=bpy.data.objects.new(name+' base',base.data.copy())
    bpy.context.scene.collection.objects.link(clone)
    clone.matrix_world=base.matrix_world.copy()
    collection=bpy.data.collections.new(name+' operands')
    bpy.context.scene.collection.children.link(collection)
    step=batch_size or max(1,len(operands))
    face_cap=batch_faces or float('inf')
    start=0
    while start<len(operands):
        batch=[]
        face_count=0
        for operand in operands[start:start+step]:
            faces=len(operand.data.polygons)
            if batch and face_count+faces>face_cap:
                break
            batch.append(operand)
            face_count+=faces
        for operand in batch:
            collection.objects.link(operand)
        modifier=clone.modifiers.new(name,'BOOLEAN')
        modifier.operation=operation
        modifier.operand_type='COLLECTION'
        modifier.collection=collection
        modifier.solver='EXACT'
        if hasattr(modifier,'material_mode'):
            modifier.material_mode='TRANSFER'
        graph=bpy.context.evaluated_depsgraph_get()
        mesh=bpy.data.meshes.new_from_object(clone.evaluated_get(graph),depsgraph=graph)
        clone.modifiers.remove(modifier)
        old=clone.data
        clone.data=mesh
        bpy.data.meshes.remove(old)
        for operand in batch:
            collection.objects.unlink(operand)
        start+=len(batch)
    bpy.data.collections.remove(collection)
    clone.name=name
    return clone


def audit_mixed_material_solids(copies, material_order):
    """Check whether each differently coloured face set is itself a closed solid.

    An open patch cannot define interior material ownership from surface paint.
    This runs before the exterior union whenever bulk volumes are requested.
    """
    records=[]
    for source in copies:
        used={face.material_index for face in source.data.polygons}
        if len(used)<2:
            continue
        groups=[]
        for index in sorted(used):
            edges=Counter()
            face_count=0
            for face in source.data.polygons:
                if face.material_index!=index:
                    continue
                face_count+=1
                vertices=tuple(face.vertices)
                for a,b in zip(vertices,vertices[1:]+vertices[:1]):
                    edges[tuple(sorted((a,b)))]+=1
            bad=[edge for edge,count in edges.items() if count!=2]
            examples=[]
            for a,b in bad[:4]:
                point=source.matrix_world @ ((source.data.vertices[a].co+
                                               source.data.vertices[b].co)/2)
                examples.append([round(float(value),6) for value in point])
            groups.append({'material':material_order[index],'faces':face_count,
                           'nonmanifold_edges':len(bad),'examples_mm':examples})
        records.append({'object':source.get('3dp_source_name',source.name),'groups':groups,
                        'closed_by_material':all(not group['nonmanifold_edges'] for group in groups)})
    return {'schema':'3dp/material-source-audit/1','mixed_objects':records,
            'closed_by_material':all(row['closed_by_material'] for row in records)}


def split_closed_material_solids(source, material_order):
    """Split only face-disjoint, independently closed material shells in one mesh."""
    used=sorted({face.material_index for face in source.data.polygons})
    if len(used)==1:
        return [source]
    audit=audit_mixed_material_solids([source],material_order)['mixed_objects'][0]
    if not audit['closed_by_material']:
        raise ValueError('Source material patches do not form closed solids: '+str(audit))
    parts=[]
    for index in used:
        faces=[tuple(face.vertices) for face in source.data.polygons
               if face.material_index==index]
        old_indices=sorted({vertex for face in faces for vertex in face})
        remap={old:new for new,old in enumerate(old_indices)}
        mesh=bpy.data.meshes.new(source.name+' '+material_order[index]+' volume mesh')
        mesh.from_pydata([source.data.vertices[i].co[:] for i in old_indices],[],
                         [tuple(remap[i] for i in face) for face in faces])
        mesh.update()
        for material in source.data.materials:
            mesh.materials.append(material)
        for face in mesh.polygons:
            face.material_index=index
        part=bpy.data.objects.new(source.name+' '+material_order[index]+' volume',mesh)
        bpy.context.scene.collection.objects.link(part)
        part.matrix_world=source.matrix_world.copy()
        parts.append(part)
    return parts


def material_volumes(copies, exterior, policy, material_order, materials, directory,
                     batch_size=None,batch_faces=None,max_faces=None):
    """Priority partition: higher ownership subtracts from each lower volume."""
    source_groups={mid:[] for mid in material_order}
    split_parts=[]
    for source in copies:
        for part in split_closed_material_solids(source,material_order):
            index=part.data.polygons[0].material_index
            source_groups[material_order[index]].append(part)
            if part is not source:
                split_parts.append(part)
    groups={}
    for mid in policy['priority']:
        members=source_groups[mid]
        if not members:
            raise ValueError('Volume priority material has no source solid: '+mid)
        if len(members)==1:
            group=bpy.data.objects.new('3dp raw volume '+mid,members[0].data.copy())
            bpy.context.scene.collection.objects.link(group)
            group.matrix_world=members[0].matrix_world.copy()
        else:
            group=volume_boolean(members[0],members[1:],'UNION','3dp raw volume '+mid,
                                 batch_size,batch_faces)
        if max_faces is not None and len(group.data.polygons)>max_faces:
            raise ValueError('Raw material volume exceeds max_output_faces: '+mid)
        groups[mid]=group
    volumes={}
    for index,mid in enumerate(policy['priority']):
        raw=groups[mid]
        volumes[mid]=(volume_boolean(raw,[groups[owner] for owner in policy['priority'][:index]],
                                     'DIFFERENCE','3dp owned volume '+mid)
                      if index else raw)
    exterior_volume=mesh_volume_mm3(exterior)
    shift=Vector(policy['bed_translation_mm'])
    envelope=bounds(exterior)
    placed=[[envelope[side][axis]+shift[axis] for axis in range(3)] for side in (0,1)]
    if any(placed[0][axis]<0 or placed[1][axis]>policy['build_volume_mm'][axis]
           for axis in range(3)):
        raise ValueError('Shared material-volume bed transform exceeds declared build volume: '+str(placed))
    records=[]
    total_volume=0.0
    directory=Path(directory)
    directory.mkdir(parents=True,exist_ok=True)
    for mid in policy['priority']:
        obj=volumes[mid]
        if max_faces is not None and len(obj.data.polygons)>max_faces:
            raise ValueError('Owned material volume exceeds max_output_faces: '+mid)
        topo=topology(obj)
        if not obj.data.polygons or topo['nonmanifold_edges'] or topo['boundary_edges']:
            raise ValueError('Material volume is empty or nonmanifold: '+mid)
        volume=mesh_volume_mm3(obj)
        if volume<policy['min_material_volume_mm3']:
            raise ValueError('Material volume below declared minimum: '+mid)
        total_volume+=volume
        outside=volume_boolean(obj,[exterior],'DIFFERENCE','3dp outside '+mid)
        outside_volume=mesh_volume_mm3(outside)
        bpy.data.objects.remove(outside,do_unlink=True)
        if outside_volume>policy['max_volume_error_mm3']:
            raise ValueError('Material volume escapes exterior union: '+mid)
        path=directory/(f'{policy["priority"].index(mid)+1:02d}-{mid.replace(":","_")}.3mf')
        labels=[0]*len(obj.data.polygons)
        original_matrix=obj.matrix_world.copy()
        obj.matrix_world=Matrix.Translation(shift) @ original_matrix
        paint.write_3mf(obj,labels,[materials[mid]['filament']],str(path),coordinate_decimals=8)
        reopened=export_regions.verify_archive(str(path),obj,labels,[materials[mid]['filament']])
        archive=archived_topology(path)
        if archive['degenerate_triangles'] or archive['nonmanifold_edges']:
            raise ValueError('Serialized material volume is invalid: '+mid)
        stl=path.with_suffix('.stl')
        bpy.ops.object.select_all(action='DESELECT')
        obj.select_set(True)
        bpy.context.view_layer.objects.active=obj
        bpy.ops.wm.stl_export(filepath=str(stl),export_selected_objects=True,
                              apply_modifiers=True,use_scene_unit=False,global_scale=1.0,
                              forward_axis='Y',up_axis='Z')
        stl_audit=stl_topology(stl)
        obj.matrix_world=original_matrix
        if stl_audit['degenerate_triangles'] or stl_audit['nonmanifold_edges']:
            raise ValueError('Float32 STL material volume is invalid: '+mid)
        records.append({'material':mid,'filament':materials[mid]['filament'],
                        'path':str(path),'sha256':hashlib.sha256(path.read_bytes()).hexdigest(),
                        'stl_path':str(stl),'stl_sha256':hashlib.sha256(stl.read_bytes()).hexdigest(),
                        'volume_mm3':round(volume,8),'outside_exterior_mm3':round(outside_volume,8),
                        'surface':topo,'archive_surface':archive,'stl_surface':stl_audit,
                        'reopened':reopened})
    overlap=[]
    for i,mid in enumerate(policy['priority']):
        for other in policy['priority'][i+1:]:
            common=volume_boolean(volumes[mid],[volumes[other]],'INTERSECT',
                                  '3dp overlap '+mid+' '+other)
            shared=mesh_volume_mm3(common) if common.data.polygons else 0.0
            overlap.append({'a':mid,'b':other,'volume_mm3':round(shared,8)})
            bpy.data.objects.remove(common,do_unlink=True)
            if shared>policy['max_overlap_volume_mm3']:
                raise ValueError('Material volumes overlap beyond declared budget: '+mid+', '+other)
    error=abs(total_volume-exterior_volume)
    if error>policy['max_volume_error_mm3']:
        raise ValueError('Material volumes do not fill exterior union within declared budget')
    for obj in set(groups.values())|set(volumes.values())|set(split_parts):
        bpy.data.objects.remove(obj,do_unlink=True)
    return {'schema':'3dp/material-volumes/1','semantics':'closed non-overlapping volumes; first priority owns overlap',
            'priority':policy['priority'],'bed_translation_mm':list(shift),
            'placed_exterior_bounds_mm':placed,
            'exterior_volume_mm3':round(exterior_volume,8),
            'sum_material_volume_mm3':round(total_volume,8),'volume_error_mm3':round(error,8),
            'overlap':overlap,'parts':records}


def archived_topology(path):
    """Audit exact serialized 3MF coordinates, welding only identical coordinates."""
    vertices=[]
    faces=[]
    with zipfile.ZipFile(path) as archive:
        with archive.open('3D/3dmodel.model') as stream:
            for event,element in ET.iterparse(stream,events=('end',)):
                tag=element.tag.rsplit('}',1)[-1]
                if tag=='vertex':
                    vertices.append(tuple(float(element.attrib[key]) for key in ('x','y','z')))
                elif tag=='triangle':
                    faces.append(tuple(int(element.attrib[key]) for key in ('v1','v2','v3')))
                element.clear()
    return serialized_topology(vertices,faces,'3MF')


def stl_topology(path):
    """Audit the exact float32 vertices QIDI receives for per-file materials."""
    content=Path(path).read_bytes()
    if len(content)<84:
        raise ValueError('Truncated material-volume STL')
    count=struct.unpack_from('<I',content,80)[0]
    if len(content)!=84+50*count:
        raise ValueError('Material-volume STL length differs from triangle count')
    vertices=[]
    faces=[]
    for index in range(count):
        floats=struct.unpack_from('<12f',content,84+50*index)
        start=len(vertices)
        vertices.extend(tuple(floats[3+3*vertex:6+3*vertex]) for vertex in range(3))
        faces.append((start,start+1,start+2))
    return serialized_topology(vertices,faces,'STL float32')


def serialized_topology(vertices,faces,format_name):
    """Connectivity after welding only byte-identical serialized positions."""
    welded={}
    remap=[]
    for vertex in vertices:
        if vertex not in welded:
            welded[vertex]=len(welded)
        remap.append(welded[vertex])
    edges=Counter()
    degenerate=0
    parents=list(range(len(welded)))
    def find(index):
        while parents[index]!=index:
            parents[index]=parents[parents[index]]
            index=parents[index]
        return index
    for face in faces:
        ids=[remap[i] for i in face]
        a,b,c=(vertices[i] for i in face)
        u=[b[i]-a[i] for i in range(3)]
        v=[c[i]-a[i] for i in range(3)]
        cross=(u[1]*v[2]-u[2]*v[1],u[2]*v[0]-u[0]*v[2],u[0]*v[1]-u[1]*v[0])
        if len(set(ids))<3 or math.sqrt(sum(x*x for x in cross))<1e-12:
            degenerate+=1
        for i,j in ((0,1),(1,2),(2,0)):
            edges[tuple(sorted((ids[i],ids[j])))] += 1
            parents[find(ids[i])]=find(ids[j])
    used={remap[index] for face in faces for index in face}
    coordinates=[None]*len(welded)
    for point,index in welded.items():coordinates[index]=point
    return {'vertices':len(vertices),'welded_vertices':len(welded),'triangles':len(faces),
            'components':len({find(index) for index in used}),
            'degenerate_triangles':degenerate,
            'boundary_edges':sum(n==1 for n in edges.values()),
            'nonmanifold_edges':sum(n!=2 for n in edges.values()),
            'nonmanifold_examples':[
                {'midpoint_mm':[round((coordinates[a][axis]+coordinates[b][axis])/2,5)
                                for axis in range(3)],'linked_triangles':count}
                for (a,b),count in edges.items() if count!=2][:16],
            'method':f'Exact serialized {format_name} vertex equality; triangle area in float64'}


def construct(spec):
    request = spec['request']
    scene = bpy.context.scene
    if scene.unit_settings.system != 'METRIC' or abs(scene.unit_settings.scale_length-.001) > 1e-8:
        raise ValueError('Construction requires metric scale_length=0.001')
    names = request['objects']
    materials = request['materials']
    material_order = request['material_order']
    depsgraph = bpy.context.evaluated_depsgraph_get()
    semantic_materials = {}
    for mid in material_order:
        mat = bpy.data.materials.new('3dp ' + mid)
        rgb = materials[mid]['hex'].lstrip('#')
        mat.diffuse_color = tuple(int(rgb[i:i+2], 16)/255 for i in (0, 2, 4)) + (1,)
        semantic_materials[mid] = mat
    copies = []
    for name in names:
        source = scene.objects[name]
        if source.type not in {'MESH', 'CURVE'}:
            raise ValueError('Construction input is neither mesh nor curve: ' + name)
        mesh = bpy.data.meshes.new_from_object(source.evaluated_get(depsgraph), depsgraph=depsgraph)
        if not mesh.polygons:
            raise ValueError('Empty evaluated surface: ' + name)
        obj = bpy.data.objects.new(name + ' | construction copy', mesh)
        obj['3dp_source_name']=name
        scene.collection.objects.link(obj)
        obj.matrix_world = Matrix.Translation(Vector(request.get('translations_mm', {}).get(name, [0, 0, 0]))) @ source.matrix_world
        slots = [mat.name if mat else '__unassigned__' for mat in source.data.materials]
        face_slots = [poly.material_index for poly in mesh.polygons]
        mesh.materials.clear()
        for mid in material_order:
            mesh.materials.append(semantic_materials[mid])
        for poly, slot in zip(mesh.polygons, face_slots):
            original = slots[slot] if slot < len(slots) else '__unassigned__'
            poly.material_index = material_order.index(request['source_material_map'][original])
        copies.append(obj)
    print(f'3dp construct: copied {len(copies)} evaluated objects', flush=True)
    # The worker edits only a copied input.blend. Once evaluated copies exist,
    # retain no duplicate authoring geometry in this disposable Blender process.
    copy_set=set(copies)
    for original in list(scene.objects):
        if original not in copy_set:
            bpy.data.objects.remove(original,do_unlink=True)
    for mesh in list(bpy.data.meshes):
        if mesh.users==0:
            bpy.data.meshes.remove(mesh)
    for curve in list(bpy.data.curves):
        if curve.users==0:
            bpy.data.curves.remove(curve)
    print('3dp construct: released original scene objects',flush=True)
    if request.get('material_volume_policy'):
        source_audit=audit_mixed_material_solids(copies,material_order)
        Path(spec['material_source_audit']).write_text(json.dumps(source_audit,indent=2)+'\n')
        if not source_audit['closed_by_material']:
            first=next(row for row in source_audit['mixed_objects']
                       if not row['closed_by_material'])
            raise ValueError('Material-volume source has open colour patches: '+
                             first['object']+'; inspect '+str(spec['material_source_audit']))
    bpy.context.view_layer.update()
    contacts = []
    cap = request['budgets']['max_contact_pairs']
    near_only=request.get('contact_report_mode','all')=='near-only'
    boxes=[bounds(obj) for obj in copies]
    nearest=[None]*len(copies)
    candidate_count=0
    for i, a in enumerate(copies):
        if i and i % 32 == 0:
            print(f'3dp construct: contact row {i}/{len(copies)}', flush=True)
        for j in range(i+1,len(copies)):
            gap=bounds_gap(boxes[i],boxes[j])
            if near_only:
                for k,other in ((i,j),(j,i)):
                    if nearest[k] is None or gap<nearest[k]['bbox_gap_mm']:
                        nearest[k]={'other':names[other],'bbox_gap_mm':gap}
                if gap>request['budgets']['contact_tolerance_mm']:
                    continue
            candidate_count+=1
            if len(contacts)<cap:
                contacts.append(contact(a,copies[j],request['budgets']['contact_tolerance_mm']))
        if not near_only and len(contacts) >= cap:
            break
    print(f'3dp construct: {len(contacts)} contact pairs; Exact union follows', flush=True)
    contact_report={'schema':'3dp/construction-contacts/1',
                    'source_sha256':spec.get('source_sha256'),
                    'source_objects':names,'contact_tolerance_mm':request['budgets']['contact_tolerance_mm'],
                    'mode':request.get('contact_report_mode','all'),
                    'contacts':contacts,
                    'truncated':(candidate_count>len(contacts) if near_only else
                                 len(copies)*(len(copies)-1)//2>len(contacts)),
                    'nearest_by_bounds':({names[i]:{'other':item['other'],
                                                     'bbox_gap_mm':round(item['bbox_gap_mm'],5)}
                                          for i,item in enumerate(nearest) if item is not None}
                                         if near_only else None)}
    Path(spec['contact_report']).write_text(json.dumps(contact_report,indent=2)+'\n')
    print('3dp construct: saved contact diagnosis '+str(spec['contact_report']),flush=True)
    base = bpy.data.objects.new('3dp union accumulator', copies[0].data.copy())
    scene.collection.objects.link(base)
    base.matrix_world = copies[0].matrix_world.copy()
    operand_collection = bpy.data.collections.new('3dp union operands')
    scene.collection.children.link(operand_collection)
    batch_size=request.get('union_batch_size',len(copies))
    batch_faces=request.get('union_batch_faces',float('inf'))
    start=1
    while start<len(copies):
        batch=[]
        input_faces=0
        for obj in copies[start:start+batch_size]:
            faces=len(obj.data.polygons)
            if batch and input_faces+faces>batch_faces:
                break
            batch.append(obj)
            input_faces+=faces
        for obj in batch:
            operand_collection.objects.link(obj)
        modifier = base.modifiers.new('3dp exact collection union', 'BOOLEAN')
        modifier.operation = 'UNION'
        modifier.operand_type = 'COLLECTION'
        modifier.collection = operand_collection
        modifier.solver = 'EXACT'
        if hasattr(modifier, 'material_mode'):
            modifier.material_mode = 'TRANSFER'
        result_mesh = bpy.data.meshes.new_from_object(
            base.evaluated_get(bpy.context.evaluated_depsgraph_get()),
            depsgraph=bpy.context.evaluated_depsgraph_get())
        base.modifiers.remove(modifier)
        old_mesh=base.data
        base.data=result_mesh
        bpy.data.meshes.remove(old_mesh)
        for obj in batch:
            operand_collection.objects.unlink(obj)
        bpy.context.view_layer.update()
        print(f'3dp construct: Exact union batch {start}-{start+len(batch)-1}/{len(copies)-1}, {input_faces} input faces, {len(result_mesh.polygons)} output faces',flush=True)
        if len(result_mesh.polygons)>request['budgets']['max_output_faces']:
            raise ValueError('Exact Boolean exceeds max_output_faces after batch '+str(start))
        start+=len(batch)
    if len(result_mesh.polygons) > request['budgets']['max_output_faces']:
        raise ValueError('Exact Boolean exceeds max_output_faces')
    result = base
    result.name='3dp manufacturing derivative'
    before_cleanup=topology(result)
    print('3dp construct: topology before local cleanup '+str(before_cleanup['components'])+' components',flush=True)
    removed_islands=remove_declared_islands(result,request.get('component_cleanup'))
    precision_report=precision_cleanup(result,request.get('precision_cleanup'))
    triangulation=triangulate_explicitly(result,request.get('triangulation'))
    opposed_pairs=remove_opposed_face_pairs(result,request.get('opposed_pair_cleanup'))
    source_bounds = [bounds(obj) for obj in copies]
    result_bounds = bounds(result)
    slots = [mat.name if mat else None for mat in result_mesh.materials]
    missing = ['3dp ' + mid for mid in material_order if '3dp ' + mid not in slots]
    if missing:
        raise ValueError('Boolean lost semantic material slots: ' + str(missing))
    labels = [material_order.index(slots[p.material_index][4:]) for p in result_mesh.polygons]
    counts = {mid: labels.count(i) for i, mid in enumerate(material_order)}
    source_counts = {mid: sum(p.material_index == i for obj in copies for p in obj.data.polygons)
                     for i, mid in enumerate(material_order)}
    palette = [(mid, materials[mid]['hex']) for mid in material_order]
    data, regions = registry.from_palette(result, palette, labels, 'construction-exact-boolean-material-transfer')
    for region in data['regions']:
        data['filament_mapping'][region['id']] = materials[region['material']]['filament']
    registry.save(result, data, regions)
    surface = topology(result)
    print('3dp construct: final Blender topology '+str(surface['components'])+' components',flush=True)
    result_tree=world_bvh(result)
    deviations = {name: deviation(obj, result, request['budgets']['samples_per_object'],
                                  target_tree=result_tree)
                  for name, obj in zip(names, copies)}
    print('3dp construct: sampled '+str(len(deviations))+' source objects for deviation',flush=True)
    by_name=dict(zip(names,copies))
    protected_regions={}
    for region in request.get('protected_regions',[]):
        protected_regions[region['name']]={
            **deviation(by_name[region['object']],result,
                        request['budgets']['samples_per_object'],box=region['box_mm'],
                        target_tree=result_tree),
            'object':region['object'],'box_mm':region['box_mm'],
            'max_deviation_mm':region['max_deviation_mm']}
    volume_report=(material_volumes(copies,result,request['material_volume_policy'],
                                    material_order,materials,spec['volume_directory'],
                                    request.get('union_batch_size'),
                                    request.get('union_batch_faces'),
                                    request['budgets']['max_output_faces'])
                   if request.get('material_volume_policy') else None)
    result_matrix = [list(row) for row in result.matrix_world]
    for obj in copies:
        bpy.data.objects.remove(obj, do_unlink=True)
    bpy.data.collections.remove(operand_collection)
    for obj in list(scene.objects):
        if obj != result:
            bpy.data.objects.remove(obj, do_unlink=True)
    bpy.ops.wm.save_as_mainfile(filepath=spec['output_blend'], compress=True)
    bpy.ops.object.select_all(action='DESELECT')
    result.select_set(True)
    bpy.context.view_layer.objects.active = result
    bpy.ops.wm.stl_export(filepath=spec['output_stl'], export_selected_objects=True,
                          apply_modifiers=True, use_scene_unit=False, global_scale=1.0,
                          forward_axis='Y', up_axis='Z')
    spool_names = list(dict.fromkeys(materials[mid]['filament'] for mid in material_order))
    if len(spool_names) > 4:
        raise ValueError('QIDI 3MF adapter supports at most four filament names')
    spool_labels = [spool_names.index(materials[material_order[i]]['filament']) for i in regions]
    metadata = export_regions.region_metadata(result, data, regions, spool_names,coordinate_decimals=8)
    paint.write_3mf(result, spool_labels, spool_names, spec['output_3mf'],
                    region_metadata=metadata,coordinate_decimals=8)
    reopened_3mf = export_regions.verify_archive(spec['output_3mf'], result, spool_labels, spool_names, metadata)
    archive_surface=archived_topology(spec['output_3mf'])
    mono_data=copy.deepcopy(data)
    mono_name=request['monochrome_filament']
    for rid in mono_data['filament_mapping']:
        mono_data['filament_mapping'][rid]=mono_name
    mono_labels=[0]*len(regions)
    mono_metadata=export_regions.region_metadata(result,mono_data,regions,[mono_name],coordinate_decimals=8)
    paint.write_3mf(result,mono_labels,[mono_name],spec['output_mono_3mf'],
                    region_metadata=mono_metadata,coordinate_decimals=8)
    reopened_mono=export_regions.verify_archive(
        spec['output_mono_3mf'],result,mono_labels,[mono_name],mono_metadata)
    Path(spec['mono_registry']).write_text(json.dumps(mono_data,indent=2)+'\n')
    Path(spec['registry']).write_text(json.dumps(data, indent=2) + '\n')
    bpy.ops.wm.read_factory_settings(use_empty=True)
    bpy.ops.wm.stl_import(filepath=spec['output_stl'], use_scene_unit=False,
                          global_scale=1.0, forward_axis='Y', up_axis='Z')
    reopened = [obj for obj in bpy.context.scene.objects if obj.type == 'MESH']
    reopened_stats = topology(reopened[0]) if len(reopened) == 1 else {'components': len(reopened), 'nonmanifold_edges': None}
    stl_bounds = bounds(reopened[0]) if len(reopened) == 1 else None
    bounds_error = max(abs(stl_bounds[side][i]-result_bounds[side][i])
                       for side in (0, 1) for i in range(3)) if stl_bounds else None
    budget = request['budgets']
    failures = []
    if surface['components'] != 1 or surface['nonmanifold_edges']:
        failures.append('Boolean result is disconnected or nonmanifold')
    stl_gate=reopened_stats['components']==1 and not reopened_stats['nonmanifold_edges'] and (
        bounds_error is not None and bounds_error<=budget['max_bounds_error_mm'])
    if request.get('delivery_format','stl-and-3mf')=='stl-and-3mf' and not stl_gate:
        failures.append('Reopened STL is disconnected or nonmanifold')
    if (archive_surface['components']!=1 or archive_surface['degenerate_triangles'] or
            archive_surface['nonmanifold_edges']):
        failures.append('Serialized 3MF contains collapsed or nonmanifold triangles')
    if request.get('delivery_format','stl-and-3mf')=='stl-and-3mf' and (
            bounds_error is None or bounds_error > budget['max_bounds_error_mm']):
        failures.append('Reopened STL bounds changed beyond budget')
    if any(counts[mid] == 0 for mid in request['required_materials']):
        failures.append('A required material has no surviving faces')
    if any(item['max_mm'] is None or item['max_mm'] > budget['max_surface_deviation_mm']
           for item in deviations.values()):
        failures.append('Source-to-result deviation exceeds budget (including intentionally removed hidden faces)')
    if any(deviations[name]['max_mm'] is None or
           deviations[name]['max_mm'] > budget['max_protected_deviation_mm']
           for name in request.get('protected_objects', [])):
        failures.append('Protected interface changed beyond budget')
    if any(item['max_mm'] is None or item['max_mm']>item['max_deviation_mm']
           for item in protected_regions.values()):
        failures.append('Protected analytic interface changed beyond budget or sampled no faces')
    report = {'schema': '3dp/construction-report/1', 'method': 'Blender Exact collection union',
              'source_objects': names, 'source_bounds_mm': source_bounds,
              'result_bounds_mm': result_bounds, 'result_matrix_world': result_matrix,
              'contacts': contacts,
              'contacts_truncated':(candidate_count>len(contacts) if near_only else
                                    len(copies)*(len(copies)-1)//2>len(contacts)),
              'contact_report_mode':request.get('contact_report_mode','all'),
              'nearest_by_bounds':({names[i]:{'other':item['other'],'bbox_gap_mm':round(item['bbox_gap_mm'],5)}
                                    for i,item in enumerate(nearest) if item is not None} if near_only else None),
              'source_material_faces': source_counts, 'derivative_material_faces': counts,
              'surface': surface, 'reopened_stl': reopened_stats, 'reopened_3mf': reopened_3mf,
              'archive_surface':archive_surface,
              'reopened_monochrome_3mf':reopened_mono,
              'delivery_format':request.get('delivery_format','stl-and-3mf'),
              'stl_gate_passed':stl_gate,
              'before_cleanup':before_cleanup,'removed_islands':removed_islands,
              'precision_cleanup':precision_report,
              'triangulation':triangulation,
              'opposed_pair_cleanup':opposed_pairs,
              'bounds_error_mm': bounds_error, 'source_to_result': deviations,
              'protected_regions':protected_regions,
              'material_semantics': ('closed priority-owned material volumes plus labelled exterior shell; no colour schedule'
                                     if volume_report else
                                     'surface-shell only; no internal material volumes or colour schedule'),
              'material_volumes':volume_report,
              'failures': failures, 'geometry_gate_passed': not failures}
    Path(spec['report']).write_text(json.dumps(report, indent=2) + '\n')
    return {'construction': report}
