"""Bounded orthographic reference registration; no image warp or colour approval."""
import argparse
import copy
import json
import math
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw
try:
    import scipy
    from scipy.optimize import least_squares
    from scipy.spatial.transform import Rotation
except ImportError:
    scipy = None
    least_squares = None
    Rotation = None

from .evaluation import checked, document, matrix
from kernel.shared.evidence import Failure, artifact, verify, write_json

POLICY_KEYS={'max_rotation_deg','max_scale_ratio','max_translation_px','fit_rms_px',
             'heldout_max_px','protected_max_px','landmark_uncertainty_px','multiview_scale_spread_fraction'}


def require_scipy():
    if scipy is None:
        raise Failure('environment_unavailable', 'Registration requires SciPy in the mesh interpreter.', 3)


def validate_policy(policy):
    if not isinstance(policy,dict) or set(policy)!=POLICY_KEYS:raise ValueError('Registration needs all explicit policy limits')
    for key,value in policy.items():
        if type(value) not in (int,float) or not math.isfinite(value) or value<=0:
            raise ValueError('Registration policy must contain positive finite values: '+key)
    if not 1<policy['max_scale_ratio']<=2 or policy['max_rotation_deg']>10:
        raise ValueError('Registration permits at most 10 degrees per axis and a 2x scale ratio')


def project(world,camera,size,parameters):
    require_scipy()
    pose=np.asarray(camera['matrix_world'],dtype=float)
    rotation=pose[:3,:3] @ Rotation.from_rotvec(parameters[:3]).as_matrix()
    scale=camera['ortho_scale']*math.exp(parameters[3])
    local=(np.asarray(world)-pose[:3,3]) @ rotation
    projected=np.column_stack((size*(.5+local[:,0]/scale-camera['shift_x'])+parameters[4],
                               size*(.5-local[:,1]/scale+camera['shift_y'])+parameters[5]))
    return projected,rotation,scale


