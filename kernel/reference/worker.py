#!/usr/bin/env python3
"""Run one immutable reference-photo operation using the vendored print3d functions."""
from __future__ import annotations
import argparse
import copy
import hashlib
import html
import json
import math
import os
from pathlib import Path
import re
import sys
from dataclasses import asdict
from urllib.parse import quote, urlsplit

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'vendor/print3d-reference/src'))
MAX_INPUT = 64 * 1024 * 1024
MAX_RECORD = 4 * 1024 * 1024
SCHEMA = '3dp/reference/1'
NAME = re.compile(r'^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$')

class Failure(Exception):
    def __init__(self, code, message, exit_code=2):
        super().__init__(message)
        self.code, self.exit_code = code, exit_code

def digest(path):
    h = hashlib.sha256()
    with path.open('rb') as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b''):
            h.update(chunk)
    return h.hexdigest()

def file_input(value, label, cap=MAX_INPUT, base=None):
    if not isinstance(value, str) or not value:
        raise Failure('invalid_input', f'{label} must name a file')
    path = Path(value).expanduser()
    if base is not None and not path.is_absolute():path = base / path
    path = path.resolve(strict=True)
    if not path.is_file() or path.stat().st_size > cap:
        raise Failure('invalid_input', f'{label} must be a regular file no larger than {cap} bytes')
    return path

def finite(value, label, *, positive=False):
    if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value):
        raise Failure('invalid_input', f'{label} must be a finite number')
    if positive and value <= 0:
        raise Failure('invalid_input', f'{label} must be positive')
    return float(value)

def ident(value, label):
    if not isinstance(value, str) or not NAME.fullmatch(value):
        raise Failure('invalid_input', f'{label} must contain 1–64 letters, numbers, underscores or hyphens')
    return value

def point_list(value, count=None, *, minimum=None):
    if not isinstance(value, list) or (count is not None and len(value) != count) or (minimum is not None and len(value) < minimum) or len(value) > 10000:
        raise Failure('invalid_input', 'points have an invalid count')
    result = []
    for point in value:
        if not isinstance(point, list) or len(point) != 2:
            raise Failure('invalid_input', 'each point must be an [x, y] pair')
        result.append([finite(point[0], 'x'), finite(point[1], 'y')])
    return result

def image_points(points, image):
    width, height = image.size
    if any(x < 0 or y < 0 or x >= width or y >= height for x, y in points):
        raise Failure('invalid_input', f'points must lie inside the upright {width}x{height} image')

def read_json(path, label):
    p = file_input(str(path), label, MAX_RECORD)
    def bad_constant(value):
        raise ValueError(f'non-finite JSON number {value}')
    value = json.loads(p.read_text(encoding='utf-8'), parse_constant=bad_constant)
    if not isinstance(value, dict):
        raise Failure('invalid_input', f'{label} must contain a JSON object')
    return p, value

