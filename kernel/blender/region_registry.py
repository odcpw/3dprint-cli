"""Named face regions, display materials and spool mappings are distinct data."""
import copy
import hashlib
import json
import re

import numpy as np

SCHEMA='3dp/regions/1'
PROPERTY='3dp_region_registry'
ATTRIBUTE='region_index'


def identifier(value):
    if not isinstance(value,str) or not re.fullmatch(r'[a-z][a-z0-9_.:-]{0,79}',value):
        raise ValueError('Region/material IDs must be 1–80 lowercase ASCII letters, digits, _ . : -')
    return value


def geometry_key(mesh):
    vertices=np.empty(len(mesh.vertices)*3,dtype='<f4');mesh.vertices.foreach_get('co',vertices)
    loops=np.empty(len(mesh.loops),dtype='<i4');mesh.loops.foreach_get('vertex_index',loops)
    sizes=np.empty(len(mesh.polygons),dtype='<i4');mesh.polygons.foreach_get('loop_total',sizes)
    digest=hashlib.sha256()
    for data in (vertices,loops,sizes):
        digest.update(str(data.shape).encode());digest.update(data.tobytes())
    return digest.hexdigest()


def object_key(obj):
    return hashlib.sha256(geometry_key(obj.data).encode()+np.asarray(obj.matrix_world,dtype='<f8').tobytes()).hexdigest()


def validate(data):
    if not isinstance(data,dict) or data.get('schema')!=SCHEMA:
        raise ValueError('Expected 3dp/regions/1 registry')
    materials=data.get('materials');regions=data.get('regions');indices=data.get('storage_index')
    if not isinstance(materials,list) or not 1<=len(materials)<=32:
        raise ValueError('Registry needs 1–32 materials')
    if not isinstance(regions,list) or not 1<=len(regions)<=256:
        raise ValueError('Registry needs 1–256 regions')
    material_ids=[];region_ids=[]
    for item in materials:
        material_ids.append(identifier(item['id']))
        if not re.fullmatch(r'#[0-9a-fA-F]{6}',item.get('hex','')):raise ValueError('Invalid display colour')
    for item in regions:
        region_ids.append(identifier(item['id']))
        if not isinstance(item.get('name'),str) or not item['name'].strip():raise ValueError('Region name is required')
        if item.get('material') not in material_ids:raise ValueError('Unknown region material')
    if len(set(material_ids))!=len(material_ids) or len(set(region_ids))!=len(region_ids):
        raise ValueError('Duplicate material or region ID')
    if not isinstance(indices,list) or len(indices)!=len(region_ids) or set(indices)!=set(region_ids):
        raise ValueError('Storage index must name each durable region exactly once')
    mapping=data.get('filament_mapping')
    if not isinstance(mapping,dict) or set(mapping)!=set(region_ids):raise ValueError('Every region needs an explicit filament mapping')
    for name in mapping.values():identifier(name)
    if data.get('precedence')!='ordered-last-assignment-wins':raise ValueError('Unknown assignment precedence')
    return data


def from_palette(obj,palette,labels,origin='source-palette-classification'):
    """Explicit generated identities, never semantic recognition from RGB."""
    regions=[{'id':'palette:'+name,'name':name+' source group','material':name,'origin':origin} for name,_ in palette]
    data={'schema':SCHEMA,'geometry_key':object_key(obj),
          'materials':[{'id':name,'hex':colour} for name,colour in palette],
          'regions':regions,'storage_index':[r['id'] for r in regions],
          'filament_mapping':{r['id']:r['material'] for r in regions},
          'precedence':'ordered-last-assignment-wins'}
    return validate(data),np.asarray(labels,dtype=np.int32).copy()


def load(obj,legacy_palette=None):
    if PROPERTY not in obj:
        if legacy_palette is None:raise ValueError('Legacy palette labels require explicit import palette')
        attribute=obj.data.attributes.get('filament_region')
        if attribute is None or attribute.domain!='FACE' or attribute.data_type!='INT':
            raise ValueError('No legacy face labels to import')
        labels=np.empty(len(obj.data.polygons),dtype=np.int32);attribute.data.foreach_get('value',labels)
        if np.any(labels<0) or np.any(labels>=len(legacy_palette)):raise ValueError('Invalid legacy labels')
        return from_palette(obj,legacy_palette,labels,'explicit-legacy-palette-import')
    data=validate(json.loads(obj[PROPERTY]))
    if data['geometry_key']!=object_key(obj):raise ValueError('Topology/coordinates changed; rebuild or explicitly transfer regions')
    attribute=obj.data.attributes.get(ATTRIBUTE)
    if attribute is None or attribute.domain!='FACE' or attribute.data_type!='INT':raise ValueError('Missing named face labels')
    labels=np.empty(len(obj.data.polygons),dtype=np.int32);attribute.data.foreach_get('value',labels)
    if np.any(labels<0) or np.any(labels>=len(data['storage_index'])):raise ValueError('Invalid named face labels')
    return data,labels


