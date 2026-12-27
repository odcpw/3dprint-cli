"""One bounded bpy process for a scene operation. All paths come from the host CLI request."""
import bpy
import bmesh
import hashlib
import json
import math
from mathutils import Matrix, Vector
from pathlib import Path
import sys
import traceback


class RequestError(Exception):
    def __init__(self, kind, message):
        self.kind, self.message = kind, message


def rounded(values):
    return [round(float(v), 5) for v in values]


def bound(objects):
    depsgraph=bpy.context.evaluated_depsgraph_get()
    evaluated=[o.evaluated_get(depsgraph) for o in objects]
    points = [o.matrix_world @ Vector(corner) for o in evaluated for corner in o.bound_box]
    if not points:
        return None
    low = [min(p[i] for p in points) for i in range(3)]
    high = [max(p[i] for p in points) for i in range(3)]
    return {'min':rounded(low),'max':rounded(high),'size':rounded([high[i]-low[i] for i in range(3)]),
            'centre':rounded([(high[i]+low[i])/2 for i in range(3)])}


def inventory():
    scene = bpy.context.scene
    scale = scene.unit_settings.scale_length
    factor = scale * 1000 if scene.unit_settings.system == 'METRIC' else None
    rows = []
    for o in sorted(scene.objects, key=lambda o:o.name):
        mesh = o.data if o.type == 'MESH' else None
        rows.append({'name':o.name,'type':o.type,'parent':o.parent.name if o.parent else None,
                     'collections':[c.name for c in o.users_collection],
                     'materials':[m.name if m else None for m in o.data.materials] if hasattr(o.data,'materials') else [],
                     'visible':not o.hide_render,'mesh_data':mesh.name if mesh else None,
                     'mesh_users':mesh.users if mesh else None,
                     'vertices':len(mesh.vertices) if mesh else None,
                     'faces':len(mesh.polygons) if mesh else None,
                     'bounds_scene':bound([o]),
                     'matrix_world':[rounded(row) for row in o.matrix_world]})
    materials = {}
    for row in rows:
        for name in row['materials']:
            if name: materials.setdefault(name,[]).append(row['name'])
    externals=[]
    for image in bpy.data.images:
        if image.source not in {'GENERATED','VIEWER'} and image.filepath and not image.packed_file:
            path=Path(bpy.path.abspath(image.filepath))
            externals.append({'kind':'image','name':image.name,'path':str(path),'exists':path.is_file()})
    for library in bpy.data.libraries:
        if library.packed_file:continue
        path=Path(bpy.path.abspath(library.filepath))
        externals.append({'kind':'library','name':library.name,'path':str(path),'exists':path.is_file()})
    known={a['path'] for a in externals}
    bundled_assets=Path(bpy.utils.system_resource('DATAFILES',path='assets')).resolve()
    for filename in bpy.utils.blend_paths(absolute=True,packed=False):
        if filename not in known:
            path=Path(filename)
            # Tool preferences retain Blender's bundled brush references even in an
            # empty scene. Actual linked libraries/images were inventoried above.
            if path.resolve().is_relative_to(bundled_assets):continue
            externals.append({'kind':'external','path':str(path),'exists':path.is_file()})
            known.add(filename)
    warnings=(['Scene units are not explicit metric millimetres; verify conversion before export.']
              if factor is None or abs(factor-1)>1e-6 else [])
    if any(not item['exists'] for item in externals):warnings.append('Missing external scene assets; check render fidelity and pack/relink them.')
    return {'blender':bpy.app.version_string,'units':{'system':scene.unit_settings.system,
             'scale_length':scale,'scene_unit_to_mm':factor,
             'note':'STL uses scene coordinates with use_scene_unit=false; inspect bounds before slicing.'},
            'bounds_scene':bound([o for o in scene.objects if o.type in {'MESH','CURVE'} and not o.hide_render]),
            'objects':rows,'collections':{c.name:sorted(o.name for o in c.objects) for c in bpy.data.collections},
            'materials':materials,'external_assets':externals,
            'camera':scene.camera.name if scene.camera else None,'warnings':warnings}


