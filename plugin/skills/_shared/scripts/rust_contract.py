"""Small authoring adapter for the Rust document and brief commands.

Skill validators remain Python authoring tools. Their document decisions come
from the same Rust executable that runs `3dp`, never a second Python contract.
"""

import json
import os
import subprocess
from pathlib import Path
from types import SimpleNamespace

def _checkout_root():
    override = os.environ.get('THREEDP_REPO') or os.environ.get('THREEDP_REPO_ROOT')
    if override:
        return Path(override).expanduser().resolve()
    here = Path(__file__).resolve()
    for parent in here.parents:
        if (parent / '3dp').is_file() and (parent / 'rust-port' / 'src').is_dir():
            return parent
    canonical = Path('<checkout>')
    if (canonical / '3dp').is_file() and (canonical / 'rust-port' / 'src').is_dir():
        return canonical
    return here.parents[4]

ROOT = _checkout_root()
RESULT_SCHEMA = '3dp/1'
FIT_CLASSES = ('press', 'transition', 'sliding', 'free', 'moving', 'component', 'port')
ROUTES = ('parametric', 'organic', 'hybrid', 'buy')
NON_VIEW_KIND = 'file'
NON_VIEW_DIRECTION = 'none'
SLICER_ROUTES = ('qidi_studio', 'orca', 'prusaslicer')
SLICER_KEYS = {
    'qidi_studio': ('filament_flow_ratio', 'pressure_advance', 'xy_contour_compensation',
                    'xy_hole_compensation', 'filament_shrink', 'elefant_foot_compensation',
                    'enable_circle_compensation', 'circle_compensation_manual_offset',
                    'apply_top_surface_compensation'),
    'orca': ('filament_flow_ratio', 'pressure_advance', 'xy_contour_compensation',
             'xy_hole_compensation', 'filament_shrink', 'elefant_foot_compensation'),
    'prusaslicer': ('xy_size_compensation', 'elefant_foot_compensation',
                    'filament_shrinkage_compensation_xy', 'extrusion_multiplier'),
}
ITERATION_RULES = tuple(f'R{i}' for i in range(1, 11)) + ('pass',)
ITERATION_VERDICTS = ('reprint', 'remeasure', 'adjust_slicer', 'adjust_firmware',
                      'redesign', 'accept')


class DocError(Exception):
    def __init__(self, code, field, message):
        super().__init__(message)
        self.code, self.field = code, field


def executable():
    override = os.environ.get('THREEDP_RUST_BIN')
    if override:
        return Path(override)
    return ROOT / ('3dp.cmd' if os.name == 'nt' else '3dp')


def run(*arguments):
    args = [str(executable()), *map(str, arguments)]
    if '--json' not in args:
        args.append('--json')
    result = subprocess.run(args,
                            cwd=ROOT, capture_output=True, text=True, timeout=120)
    try:
        data = json.loads(result.stdout)
    except (ValueError, TypeError) as error:
        raise DocError('invalid_output', '$', f'Rust 3dp emitted no JSON: {error}') from error
    return result.returncode, data


def validate_path(path, require_artifacts=False):
    arguments = ['doc', 'validate', path]
    if require_artifacts:
        arguments.append('--require-artifacts')
    code, data = run(*arguments)
    error = data.get('error') or {}
    if code not in (0, 1) or (code == 1 and error.get('code') not in ('gate_failed', 'gates_unmet', None)):
        raise DocError(error.get('code', 'document_invalid'), error.get('field', '$'),
                       error.get('message', 'Document validation failed'))
    if not data.get('document'):
        raise DocError(error.get('code', 'document_invalid'), error.get('field', '$'),
                       error.get('message', 'Document validation failed'))
    return data['document'], SimpleNamespace(gates=data.get('gates', [])), data, data.get('records', 1)


def brief_main(arguments):
    code, _data = run('brief', *arguments)
    return code


def doc_main(arguments):
    code, data = run('doc', *arguments)
    print(json.dumps(data))
    return code
