"""Select first-hit triangles from a saved physical camera without changing geometry."""
import argparse
import hashlib
import heapq
import importlib.util
import json
import math
from pathlib import Path
import sys

import bpy
import numpy as np
from mathutils import Matrix, Vector
from mathutils.bvhtree import BVHTree
from bpy_extras.object_utils import world_to_camera_view

ROOT=Path(__file__).resolve().parents[2]
spec=importlib.util.spec_from_file_location('selection_renderer',ROOT/'kernel/blender/render-views.py')
renderer=importlib.util.module_from_spec(spec);spec.loader.exec_module(renderer)


def artifact(path):
    path=Path(path).resolve()
    return {'path':str(path),'sha256':hashlib.sha256(path.read_bytes()).hexdigest()}


def verify(item):
    if not isinstance(item,dict) or set(item)!={'path','sha256'}:
        raise ValueError('Expected an explicit path and sha256 artifact')
    path=Path(item['path'])
    if artifact(path)!=dict(item,path=str(path.resolve())):raise ValueError('Stale artifact: '+str(path))
    return path


def canonical(obj):
    mesh=obj.data;mesh.calc_loop_triangles()
    vertices=np.asarray([obj.matrix_world @ v.co for v in mesh.vertices],dtype='<f4')
    faces=np.asarray([t.vertices[:] for t in mesh.loop_triangles],dtype='<i4')
    polygons=np.asarray([t.polygon_index for t in mesh.loop_triangles],dtype='<i4')
    triangles=np.ascontiguousarray(vertices[faces],dtype='<f4')
    if not len(faces) or not np.isfinite(triangles).all():raise ValueError('Empty/nonfinite selection mesh')
    key=hashlib.sha256(triangles.tobytes()).hexdigest()
    return vertices,faces,polygons,triangles,key


def load_selection(obj,report_path,geometry_sha256):
    """Consumer guard: byte identity does not establish imported face ordering."""
    report=renderer.read_settings(report_path)
    if report.get('schema')!='3dp/selection/1' or report.get('geometry_sha256')!=geometry_sha256:
        raise ValueError('Selection belongs to different geometry')
    for item in report['inputs'].values():verify(item)
    _,_,polygons,triangles,key=canonical(obj)
    if key!=report['canonical_triangles_sha256']:raise ValueError('Imported triangle ordering/coordinates differ from selection')
    with np.load(verify(report['triangles']),allow_pickle=False) as data:
        indices=data['triangle_ids'].copy()
        if indices.ndim!=1 or not np.issubdtype(indices.dtype,np.integer) or np.any(indices<0) or np.any(indices>=len(triangles)):
            raise ValueError('Invalid selected triangle indices')
        if len(indices)!=report['selected_faces'] or len(np.unique(indices))!=len(indices):raise ValueError('Invalid selected triangle count')
        if not np.array_equal(triangles[indices],data['triangles_mm']) or not np.array_equal(polygons[indices],data['polygon_ids']):
            raise ValueError('Selection triangle mapping differs')
    return indices


def image_pixels(path,size):
    image=bpy.data.images.load(str(path),check_existing=False)
    try:
        if list(image.size)!=[size,size]:raise ValueError('Image dimensions differ from saved camera')
        image.colorspace_settings.name='Non-Color'
        pixels=np.empty(size*size*4,dtype=np.float32);image.pixels.foreach_get(pixels)
        return pixels.reshape(size,size,4)[::-1].copy()
    finally:bpy.data.images.remove(image)


def pixels_for(spec,size):
    kinds=[name for name in ('pixels','polygon','mask') if name in spec]
    if len(kinds)!=1:raise ValueError('Choose exactly one of pixels, polygon or mask')
    yy,xx=np.mgrid[:size,:size]
    if kinds[0]=='mask':
        pixels=image_pixels(verify(spec['mask']),size)
        if not np.allclose(pixels[:,:,:3],pixels[:,:,:1],atol=1/255):raise ValueError('Mask must be greyscale')
        selected=(pixels[:,:,0]>.5)&(pixels[:,:,3]>.5)
    else:
        points=spec[kinds[0]]
        if not isinstance(points,list) or not 1<=len(points)<=4096:raise ValueError('Expected 1–4096 image points')
        for point in points:
            if not isinstance(point,list) or len(point)!=2 or any(type(x) not in (int,float) or not math.isfinite(x) for x in point):
                raise ValueError('Image points must be finite XY pairs')
            if any(x<0 or x>=size for x in point):raise ValueError('Image point outside saved image')
        if kinds[0]=='pixels':
            if any(any(type(x) is not int for x in point) for point in points):raise ValueError('Seed pixels must be integer XY indices')
            selected=np.zeros((size,size),dtype=bool)
            for x,y in points:selected[y,x]=True
        else:
            if len(points)<3:raise ValueError('Polygon needs at least three points')
            selected=np.zeros((size,size),dtype=bool)
            for (ax,ay),(bx,by) in zip(points,points[1:]+points[:1]):
                if ay!=by:selected ^= ((ay>yy+.5)!=(by>yy+.5)) & (xx+.5 < (bx-ax)*(yy+.5-ay)/(by-ay)+ax)
    if not selected.any():raise ValueError('Empty selection mask')
    return selected


