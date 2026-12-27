"""Selected mesh and colour engine flows used by external image analysis."""

import copy
import shutil
from pathlib import Path

from kernel.shared.evidence import Failure, artifact, read_json, verify, write_json
from .runtime import ROOT, python, blender, run_engine, require_engine
from .evaluation import generation, document, matrix as checked_matrix
from . import jobs

IDENTITY = [[1.,0.,0.,0.],[0.,1.,0.,0.],[0.,0.,1.,0.],[0.,0.,0.,1.]]

def check_inputs(candidate, height):
    # Evidence about the environment, not a call into it: on a machine with no mesh interpreter
    # this records an empty export backend, exactly as the old absent hard-coded path did. The
    # refusal belongs to the command that actually runs the kernel, so `3dp status` keeps working.
    interpreter=python(required=False)
    metadata=list(interpreter.parent.parent.glob('lib/python*/site-packages/open3d-*.dist-info/METADATA')) if interpreter else []
    return {'geometry':candidate['mesh'], 'height_mm':height,
            'export_backend':{'distributions':len(metadata),
                              'files':[artifact(path) for item in sorted(metadata)
                                       for path in (item,item.parent/'RECORD') if path.is_file()]},
            'checker':[artifact(ROOT/name) for name in ('kernel/blender/check_mesh.py',
                       'kernel/blender/solidify.py','kernel/mesh/check_export.py')],
            'thresholds':artifact(ROOT/'profiles/thresholds-default.toml')}

def colour_inputs(candidate, result):
    return {'candidate_id':candidate['id'], 'geometry':candidate['mesh'],
            'source':result['source'], 'selection':result['source_selection'],
            'source_map':result['source_map'], 'palette':result['palette_spec'],
            'edits':result['edits'], 'base_colour':result.get('base_colour'),
            'region_operations':result.get('region_operations'), 'parent_colours':result.get('parent_colours'),
            'region_selections':result.get('region_selections'),
            'registry':result.get('region_registry'),
            'transfer_policy':artifact(ROOT/'profiles/colour-transfer.toml'),
            'rules':[artifact(ROOT/name) for name in ('kernel/blender/regions.py','kernel/blender/paint.py','kernel/blender/region_registry.py','kernel/blender/select_region.py')]}

def matmul(a, b):
    return [[sum(a[i][k] * b[k][j] for k in range(4)) for j in range(4)] for i in range(4)]

def affine(transform):
    matrix = copy.deepcopy(IDENTITY)
    for i in range(3):
        matrix[i][i] = transform['scale']
        matrix[i][3] = transform['translation_mm'][i]
    return matrix

def inspect(candidate, height, directory):
    candidate = copy.deepcopy(candidate)
    source = verify(candidate['mesh'])
    dependencies = jobs.bind(check_inputs(candidate,height))
    out = directory / 'inspection'
    result = run_engine(blender('kernel/blender/check_mesh.py', '--source', source,
                                '--height-mm', height, '--out-dir', out), directory, 'inspect')
    require_engine(result)
    data = read_json(out / 'inspection.json')
    independent = directory / 'export-check.json'
    result = run_engine([python(), ROOT/'kernel/mesh/check_export.py', '--source', source,
                         '--report', independent], directory, 'check-export')
    require_engine(result)
    export = read_json(independent)
    if data['source_sha256'] != candidate['mesh']['sha256'] or export['source_sha256'] != candidate['mesh']['sha256']:
        raise Failure('check_binding', 'Inspection source changed while checking.', 5)
    candidate.update(inspection=artifact(out/'inspection.json'), export_check=artifact(independent),
                     checks_passed=bool(data['ok'] and export['ok']),
                     summary={'checks': data['checks'], 'gates': {**data['gates'], **export['gates']}})
    if (out/'thin-spots.glb').exists(): candidate['thin_spots'] = artifact(out/'thin-spots.glb')
    else: candidate.pop('thin_spots', None)
    reason=jobs.stale_reason(dependencies,check_inputs(candidate,height))
    if reason:raise Failure('check_inputs_changed',reason,5)
    candidate['check_dependencies']=dependencies
    return candidate

