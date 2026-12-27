"""Register explicit, verified inputs for repeatable mesh comparisons; no engine runs."""
import argparse
import hashlib
import json
import math
from pathlib import Path
import re
import subprocess
import sys

from kernel.shared.evidence import Failure, artifact, digest, verify, write_json

ROOT = Path(__file__).resolve().parents[2]

MAX_MANIFEST_BYTES = 8 * 1024 * 1024
VIEWS = {'front', 'back', 'left', 'right'}


def document(path):
    path = Path(path).resolve()
    if path.stat().st_size > MAX_MANIFEST_BYTES:
        raise Failure('manifest_limit', f'Manifest exceeds 8 MiB: {path}', 2)
    descriptor = artifact(path)
    try:
        data = json.loads(path.read_text(encoding='utf-8'))
    except (json.JSONDecodeError, UnicodeError) as exc:
        raise Failure('manifest_json', f'Invalid manifest {path}: {exc}', 2) from exc
    if not isinstance(data, dict):
        raise Failure('manifest_schema', f'Expected an object in {path}', 2)
    verify(descriptor)
    return data, descriptor


def native_recipe(path):
    """Use the Rust recipe contract for image-analysis qualification."""
    executable = ROOT / ('3dp.cmd' if sys.platform == 'win32' else '3dp')
    try:
        result = subprocess.run([str(executable), 'recipe-validate', str(path), '--json'],
                                cwd=ROOT, capture_output=True, text=True, timeout=120)
        response = json.loads(result.stdout)
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise Failure('environment_unavailable', f'Cannot run Rust recipe validation: {exc}', 3) from exc
    except json.JSONDecodeError as exc:
        raise Failure('invalid_output', f'Rust recipe validation emitted invalid JSON: {exc}', 4) from exc
    if not isinstance(response, dict):
        raise Failure('invalid_output', 'Rust recipe validation emitted no JSON envelope', 4)
    if result.returncode or response.get('ok') is not True:
        error = response.get('error') or {}
        raise Failure(error.get('code', 'invalid_recipe'),
                      error.get('message', 'Rust recipe validation failed'),
                      result.returncode or 2)
    if not isinstance(response.get('recipe'), dict) or not isinstance(response.get('source'), dict):
        raise Failure('invalid_output', 'Rust recipe validation omitted recipe or source', 4)
    return response['recipe'], response['source']


def checked(item, base):
    if (not isinstance(item, dict) or not isinstance(item.get('path'), str)
            or not isinstance(item.get('sha256'), str)
            or not re.fullmatch(r'[0-9a-f]{64}', item['sha256'])):
        raise Failure('artifact_schema', f'Expected path and SHA-256 in {base}: {item!r}', 2)
    path = Path(item['path'])
    if not path.is_absolute():
        path = base / path
    result = {'path': str(path.resolve()), 'sha256': item['sha256']}
    verify(result)
    return result


def references(entries, base, sides, physical_frame_known):
    if not isinstance(entries, list) or len(entries) > 4:
        raise Failure('reference_schema', f'Expected at most four references in {base}', 2)
    result = []
    seen = set()
    directions = {'front': '-Y', 'back': '+Y', 'left': '-X', 'right': '+X'}
    if sides == 'anatomical':
        directions.update(left='+X', right='-X')
    for entry in entries:
        view = entry.get('view') if isinstance(entry, dict) else None
        if view not in VIEWS or view in seen:
            raise Failure('reference_view', f'Invalid or repeated view {view!r} in {base}', 2)
        seen.add(view)
        result.append({'view': view, 'artifact': checked(entry, base),
                       'camera_direction': directions[view] if physical_frame_known and sides in
                       {'anatomical', 'camera'} else None})
    return result