def exact(names, *, meshes=False):
    if (not isinstance(names,list) or not names or any(not isinstance(n,str) for n in names)
            or len(set(names)) != len(names)):
        raise RequestError('invalid_selection','Selection needs unique exact object names.')
    missing = [name for name in names if name not in bpy.context.scene.objects]
    if missing:
        raise RequestError('missing_selection',f'Objects not in scene: {missing}')
    objects = [bpy.data.objects[name] for name in names]
    if meshes and any(o.type not in {'MESH','CURVE'} for o in objects):
        raise RequestError('invalid_selection','Export supports mesh and curve objects only.')
    return objects


def protected_signature(names):
    bpy.context.view_layer.update()
    depsgraph=bpy.context.evaluated_depsgraph_get()
    h=hashlib.sha256()
    units=bpy.context.scene.unit_settings
    h.update(str((units.system,units.scale_length)).encode())
    for o in exact(names):
        h.update(o.name.encode());h.update(str(tuple(tuple(row) for row in o.matrix_world)).encode())
        h.update(str((o.hide_render,o.hide_viewport,o.hide_get())).encode())
        h.update(str([slot.material.name if slot.material else None for slot in o.material_slots]).encode())
        if o.type == 'MESH':
            for vertex in o.data.vertices:h.update(str(tuple(vertex.co)).encode())
            for polygon in o.data.polygons:h.update(str(tuple(polygon.vertices)).encode())
        if o.type in {'MESH','CURVE','SURFACE','FONT','META'}:
            evaluated=o.evaluated_get(depsgraph)
            mesh=evaluated.to_mesh()
            try:
                for vertex in mesh.vertices:h.update(str(tuple(vertex.co)).encode())
                for polygon in mesh.polygons:
                    h.update(str((tuple(polygon.vertices),polygon.material_index)).encode())
            finally:evaluated.to_mesh_clear()
    return h.hexdigest()


def pack_assets():
    # Resolve dependencies while the file is still open at its source path.
    bpy.ops.file.make_paths_absolute()
    missing=[a for a in inventory()['external_assets'] if not a['exists']]
    if missing:
        raise RequestError('invalid_assets',f'Missing external assets: {missing}')
    bpy.ops.file.pack_all()
    if bpy.data.libraries:
        # Blender requires relative library paths for packing; the original file is
        # still open here, so this conversion retains the correct source directory.
        bpy.ops.file.make_paths_relative()
        bpy.ops.file.pack_libraries()


def saved_inventory():
    result=inventory()
    if result['external_assets']:
        raise RequestError('invalid_assets',
            'Scene still references external files after packing. Bake or pack these assets before importing: '
            +str(result['external_assets']))
    return result


def initialize(spec):
    pack_assets()
    output=str(spec['output'])
    bpy.ops.wm.save_as_mainfile(filepath=output,compress=True)
    bpy.ops.wm.open_mainfile(filepath=output)
    result={'inventory':saved_inventory()}
    Path(spec['report']).write_text(json.dumps(result['inventory'],indent=2)+'\n')
    return result