def fit(camera,size,landmarks,policy):
    require_scipy()
    validate_policy(policy)
    if camera.get('type')!='ORTHO' or camera.get('sensor_fit') not in ('AUTO','HORIZONTAL'):
        raise ValueError('Initial registration supports square orthographic AUTO/HORIZONTAL cameras')
    pose=np.asarray(matrix(camera.get('matrix_world'),'registration camera'),dtype=float)
    if not np.allclose(pose[:3,:3].T@pose[:3,:3],np.eye(3),atol=1e-5) or np.linalg.det(pose[:3,:3])<0:
        raise ValueError('Registration camera must be rigid and right handed')
    for key in ('ortho_scale','shift_x','shift_y'):
        if type(camera.get(key)) not in (int,float) or not math.isfinite(camera[key]):raise ValueError('Nonfinite camera field')
    if camera['ortho_scale']<=0:raise ValueError('Camera scale must be positive')
    if not isinstance(landmarks,list) or not 8<=len(landmarks)<=128:raise ValueError('Use 8–128 reviewed landmarks')
    identifiers=[]
    for item in landmarks:
        if not isinstance(item,dict) or set(item)!={'id','world_mm','reference_xy','role','protected'}:
            raise ValueError('Landmarks require id, world_mm, reference_xy, role and protected')
        if not isinstance(item['id'],str) or not item['id']:raise ValueError('Landmark id is required')
        identifiers.append(item['id'])
        for key,length in (('world_mm',3),('reference_xy',2)):
            if not isinstance(item[key],list) or len(item[key])!=length or any(type(x) not in (int,float) or not math.isfinite(x) for x in item[key]):
                raise ValueError('Landmark coordinates must be finite')
        if any(x<0 or x>=size for x in item['reference_xy']):raise ValueError('Landmark outside reference image')
        if item['role'] not in ('fit','heldout') or type(item['protected']) is not bool:raise ValueError('Unknown landmark role/protection')
    if len(set(identifiers))!=len(identifiers):raise ValueError('Duplicate landmarks within view')
    world=np.asarray([p['world_mm'] for p in landmarks]);target=np.asarray([p['reference_xy'] for p in landmarks])
    training=np.asarray([p['role']=='fit' for p in landmarks]);protected=np.asarray([p['protected'] for p in landmarks])
    if training.sum()<6 or (~training).sum()<2 or not protected.any():raise ValueError('Need six fit, two held-out and at least one protected landmark')
    bound=np.array([math.radians(policy['max_rotation_deg'])]*3+[math.log(policy['max_scale_ratio'])]+[policy['max_translation_px']]*2)
    result=least_squares(lambda params:(project(world[training],camera,size,params)[0]-target[training]).ravel(),
                         np.zeros(6),bounds=(-bound,bound),x_scale=bound,max_nfev=200,
                         ftol=1e-10,xtol=1e-10,gtol=1e-10)
    predicted,rotation,scale=project(world,camera,size,result.x)
    errors=np.linalg.norm(predicted-target,axis=1)
    rms=float(np.sqrt(np.mean(errors[training]**2)));heldout=float(errors[~training].max());protect=float(errors[protected].max())
    reasons=[]
    if not result.success:reasons.append('optimizer_incomplete')
    if np.linalg.matrix_rank(result.jac)<6:reasons.append('underconstrained_camera')
    if np.any(np.abs(result.x)>=bound*.999):reasons.append('camera_at_adjustment_bound')
    if rms>policy['fit_rms_px']:reasons.append('fit_residual_exceeds_tolerance')
    if heldout>policy['heldout_max_px']:reasons.append('heldout_residual_exceeds_tolerance')
    if protect+policy['landmark_uncertainty_px']>policy['protected_max_px']:reasons.append('protected_boundary_budget_exceeded')
    fitted=copy.deepcopy(camera);fitted_pose=pose.copy();fitted_pose[:3,:3]=rotation
    fitted_pose[:3,3]+=rotation @ np.array([-result.x[4]*scale/size,result.x[5]*scale/size,0.])
    fitted.update(matrix_world=fitted_pose.tolist(),ortho_scale=float(scale))
    return {'state':'rejected' if reasons else 'calibrated_subset','reasons':reasons,
            'camera':fitted,'parameters':{'rotation_vector_deg':np.degrees(result.x[:3]).tolist(),
             'scale_ratio':float(math.exp(result.x[3])),'translation_xy_px':result.x[4:].tolist()},
            'fit_rms_px':rms,'heldout_max_px':heldout,'protected_max_px':protect,
            'mm_per_pixel':float(scale/size),'protected_error_plus_annotation_mm':float((protect+policy['landmark_uncertainty_px'])*scale/size),
            'landmarks':[dict(item,predicted_xy=xy.tolist(),error_px=float(error)) for item,xy,error in zip(landmarks,predicted,errors)],
            'optimizer_evaluations':result.nfev,'jacobian_rank':int(np.linalg.matrix_rank(result.jac))}