def apply(data,labels,centres,operations,selections=None):
    data=copy.deepcopy(validate(data));labels=labels.copy();reports=[]
    if not isinstance(operations,list) or not 1<=len(operations)<=256:raise ValueError('Expected 1–256 region operations')
    for operation_index,operation in enumerate(operations):
        if not isinstance(operation,dict):raise ValueError('Region operation must be an object')
        kind=operation.get('op');regions={r['id']:r for r in data['regions']};materials={m['id']:m for m in data['materials']}
        allowed={'create':{'op','id','name','material','filament'},
                 'assign':{'op','region','box','ellipse','selection','from_regions'},
                 'recolour':{'op','region','material','hex'},'map':{'op','regions','filament'}}
        if kind not in allowed or set(operation)-allowed[kind]:raise ValueError('Unknown operation or field')
        report={'op':kind}
        if kind=='create':
            rid=identifier(operation['id'])
            if rid in regions:raise ValueError('Region ID already exists')
            if operation['material'] not in materials:raise ValueError('Unknown material')
            data['regions'].append({'id':rid,'name':operation['name'],'material':operation['material'],'origin':'explicit'})
            data['storage_index'].append(rid)
            data['filament_mapping'][rid]=identifier(operation['filament'])
            report.update(region=rid,selected_faces=0)
        elif kind=='assign':
            rid=operation['region']
            if rid not in regions:raise ValueError('Unknown region')
            if sum(key in operation for key in ('box','ellipse','selection'))!=1:raise ValueError('Assign needs exactly one box, ellipse or saved selection')
            if 'selection' in operation:
                selected=(selections or {}).get(operation_index)
                if not isinstance(selected,np.ndarray) or selected.dtype!=np.bool_ or selected.shape!=labels.shape:
                    raise ValueError('Saved selection has not been validated against this mesh')
                selected=selected.copy();report['selection']=operation['selection']
            elif 'ellipse' in operation:
                ellipse=operation['ellipse']
                if not isinstance(ellipse,dict) or set(ellipse)!={'axes','center','radii','depth'}:raise ValueError('Ellipse requires axes, center, radii and depth')
                axes=ellipse['axes']
                if not isinstance(axes,list) or len(axes)!=2 or any(type(a) is not int or a not in (0,1,2) for a in axes) or len(set(axes))!=2:raise ValueError('Ellipse axes must be two distinct XYZ indices')
                center=np.asarray(ellipse['center'],dtype=float);radii=np.asarray(ellipse['radii'],dtype=float);depth=np.asarray(ellipse['depth'],dtype=float)
                if (center.shape!=(2,) or radii.shape!=(2,) or depth.shape!=(2,) or
                    not np.isfinite(np.concatenate([center,radii,depth])).all() or
                    np.any(center<0) or np.any(center>1) or np.any(radii<=0) or
                    depth[0]<0 or depth[1]>1 or depth[0]>=depth[1]):raise ValueError('Invalid normalized ellipse window')
                normal=next(a for a in (0,1,2) if a not in axes)
                selected=(np.sum(((centres[:,axes]-center)/radii)**2,axis=1)<=1)&(centres[:,normal]>=depth[0])&(centres[:,normal]<=depth[1])
                report['boundary']='Analytic ellipse evaluated at triangle centres; discretization follows mesh resolution'
            else:
                bounds=np.asarray(operation['box'],dtype=float)
                if bounds.shape!=(2,3) or not np.isfinite(bounds).all() or np.any(bounds<0) or np.any(bounds>1) or np.any(bounds[0]>=bounds[1]):
                    raise ValueError('Assignment box must be increasing normalized XYZ bounds')
                selected=np.all((centres>=bounds[0]) & (centres<=bounds[1]),axis=1)
            if 'from_regions' in operation:
                names=operation['from_regions']
                if not isinstance(names,list) or not names or any(n not in regions for n in names):raise ValueError('Unknown source region')
                selected &= np.isin(labels,[data['storage_index'].index(n) for n in names])
            if not selected.any():raise ValueError('Assignment matched no faces')
            index=data['storage_index'].index(rid)
            report.update(region=rid,selected_faces=int(selected.sum()),changed_faces=int(np.count_nonzero(labels[selected]!=index)))
            labels[selected]=index
        elif kind=='recolour':
            material=operation['material']
            if material not in materials:raise ValueError('Unknown material')
            if 'region' in operation:
                if 'hex' in operation or operation['region'] not in regions:raise ValueError('Choose a region material OR a material RGB change')
                regions[operation['region']]['material']=material
            elif 'hex' in operation:materials[material]['hex']=operation['hex']
            else:raise ValueError('Recolour needs region or hex')
        elif kind=='map':
            names=operation['regions']
            if names=='*':names=list(regions)
            if not isinstance(names,list) or not names or any(n not in regions for n in names):raise ValueError('Map needs existing region IDs or *')
            filament=identifier(operation['filament'])
            for name in names:data['filament_mapping'][name]=filament
        validate(data);reports.append(report)
    return data,labels,reports


def material_labels(data,labels):
    materials=[m['id'] for m in data['materials']];regions={r['id']:r for r in data['regions']}
    table=np.array([materials.index(regions[rid]['material']) for rid in data['storage_index']],dtype=np.int32)
    return table[labels]


def filament_labels(data,labels,names=None):
    mapping=data['filament_mapping']
    ordered=list(dict.fromkeys(mapping[rid] for rid in data['storage_index']))
    if names is not None and names!=ordered:raise ValueError('Requested spool order differs from saved mapping')
    table=np.array([ordered.index(mapping[rid]) for rid in data['storage_index']],dtype=np.int32)
    return table[labels],ordered


def save(obj,data,labels):
    validate(data)
    if data['geometry_key']!=object_key(obj):raise ValueError('Region editing changed geometry')
    if len(labels)!=len(obj.data.polygons) or np.any(labels<0) or np.any(labels>=len(data['storage_index'])):raise ValueError('Invalid face label count/range')
    obj[PROPERTY]=json.dumps(data,sort_keys=True)
    attribute=obj.data.attributes.get(ATTRIBUTE) or obj.data.attributes.new(ATTRIBUTE,'INT','FACE')
    attribute.data.foreach_set('value',labels)