class Surface:
    def __init__(self,obj,camera,size):
        self.obj=obj;self.camera=camera;self.size=size
        self.vertices,self.faces,self.polygons,self.triangles,self.key=canonical(obj)
        self.bvh=BVHTree.FromPolygons(self.vertices.tolist(),self.faces.tolist(),all_triangles=True)
        scene=bpy.context.scene;scene.camera=camera
        scene.render.resolution_x=scene.render.resolution_y=size;scene.render.resolution_percentage=100
        projection=camera.calc_matrix_camera(bpy.context.evaluated_depsgraph_get(),x=size,y=size,scale_x=1,scale_y=1)
        self.unproject=camera.matrix_world @ projection.inverted()
        self.centres=self.triangles.mean(axis=1)
        cross=np.cross(self.triangles[:,1]-self.triangles[:,0],self.triangles[:,2]-self.triangles[:,0])
        lengths=np.linalg.norm(cross,axis=1)
        if np.any(lengths==0):raise ValueError('Degenerate triangle prevents constrained selection')
        self.normals=cross/lengths[:,None]

    def hit(self,x,y):
        coords=[]
        for z in (-1,1):
            point=self.unproject @ Vector((2*(x+.5)/self.size-1,1-2*(y+.5)/self.size,z,1))
            coords.append(Vector(point[:3])/point.w)
        delta=coords[1]-coords[0]
        _,_,index,_=self.bvh.ray_cast(coords[0],delta.normalized(),delta.length)
        return index

    def visible(self,index):
        point=world_to_camera_view(bpy.context.scene,self.camera,Vector(self.centres[index]))
        if not (0<=point.x<1 and 0<point.y<=1 and self.camera.data.clip_start<=point.z<=self.camera.data.clip_end):return False
        return self.hit(point.x*self.size-.5,(1-point.y)*self.size-.5)==index

    def select(self,mask,growth=None):
        selected=set()
        for y,x in np.argwhere(mask):
            index=self.hit(int(x),int(y))
            if index is not None:selected.add(index)
        if not selected:raise ValueError('Selection contains no visible surface hits')
        seeds=set(selected)
        if growth is not None:
            if not isinstance(growth,dict) or set(growth)!={'max_distance_mm','max_dihedral_deg','max_faces'}:
                raise ValueError('Growth requires max_distance_mm, max_dihedral_deg and max_faces')
            if type(growth['max_faces']) is not int or not 1<=growth['max_faces']<=100000:
                raise ValueError('Growth max_faces must be 1–100000')
            for key in ('max_distance_mm','max_dihedral_deg'):
                if type(growth[key]) not in (int,float) or not math.isfinite(growth[key]) or growth[key]<=0:
                    raise ValueError('Growth limits must be positive finite numbers')
            if growth['max_dihedral_deg']>180:raise ValueError('Dihedral limit exceeds 180 degrees')
            if len(seeds)>growth['max_faces']:raise ValueError('Seed selection exceeds growth face budget')
            # Exact coordinate indexing makes STL welding independent of importer indices.
            _,weld=np.unique(self.vertices,axis=0,return_inverse=True)
            edges={};neighbours={}
            for face,ids in enumerate(weld[self.faces]):
                for a,b in ((ids[0],ids[1]),(ids[1],ids[2]),(ids[2],ids[0])):
                    edges.setdefault(tuple(sorted((int(a),int(b)))),[]).append(face)
            for faces in edges.values():
                if len(faces)==2:
                    a,b=faces;neighbours.setdefault(a,[]).append(b);neighbours.setdefault(b,[]).append(a)
            pending=[(0.,i) for i in selected];heapq.heapify(pending);distance={i:0. for i in selected}
            cosine=math.cos(math.radians(growth['max_dihedral_deg']))
            while pending:
                length,face=heapq.heappop(pending)
                if length>distance[face]:continue
                for other in neighbours.get(face,[]):
                    if np.dot(self.normals[face],self.normals[other])<cosine:continue
                    total=length+float(np.linalg.norm(self.centres[face]-self.centres[other]))
                    if total>growth['max_distance_mm'] or total>=distance.get(other,math.inf):continue
                    if not self.visible(other):continue
                    if other not in selected and len(selected)>=growth['max_faces']:
                        raise ValueError('Growth exceeded face budget; reduce its extent')
                    selected.add(other);distance[other]=total;heapq.heappush(pending,(total,other))
        return np.asarray(sorted(selected),dtype='<i4'),len(seeds)