def register(specification,output):
    spec,source=document(specification);base=Path(source['path']).parent
    implementation=artifact(Path(__file__))
    if spec.get('schema')!='3dp/registration-request/1' or set(spec)!={'schema','geometry','cameras','labels','views','policy','annotation'}:
        raise Failure('registration_schema','Expected 3dp/registration-request/1 with explicit geometry, cameras, labels, views, policy and annotation.',2)
    validate_policy(spec['policy'])
    geometry=checked(spec['geometry'],base);cameras_artifact=checked(spec['cameras'],base)
    cameras,_=document(verify(cameras_artifact))
    if cameras.get('schema')!='3dp/cameras/1' or cameras.get('units')!='mm' or cameras.get('frame')!='blender-z-up' or cameras.get('pixel_aspect')!=[1,1]:
        raise ValueError('Expected saved millimetre cameras with square pixels')
    annotation=spec['annotation']
    if not isinstance(annotation,dict) or set(annotation)!={'reviewer','minutes','method'} or not all(isinstance(annotation[k],str) and annotation[k].strip() for k in ('reviewer','method')):
        raise ValueError('Annotation must record reviewer, minutes and method')
    if type(annotation['minutes']) not in (int,float) or not math.isfinite(annotation['minutes']) or annotation['minutes']<0:raise ValueError('Invalid annotation minutes')
    labels=spec['labels']
    if not isinstance(labels,dict) or not labels or any(not k.isdecimal() or not 1<=int(k)<=255 or not isinstance(v,str) or not v for k,v in labels.items()):
        raise ValueError('Categorical mask labels are named integer IDs 1–255; zero means unobserved')
    if not isinstance(spec['views'],list) or not 1<=len(spec['views'])<=4:raise ValueError('Use one to four explicit reference views')
    output=Path(output);output.mkdir(parents=True,exist_ok=False)
    results=[];seen=set();assets=[source,geometry,cameras_artifact,implementation];shared={}
    for entry in spec['views']:
        if not isinstance(entry,dict) or set(entry)!={'view','reference','mask','landmarks'}:raise ValueError('Invalid reference observation')
        view=entry['view']
        if view not in cameras['views'] or view in seen or view not in ('front','back','left','right'):raise ValueError('Unknown/duplicate view')
        seen.add(view);reference=checked(entry['reference'],base);mask=checked(entry['mask'],base);assets.extend([reference,mask])
        with Image.open(verify(reference)) as image:
            if image.width!=image.height or not 16<=image.width<=2048:raise ValueError('References must be square 16–2048 images')
            size=image.width;preview=image.convert('RGB')
        with Image.open(verify(mask)) as image:
            if image.mode not in ('L','P') or image.size!=(size,size):raise ValueError('Mask must be same-size categorical L/P image')
            values=np.asarray(image)
            if any(int(n)!=0 and str(n) not in labels for n in np.unique(values)):raise ValueError('Mask contains undeclared categorical IDs')
            if not np.any(values):raise ValueError('Empty reference observation mask')
        result=fit(cameras['views'][view],size,entry['landmarks'],spec['policy'])
        draw=ImageDraw.Draw(preview)
        for point in result['landmarks']:
            x,y=point['reference_xy'];px,py=point['predicted_xy']
            draw.line([(x,y),(px,py)],fill='yellow',width=2)
            draw.ellipse((x-3,y-3,x+3,y+3),outline='lime',width=2)
            draw.ellipse((px-3,py-3,px+3,py+3),outline='red',width=2)
            if point['id'] in shared and not np.allclose(shared[point['id']],point['world_mm'],rtol=0,atol=1e-6):
                raise ValueError('Shared landmark ID has inconsistent world coordinates')
            shared[point['id']]=point['world_mm']
        preview.save(output/(view+'-landmarks.png'))
        result.update(view=view,reference=reference,mask=mask,image_size=[size,size],
                      observed_mask_pixels=int(np.count_nonzero(values)),unobserved_mask_pixels=int(np.count_nonzero(values==0)),
                      preview=artifact(output/(view+'-landmarks.png')))
        results.append(result)
    scales=[r['parameters']['scale_ratio'] for r in results]
    spread=float(max(scales)/min(scales)-1)
    common=set.intersection(*(set(p['id'] for p in r['landmarks']) for r in results))
    reasons=sorted(set(reason for r in results for reason in r['reasons']))
    if len(results)<2:reasons.append('single_view_only_cross_view_consistency_unchecked')
    if len(common)<2:reasons.append('insufficient_shared_landmarks_across_views')
    if spread>spec['policy']['multiview_scale_spread_fraction']:reasons.append('cross_view_scale_disagreement')
    for item in assets:verify(item)
    report={'schema':'3dp/registration/1','request':source,'geometry':geometry,'initial_cameras':cameras_artifact,
            'implementation':implementation,'versions':{'numpy':np.__version__,'scipy':scipy.__version__},
            'labels':labels,'annotation':annotation,'policy':spec['policy'],'views':results,
            'cross_view_scale_spread_fraction':spread,'shared_landmarks':sorted(common),
            'projection_eligible':not reasons,'decision':'calibrated_subset' if not reasons else 'do_not_project',
            'reasons':reasons,'scope':'Reviewed categorical pixels only; zero/unseen surfaces remain unobserved. Landmark agreement does not prove every boundary or shape quality.'}
    write_json(output/'registration.json',report)
    return report


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--request',type=Path,required=True);parser.add_argument('--output',type=Path,required=True)
    args=parser.parse_args()
    try:
        result=register(args.request,args.output)
        print(json.dumps({'schema':'3dp/1','command':'register-references','ok':True,
                          'report':artifact(args.output/'registration.json'),'decision':result['decision'],'reasons':result['reasons']}))
    except (Failure,OSError,ValueError,KeyError) as exc:
        print(json.dumps({'schema':'3dp/1','command':'register-references','ok':False,
                          'error':{'code':getattr(exc,'code','invalid_registration'),'message':str(exc)}}))
        raise SystemExit(getattr(exc,'exit_code',2))


if __name__=='__main__':main()