def generation(path):
    data, manifest = document(path)
    base = Path(manifest['path']).parent
    if data.get('schema') != '3dp/1' or data.get('command') != 'generate' or data.get('ok') is not True:
        raise Failure('generation_state', f'Expected a completed generation: {path}', 2)
    outputs = data.get('outputs')
    if not isinstance(outputs, list) or not 1 <= len(outputs) <= 16:
        raise Failure('generation_outputs', f'Expected 1–16 named output artifacts: {path}', 2)
    roles = {}
    for output in outputs:
        item = checked(output, base)
        name = Path(item['path']).name
        role = next((r for r in ['geometry', 'vertexcolour', 'textured'] if name.startswith(r+'_')), None)
        if role is None or role in roles or Path(item['path']).suffix.lower() != '.glb':
            raise Failure('generation_outputs', f'Unknown or repeated output role: {item["path"]}', 2)
        roles[role] = item
    if 'geometry' not in roles:
        raise Failure('generation_outputs', f'Missing geometry export: {path}', 2)
    provenance_keys = ['workflow_sha256', 'declared_pack_manifest_sha256', 'adapter_sha256',
                       'quality', 'seed', 'view_frame', 'mesh_policy', 'colour_mode', 'reference_sides',
                       'model_revision', 'node_revision', 'source_revision']
    return {'kind': 'generation', 'manifest': manifest, 'geometry': roles['geometry'],
            'colour_sources': {k: v for k, v in roles.items() if k != 'geometry'},
            'frame': {'file': 'gltf-y-up', 'imported': 'blender-z-up', 'units': 'model',
                      'source_to_prepared': None},
            'references': references(data.get('inputs'), base, data.get('reference_sides'),
                                     data.get('view_frame') == 'print'),
            'provenance': {key: data.get(key) for key in provenance_keys},
            'unknowns': [key for key in provenance_keys if data.get(key) is None]}


def matrix(value, path):
    if (not isinstance(value, list) or len(value) != 4 or
            any(not isinstance(row, list) or len(row) != 4 for row in value) or
            any(isinstance(v, bool) or not isinstance(v, (int, float)) or not math.isfinite(v)
                for row in value for v in row) or value[3] != [0, 0, 0, 1]):
        raise Failure('source_transform', f'Expected a finite affine 4×4 source matrix: {path}', 2)
    a, b, c = value[:3]
    det = a[0]*(b[1]*c[2]-b[2]*c[1])-a[1]*(b[0]*c[2]-b[2]*c[0])+a[2]*(b[0]*c[1]-b[1]*c[0])
    if not math.isfinite(det) or det == 0:
        raise Failure('source_transform', f'Singular source matrix: {path}', 2)
    return value


def candidate(job, attempt_id):
    root = Path(job).resolve()
    if not re.fullmatch(r'[0-9]{4,}-[a-zA-Z0-9_-]+', attempt_id):
        raise Failure('candidate_id', 'Supply an explicit attempt ID such as 0006-repair.', 2)
    spec, job_file = document(root/'job.json')
    if spec.get('schema') != '3dp/job/1' or spec.get('units') != 'mm' or spec.get('up') != 'Z':
        raise Failure('job_frame', f'Expected a millimetre Z-up v1 job: {root}', 2)
    record, record_file = document(root/'attempts'/attempt_id/'result.json')
    if record.get('attempt') != attempt_id or record.get('state') not in {'completed', 'needs_attention'}:
        raise Failure('candidate_state', f'Attempt is not a retained geometry result: {record_file["path"]}', 2)
    bound_job = checked(record.get('job_spec'), Path(record_file['path']).parent)
    if bound_job != job_file:
        raise Failure('job_binding', f'Attempt does not bind this job.json: {record_file["path"]}', 5)
    data = record.get('candidate')
    if not isinstance(data, dict):
        raise Failure('candidate_state', f'No geometry candidate in {record_file["path"]}', 2)
    geometry = checked(data.get('mesh'), root)
    if Path(geometry['path']).suffix.lower() != '.stl':
        raise Failure('candidate_frame', f'Expected prepared Z-up STL: {geometry["path"]}', 2)
    refs = spec.get('references')
    if not isinstance(refs, dict) or any(not isinstance(v, dict) for v in refs.values()):
        raise Failure('reference_schema', f'Invalid reference map in {root}/job.json', 2)
    return {'kind': 'candidate', 'job': job_file, 'manifest': record_file,
            'requested_attempt': attempt_id, 'candidate_id': data.get('id'),
            'geometry': geometry,
            'source_geometry': checked(spec.get('source'), root),
            'colour_sources': {'job_source': checked(spec.get('colour_source'), root)},
            'frame': {'file': 'stl-z-up', 'imported': 'blender-z-up', 'units': 'mm',
                      'source_to_prepared': matrix(data.get('source_matrix'), record_file['path']),
                      'matrix_scope': 'imported source Blender Z-up coordinates to prepared millimetres'},
            'references': references([dict(v, view=k) for k, v in refs.items()], root,
                                     spec.get('reference_sides'), True),
            'requested_height_mm': spec.get('height_mm'),
            'checks_passed': data.get('checks_passed'),
            'generation_provenance': checked(spec['generation'], root) if spec.get('generation') else None}