def initialize_mesh(spec):
    source=Path(spec['blend'])
    if source.suffix.lower()=='.glb':
        bpy.ops.import_scene.gltf(filepath=str(source))
    elif source.suffix.lower()=='.stl':
        bpy.ops.wm.stl_import(filepath=str(source),use_scene_unit=False,global_scale=1.0,
                              forward_axis='Y',up_axis='Z')
    else:
        raise RequestError('invalid_source','Scene mesh import supports .glb and .stl.')
    objects=[o for o in bpy.context.scene.objects if o.type=='MESH']
    if not objects:
        raise RequestError('invalid_source','Imported source has no mesh objects.')
    original=bound(objects)
    height=spec['height_mm']
    if not original or not math.isfinite(original['size'][2]) or original['size'][2]<=0:
        raise RequestError('invalid_source','Imported source has no finite vertical extent.')
    factor=height/original['size'][2]
    if not math.isfinite(factor) or factor<=0:
        raise RequestError('invalid_source','Imported source cannot be scaled to the requested height.')
    centre=original['centre']
    transform=(Matrix.Translation(Vector((-centre[0]*factor,-centre[1]*factor,
                                          -original['min'][2]*factor))) @ Matrix.Scale(factor,4))
    for obj in [o for o in bpy.context.scene.objects if o.parent is None]:
        obj.matrix_world=transform @ obj.matrix_world
    bpy.context.scene.unit_settings.system='METRIC'
    bpy.context.scene.unit_settings.scale_length=.001
    bpy.context.scene.unit_settings.length_unit='MILLIMETERS'
    bpy.context.view_layer.update()
    normalized=bound(objects)
    result=initialize(spec)
    result['import']={'format':source.suffix.lower().lstrip('.'),'requested_height_mm':height,
                      'source_bounds':original,'transform':{'scale':factor,
                      'translation_mm':rounded(transform.translation)},'bounds_mm':normalized}
    return result


def world_transform(objects, operation):
    kind=operation['kind']
    if kind == 'translate':
        delta=operation.get('mm')
        if not isinstance(delta,list) or len(delta)!=3 or any(not isinstance(n,(int,float)) or not math.isfinite(n) for n in delta):
            raise RequestError('invalid_transform','translate needs finite mm: [x,y,z].')
        transform=Matrix.Translation(Vector(delta))
    else:
        pivot=operation.get('pivot_mm')
        if not isinstance(pivot,list) or len(pivot)!=3 or any(not isinstance(n,(int,float)) or not math.isfinite(n) for n in pivot):
            raise RequestError('invalid_transform',f'{kind} needs explicit pivot_mm: [x,y,z].')
        if kind == 'rotate':
            axis=operation.get('axis');degrees=operation.get('degrees')
            if axis not in ('X','Y','Z') or not isinstance(degrees,(int,float)) or not math.isfinite(degrees):
                raise RequestError('invalid_transform','rotate needs axis X/Y/Z and finite degrees.')
            centre=Matrix.Rotation(math.radians(degrees),4,axis)
        else:
            factors=operation.get('factors')
            if not isinstance(factors,list) or len(factors)!=3 or any(not isinstance(n,(int,float)) or not 0<n<=10 for n in factors):
                raise RequestError('invalid_transform','scale needs three positive factors <= 10.')
            centre=Matrix.Diagonal((*factors,1))
        transform=Matrix.Translation(Vector(pivot)) @ centre @ Matrix.Translation(-Vector(pivot))
    original={o.name:o.matrix_world.copy() for o in objects}
    # Parent updates propagate to children; reset every selected object's final world matrix from
    # its own original matrix so selected descendants receive the transform exactly once.
    def depth(o):
        count=0
        while o.parent:count+=1;o=o.parent
        return count
    for o in sorted(objects,key=depth):
        o.matrix_world=transform @ original[o.name]
    bpy.context.view_layer.update()
    return [rounded(row) for row in transform]


def edit(spec):
    selected=exact(spec['objects']); protected=spec.get('protect',[])
    if bpy.context.scene.unit_settings.system!='METRIC' or abs(bpy.context.scene.unit_settings.scale_length-.001)>1e-8:
        raise RequestError('invalid_units','Scene edits in mm require metric scale_length=0.001.')
    if set(protected)&{o.name for o in selected}:
        raise RequestError('invalid_selection','A protected object is also selected for editing.')
    before=protected_signature(protected) if protected else None
    changes=[]
    for operation in spec['operations']:
        kind=operation['kind']
        if kind == 'custom':
            path=Path(operation['script'])
            source=path.read_text()
            scope={'bpy':bpy,'selected':selected,'objects':{o.name:o for o in selected},
                   'Vector':Vector,'Matrix':Matrix,'request':operation}
            exec(compile(source,str(path),'exec'),scope)
            changes.append({'kind':'custom','script':str(path)})
        else:
            changes.append({'kind':kind,'matrix':world_transform(selected,operation)})
    if protected and protected_signature(protected)!=before:
        raise RequestError('protected_changed','Protected mechanical geometry or transform changed.')
    pack_assets()
    output=Path(spec['output'])
    bpy.ops.wm.save_as_mainfile(filepath=str(output),compress=True)
    bpy.ops.wm.open_mainfile(filepath=str(output))
    exact(spec['objects'])
    result={'changes':changes,'inventory':saved_inventory()}
    Path(spec['report']).write_text(json.dumps(result['inventory'],indent=2)+'\n')
    if spec.get('views'):
        result['renders']=renders(spec['views'],Path(spec['render_dir']))
    return result