def repair(candidate, height, directory, identifier, dilation, smooth, pitch, remesh, *,
           closing_steps=0, fill_enclosed=False, components='preserve', floor_mm=0, rescale_input=False, interior='surface',offset_mm=0,fit_height=False):
    if interior not in ('surface','winding','distance') or (interior in ('winding','distance') and (dilation or closing_steps or fill_enclosed or remesh)):
        raise Failure('invalid_repair_policy','Winding inference requires zero dilation/closing and no cavity filling or final remesh.',2)
    if not 0 <= floor_mm < height or not 0 <= closing_steps <= 16 or components not in ('preserve','largest'):
        raise Failure('invalid_repair_policy', 'Floor must be below target height; closing steps 0..16; components preserve or largest.', 2)
    if remesh and not fill_enclosed:
        raise Failure('invalid_repair_policy', 'Final voxel reconstruction can fill cavities; --remesh-mm requires explicit --fill-enclosed.', 2)
    source = verify(candidate['mesh'])
    out = directory / 'repair'
    policy_args = ['--closing-steps', closing_steps, '--components', components,'--interior',interior]
    policy_args += ['--offset-mm',offset_mm]
    if fit_height:policy_args += ['--fit-height']
    if fill_enclosed: policy_args += ['--fill-enclosed']
    if not rescale_input: policy_args += ['--preserve-coordinates']
    result = run_engine([python(), ROOT/'kernel/mesh/repair_surface.py', '--source', source,
                         '--out-dir', out, '--height-mm', height, '--pitch-mm', pitch,
                         '--dilate-mm', dilation, '--smooth-mm', smooth, *policy_args], directory, 'repair')
    require_engine(result, (0, 1))
    if not (out/'repair.json').is_file():
        raise Failure('engine_failed',f"Repair engine produced no report; inspect {result['log']}",4)
    repaired = read_json(out/'repair.json')
    if not repaired['ok'] and not remesh:
        raise Failure('open_repair', 'Repair export is still open; it was preserved for inspection.', 1,
                      'Inspect repair/surface.stl and repair/repair.json; retry from the same source with adjusted --smooth-mm or --pitch-mm.')
    args = ['--voxel-mm', remesh, '--fill-enclosed'] if remesh else ['--skip-remesh']
    # Material components were already filtered in the volume field. An inward
    # cavity wall is a separate surface component, not a disconnected solid.
    result = run_engine(blender('kernel/blender/solidify.py', '--in', out/'surface.stl',
                                '--out-stl', out/'prepared.stl', '--height-mm', height,
                                '--target-faces', 1000000, '--floor-mm', floor_mm,
                                '--components', 'preserve', '--preserve-coordinates',
                                '--report', out/'preparation.json', *args), directory, 'prepare')
    require_engine(result, (0, 1))
    if not (out/'preparation.json').is_file():
        raise Failure('engine_failed',f"Preparation engine produced no report; inspect {result['log']}",4)
    prepared = read_json(out/'preparation.json')
    matrix = matmul(affine(prepared['source_transform']),
                    matmul(repaired['source_to_stl_matrix'], candidate['source_matrix']))
    edited = {'id': identifier, 'mesh': artifact(out/'prepared.stl'), 'source_matrix': matrix,
              'parent': candidate['id'], 'parent_mesh': candidate['mesh'],
              'repair_report': artifact(out/'repair.json'), 'preparation': artifact(out/'preparation.json')}
    return inspect(edited, height, directory)

