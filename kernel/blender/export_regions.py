"""Export saved face-region labels to QIDI-compatible triangle paint codes."""
import argparse
from array import array
import hashlib
import json
from pathlib import Path
import sys
import xml.etree.ElementTree as ET
import zipfile

import bpy
import numpy as np
sys.path.insert(0,str(Path(__file__).resolve().parent))
import paint
import region_registry as registry


def region_metadata(obj,data,regions,names,coordinate_decimals=5):
    obj.data.calc_loop_triangles()
    return {'schema':'3dp/3mf-regions/1','registry':data,'palette':names,
            'geometry_key':registry.object_key(obj),'source_matrix_world':[list(row) for row in obj.matrix_world],
            'coordinates':'world millimetres; transform baked into vertices; identity build transform',
            'coordinate_decimals':coordinate_decimals,
            'triangle_regions':[int(regions[t.polygon_index]) for t in obj.data.loop_triangles]}


def verify_archive(path,obj,labels,names,metadata=None):
    """Reopen XML/JSON and compare actual emitted triangles, coordinates and slots."""
    mesh=obj.data;mesh.calc_loop_triangles()
    expected_vertices=np.asarray([obj.matrix_world @ v.co for v in mesh.vertices],dtype=float)
    expected_faces=np.asarray([t.vertices[:] for t in mesh.loop_triangles],dtype=np.int64)
    expected_labels=np.asarray([labels[t.polygon_index] for t in mesh.loop_triangles],dtype=np.int32)
    vertices=array('d');faces=array('I');slots=array('B');build=[];objects=[]
    with zipfile.ZipFile(path) as archive:
        members=archive.namelist()
        expected_members={'[Content_Types].xml','_rels/.rels','3D/3dmodel.model'}
        if metadata is not None:expected_members.add('Metadata/3dp-regions.json')
        if set(members)!=expected_members or len(members)!=len(expected_members):raise ValueError('Unexpected/duplicate 3MF members')
        if archive.getinfo('3D/3dmodel.model').file_size>len(expected_faces)*240+len(expected_vertices)*160+1048576:
            raise ValueError('3MF XML exceeds geometry-derived byte limit')
        with archive.open('3D/3dmodel.model') as stream:
            for event,element in ET.iterparse(stream,events=('start','end')):
                tag=element.tag.rsplit('}',1)[-1]
                if event=='start':
                    if tag=='model' and (element.get('unit')!='millimeter' or element.tag!='{http://schemas.microsoft.com/3dmanufacturing/core/2015/02}model'):
                        raise ValueError('3MF units/namespace changed')
                    continue
                if tag=='vertex':vertices.extend(float(element.attrib[key]) for key in ('x','y','z'))
                elif tag=='triangle':
                    faces.extend(int(element.attrib[key]) for key in ('v1','v2','v3'))
                    if element.get('paint_color') not in paint.PAINT_CODES[:len(names)]:raise ValueError('Unknown triangle paint code')
                    slots.append(paint.PAINT_CODES.index(element.get('paint_color')))
                elif tag=='item':build.append(dict(element.attrib))
                elif tag=='object':objects.append(dict(element.attrib))
                elif tag=='components':raise ValueError('Unexpected multipart/component geometry')
                element.clear()
        if objects!=[{'id':'1','type':'model'}] or build!=[{'objectid':'1'}]:raise ValueError('3MF object/build transform changed')
        if metadata is not None:
            encoded=json.dumps(metadata,separators=(',',':'),allow_nan=False).encode()
            if archive.getinfo('Metadata/3dp-regions.json').file_size>len(encoded)+1024:raise ValueError('Region metadata exceeds expected size')
            stored=json.loads(archive.read('Metadata/3dp-regions.json'))
            if stored!=metadata:raise ValueError('Region identities or mapping changed in archive')
            registry.validate(stored['registry'])
            region_ids=np.asarray(stored['triangle_regions'],dtype=np.int32)
            actual_registry=stored['registry'];lookup=actual_registry['storage_index']
            if len(region_ids)!=len(slots) or np.any(region_ids<0) or np.any(region_ids>=len(lookup)):
                raise ValueError('Invalid triangle-to-region mapping')
            table=np.asarray([names.index(actual_registry['filament_mapping'][rid]) for rid in lookup])
            if not np.array_equal(table[region_ids],np.asarray(slots)):
                raise ValueError('Triangle paint codes disagree with named region filament mapping')
    actual_vertices=np.asarray(vertices).reshape(-1,3);actual_faces=np.asarray(faces).reshape(-1,3)
    if actual_vertices.shape!=expected_vertices.shape or not np.isfinite(actual_vertices).all():raise ValueError('Exported vertex count/coordinates invalid')
    error=float(np.max(np.abs(actual_vertices-expected_vertices)))
    decimals=metadata.get('coordinate_decimals',5) if metadata is not None else 5
    tolerance=.5*10**-decimals+np.finfo(float).eps*max(1,float(np.abs(expected_vertices).max()))*4
    if error>tolerance:raise ValueError('Exported geometry moved beyond decimal serialization precision')
    if not np.array_equal(actual_faces,expected_faces):raise ValueError('Exported triangle topology/order changed')
    if not np.array_equal(np.asarray(slots),expected_labels):raise ValueError('Exported filament assignments changed')
    return {'reopened':True,'vertices':len(actual_vertices),'triangles':len(actual_faces),
            'triangles_per_filament':np.bincount(np.asarray(slots),minlength=len(names)).tolist(),
            'bounds_mm':[actual_vertices.min(axis=0).tolist(),actual_vertices.max(axis=0).tolist()],
            'max_coordinate_error_mm':error,'coordinate_tolerance_mm':tolerance,
            'regions_preserved':metadata is not None,'build_transform':'identity; source transform baked into vertices',
            'scope':'Archive geometry, surface-region identity and paint-code verification; internal material volumes/toolpaths are not proven.'}


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--blend',type=Path,required=True); p.add_argument('--palette',required=True)
    p.add_argument('--out',type=Path,required=True); p.add_argument('--report',type=Path,required=True)
    a=p.parse_args(sys.argv[sys.argv.index('--')+1:])
    names=a.palette.split(',')
    if a.out.exists() or a.report.exists(): raise FileExistsError('Export paths must be new')
    if not 1<=len(names)<=4: raise ValueError('Q2 adapter supports one box, at most four filaments')
    source_sha256=hashlib.sha256(a.blend.read_bytes()).hexdigest()
    bpy.ops.wm.open_mainfile(filepath=str(a.blend))
    meshes=[o for o in bpy.context.scene.objects if o.type=='MESH']
    if len(meshes)!=1: raise ValueError('Expected exactly one saved region mesh')
    obj=meshes[0]
    metadata=None
    if registry.PROPERTY in obj:
        data,regions=registry.load(obj)
        unresolved=[data['storage_index'].index(r['id']) for r in data['regions'] if r['origin']=='unresolved-transfer']
        if np.isin(regions,unresolved).any():raise ValueError('Unresolved colour transfer faces require reviewed assignment before mapped export')
        labels,_=registry.filament_labels(data,regions,names)
        metadata=region_metadata(obj,data,regions,names)
    else:
        if [m.name for m in obj.data.materials]!=names: raise ValueError('Palette order must match the saved material slots')
        attribute=obj.data.attributes.get('filament_region')
        if attribute is None or attribute.domain!='FACE': raise ValueError('Missing durable face-region labels')
        labels=np.empty(len(obj.data.polygons),dtype=np.int32); attribute.data.foreach_get('value',labels)
    if labels.min()<0 or labels.max()>=len(names): raise ValueError('Out-of-range region labels')
    counts=paint.write_3mf(obj,labels,names,str(a.out),region_metadata=metadata)
    verification=verify_archive(a.out,obj,labels,names,metadata)
    if hashlib.sha256(a.blend.read_bytes()).hexdigest()!=source_sha256:raise ValueError('Source changed during export')
    report={'schema':'3dp/1','ok':True,'source_sha256':source_sha256,
            'output_sha256':hashlib.sha256(a.out.read_bytes()).hexdigest(),'triangles_per_filament':counts,'palette':names,
            'verification':verification,'geometry_key':registry.object_key(obj)}
    with a.report.open('x') as f: json.dump(report,f,indent=2)
    print(json.dumps(report))


if __name__=='__main__': main()
