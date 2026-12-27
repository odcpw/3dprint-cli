"""Bounded diagnostics for registered render pairs; never a quality approval."""
import argparse
import html
import json
from pathlib import Path
import re
import sys

import numpy as np
from PIL import Image
try:
    from scipy import ndimage
except ImportError:
    ndimage = None

from .evaluation import checked, document, matrix
from kernel.shared.evidence import Failure, artifact, verify, write_json

VIEWS = {'front','back','left','right','top','three_quarter'}


def require_scipy():
    if ndimage is None:
        raise Failure('environment_unavailable', 'Registered comparison requires SciPy in the mesh interpreter.', 3)


def pixels(path):
    with Image.open(path) as source:
        if max(source.size) > 4096 or min(source.size) < 1:
            raise Failure('image_limit','Comparison images must be at most 4096 pixels per dimension.',2)
        return np.array(source.convert('RGBA'))


def visible_holes(mask):
    require_scipy()
    labels,count=ndimage.label(~mask)
    border=set(np.concatenate([labels[0],labels[-1],labels[:,0],labels[:,-1]]))
    sizes=np.bincount(labels.ravel())
    return int(sum(i not in border and sizes[i]>=4 for i in range(1,count+1)))


def metrics(a,b,registered=False):
    reasons=[]
    if not registered: reasons.append('missing_registration: provide hash-bound render sidecars with identical cameras')
    if a.shape!=b.shape: reasons.append('dimensions_differ: render with the same camera and image size')
    for name,image in [('reference',a),('candidate',b)]:
        mask=image[:,:,3]>127
        if not mask.any(): reasons.append(name+'_empty: no foreground alpha')
        elif mask.all(): reasons.append(name+'_opaque: provide a transparent render or an explicit foreground mask')
    if reasons: return {'state':'unknown','reasons':reasons,'units':'pixels','silhouette_iou':None}
    am=a[:,:,3]>127;bm=b[:,:,3]>127
    ac=np.argwhere(am).mean(axis=0);bc=np.argwhere(bm).mean(axis=0)
    return {'state':'applicable','units':'pixels','silhouette_iou':float((am&bm).sum()/(am|bm).sum()),
            'reference_foreground_pixels':int(am.sum()),'candidate_foreground_pixels':int(bm.sum()),
            'centroid_delta_xy_pixels':[float(bc[1]-ac[1]),float(bc[0]-ac[0])],
            'reference_visible_holes':visible_holes(am),'candidate_visible_holes':visible_holes(bm),
            'opening_method':'enclosed background components of at least 4 pixels; not 3D topology',
            'different_pixels':int(np.count_nonzero(am^bm))}


def compare(reference,candidate,registered=False):
    return metrics(pixels(reference),pixels(candidate),registered)


def registered_pair(a,b,reference_sidecar,candidate_sidecar):
    if not reference_sidecar or not candidate_sidecar: return False
    states=[]
    for image,sidecar in [(a,reference_sidecar),(b,candidate_sidecar)]:
        data,_=document(verify(sidecar))
        entries=[v for v in data.get('views',[]) if v.get('sha256')==image['sha256']
                 and Path(v.get('file','')).resolve()==Path(image['path']).resolve()]
        if len(entries)!=1: raise Failure('render_binding','Image is not uniquely bound to its render sidecar.',5)
        cameras=data.get('cameras',{})
        if (cameras.get('schema')!='3dp/cameras/1' or cameras.get('frame')!='blender-z-up'
                or cameras.get('units') not in ('mm','model') or cameras.get('pixel_aspect')!=[1,1]):
            raise Failure('camera_contract','Render sidecar lacks a supported camera contract.',2)
        state=cameras.get('views',{}).get(entries[0]['view'])
        if not state: raise Failure('camera_contract','Render sidecar lacks the image camera.',2)
        matrix(state.get('matrix_world'),sidecar['path'])
        if state.get('type') not in ('ORTHO','PERSP') or 'direction' not in state:
            raise Failure('camera_contract','Render sidecar lacks a supported projection and view direction.',2)
        for key in ('ortho_scale','lens','sensor_width','sensor_height','clip_start','clip_end'):
            value=state.get(key)
            if type(value) not in (int,float) or not np.isfinite(value) or value<=0:
                raise Failure('camera_contract','Invalid camera parameter: '+key,2)
        with Image.open(verify(image)) as opened:
            if list(opened.size)!=cameras.get('image_size'):
                raise Failure('camera_contract','Image size disagrees with bound camera.',2)
        states.append((cameras,state))
    x,y=states
    for key in ['frame','units','image_size','pixel_aspect']:
        if x[0].get(key)!=y[0].get(key): return False
    if x[1].keys()!=y[1].keys(): return False
    for key in x[1]:
        if isinstance(x[1][key],str):
            if x[1][key]!=y[1][key]: return False
        elif not np.allclose(x[1][key],y[1][key],rtol=0,atol=1e-5): return False
    return True