def source_identity(root=ROOT):
    """Execution revision, separate from the historical generation's declared provenance."""
    def git(*args):
        result = subprocess.run(['git', '-C', str(root), *args], capture_output=True, timeout=30, check=False)
        if result.stderr:
            print(result.stderr.decode(errors='replace'), file=sys.stderr, end='')
        result.check_returncode()
        return result.stdout
    try:
        head = git('rev-parse', 'HEAD').decode().strip()
        diff = git('diff', '--no-ext-diff', '--no-textconv', '--binary', 'HEAD')
        untracked = {}
        for name in git('ls-files', '--others', '--exclude-standard', '-z').decode().split('\0'):
            if name and (name == '3dp' or name.split('/')[0] in {'rust-port', 'kernel', 'packs', 'profiles', 'tests'}):
                untracked[name] = digest(root/name)
        return {'head': head, 'tracked_diff_sha256': hashlib.sha256(diff).hexdigest(),
                'untracked_source_sha256': untracked, 'scope': 'current execution code, not generation revision'}
    except subprocess.CalledProcessError as exc:
        raise Failure('source_identity', f'Cannot record source revision: {exc.stderr.decode().strip()}', 3) from exc


def register(output, generations=(), candidates=()):
    if not 1 <= len(generations) + len(candidates) <= 32:
        raise Failure('evaluation_limit', 'Register 1–32 explicitly named input sets.', 2)
    output = Path(output).resolve()
    if output.exists():
        raise Failure('evaluation_exists', f'Refusing to replace evaluation directory: {output}', 5)
    sources = [generation(path) for path in generations]
    sources.extend(candidate(job, attempt_id) for job, attempt_id in candidates)
    keys = [(s['kind'], s['manifest']['path']) for s in sources]
    if len(keys) != len(set(keys)):
        raise Failure('duplicate_input', 'An input set was selected more than once.', 2)
    data = {'schema': '3dp/evaluation-inputs/1', 'sources': sources,
            'execution_source': source_identity(),
            'scope': 'Verified input registration only; no mesh, correspondence or quality approval'}
    output.mkdir(parents=False, exist_ok=False)
    write_json(output/'inputs.json', data)
    return artifact(output/'inputs.json')


def parse_palette(value):
    if not isinstance(value, str):
        raise argparse.ArgumentTypeError('Palette must be text')
    entries = value.split(',')
    if not 1 <= len(entries) <= 8 or any(not re.fullmatch(r'[a-z][a-z0-9_-]*:#[0-9A-Fa-f]{6}', entry)
                                           for entry in entries):
        raise argparse.ArgumentTypeError('Use 1–8 entries: name:#RRGGBB,name:#RRGGBB')
    if len({entry.split(':')[0] for entry in entries}) != len(entries):
        raise argparse.ArgumentTypeError('Palette names must be unique')
    return value


