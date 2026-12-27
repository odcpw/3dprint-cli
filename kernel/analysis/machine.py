"""Resolve external analysis engines from the same per-host profile as the Rust CLI."""

import os
import platform
import shutil
import tomllib
from pathlib import Path

from kernel.shared.evidence import Failure

ROOT = Path(__file__).resolve().parents[2]


def resolve(kind, name, required=True):
    prefix = {'engines': 'THREEDP_ENGINE_', 'interpreters': 'THREEDP_INTERPRETER_'}[kind]
    override = os.environ.get(prefix + name.upper())
    hostname = os.environ.get('THREEDP_MACHINE') or platform.node().split('.')[0]
    local = ROOT / '.local' / 'machine.toml'
    profile = Path(os.environ.get('THREEDP_MACHINE_PROFILE') or
                   (local if local.is_file() else ROOT / 'profiles' / 'machines' / f'{hostname}.toml')).expanduser()
    if override:
        candidates = [override]
    else:
        try:
            with profile.open('rb') as stream:
                data = tomllib.load(stream)
        except (OSError, tomllib.TOMLDecodeError) as exc:
            raise Failure('environment_unavailable', f'Cannot read machine profile {profile}: {exc}', 3) from exc
        if data.get('schema') != '3dp/machine/1':
            raise Failure('environment_unavailable', f'Invalid machine profile schema: {profile}', 3)
        candidates = data.get(kind, {}).get(name, {}).get('paths', [])
    for candidate in candidates:
        if not isinstance(candidate, str):
            continue
        path = (Path(candidate).expanduser() if ('/' in candidate or '\\' in candidate or
                (len(candidate) > 1 and candidate[1] == ':')) else
                Path(shutil.which(candidate) or candidate))
        if path.is_file():
            return path.resolve()
    if not required:
        return None
    raise Failure('environment_unavailable', f'No {kind[:-1]} {name!r} on {hostname}; {profile} tried {candidates}.', 3)


def interpreter(role='mesh', required=True):
    return resolve('interpreters', role, required)


def engine(name, required=True):
    return resolve('engines', name, required)