def labels(path,shape):
    with Image.open(path) as source:
        if source.mode not in ('L','P') or source.size!=(shape[1],shape[0]):
            raise Failure('label_image','Region labels must be same-size L or P images; RGB shading is not a region label.',2)
        return np.array(source)


def region_metrics(a,b,am,bm):
    require_scipy()
    if np.any((a>0)!=am) or np.any((b>0)!=bm):
        return {'state':'unknown','reason':'Labels must use zero only outside the silhouette and positive IDs inside.'}
    common=am&bm
    interior=ndimage.binary_erosion(common)
    result={}
    for label in sorted(set(np.unique(a))|set(np.unique(b))):
        if label==0: continue
        aa=(a==label)&common;bb=(b==label)&common
        union=np.count_nonzero(aa|bb)
        ab=(aa ^ ndimage.binary_erosion(aa))&interior
        ba=(bb ^ ndimage.binary_erosion(bb))&interior
        distance=None
        if ab.any() and ba.any():
            distance=float((ndimage.distance_transform_edt(~ba)[ab].mean()+
                            ndimage.distance_transform_edt(~ab)[ba].mean())/2)
        result[str(int(label))]={'iou_on_shared_foreground':float((aa&bb).sum()/union) if union else None,
                                'boundary_mean_distance_pixels':distance,
                                'boundary_state':'applicable' if distance is not None else 'unknown_no_internal_boundary'}
    return {'state':'applicable','regions':result,'units':'pixels',
            'scope':'Declared semantic label IDs on shared foreground; excludes RGB shading and outer silhouette'}


def write_panels(a,b,directory,prefix):
    if a.shape!=b.shape: return {}
    am=a[:,:,3]>127;bm=b[:,:,3]>127
    overlay=np.zeros_like(a);overlay[:]=[235,235,235,255]
    overlay[am&bm]=[110,110,110,255];overlay[am&~bm]=[30,150,240,255];overlay[bm&~am]=[230,75,100,255]
    difference=np.zeros_like(a);difference[:]=[235,235,235,255]
    difference[am^bm]=overlay[am^bm]
    outputs={}
    for name,data in [('pair',np.concatenate([a,b],axis=1)),('overlay',overlay),('difference',difference)]:
        path=directory/(prefix+'-'+name+'.png');Image.fromarray(data).save(path)
        outputs[name]=artifact(path)
    return outputs