def colour_experiment_inputs(path):
    """Validate selection before invoking an engine or creating an output directory."""
    spec,binding=document(path)
    if spec.get('schema')!='3dp/colour-experiment/1':
        raise Failure('experiment_schema','Expected 3dp/colour-experiment/1.',2)
    registration=checked(spec.get('registered_inputs'),Path(binding['path']).parent)
    inputs,_=document(verify(registration))
    if inputs.get('schema')!='3dp/evaluation-inputs/1':
        raise Failure('experiment_inputs','Expected registered evaluation inputs.',2)
    selected=[s for s in inputs.get('sources',[]) if s.get('kind')=='candidate'
              and s.get('manifest',{}).get('sha256')==spec.get('candidate_manifest_sha256')]
    if len(selected)!=1: raise Failure('experiment_candidate','Select exactly one registered candidate manifest hash.',2)
    registered=selected[0]
    fresh=candidate(Path(verify(registered['job'])).parent,registered['requested_attempt'])
    if fresh['manifest']!=registered['manifest'] or fresh['geometry']!=registered['geometry']:
        raise Failure('experiment_changed','Registered candidate changed.',5)
    job,_=document(verify(fresh['job']))
    if not job.get('generation'): raise Failure('experiment_generation','Candidate needs a retained generation.',2)
    generated=generation(verify(job['generation']))
    if not any(s.get('kind')=='generation' and s.get('manifest',{}).get('sha256')==generated['manifest']['sha256']
               for s in inputs.get('sources',[])):
        raise Failure('experiment_generation','Generation must also be registered explicitly.',2)
    from .operations import colour_source
    record,_=document(verify(fresh['manifest']));target=record['candidate']
    for variant in ('vertexcolour','textured'): colour_source(job,target,variant=variant)
    try:
        selected_palette=parse_palette(spec.get('palette',job['palette']))
    except (argparse.ArgumentTypeError,AttributeError) as exc:
        raise Failure('experiment_palette',str(exc),2) from exc
    if len(selected_palette.split(','))<2: raise Failure('experiment_palette','Use at least two colours for this comparison.',2)
    return spec,binding,registration,job,target,selected_palette


def colour_experiment(path,output):
    from . import operations,review
    from .runtime import python,run_engine,require_engine
    spec,binding,registration,job,target,palette=colour_experiment_inputs(path)
    execution_source=source_identity()
    output=Path(output).resolve()
    if output.exists(): raise Failure('experiment_exists','Use a new experiment directory.',5)
    output.mkdir(parents=False,exist_ok=False)
    write_json(output/'input.json',spec)
    write_json(output/'source-to-mm.json',target['source_matrix'])
    transform=artifact(output/'source-to-mm.json')
    fitted=review.render(target['mesh'],output,'geometry',[],lighting='flat')
    variants={}
    for variant,mode in [('vertexcolour','vertex'),('textured','texture')]:
        directory=output/variant;directory.mkdir()
        result=operations.colours(job,target,directory,palette,[],source_variant=variant)
        appearance=review.render(result['source'],directory,'source',[],mode,fitted['cameras'],
                                 lighting='flat',transform=transform)
        final=review.render(result['glb'],directory,'final',[],'material',fitted['cameras'],lighting='flat')
        variants[variant]={'colours':result,'source_render':appearance,'final_render':final}
    a,b=[variants[v]['final_render'] for v in ('vertexcolour','textured')]
    comparison={'schema':'3dp/comparison/1','views':review.VIEWS,
                'reference':a['images'],'candidate':b['images'],
                'reference_render':a['sidecar'],'candidate_render':b['sidecar'],'crops':spec.get('crops',{})}
    write_json(output/'comparison-input.json',comparison)
    result=run_engine(['env','PYTHONPATH='+str(ROOT),python(),'-m','kernel.analysis.comparison',
                       '--manifest',output/'comparison-input.json','--output',output/'comparison'],
                       output,'compare',timeout=60,memory_gib=3)
    require_engine(result)
    data={'schema':'3dp/colour-experiment-result/1','input':binding,'registered_inputs':registration,
          'target':target['mesh'],'palette':palette,'source_to_mm':transform,'cameras':fitted['cameras'],
          'variants':variants,'comparison':artifact(output/'comparison/metrics.json'),
          'page':artifact(output/'comparison/review.html'),'decision':None,
          'correction_effort':{'automated_edits':0,'manual_edits':0},
          'scope':'Fixed-target source-route comparison; human/agent boundary review required. No automatic approval.',
          'execution_source':execution_source}
    write_json(output/'experiment.json',data)
    return artifact(output/'experiment.json')