def aim(camera,target,direction):
    camera.location=Vector(target)+Vector(direction)
    camera.rotation_euler=(Vector(target)-camera.location).to_track_quat('-Z','Y').to_euler()


def renders(views,root):
    if not isinstance(views,list) or not 1<=len(views)<=8:
        raise RequestError('invalid_views','Provide 1–8 named view requests.')
    scene=bpy.context.scene
    if scene.unit_settings.system!='METRIC' or abs(scene.unit_settings.scale_length-.001)>1e-8:
        raise RequestError('invalid_units','Render framing in mm requires metric scale_length=0.001.')
    if any(not isinstance(view,dict) or not isinstance(view.get('name'),str) for view in views):
        raise RequestError('invalid_views','Each view needs an object with a unique name.')
    if not scene.camera:
        camera=bpy.data.cameras.new('3dp review camera')
        object_=bpy.data.objects.new('3dp review camera',camera)
        scene.collection.objects.link(object_);scene.camera=object_
    camera=scene.camera;camera.data.type='ORTHO'
    original_engine=scene.render.engine
    records=[]
    if len({view.get('name') for view in views})!=len(views):
        raise RequestError('invalid_views','View names must be unique within a request.')
    for view in views:
        name=view.get('name')
        if not isinstance(name,str) or not re_name(name):
            raise RequestError('invalid_views','Each view needs a simple unique name.')
        focus=exact(view['objects']) if view.get('objects') else [o for o in scene.objects if o.type in {'MESH','CURVE'} and not o.hide_render]
        bb=bound(focus)
        if not bb:raise RequestError('missing_selection',f'View {name} has no geometry.')
        target=view.get('target_mm',bb['centre']);scale=view.get('scale_mm',max(bb['size'])*1.25)
        if type(scale) not in (int,float) or not math.isfinite(scale) or not 0<scale<=1000:
            raise RequestError('invalid_views',f'Invalid scale in view {name}.')
        preset=view.get('preset','assembled')
        if preset not in ('assembled','top','side','front','underside') or ('direction' in view and 'preset' in view):
            raise RequestError('invalid_views',f'View {name}: use one known preset or an explicit direction.')
        directions={'assembled':[1,-1,1.3],'top':[0,0,1],'side':[1,0,0],
                    'front':[0,-1,0],'underside':[0,0,-1]}
        direction=view.get('direction',[n*max(scale,10)*2 for n in directions[preset]])
        resolution=view.get('resolution',[960,720])
        def vector(value):
            return isinstance(value,list) and len(value)==3 and all(type(n) in (int,float) and math.isfinite(n) for n in value)
        if (not vector(target) or not vector(direction) or
                sum(n*n for n in direction)<1e-8 or
                not isinstance(resolution,list) or len(resolution)!=2 or
                any(type(n) is not int or not 128<=n<=2400 for n in resolution)):
            raise RequestError('invalid_views',f'Invalid framing in view {name}.')
        mode=view.get('mode','scene')
        if mode not in ('scene','geometry','materials'):
            raise RequestError('invalid_views',f'View {name}: mode must be scene, geometry or materials.')
        has_light=any(o.type=='LIGHT' and not o.hide_render for o in scene.objects)
        surface_preview=mode=='materials' or (mode=='scene' and not has_light)
        shading='scene'
        if mode=='geometry' or surface_preview:
            scene.render.engine='BLENDER_WORKBENCH'
            scene.display.shading.light='STUDIO' if surface_preview else 'FLAT'
            materials=[m for o in focus if hasattr(o.data,'materials') for m in o.data.materials if m]
            textured=any(m.node_tree and any(n.type=='TEX_IMAGE' and n.image for n in m.node_tree.nodes)
                         for m in materials)
            shading='texture' if surface_preview and textured else 'material' if surface_preview and materials else 'geometry'
            scene.display.shading.color_type={'texture':'TEXTURE','material':'MATERIAL',
                                              'geometry':'SINGLE'}[shading]
            scene.display.shading.single_color=(0.35,0.43,0.48)
            scene.display.shading.background_type='VIEWPORT'
            scene.display.shading.background_color=(0.95,0.95,0.95)
            scene.display.shading.show_cavity=True
        else:scene.render.engine=original_engine
        aim(camera,target,direction);camera.data.ortho_scale=scale
        scene.render.resolution_x,scene.render.resolution_y=map(int,resolution)
        scene.render.resolution_percentage=100
        if scene.render.engine=='CYCLES':scene.cycles.samples=min(scene.cycles.samples,24)
        scene.render.image_settings.file_format='PNG'
        path=root/(name+'.png');scene.render.filepath=str(path)
        hidden={}
        if view.get('only_objects'):
            if not view.get('objects'):
                raise RequestError('invalid_views',f'View {name}: only_objects needs exact objects.')
            selected_names={obj.name for obj in focus}
            for obj in scene.objects:
                if obj.type in {'MESH','CURVE','SURFACE','FONT'} and obj.name not in selected_names:
                    hidden[obj.name]=obj.hide_render
                    obj.hide_render=True
        try:
            bpy.ops.render.render(write_still=True)
        finally:
            for object_name,state in hidden.items():
                scene.objects[object_name].hide_render=state
        records.append({'name':name,'path':str(path),'camera':{'target_mm':rounded(target),
                        'direction':rounded(direction),'ortho_scale_mm':scale,'resolution':resolution},
                        'mode':mode,'shading':shading,
                        'focus_bounds_scene':bb})
    return records