def run(request_path, parent_path, output, blender_path=None):
    from PIL import Image
    import warnings
    Image.MAX_IMAGE_PIXELS = 30_000_000
    warnings.simplefilter('error', Image.DecompressionBombWarning)
    from print3d import photo, spec as specs, likeness, dfm, printability, fits

    request_path, request = read_json(request_path, 'request')
    request_hash = digest(request_path)
    action = request.get('action')
    if action not in {'grid','scale','rectify','meet','measure','given','listing','listing_dimension','outline','unknown','compare','analyze','fits','model','slice_plan','handoff','inspect'}:
        raise Failure('invalid_input', 'unknown action; see docs/REFERENCE.md')
    state = {'views': {}, 'dims': {}, 'unknowns': []}
    sources = {}
    history = []
    parent = None
    if parent_path:
        parent_file, record = read_json(parent_path, 'input record')
        if record.get('schema') != SCHEMA or not isinstance(record.get('spec'), dict) or not isinstance(record.get('sources'), dict):
            raise Failure('invalid_input', 'input is not a 3dp/reference/1 record')
        state = copy.deepcopy(record['spec'])
        if not all(isinstance(state.get(k), v) for k, v in [('views',dict),('dims',dict),('unknowns',list)]):
            raise Failure('invalid_input', 'input record has invalid measurement fields')
        sources = dict(record['sources'])
        history = record.get('history', [])
        if not isinstance(history,list) or len(history)>255:
            raise Failure('invalid_input','reference history is invalid or exceeds 255 revisions')
        for entry in history:
            if not isinstance(entry,dict) or not isinstance(entry.get('record'),dict):
                raise Failure('invalid_input','reference history entry is malformed')
            previous=entry['record']
            try:path=file_input(previous['path'],'earlier record',MAX_RECORD)
            except (KeyError,OSError,Failure):raise Failure('artifact_changed','an earlier record is unavailable',5) from None
            if digest(path)!=previous.get('sha256'):raise Failure('artifact_changed',f'earlier record changed: {path}',5)
        for name, expected in sources.items():
            try:path = file_input(name, 'recorded source')
            except (OSError, Failure):raise Failure('artifact_changed', f'recorded source is unavailable: {name}', 5) from None
            if not isinstance(expected, str) or digest(path) != expected:
                raise Failure('artifact_changed', f'recorded source has changed: {path}', 5)
        for name,view in state['views'].items():
            ident(name,'view')
            if not isinstance(view, dict):raise Failure('invalid_input', 'invalid view')
            for key in ('photo', 'mask'):
                if key in view and str(Path(view[key]).resolve()) not in sources:
                    raise Failure('invalid_input', f'view {key} is not bound to a source hash')
        parent = {'path': str(parent_file), 'sha256': digest(parent_file)}
        history = [*history, {'operation':record.get('operation'),'record':parent,'artifacts':record.get('artifacts',[])}]
    def source(value, label):
        path = file_input(value, label, base=request_path.parent)
        current = digest(path)
        old = sources.get(str(path))
        if old is not None and old != current:
            raise Failure('artifact_changed', f'{label} changed: {path}', 5)
        sources[str(path)] = current
        return path
    def view_name():return ident(request.get('view'), 'view')
    def dim_name():return ident(request.get('name'), 'name')
    def photo_input():return source(request.get('photo'), 'photo')
    output = Path(output).expanduser().absolute()
    if output.exists() or output.is_symlink():raise Failure('output_exists', f'output already exists: {output}', 5)
    if not output.parent.is_dir():raise Failure('invalid_input', f'output parent is missing: {output.parent}')
    output.mkdir(mode=0o700)
    result = {}
    passed = True
    if action == 'grid':
        img = photo_input(); crop = request.get('crop'); step = request.get('step')
        if crop is not None:
            if not isinstance(crop, list) or len(crop) != 4:raise Failure('invalid_input', 'crop must be [x0,y0,x1,y1]')
            crop = tuple(finite(x, 'crop') for x in crop)
        if step is not None:
            if isinstance(step, bool) or not isinstance(step, int) or step < 1:raise Failure('invalid_input', 'step must be a positive integer')
        result = photo.grid(img, output / 'grid.png', crop=crop, step=step)
    elif action == 'scale':
        img=photo_input(); points=point_list(request.get('points'),2);image_points(points,photo.open_upright(img))
        ref=request.get('reference');
        if not isinstance(ref,(str,int,float)) or isinstance(ref,bool):raise Failure('invalid_input','reference must name a reference or a positive length')
        ref=str(ref);ref_mm,_=specs.reference_mm(state,ref);finite(ref_mm,'reference',positive=True)
        result=specs.set_scale(state,view_name(),img,ref,points,look=request.get('look'),up=request.get('up'))
        with Image.open(img) as original:
            state['views'][view_name()]['original_exif_orientation']=original.getexif().get(274,1)
    elif action == 'rectify':
        img=photo_input();corners=point_list(request.get('corners'),4);image_points(corners,photo.open_upright(img))
        size=request.get('size_mm');
        if not isinstance(size,list) or len(size)!=2:raise Failure('invalid_input','size_mm must be [width,height]')
        w,h=[finite(v,'size_mm',positive=True) for v in size];margin=0.25*max(w,h)
        if (w+2*margin)*(h+2*margin)*400>20_000_000:raise Failure('invalid_input','rectified image would exceed 20 megapixels')
        result=specs.rectify_view(state,view_name(),img,corners,(w,h),output/'rectified.png',look=request.get('look'),up=request.get('up'))
        with Image.open(img) as original:
            state['views'][view_name()]['original_exif_orientation']=original.getexif().get(274,1)
        source(str(output/'rectified.png'),'rectified photo')
    elif action == 'meet':
        a=point_list(request.get('edge_a'),2);b=point_list(request.get('edge_b'),2);result={'point':photo.meet(*a,*b)}
    elif action == 'measure':
        view=view_name();entry=state['views'].get(view,{})
        if 'photo' not in entry:raise Failure('invalid_input','view has no scaled photo')
        points=point_list(request.get('points'),2);image_points(points,photo.open_upright(Path(entry['photo'])))
        result=specs.measure_dim(state,dim_name(),view,points)
    elif action == 'given':
        result=specs.given_dim(state,dim_name(),finite(request.get('mm'),'mm',positive=True),request.get('source'),request.get('why'))
    elif action == 'listing':
        url=request.get('url');u=urlsplit(url) if isinstance(url,str) else None
        if not u or u.scheme not in ('http','https') or not u.hostname or u.username or u.password:
            raise Failure('invalid_input','listing URL must be an HTTP(S) URL without credentials')
        price=request.get('price')
        if price is not None and finite(price,'price') < 0:raise Failure('invalid_input','price cannot be negative')
        result=specs.set_listing(state,url,request.get('name'),price,request.get('currency'))
    elif action == 'listing_dimension':
        tol=request.get('tolerance_mm')
        if tol is not None and finite(tol,'tolerance_mm') < 0:raise Failure('invalid_input','tolerance cannot be negative')
        result=specs.listing_dim(state,dim_name(),finite(request.get('mm'),'mm',positive=True),request.get('quote'),tol)
    elif action == 'outline':
        view=view_name();points=request.get('points');mask=request.get('mask')
        if (points is None)==(mask is None):raise Failure('invalid_input','provide exactly one of points or mask')
        if points is not None:
            points=point_list(points,minimum=3);entry=state['views'].get(view,{})
            if 'photo' not in entry:raise Failure('invalid_input','view has no scaled photo')
            image_points(points,photo.open_upright(Path(entry['photo'])))
        else:mask=source(mask,'mask')
        result=specs.set_outline(state,view,points=points,mask=mask)
    elif action == 'unknown':
        text=request.get('text')
        if not isinstance(text,str) or not text.strip() or len(text)>4000:raise Failure('invalid_input','unknown must be nonempty text of at most 4000 characters')
        result={'unknowns':specs.add_unknown(state,text)}
    elif action == 'compare':
        mesh=source(request.get('mesh'),'mesh')
        thresholds=request.get('thresholds',{})
        if not isinstance(thresholds,dict) or set(thresholds)-{'warn','error'}:raise Failure('invalid_input','thresholds accepts warn and error only')
        warn=finite(thresholds.get('warn',0.90),'warn');error=finite(thresholds.get('error',0.80),'error')
        if not 0 <= error <= warn <= 1:raise Failure('invalid_input','thresholds must satisfy 0 <= error <= warn <= 1')
        likeness.IOU_WARN,likeness.IOU_ERROR=warn,error
        comparisons=likeness.check_likeness(mesh,state,output/'overlays')
        if not comparisons:raise Failure('invalid_input','add at least one scaled outline or mask before comparison')
        advice=[asdict(item) for item in likeness.likeness_advice(comparisons)]
        passed=not any(item['severity']=='error' for item in advice)
        result={'comparisons':comparisons,'advice':advice,'thresholds':{'warn':warn,'error':error},'passed':passed,'scope':'Heuristic 2D silhouette only; hidden geometry, fit, strength and physical print remain unverified.'}
    elif action == 'analyze':
        mesh=source(request.get('mesh'),'mesh');bed=request.get('bed_mm')
        if bed is not None:
            if not isinstance(bed,list) or len(bed)!=3:raise Failure('invalid_input','bed_mm must have three dimensions')
            bed=tuple(finite(x,'bed_mm',positive=True) for x in bed)
        report=dfm.check_mesh(mesh,bed_mm=bed);geometry=printability.analyze_mesh(mesh)
        sliced=None
        if request.get('gcode'):
            gcode=source(request['gcode'],'G-code')
            sliced=printability.analyze_slice(gcode)
        usable_slice = sliced if sliced is not None and not sliced['unresolved'] else None
        advice=[asdict(item) for item in printability.advise(geometry,usable_slice)]
        if sliced is not None and sliced['unresolved']:
            advice.append({'code':'slice_unresolved','severity':'warn','message':'G-code state is incomplete or unsupported; slice-derived advice was not applied.','fix':'Inspect the source G-code, units, extrusion mode and tool changes.','part':None})
        passed=report.ok
        result={'mesh':report.as_dict(),'geometry':geometry,'slice':sliced,'advice':advice,'passed':passed,'scope':'Heuristic mesh and G-code checks; no self-intersection or physical print qualification.'}
    elif action == 'fits':
        pairs=request.get('pairs');declared=request.get('declared');context=request.get('context');clearance=request.get('clearances')
        if not isinstance(pairs,list) or not isinstance(declared,list) or not isinstance(context,dict) or not isinstance(clearance,dict):raise Failure('invalid_input','fits requires pairs, declared, context and explicit clearances')
        if any(not context.get(k) for k in ('printer','material','process')):raise Failure('invalid_input','fit context must name printer, material and process')
        finite(context.get('nozzle_mm'),'nozzle_mm',positive=True)
        if set(clearance)!=set(fits.KINDS):raise Failure('invalid_input','provide all four explicit fit clearances')
        values={k:finite(v,k) for k,v in clearance.items()}
        if any(v<0 or v>1 for v in values.values()) or [values[k] for k in fits.KINDS]!=sorted(values.values()):raise Failure('invalid_input','fit clearances must increase from press to free and lie within 0–1 mm')
        calibrated=request.get('calibrated',False)
        if not isinstance(calibrated,bool):raise Failure('invalid_input','calibrated must be a boolean')
        evidence=None
        if calibrated:
            path=source(request.get('evidence'),'calibration evidence')
            evidence={'path':str(path),'sha256':sources[str(path)]}
        pairs=copy.deepcopy(pairs)
        notes=fits.fit_advice(pairs,declared,values)
        result={'pairs':pairs,'advice':[asdict(item) for item in notes],'context':context,'clearances':values,'calibrated':calibrated,'evidence':evidence,'scope':'Calibration is a user assertion, not independently verified. Geometry-based fit advice does not establish physical fit.'}
        passed=not any(item.severity=='error' for item in notes)
    elif action == 'model':
        from print3d import blender
        script=source(request.get('script'),'model script')
        if not blender_path:raise Failure('environment_unavailable','configure Blender or pass --blender',3)
        binary=file_input(blender_path,'Blender executable',cap=4*1024*1024*1024)
        params=request.get('params',{})
        if not isinstance(params,dict):raise Failure('invalid_input','params must be an object')
        params=copy.deepcopy(params);params['dims']=specs.model_dims(state)
        # The script is explicit user-provided code; bounded resources are not a security sandbox.
        result=blender.run_model_script(script,output/'model.stl',params=params,blender=binary)
        result['scope']='Generated script ran with the user’s permissions; physical fit and printability remain unverified.'
    elif action == 'slice_plan':
        route=request.get('route');group=ident(request.get('object'),'object')
        if route not in ('qidi','prusa'):raise Failure('invalid_input','route must be qidi or prusa')
        model=None
        for entry in reversed(history):
            if entry.get('operation')=='model':
                _,model=read_json(entry['record']['path'],'model record');break
        if model is None:raise Failure('invalid_input','slice_plan requires a previous model record')
        produced=model.get('result',{});objects=produced.get('objects',[]);parts=produced.get('parts',[])
        selected=next((item for item in objects if item.get('name')==group),None)
        if not selected:raise Failure('invalid_input',f'no generated object named {group}')
        members=[item for item in parts if item.get('name') in selected['parts']]
        colors={item.get('color') for item in members}
        if len(colors)>1:
            raise Failure('unsupported_color_mapping','A fused multi-color object needs a supported explicitly mapped 3MF; the reference adapter exports STL only. Use the existing QIDI 3MF workflow.',2)
        model_path=source(selected['stl'],'selected print object')
        artifacts={item.get('path'):item.get('sha256') for item in model.get('artifacts',[])}
        if artifacts.get(str(model_path))!=digest(model_path):raise Failure('artifact_changed','generated print object changed',5)
        result={'route':route,'model':str(model_path),'sha256':digest(model_path),'object':group,'parts':members,
                'plate':selected.get('plate'),'scope':'Single-color STL handoff. Select appropriate existing slicer profiles and review the resulting slice; this does not authorize a print.'}
    elif action == 'handoff':
        artifacts=[]
        for entry in history:
            for item in entry.get('artifacts',[]):
                if not isinstance(item,dict) or 'path' not in item or 'sha256' not in item:
                    raise Failure('invalid_input','recorded artifact is malformed')
                try:path=file_input(item['path'],'recorded artifact')
                except (OSError,Failure):raise Failure('artifact_changed','a handoff artifact is unavailable',5) from None
                if digest(path)!=item['sha256']:raise Failure('artifact_changed',f'handoff artifact changed: {path}',5)
                artifacts.append(item)
        slice_info=None
        if request.get('slice_summary'):
            summary_path=source(request['slice_summary'],'slice summary');_,summary=read_json(summary_path,'slice summary')
            if summary.get('schema')!='3dp/slice-bundle/1' or summary.get('route') not in ('qidi_studio','prusaslicer'):
                raise Failure('invalid_input','slice_summary must be an existing 3dp slice bundle')
            prior_hashes={item['sha256'] for item in artifacts} | set(sources.values())
            model_info=summary.get('source_model',{});gcode_info=summary.get('gcode',{})
            if not isinstance(model_info,dict) or not isinstance(gcode_info,dict):raise Failure('invalid_input','slice bundle has invalid artifact entries')
            model_path=source(str((summary_path.parent / model_info.get('path','')).resolve()),'slice model')
            gcode_path=source(str((summary_path.parent / gcode_info.get('path','')).resolve()),'slice G-code')
            if digest(model_path)!=model_info.get('sha256') or digest(gcode_path)!=gcode_info.get('sha256'):
                raise Failure('artifact_changed','slice bundle artifact changed',5)
            if model_info['sha256'] not in prior_hashes:raise Failure('invalid_input','slice model is not part of reference history')
            record_path=source(str(summary_path.parent/'slice-record.json'),'slice record')
            _,slice_record=read_json(record_path,'slice record')
            if (slice_record.get('schema')!='3dp/1' or slice_record.get('command')!='slice' or not slice_record.get('ok')
                or slice_record.get('route')!=summary['route'] or slice_record.get('model',{}).get('sha256')!=model_info['sha256']
                or slice_record.get('summary',{}).get('sha256')!=digest(summary_path)):
                raise Failure('invalid_input','slice record does not bind this summary and model')
            profile={k:slice_record.get(k) for k in ('config','process','filaments_requested','machine','filament_ids') if k in slice_record}
            kernel=slice_record.get('kernel',{})
            if (summary['route']=='prusaslicer' and 'config' not in profile and isinstance(kernel,dict)
                and Path(kernel.get('script','')).name=='slice-q2-prusa.sh' and len(kernel.get('argv',[]))==2):
                profile={'config':'prusa/q2-0.4-pla.ini','evidence':'Inferred kernel default; the slice record did not bind the profile file hash.'}
            slice_info={'route':summary['route'],'summary':str(summary_path),'record':str(record_path),'model':str(model_path),
                        'gcode':str(gcode_path),'profile':profile}
        result={'dimensions':state['dims'],'unknowns':state['unknowns'],'views':list(state['views']),
                'sources':sources,'artifacts':artifacts,'slice':slice_info,'scope':'Review source evidence, assumptions, model and slice before printing.'}
        def link(path):
            return quote(os.path.relpath(path,output),safe='/')
        rows=''.join('<tr><th>'+html.escape(str(name))+'</th><td>'+html.escape(json.dumps(value,ensure_ascii=False))+'</td></tr>' for name,value in state['dims'].items())
        unknowns=''.join('<li>'+html.escape(str(item))+'</li>' for item in state['unknowns']) or '<li>None recorded; this does not establish that nothing is unknown.</li>'
        files=''.join('<li><a href="'+link(item['path'])+'">'+html.escape(item['path'])+'</a>'+
                      ('<br><img alt="Reference comparison" loading="lazy" style="max-width:480px" src="'+link(item['path'])+'">' if Path(item['path']).suffix.lower()=='.png' else '')+'</li>' for item in artifacts)
        evidence=''.join('<li><a href="'+link(path)+'">'+html.escape(path)+'</a></li>' for path in sources)
        page=('<!doctype html><meta charset="utf-8"><title>3dp reference handoff</title>'
              '<style>body{font:16px system-ui;max-width:70rem;margin:2rem auto;padding:0 1rem}th{text-align:left;padding-right:1rem}pre{white-space:pre-wrap;overflow-wrap:anywhere}</style>'
              '<h1>Reference handoff</h1><p>2D evidence does not prove physical fit or print success. Review the exact slice and existing print gate.</p>'
              '<h2>Dimensions and sources</h2><table>'+rows+'</table><h2>Unknowns</h2><ul>'+unknowns+'</ul>'
              '<h2>Generated artifacts and overlays</h2><ul>'+files+'</ul><h2>Source evidence</h2><ul>'+evidence+'</ul>'
              '<h2>Slice and profile</h2><pre>'+html.escape(json.dumps(slice_info,indent=2,ensure_ascii=False))+'</pre>'
              '<details><summary>Machine-readable handoff</summary><pre>'+html.escape(json.dumps(result,indent=2,ensure_ascii=False))+'</pre></details>')
        (output/'handoff.html').write_text(page,encoding='utf-8')
        result['handoff']=str(output/'handoff.html')
    elif action == 'inspect':
        result={'dimensions':state['dims'],'views':list(state['views']),'unknowns':state['unknowns'],'listing':state.get('listing')}
    for name, expected in sources.items():
        if digest(Path(name)) != expected:raise Failure('artifact_changed', f'source changed during processing: {name}',5)
    if digest(request_path)!=request_hash:raise Failure('artifact_changed','request changed during processing',5)
    if parent and digest(Path(parent['path']))!=parent['sha256']:raise Failure('artifact_changed','input record changed during processing',5)
    artifacts=[]
    for path in sorted(output.rglob('*')):
        if path.is_symlink():raise Failure('invalid_input','output contains a symlink')
        if path.is_file():artifacts.append({'path':str(path),'sha256':digest(path),'bytes':path.stat().st_size})
    record={'schema':SCHEMA,'operation':action,'parent':parent,'history':history,'request':{'path':str(request_path),'sha256':request_hash},'spec':state,'sources':sources,'result':result,'artifacts':artifacts}
    path=output/'reference.json'
    with path.open('x',encoding='utf-8') as f:json.dump(record,f,indent=2,ensure_ascii=False,allow_nan=False);f.write('\n')
    return {'record':{'path':str(path),'sha256':digest(path)},'output':str(output),'result':result,'artifacts':artifacts,'passed':passed}