def geometry_experiment_inputs(path):
    spec,binding=document(path)
    if spec.get('schema')!='3dp/geometry-experiment/1':
        raise Failure('experiment_schema','Expected 3dp/geometry-experiment/1.',2)
    registration=checked(spec.get('registered_inputs'),Path(binding['path']).parent)
    inputs,_=document(verify(registration))
    if inputs.get('schema')!='3dp/evaluation-inputs/1':
        raise Failure('experiment_inputs','Expected registered evaluation inputs.',2)
    selected=[]
    for key in ('source_manifest_sha256','baseline_manifest_sha256'):
        found=[s for s in inputs.get('sources',[]) if s.get('kind')=='candidate'
               and s.get('manifest',{}).get('sha256')==spec.get(key)]
        if len(found)!=1: raise Failure('experiment_candidate','Select one registered '+key,2)
        old=found[0]
        fresh=candidate(Path(verify(old['job'])).parent,old['requested_attempt'])
        if fresh['manifest']!=old['manifest'] or fresh['geometry']!=old['geometry']:
            raise Failure('experiment_changed','Registered candidate changed.',5)
        record,_=document(verify(fresh['manifest']))
        selected.append((fresh,record['candidate']))
    if selected[0][0]['job']!=selected[1][0]['job']:
        raise Failure('experiment_frame','Source and baseline must belong to the same physical job.',2)
    variants=spec.get('variants',[])
    if not isinstance(variants,list) or len(variants)>3:
        raise Failure('experiment_limit','Use at most three explicit repair variants.',2)
    allowed={'name','dilation','smooth','pitch','remesh','closing_steps','fill_enclosed','components','floor_mm','rescale_input'}
    names={'preserved','baseline','source'}
    for variant in variants:
        if not isinstance(variant,dict) or set(variant)-allowed:
            raise Failure('experiment_variant','Unknown repair variant fields.',2)
        name=variant.get('name','')
        if not re.fullmatch(r'[a-z][a-z0-9-]{0,39}',name) or name in names:
            raise Failure('experiment_variant','Use unique short lowercase variant names.',2)
        names.add(name)
        for key in ('dilation','smooth','pitch'):
            value=variant.get(key)
            if type(value) not in (float,int) or not math.isfinite(value) or value<0 or (key=='pitch' and value==0):
                raise Failure('experiment_variant','Supply finite dilation/smooth >=0 and pitch >0.',2)
        remesh=variant.get('remesh')
        if remesh is not None and (type(remesh) not in (float,int) or not math.isfinite(remesh) or remesh<=0):
            raise Failure('experiment_variant','Remesh must be null or a positive finite pitch.',2)
        if remesh and variant.get('fill_enclosed') is not True:
            raise Failure('experiment_variant','Remesh requires explicit fill_enclosed.',2)
        if type(variant.get('closing_steps',0))!=int or not 0<=variant.get('closing_steps',0)<=16:
            raise Failure('experiment_variant','Closing steps must be an integer 0..16.',2)
        if variant.get('components','preserve') not in ('preserve','largest'):
            raise Failure('experiment_variant','Invalid component policy.',2)
        for key in ('fill_enclosed','rescale_input'):
            if type(variant.get(key,False))!=bool: raise Failure('experiment_variant',key+' must be Boolean.',2)
        floor=variant.get('floor_mm',0)
        if type(floor) not in (float,int) or not math.isfinite(floor) or not 0<=floor<selected[0][0]['requested_height_mm']:
            raise Failure('experiment_variant','Floor cut must be finite and below requested height.',2)
    return spec,binding,registration,selected