def re_name(value):
    return value and len(value)<=64 and all(c.isalnum() or c in '_-' for c in value)


def export(spec):
    selected=exact(spec['objects'],meshes=True)
    source_names=[o.name for o in selected]
    source_materials={o.name:[m.name if m else None for m in o.data.materials] for o in selected}
    scene=bpy.context.scene
    scale=scene.unit_settings.scale_length
    if scene.unit_settings.system!='METRIC' or abs(scale-.001)>1e-8:
        raise RequestError('invalid_units','STL export requires metric scale_length=0.001 (scene coordinates in mm).')
    # Explicitly evaluate curves and modifiers into disposable mesh copies. Blender's
    # selected-object STL exporter alone does not guarantee curve inclusion.
    depsgraph=bpy.context.evaluated_depsgraph_get()
    copies=[]
    selected_names=set(source_names)
    def unrealized(instance):
        if not instance.is_instance or not instance.parent or instance.parent.original.name not in selected_names:
            return False
        # Blender represents a legacy curve's own bevelled surface as a self-instance.
        # new_from_object already includes that surface; only additional instances fail.
        return not (instance.parent.original.type=='CURVE' and
                    instance.object.original==instance.parent.original and
                    instance.matrix_world==instance.parent.matrix_world)
    if any(unrealized(instance) for instance in depsgraph.object_instances):
        raise RequestError('invalid_selection',
            'Selection contains unrealized instances. Realize them in a derived revision before export.')
    for original in selected:
        mesh=bpy.data.meshes.new_from_object(original.evaluated_get(depsgraph),depsgraph=depsgraph)
        if not mesh.polygons:
            raise RequestError('invalid_selection',f'{original.name} evaluates to no surface.')
        copy=bpy.data.objects.new('3dp export '+original.name,mesh)
        scene.collection.objects.link(copy);copy.matrix_world=original.matrix_world.copy()
        copies.append(copy)
    bpy.context.view_layer.update()
    before=bound(copies)
    bpy.ops.object.select_all(action='DESELECT')
    for o in copies:o.select_set(True)
    bpy.context.view_layer.objects.active=copies[0]
    output=Path(spec['output'])
    bpy.ops.wm.stl_export(filepath=str(output),export_selected_objects=True,
                          apply_modifiers=True,use_scene_unit=False,global_scale=1.0,
                          forward_axis='Y',up_axis='Z')
    # Reopen exact bytes into a fresh Blender scene and assess the derived triangle surface.
    bpy.ops.wm.read_factory_settings(use_empty=True)
    bpy.ops.wm.stl_import(filepath=str(output),use_scene_unit=False,global_scale=1.0,
                          forward_axis='Y',up_axis='Z')
    imported=[o for o in bpy.context.scene.objects if o.type=='MESH']
    after=bound(imported)
    # STL import normally yields one object. Count boundary and nonmanifold edges in that exact mesh.
    edge_counts=[];components=0;triangles=0
    for o in imported:
        mesh=o.data;triangles+=len(mesh.polygons)
        local=bmesh.new();local.from_mesh(mesh)
        edge_counts.extend(len(e.link_faces) for e in local.edges)
        unseen=set(local.verts)
        while unseen:
            components+=1;stack=[unseen.pop()]
            while stack:
                for e in stack.pop().link_edges:
                    for v in e.verts:
                        if v in unseen:unseen.remove(v);stack.append(v)
        local.free()
    difference=[round(after['size'][i]-before['size'][i],5) for i in range(3)]
    bounds_error=max(abs(after[side][i]-before[side][i]) for side in ('min','max') for i in range(3))
    tolerance=spec['bounds_tolerance_mm']
    report={'source_objects':source_names,'source_materials':source_materials,
            'bounds_before_mm':before,
            'bounds_reopened_mm':after,'size_delta_mm':difference,'triangles':triangles,
            'bounds_max_error_mm':bounds_error,'bounds_tolerance_mm':tolerance,
            'components':components,'boundary_edges':sum(n==1 for n in edge_counts),
            'nonmanifold_edges':sum(n!=2 for n in edge_counts),
            'geometry_gate_passed':components==1 and all(n==2 for n in edge_counts)
                                     and bounds_error<=tolerance,
            'scope':'Reopened STL topology and bounds only; intersections, wall thickness, slicing and support removal need separate checks.'}
    Path(spec['report']).write_text(json.dumps(report,indent=2)+'\n')
    return {'export':report}