def main():
    parser=argparse.ArgumentParser();parser.add_argument('--request',required=True);parser.add_argument('--output',required=True);parser.add_argument('--response',required=True);parser.add_argument('--input');parser.add_argument('--blender')
    a=parser.parse_args()
    try:
        payload=run(a.request,a.input,a.output,a.blender)
        result={'ok':True,'payload':payload}
    except ModuleNotFoundError as e:
        result={'ok':False,'code':'environment_unavailable','message':f'Missing Python dependency: {e.name}. Install the reference requirements in the selected interpreter.','exit_code':3}
    except Failure as e:
        result={'ok':False,'code':e.code,'message':str(e),'exit_code':e.exit_code}
    except (OSError,ValueError,KeyError,TypeError,ArithmeticError) as e:
        result={'ok':False,'code':'invalid_input','message':str(e),'exit_code':2}
    except Exception as e:
        result={'ok':False,'code':'engine_failed','message':f'{type(e).__name__}: {e}','exit_code':4}
    if not result['ok'] and Path(a.output).is_dir():result['output']=str(Path(a.output).absolute())
    with open(a.response,'x',encoding='utf-8') as f:json.dump(result,f,ensure_ascii=False,allow_nan=False)
    return 0
if __name__=='__main__':raise SystemExit(main())