def geometry_experiment(path,output):
    from . import operations,review
    from .runtime import python,blender,run_engine,require_engine
    spec,binding,registration,selected=geometry_experiment_inputs(path)
    source,baseline=[entry[1] for entry in selected]
    height=selected[0][0]['requested_height_mm']
    execution_source=source_identity()
    output=Path(output).resolve()
    if output.exists(): raise Failure('experiment_exists','Use a new experiment directory.',5)
    output.mkdir(parents=False,exist_ok=False)
    write_json(output/'input.json',spec)
    candidates={'preserved':source,'baseline':baseline};failures={}
    for variant in spec.get('variants',[]):
        name=variant['name'];directory=output/name;directory.mkdir()
        parameters={k:v for k,v in variant.items() if k!='name'}
        parameters.setdefault('remesh',None)
        try:
            candidates[name]=operations.repair(source,height,directory,name,**parameters)
        except Failure as exc:
            failures[name]={'code':exc.code,'message':str(exc),'directory':str(directory)}
            # Known output names only. A failed inspection never becomes a passed candidate.
            for filename in ('prepared.stl','surface.stl'):
                mesh=directory/'repair'/filename
                if mesh.exists():
                    candidates[name]={'id':name,'mesh':artifact(mesh),'checks_passed':False,
                                      'summary':{'inspection_failure':failures[name]}}
                    break
    fitted=review.render(source['mesh'],output,'source',[],lighting='studio')
    results={}
    for name,candidate_data in candidates.items():
        directory=output/name;directory.mkdir(exist_ok=True)
        entry={'candidate':candidate_data,'state':'retained','failure':failures.get(name)}
        try:
            distance=directory/'surface-distance.json'
            result=run_engine(blender('kernel/blender/compare_surface.py','--source',verify(source['mesh']),
                '--candidate',verify(candidate_data['mesh']),'--report',distance),directory,'surface-distance',timeout=90,memory_gib=4)
            require_engine(result)
            data,_=document(distance)
            if data['source_sha256']!=source['mesh']['sha256'] or data['candidate_sha256']!=candidate_data['mesh']['sha256']:
                raise Failure('comparison_binding','Surface distance result does not bind both meshes.',5)
            entry['surface_distance']=artifact(distance)
            rendered=review.render(candidate_data['mesh'],directory,'render',[],cameras=fitted['cameras'])
            entry['render']=rendered
            comparison={'schema':'3dp/comparison/1','views':review.VIEWS,
                'reference':fitted['images'],'candidate':rendered['images'],
                'reference_render':fitted['sidecar'],'candidate_render':rendered['sidecar'],'crops':spec.get('crops',{})}
            write_json(directory/'comparison-input.json',comparison)
            result=run_engine(['env','PYTHONPATH='+str(ROOT),python(),'-m','kernel.analysis.comparison',
                '--manifest',directory/'comparison-input.json','--output',directory/'comparison'],
                directory,'compare',timeout=60,memory_gib=3)
            require_engine(result)
            entry['comparison']=artifact(directory/'comparison/metrics.json')
            entry['page']=artifact(directory/'comparison/review.html')
        except Failure as exc:
            entry['state']='comparison_incomplete';entry['comparison_failure']={'code':exc.code,'message':str(exc)}
        results[name]=entry
    data={'schema':'3dp/geometry-experiment-result/1','input':binding,'registered_inputs':registration,
          'source':source['mesh'],'variants':results,'failures':failures,'decision':None,
          'execution_source':execution_source,'scope':'Bounded route comparison; sampled distances and current checks do not certify likeness or every feature.'}
    write_json(output/'experiment.json',data)
    return artifact(output/'experiment.json')