def run(source,specification,output):
    request=renderer.read_settings(specification)
    allowed={'schema','name','geometry_sha256','camera','render','view','origin','pixels','polygon','mask','growth'}
    if not isinstance(request,dict) or request.get('schema')!='3dp/selection-request/1' or set(request)-allowed:
        raise ValueError('Expected 3dp/selection-request/1 with known fields')
    name=request.get('name')
    if not isinstance(name,str) or not 1<=len(name.strip())<=120:raise ValueError('Selection needs a name of 1–120 characters')
    if request.get('origin')!='top-left':raise ValueError('Use explicit top-left image coordinates')
    bound={'source':artifact(source),'request':artifact(specification),'camera':request['camera'],'render':request['render']}
    if bound['source']['sha256']!=request['geometry_sha256']:raise ValueError('Stale selection geometry')
    sidecar=renderer.read_settings(verify(request['render']))
    if sidecar.get('mesh_sha256')!=request['geometry_sha256'] or sidecar.get('mesh_transform') is not None:
        raise ValueError('Render must bind this exact untransformed millimetre mesh; rerender legacy evidence')
    size=sidecar['size'];view=request['view']
    if view not in renderer.VIEW_DIRS:raise ValueError('Unknown saved camera view')
    if type(size) is not int or not 16<=size<=1024:raise ValueError('Selection supports saved images of 16–1024 pixels per side')
    cameras=renderer.load_cameras(verify(request['camera']),size,[view],'mm')
    if cameras!=sidecar['cameras']:raise ValueError('Saved camera differs from rendered camera')
    images=[item for item in sidecar['views'] if item['view']==view]
    if len(images)!=1:raise ValueError('Render does not contain the requested camera view')
    bound['image']={'path':images[0]['file'],'sha256':images[0]['sha256']}
    verify(bound['image'])
    if 'mask' in request:bound['mask']=request['mask'];verify(bound['mask'])
    bpy.ops.wm.read_factory_settings(use_empty=True)
    objects=renderer.import_mesh(str(source))
    if len(objects)!=1:raise ValueError('Selection requires one prepared mesh object')
    state=cameras['views'][view];camera=bpy.data.objects.new('SelectionCamera',bpy.data.cameras.new('SelectionCamera'))
    bpy.context.collection.objects.link(camera);camera.matrix_world=Matrix(state['matrix_world'])
    for field in renderer.CAMERA_FIELDS:setattr(camera.data,field,state[field])
    bpy.context.view_layer.update()
    surface=Surface(objects[0],camera,size)
    mask=pixels_for(request,size);selected,seeds=surface.select(mask,request.get('growth'))
    pixels=image_pixels(verify(bound['image']),size);selected_set=set(selected.tolist())
    visible_pixels=0
    for y in range(size):
        for x in range(size):
            if surface.hit(x,y) in selected_set:
                pixels[y,x,:3]=pixels[y,x,:3]*.35+np.array([1.,.08,.02])*.65
                pixels[y,x,3]=1;visible_pixels+=1
    for item in bound.values():verify(item)
    output.mkdir(exist_ok=False,parents=True)
    with (output/'triangles.npz').open('xb') as stream:
        np.savez_compressed(stream,triangle_ids=selected,polygon_ids=surface.polygons[selected],
                            triangles_mm=surface.triangles[selected])
    image=bpy.data.images.new('SelectionOverlay',width=size,height=size,alpha=True)
    image.colorspace_settings.name='Non-Color';image.pixels.foreach_set(pixels[::-1].reshape(-1))
    image.filepath_raw=str(output/'overlay.png');image.file_format='PNG';image.save();bpy.data.images.remove(image)
    report={'schema':'3dp/selection/1','name':name,'inputs':bound,'view':view,'origin':'top-left',
            'geometry_sha256':request['geometry_sha256'],'canonical_triangles_sha256':surface.key,
            'representation':'Blender loop triangles, world millimetres, ordered corners, little-endian float32 C array (N,3,3)',
            'triangle_count':len(surface.faces),'selected_faces':len(selected),'seed_faces':seeds,
            'growth':request.get('growth'),'visible_overlay_pixels':visible_pixels,
            'triangles':artifact(output/'triangles.npz'),'preview':artifact(output/'overlay.png'),
            'scope':'Pixel-centre first hits; optional growth requires visible triangle centroids. Hidden surfaces are excluded. Geometry and colours unchanged.'}
    with (output/'selection.json').open('x',encoding='utf-8') as stream:json.dump(report,stream,indent=2,allow_nan=False)
    return report


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--source',type=Path,required=True);parser.add_argument('--request',type=Path,required=True)
    parser.add_argument('--output',type=Path,required=True)
    args=parser.parse_args(sys.argv[sys.argv.index('--')+1:])
    print(json.dumps(run(args.source,args.request,args.output)))


if __name__=='__main__':main()