def report(manifest,output):
    spec,binding=document(manifest);base=Path(binding['path']).parent
    if spec.get('schema')!='3dp/comparison/1': raise Failure('comparison_schema','Expected 3dp/comparison/1.',2)
    views=spec.get('views',['front','back','left','right','three_quarter'])
    if not isinstance(views,list) or not 1<=len(views)<=6 or len(set(views))!=len(views) or not set(views)<=VIEWS:
        raise Failure('comparison_views','Name 1–6 unique canonical views.',2)
    output=Path(output).resolve()
    if output.exists(): raise Failure('comparison_exists','Use a new comparison directory.',5)
    prepared={};missing=[]
    for view in views:
        entries=[spec.get(key,{}).get(view) for key in ('reference','candidate')]
        if not all(entries): missing.append(view);continue
        a,b=[checked(item,base) for item in entries]
        sidecars=[checked(spec[k],base) if spec.get(k) else None for k in ('reference_render','candidate_render')]
        registered=registered_pair(a,b,*sidecars)
        aa,bb=pixels(verify(a)),pixels(verify(b))
        prepared[view]=(a,b,aa,bb,registered)
    output.mkdir(parents=False,exist_ok=False)
    results={};rows=[]
    for view,(a,b,aa,bb,registered) in prepared.items():
        measurement=metrics(aa,bb,registered)
        rendered=write_panels(aa,bb,output,view)
        colour={'state':'unknown','reason':'No semantic region-label images; RGB is not material evidence.'}
        label_input=spec.get('labels',{}).get(view)
        if label_input and measurement['state']=='applicable':
            la,lb=[checked(label_input[key],base) for key in ('reference','candidate')]
            colour=region_metrics(labels(verify(la),aa.shape),labels(verify(lb),bb.shape),aa[:,:,3]>127,bb[:,:,3]>127)
        crops=[]
        requested=spec.get('crops',{}).get(view,[])
        if not isinstance(requested,list) or len(requested)>16: raise Failure('crop_limit','At most 16 detail crops per view.',2)
        names=set()
        for crop in requested:
            name=crop.get('name','');box=crop.get('box',[])
            if (not re.fullmatch(r'[a-zA-Z0-9_-]{1,48}',name) or name in names or len(box)!=4
                    or any(type(v)!=int for v in box) or not (0<=box[0]<box[2]<=aa.shape[1] and 0<=box[1]<box[3]<=aa.shape[0])
                    or aa.shape!=bb.shape): raise Failure('crop_bounds','Use unique named pixel crops within both images.',2)
            names.add(name);x0,y0,x1,y1=box
            ac,bc=aa[y0:y1,x0:x1],bb[y0:y1,x0:x1]
            crops.append({'name':name,'box_pixels':box,'shape':metrics(ac,bc,registered),
                          'images':write_panels(ac,bc,output,view+'-'+name)})
        results[view]={'reference':a,'candidate':b,'registered':registered,'shape':measurement,'colour':colour,
                       'images':rendered,'crops':crops}
        rows.append('<h2>'+html.escape(view)+'</h2><pre>'+html.escape(json.dumps({'shape':measurement,'colour':colour},indent=2))+'</pre>')
        for section in [rendered,*(crop['images'] for crop in crops)]:
            for title,item in section.items():
                filename=Path(item['path']).name
                rows.append('<figure><figcaption>'+html.escape(filename)+'</figcaption><img src="'+html.escape(filename)+'"></figure>')
    data={'schema':'3dp/comparison-result/1','input':binding,'views':results,'missing_views':missing,
          'scope':'Image diagnostics only; no likeness, material or manufacturing approval'}
    write_json(output/'metrics.json',data)
    with (output/'review.html').open('x',encoding='utf-8') as stream:
        stream.write('<!doctype html><meta charset="utf-8"><title>Mesh comparison</title><style>body{font:16px system-ui;max-width:1100px;margin:24px auto;background:#eee}img{max-width:100%;background:#ccc}pre{white-space:pre-wrap}figure{margin:12px 0}</style><h1>Mesh comparison</h1><p>Blue: reference only. Red: candidate only. Grey: overlap. No automatic approval.</p><p>Missing views: '+html.escape(', '.join(missing) or 'none')+'</p>'+''.join(rows))
    return {'metrics':artifact(output/'metrics.json'),'page':artifact(output/'review.html')}


def main():
    class Parser(argparse.ArgumentParser):
        def error(self,message): raise Failure('invalid_arguments',message,2)
    parser=Parser(description=__doc__)
    parser.add_argument('--manifest',type=Path,required=True)
    parser.add_argument('--output',type=Path,required=True)
    try:
        args=parser.parse_args()
        result=report(args.manifest,args.output)
        print(json.dumps({'schema':'3dp/1','command':'compare-views','ok':True,**result}))
        return 0
    except (Failure,OSError,ValueError,KeyError,TypeError) as exc:
        print(json.dumps({'schema':'3dp/1','command':'compare-views','ok':False,
                          'error':{'code':getattr(exc,'code',type(exc).__name__),'message':str(exc)}}))
        return getattr(exc,'exit_code',4)


if __name__=='__main__': sys.exit(main())