def qualify_route(route,geometry,required_features,required_views,base):
    """Bind a reviewed colour version; numeric/source success is not visual acceptance."""
    from . import jobs
    if not isinstance(route,dict) or set(route)!={'id','method','colours','render','reviews','registration'}:
        raise Failure('colour_route','Route needs id, method, colours, render, reviews and registration.',2)
    if not isinstance(route['id'],str) or not re.fullmatch(r'[a-z][a-z0-9_-]{0,63}',route['id']):
        raise Failure('colour_route','Invalid route ID.',2)
    if route['method'] not in ('generated_source','named_edits','reference_projection'):
        raise Failure('colour_route','Unknown route method.',2)
    colours_item=checked(route['colours'],base);colours,_=document(verify(colours_item))
    if colours.get('mesh_sha256')!=geometry['sha256']:raise Failure('colour_binding','Colour version belongs to a different target.',5)
    jobs.verify_dependencies(colours)
    report,_=document(verify(colours['report']))
    if report.get('geometry_sha256')!=geometry['sha256'] or report.get('geometry_changed') is not False:
        raise Failure('colour_binding','Colour report must bind unchanged target geometry.',5)
    registry=report.get('region_registry')
    if not isinstance(registry,dict) or registry.get('schema')!='3dp/regions/1':raise Failure('colour_registry','Named region registry is required.',2)
    unresolved=report.get('unresolved_region_faces')
    if type(unresolved) is not int or unresolved<0:raise Failure('colour_uncertainty','Explicit unresolved region count is required.',2)
    counts=report.get('faces_per_region',{})
    if set(counts)!=set(registry['storage_index']) or any(type(n) is not int or n<0 for n in counts.values()):
        raise Failure('colour_uncertainty','Region counts must cover the registry.',2)
    if unresolved!=sum(counts[r['id']] for r in registry['regions'] if r['origin']=='unresolved-transfer'):
        raise Failure('colour_uncertainty','Unresolved count disagrees with region labels.',2)
    render_item=checked(route['render'],base);render,_=document(verify(render_item));jobs.verify_dependencies(render)
    sidecar,_=document(verify(render['sidecar']))
    camera,_=document(verify(render['cameras']))
    # Existing experiment render keys already bind GLB bytes; new sidecars bind them too.
    if not render.get('key') or render['key'][0]!=colours['glb']['sha256'] or sidecar.get('cameras')!=camera:
        raise Failure('colour_render','Render does not belong to the colour version/camera.',5)
    for name,item in render['images'].items():
        if not any(v['sha256']==item['sha256'] and Path(v['file']).resolve()==Path(item['path']).resolve() for v in sidecar['views']):
            raise Failure('colour_render','Image is not in the bound render.',5)
    reasons=[]
    if not set(required_views)<=set(render['images']):reasons.append('required_views_missing')
    if unresolved:reasons.append('unresolved_region_faces')
    reviews=route['reviews']
    if not isinstance(reviews,list) or len(reviews)>256:raise Failure('colour_review','Expected bounded feature reviews.',2)
    seen=set()
    for review in reviews:
        if not isinstance(review,dict) or set(review)!={'feature','state','reason','evidence'}:raise Failure('colour_review','Malformed feature review.',2)
        if review['feature'] in seen or review['feature'] not in required_features:raise Failure('colour_review','Unknown/duplicate reviewed feature.',2)
        seen.add(review['feature'])
        if review['state'] not in ('accepted','rejected','unknown') or not isinstance(review['reason'],str) or not review['reason'].strip():
            raise Failure('colour_review','Review needs an explicit state and reason.',2)
        if not isinstance(review['evidence'],list) or not 1<=len(review['evidence'])<=16:raise Failure('colour_review','Review needs inspectable evidence.',2)
        for item in review['evidence']:checked(item,base)
        if review['state']!='accepted':reasons.append(review['feature']+':'+review['state'])
    if seen!=set(required_features):reasons.append('required_features_unreviewed')
    registration=None
    if route['method']=='reference_projection':
        registration=checked(route['registration'],base);registered,_=document(verify(registration))
        if registered.get('geometry')!=geometry or registered.get('projection_eligible') is not True:
            reasons.append('reference_registration_not_qualified')
    elif route['registration'] is not None:raise Failure('colour_route','Only projected routes consume registration.',2)
    return {'id':route['id'],'method':route['method'],'qualified':not reasons,'reasons':reasons,
            'colours':colours_item,'render':render_item,'reviews':reviews,'registration':registration,
            'unresolved_faces':unresolved,'recipe':{'source':colours['source'],'source_selection':colours['source_selection'],
              'source_map':colours['source_map'],'palette':colours['palette'],'edits':colours['edits'],
              'base_colour':colours.get('base_colour'),'region_operations':colours.get('region_operations'),
              'registry':registry,'region_labels_sha256':report['region_labels_sha256'],
              'region_origins':{r['id']:r['origin'] for r in registry['regions']}}}


