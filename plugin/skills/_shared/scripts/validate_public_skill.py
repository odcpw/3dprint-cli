#!/usr/bin/env python3
"""Run the CLI's structural skill checker; self-test its actual refusal paths."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import uuid


def unavailable(message):
    try:
        stamp = datetime.fromtimestamp(int(os.environ['SOURCE_DATE_EPOCH']), timezone.utc)
        deterministic = True
    except (KeyError, ValueError, OverflowError, OSError):
        stamp = datetime.now(timezone.utc)
        deterministic = False
    utc = stamp.strftime('%Y-%m-%dT%H:%M:%SZ')
    run_id = (hashlib.sha256(('skill check\0' + utc + '\0' + message).encode()).hexdigest()[:12]
              if deterministic else uuid.uuid4().hex[:12])
    return {'schema': '3dp/1', 'contract_version': '1.1', 'command': 'skill check',
            'ok': False, 'error': {'code': 'environment_unavailable', 'message': message},
            'warnings': [], 'recovery': [{'argv': ['3dp', 'capabilities'],
                                           'effect': 'Check the local CLI installation.'}],
            'meta': {'tool_version': '0.1.0', 'utc': utc, 'deterministic': deterministic, 'run_id': run_id}}


def main(skill):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--strict', action='store_true')
    parser.add_argument('--json', action='store_true')
    parser.add_argument('--self-test', action='store_true')
    args = parser.parse_args()
    skill = Path(skill).resolve()
    configured = os.environ.get('THREEDP_ROOT')
    candidates = [Path(configured)] if configured else list(skill.parents)
    root = next((p for p in candidates if (p / '3dp').is_file()), None)
    if root is None:
        print(json.dumps(unavailable('Set THREEDP_ROOT to the configured checkout.')))
        return 3
    environment = os.environ.copy()
    environment['THREEDP_ROOT'] = str(root)
    environment['THREEDP_SHARED'] = str(skill.parent / '_shared')
    cli = Path(environment['THREEDP_CLI']) if environment.get('THREEDP_CLI') else root / '3dp'

    def check(path):
        try:
            process = subprocess.run([str(cli), 'skill', 'check', str(path), '--strict', '--json'],
                                     text=True, capture_output=True, env=environment, timeout=180)
        except (OSError, subprocess.TimeoutExpired) as error:
            return 3, unavailable(str(error))
        if process.stderr:
            print(process.stderr, file=sys.stderr, end='')
        try:
            result = json.loads(process.stdout)
        except json.JSONDecodeError as error:
            raise RuntimeError(f'CLI returned invalid JSON: {error}') from error
        return process.returncode, result

    if not args.self_test:
        code, result = check(skill)
        print(json.dumps(result, indent=2 if args.json else None))
        return code
    failed = []
    checks = 1
    code, result = check(skill)
    if code or not result.get('ok'):
        failed.append('the installed skill failed its strict structural check')
    with tempfile.TemporaryDirectory(prefix='3dp-skill-selftest-') as temp:
        copy = Path(temp) / skill.name
        # Match the packaged regular files without following private checkout links.
        shutil.copytree(skill, copy, ignore=lambda directory, names: [
            name for name in names if (Path(directory) / name).is_symlink()
        ])
        main_file = copy / 'SKILL.md'
        main_file.write_text(main_file.read_text() + '\n[broken reference](references/nonexistent-check.md)\n')
        code, result = check(copy)
        checks += 1
        findings = [f for item in result.get('skills', []) for f in item.get('findings', [])]
        if code == 0 or not any(f.get('check_id') == 'S2' for f in findings):
            failed.append('a missing skill reference was not refused')
        if skill.name == '3dprint':
            main_file.write_text(main_file.read_text() + '\n```bash\nmoonraker_print_start\n```\n')
            code, result = check(copy)
            checks += 1
            findings = [f for item in result.get('skills', []) for f in item.get('findings', [])]
            if code == 0 or not any(f.get('check_id') == 'S9' for f in findings):
                failed.append('an ungated printer start was not refused')
            original = (skill / 'SKILL.md').read_text()
            altered, replaced = re.subn(
                r'(<!-- canonical-clause:start name=print-gate -->).*?(<!-- canonical-clause:end -->)',
                r'\1\nremoved for negative test\n\2', original, count=1, flags=re.S)
            main_file.write_text(altered)
            code, result = check(copy)
            checks += 1
            findings = [f for item in result.get('skills', []) for f in item.get('findings', [])]
            if replaced != 1 or code == 0 or not any(f.get('check_id') == 'S8' for f in findings):
                failed.append('a removed physical-action clause was not refused')
    commands = ([('cad', 'self-test'), ('slice', '--self-test'), ('qa', 'fit', '--self-test'),
                 ('board', 'handoff', '--self-test')] if skill.name == '3dprint'
                else [('board', 'handoff', '--self-test')])
    for argv in commands:
        checks += 1
        try:
            process = subprocess.run([str(cli), *argv, '--json'], text=True, capture_output=True,
                                     env=environment, timeout=180)
            if process.stderr:
                print(process.stderr, file=sys.stderr, end='')
            result = json.loads(process.stdout)
            test = result.get('self_test', {})
            if (process.returncode or not result.get('ok') or test.get('failed') != []
                    or not isinstance(test.get('checks'), int) or test['checks'] < 1):
                failed.append(f'{" ".join(argv)} did not pass its CLI self-test')
        except (OSError, subprocess.TimeoutExpired, json.JSONDecodeError) as error:
            failed.append(f'{" ".join(argv)} could not run: {error}')
    print(json.dumps({'self_test': {'checks': checks, 'failed': failed}}, indent=2))
    return int(bool(failed))


if __name__ == '__main__':
    sys.exit(main(Path(__file__).resolve().parents[2]))