def colour_source(spec,candidate,variant=None,override=None,mapping=None):
    if variant and (override or mapping):
        raise Failure('colour_source_arguments','A registered variant cannot also specify a custom source or map.',2)
    if bool(override)!=bool(mapping):
        raise Failure('colour_source_arguments','A custom colour source requires its hash-bound --source-map.',2)
    selection={'kind':'job_source'}
    source=spec['colour_source'];transform=candidate['source_matrix']
    if variant:
        if variant not in ('vertexcolour','textured') or not spec.get('generation'):
            raise Failure('colour_variant','Select vertexcolour or textured from a job with a generation manifest.',2)
        data=generation(verify(spec['generation']))
        if (data['geometry']['sha256']!=spec['source']['sha256'] or
                data['provenance']['view_frame']!='print' or variant not in data['colour_sources']):
            raise Failure('colour_frame','Generation geometry or declared print frame does not match this job.',5)
        source=data['colour_sources'][variant]
        selection={'kind':'generation_variant','variant':variant,'generation':data['manifest']}
    elif override:
        source=artifact(override)
        data,binding=document(mapping)
        if (data.get('schema')!='3dp/source-map/1' or data.get('frame')!='blender-z-up'
                or data.get('source_sha256')!=source['sha256']
                or data.get('geometry_sha256')!=candidate['mesh']['sha256']):
            raise Failure('colour_mapping','Source map must bind this source and target in Blender Z-up coordinates.',5)
        transform=data.get('matrix')
        selection={'kind':'explicit_source_map','mapping':binding}
    if Path(source['path']).suffix.lower() not in ('.glb','.stl'):
        raise Failure('colour_source_format','Use a self-contained GLB or STL source supported by the colour kernel.',2)
    verify(source)
    return source,checked_matrix(transform,source['path']),selection

def colours(spec, candidate, directory, palette, edits, base_colour=None, *,
            source_variant=None, source_override=None, source_mapping=None):
    out = directory/'regions'
    geometry = verify(candidate['mesh'])
    selected,transform,selection=colour_source(spec,candidate,source_variant,source_override,source_mapping)
    if source_variant or source_override:
        source=directory/('colour-source'+Path(selected['path']).suffix.lower())
        with verify(selected).open('rb') as src, source.open('xb') as dst:
            shutil.copyfileobj(src,dst)
        copied=artifact(source)
        if copied['sha256']!=selected['sha256']:
            raise Failure('input_changed','Colour source changed while copying.',5)
    else:
        source=verify(selected);copied=selected
    source_map = {'schema': '3dp/source-map/1', 'frame': 'blender-z-up',
                  'source_sha256': selected['sha256'],
                  'geometry_sha256': candidate['mesh']['sha256'], 'matrix': transform}
    write_json(directory/'source-map.json', source_map)
    provenance={'candidate_id':candidate['id'], 'source':copied, 'source_selection':selection,
                'source_map':artifact(directory/'source-map.json'), 'palette_spec':palette,
                'edits':edits, 'base_colour':base_colour}
    dependencies=jobs.bind(colour_inputs(candidate,provenance))
    args = ['--base-colour', base_colour] if base_colour else []
    if source_variant: args += ['--expected-source-kind', source_variant]
    if edits:
        write_json(directory/'edits.json', edits)
        args.extend(['--edits', directory/'edits.json'])
    result = run_engine(blender('kernel/blender/regions.py', '--source', source, '--geometry', geometry,
                                '--source-map', directory/'source-map.json', '--palette', palette,
                                '--out-dir', out, *args), directory, 'colours')
    require_engine(result)
    report = read_json(out/'regions.json')
    if report['source_sha256']!=selected['sha256'] or report['geometry_sha256']!=candidate['mesh']['sha256']:
        raise Failure('colour_binding','Colour result does not bind the selected source and target.',5)
    reason=jobs.stale_reason(dependencies,colour_inputs(candidate,provenance))
    if reason:raise Failure('colour_inputs_changed',reason,5)
    result={'mesh_sha256': candidate['mesh']['sha256'], 'palette': report['palette'],
            'blend': artifact(out/'regions.blend'), 'glb': artifact(out/'regions.glb'),
            'report': artifact(out/'regions.json'), 'edits': edits,
            **provenance,'dependencies':dependencies,'source_kind':report['source_colour_kind'],
            'appearance_review': 'unreviewed'}
    # Registry is produced by the classifier; preserve it as an output, not an input
    # to that earlier stage. Saved edits bind their input registry separately.
    result['region_registry']=report['region_registry']
    result['filament_names']=report['filament_names']
    result['dependencies']=jobs.bind(colour_inputs(candidate,result))
    return result