def qualify_colours(path,output):
    from . import jobs
    spec,binding=document(path);base=Path(binding['path']).parent
    if spec.get('schema')!='3dp/colour-qualification-request/1' or set(spec)!={'schema','geometry','recipe','reviewer','routes','preferred','optional_projection','next'}:
        raise Failure('colour_qualification','Expected explicit colour qualification request.',2)
    geometry=checked(spec['geometry'],base);recipe_item=checked(spec['recipe'],base)
    intent,_=native_recipe(verify(recipe_item))
    if not isinstance(spec['reviewer'],str) or not spec['reviewer'].strip():raise Failure('colour_review','Reviewer identity is required.',2)
    if not isinstance(spec['routes'],list) or not 1<=len(spec['routes'])<=4:raise Failure('colour_route','Use one to four demonstrated routes.',2)
    required=[r['name'] for r in intent['regions']]+[r['name'] for r in intent['protected_features'] if r['kind']=='colour']
    results=[qualify_route(route,geometry,required,[r['name'] for r in intent['references']],base) for route in spec['routes']]
    expected_materials={m['name']:m['display_rgb'].upper() for m in intent['materials']}
    for result in results:
        actual={m['id']:m['hex'].upper() for m in result['recipe']['registry'].get('materials',[])}
        if any(actual.get(name)!=colour for name,colour in expected_materials.items()):
            result['qualified']=False;result['reasons'].append('design_materials_differ_from_recipe')
    if len({r['id'] for r in results})!=len(results):raise Failure('colour_route','Duplicate route IDs.',2)
    if spec['preferred'] not in [None,*[r['id'] for r in results]]:raise Failure('colour_route','Preferred route is absent.',2)
    optional=spec['optional_projection']
    if not isinstance(optional,dict) or set(optional)!={'status','reason','evidence'} or optional['status'] not in ('deferred','activated','failed','not_needed'):
        raise Failure('colour_route','Declare the optional projection status explicitly.',2)
    if not isinstance(optional['reason'],str) or not optional['reason'].strip():raise Failure('colour_route','Optional-route reason is required.',2)
    for item in optional['evidence']:checked(item,base)
    if any(r['method']=='reference_projection' for r in results) and optional['status']!='activated':
        raise Failure('colour_route','Projected route needs activated status.',2)
    chosen=next((r for r in results if r['id']==spec['preferred'] and r['qualified']),None)
    if not chosen and (not isinstance(spec['next'],str) or not spec['next'].strip()):
        raise Failure('colour_route','An unqualified result needs a concrete next discriminating action.',2)
    jobs.verify_dependencies(spec)
    output=Path(output).resolve();output.mkdir(parents=True,exist_ok=False)
    decision={'schema':'3dp/colour-qualification/1','request':binding,'geometry':geometry,'intent_recipe':recipe_item,
              'reviewer':spec['reviewer'],'routes':results,'preferred_source':spec['preferred'],
              'qualified_route':chosen['id'] if chosen else None,'decision':'qualified' if chosen else 'no_route_qualified',
              'optional_projection':optional,'next':spec['next'],'execution_source':source_identity(),
              'scope':'Reviewed design colour route only. White mapping is not five-colour qualification; shape/manufacturing/physical print acceptance are separate.'}
    write_json(output/'colour-recipe.json',decision)
    return artifact(output/'colour-recipe.json')


def main():
    command='register-evaluation'
    class Parser(argparse.ArgumentParser):
        def error(self, message):
            raise Failure('invalid_arguments', message, 2)

    parser = Parser(description=__doc__)
    parser.add_argument('--generation', action='append', type=Path, default=[])
    parser.add_argument('--candidate', action='append', nargs=2, metavar=('JOB', 'ATTEMPT'), default=[])
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--colour-experiment',type=Path,help='Run a registered fixed-target vertex/texture comparison')
    parser.add_argument('--geometry-experiment',type=Path,help='Compare registered source/baseline and explicit repair variants')
    parser.add_argument('--qualify-colours',type=Path,help='Bind reviewed colour route decisions and replayable source/region operations')
    try:
        args = parser.parse_args()
        if args.colour_experiment: command='colour-experiment'
        if args.geometry_experiment: command='geometry-experiment'
        if args.qualify_colours: command='qualify-colours'
        if sum(bool(x) for x in (args.colour_experiment,args.geometry_experiment,args.qualify_colours))>1:
            raise Failure('invalid_arguments','Choose one experiment.',2)
        if (args.colour_experiment or args.geometry_experiment or args.qualify_colours) and (args.generation or args.candidate):
            raise Failure('invalid_arguments','Choose input registration or a colour experiment, not both.',2)
        if args.colour_experiment: result=colour_experiment(args.colour_experiment,args.output)
        elif args.geometry_experiment: result=geometry_experiment(args.geometry_experiment,args.output)
        elif args.qualify_colours: result=qualify_colours(args.qualify_colours,args.output)
        else: result=register(args.output,args.generation,args.candidate)
        print(json.dumps({'schema': '3dp/1', 'command': command, 'ok': True, 'manifest': result}))
        return 0
    except (Failure, OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as exc:
        print(json.dumps({'schema': '3dp/1', 'command': command, 'ok': False,
                          'error': {'code': getattr(exc, 'code', type(exc).__name__), 'message': str(exc)}}))
        return getattr(exc, 'exit_code', 4)


if __name__ == '__main__':
    sys.exit(main())