def main():
    request=Path(sys.argv[sys.argv.index('--')+1]);spec=json.loads(request.read_text())
    result_path=request.parent/'worker-result.json'
    try:
        action=spec['action']
        if action=='init_mesh':
            bpy.ops.wm.read_factory_settings(use_empty=True)
        else:
            bpy.ops.wm.open_mainfile(filepath=str(spec['blend']))
        if action=='init':result=initialize(spec)
        elif action=='init_mesh':result=initialize_mesh(spec)
        elif action=='inspect':
            result={'inventory':inventory()};Path(spec['report']).write_text(json.dumps(result['inventory'],indent=2)+'\n')
        elif action=='apply':result=edit(spec)
        elif action=='render':result={'renders':renders(spec['views'],Path(spec['render_dir']))}
        elif action=='export':result=export(spec)
        elif action=='construct':
            sys.path.insert(0,str(Path(__file__).resolve().parent))
            from construct_scene import construct
            result=construct(spec)
        else:raise RequestError('invalid_action',f'Unknown action {action}')
    except RequestError as exc:
        result={'error':{'kind':exc.kind,'message':exc.message}}
    except Exception as exc:
        traceback.print_exc()
        result={'error':{'kind':'engine_failed','message':f'{type(exc).__name__}: {exc}'}}
    result_path.write_text(json.dumps(result,indent=2)+'\n')


main()
