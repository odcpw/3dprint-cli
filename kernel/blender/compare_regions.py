"""Compare face labels only when saved mesh coordinates/topology match exactly."""
import argparse
import hashlib
import json
from pathlib import Path
import sys

import bpy
import numpy as np
sys.path.insert(0,str(Path(__file__).resolve().parent))
import region_registry as registry
from regions import face_pairs


def read(path,legacy_names):
    bpy.ops.wm.open_mainfile(filepath=str(path))
    objects=[obj for obj in bpy.context.scene.objects if obj.type=='MESH']
    if len(objects)!=1:raise ValueError('Expected one saved region mesh')
    obj=objects[0];key=registry.object_key(obj)
    if registry.PROPERTY in obj:
        data,labels=registry.load(obj)
        names=data['storage_index']
        unresolved=np.isin(labels,[names.index(r['id']) for r in data['regions'] if r['origin']=='unresolved-transfer'])
    else:
        attribute=obj.data.attributes.get('filament_region')
        if attribute is None:raise ValueError('No legacy face labels')
        labels=np.empty(len(obj.data.polygons),dtype=np.int32);attribute.data.foreach_get('value',labels)
        names=['palette:'+name for name in legacy_names];unresolved=np.zeros(len(labels),dtype=bool)
        if np.any(labels<0) or np.any(labels>=len(names)):raise ValueError('Legacy palette does not cover labels')
    return key,labels,names,unresolved,face_pairs(obj.data)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--before',type=Path,required=True);parser.add_argument('--after',type=Path,required=True)
    parser.add_argument('--legacy-palette',required=True);parser.add_argument('--output',type=Path,required=True)
    args=parser.parse_args(sys.argv[sys.argv.index('--')+1:])
    if args.output.exists():raise FileExistsError(args.output)
    a,old,old_names,old_unknown,edges=read(args.before,args.legacy_palette.split(','))
    b,new,new_names,new_unknown,_=read(args.after,args.legacy_palette.split(','))
    if a!=b:raise ValueError('Mesh coordinates/topology differ; raw face comparison is invalid')
    names=sorted(set(old_names+new_names))
    old=np.asarray([names.index(name) for name in old_names],dtype=np.int32)[old]
    new=np.asarray([names.index(name) for name in new_names],dtype=np.int32)[new]
    known=~(old_unknown|new_unknown)
    edge_known=known[edges[:,0]] & known[edges[:,1]]
    old_boundary=old[edges[:,0]]!=old[edges[:,1]];new_boundary=new[edges[:,0]]!=new[edges[:,1]]
    report={'schema':'3dp/region-comparison/1','geometry_key':a,'geometry_identical':True,
            'before':{'path':str(args.before),'sha256':hashlib.sha256(args.before.read_bytes()).hexdigest()},
            'after':{'path':str(args.after),'sha256':hashlib.sha256(args.after.read_bytes()).hexdigest()},
            'faces':len(old),'changed_known_faces':int(np.count_nonzero((old!=new)&known)),
            'before_unresolved_faces':int(old_unknown.sum()),'after_unresolved_faces':int(new_unknown.sum()),
            'changed_known_boundary_edges':int(np.count_nonzero((old_boundary!=new_boundary)&edge_known)),
            'before_known_boundary_edges':int(np.count_nonzero(old_boundary&edge_known)),
            'after_known_boundary_edges':int(np.count_nonzero(new_boundary&edge_known)),
            'scope':'Exact mesh/label change measurement; fewer boundaries do not prove better likeness.'}
    with args.output.open('x',encoding='utf-8') as stream:json.dump(report,stream,indent=2)
    print(json.dumps(report))


if __name__=='__main__':main()
