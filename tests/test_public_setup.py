"""Behavioral tests: configuration never needs the author's machine or a printer."""
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
import venv
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('public_setup', ROOT / 'configure.py')
setup = importlib.util.module_from_spec(spec)
spec.loader.exec_module(setup)


class Configuration(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix='3dp-setup-')
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        (self.root / 'plugin').mkdir()
        self.patch = patch.object(setup, 'ROOT', self.root)
        self.patch.start(); self.addCleanup(self.patch.stop)

    def run_setup(self, *args):
        import contextlib, io
        output = io.StringIO()
        with contextlib.redirect_stdout(output):code = setup.main(['--project-base', str(self.root / 'projects'), *args])
        result = json.loads(output.getvalue())
        self.assertEqual(result['schema'], '3dp/1')
        if code:self.assertTrue(result['recovery'])
        return code, result

    def test_dry_run_writes_nothing_and_no_printer_is_enabled_by_default(self):
        code, result = self.run_setup('--dry-run')
        self.assertEqual(code, 0)
        self.assertFalse((self.root / '.local').exists())
        self.assertFalse((self.root / 'projects').exists())
        self.assertNotIn('plugin/.mcp.json', result['files'])
        code, _ = self.run_setup('--project-base', str(self.root / 'my parts'))
        self.assertEqual(code, 0)
        with (self.root / '.local/machine.toml').open('rb') as stream:profile = tomllib.load(stream)
        self.assertEqual(profile['resources']['project_base']['paths'], [str(self.root / 'my parts')])
        self.assertTrue((self.root / 'my parts').is_dir())
        self.assertFalse((self.root / 'plugin/.mcp.json').exists())

    def test_solidcraft_cli_detection_and_explicit_override_keep_private_settings_out_of_plugin(self):
        executable = self.root / ('solidcraft-cli.exe' if os.name == 'nt' else 'solidcraft-cli')
        shutil.copy2(sys.executable, executable)
        with patch.dict(os.environ, PATH=str(self.root)):
            code, result = self.run_setup('--dry-run')
        self.assertEqual(code, 0)
        self.assertEqual(Path(result['engines']['solidcraft']), executable)
        legacy = self.root / 'plugin/.mcp.json'
        legacy.write_text('private')
        code, _ = self.run_setup('--force', '--solidcraft', sys.executable)
        self.assertEqual(code, 0)
        with (self.root / '.local/machine.toml').open('rb') as stream:
            engines = tomllib.load(stream)['engines']
        self.assertEqual(engines['solidcraft']['paths'], [str(Path(sys.executable).absolute())])
        self.assertEqual(legacy.read_text(), 'private')
        self.assertFalse(legacy.with_suffix('.json.bak').exists())

    def test_configured_python_keeps_its_virtual_environment(self):
        environment = self.root / 'cad-env'
        venv.create(environment, with_pip=False, symlinks=True)
        python = environment / ('Scripts/python.exe' if os.name == 'nt' else 'bin/python')
        code, _ = self.run_setup('--cad-python', str(python), '--reference-python', str(python))
        self.assertEqual(code, 0)
        with (self.root / '.local/machine.toml').open('rb') as stream:
            interpreters = tomllib.load(stream)['interpreters']
        configured = interpreters['cad']['paths'][0]
        self.assertEqual(interpreters['reference']['paths'][0], str(python))
        actual_prefix = subprocess.check_output([configured, '-c', 'import sys; print(sys.prefix)'], text=True).strip()
        self.assertEqual(Path(actual_prefix), environment)

    def test_bad_executable_and_credential_url_leave_existing_config_untouched(self):
        legacy = self.root / 'plugin/.mcp.json'
        legacy.write_text('private')
        code, _ = self.run_setup('--blender', str(self.root / 'missing'))
        self.assertEqual(code, 3)
        code, result = self.run_setup('--mcp', 'klipper=' + sys.executable,
                                      '--printer-url', 'http://alice:secret@printer.example:7125')
        self.assertEqual(code, 2)
        self.assertNotIn('alice:secret', json.dumps(result))
        self.assertEqual(legacy.read_text(), 'private')
        self.assertFalse((self.root / '.local').exists())

    def test_existing_configuration_needs_force_and_retains_backup(self):
        self.assertEqual(self.run_setup('--project-base', str(self.root / 'first'))[0], 0)
        before = (self.root / '.local/machine.toml').read_bytes()
        self.assertEqual(self.run_setup('--project-base', str(self.root / 'second'))[0], 5)
        self.assertEqual((self.root / '.local/machine.toml').read_bytes(), before)
        self.assertEqual(self.run_setup('--force', '--project-base', str(self.root / 'second'))[0], 0)
        self.assertEqual((self.root / '.local/machine.toml.bak').read_bytes(), before)
        if os.name == 'posix':
            backup = self.root / '.local/machine.toml.bak'
            backup.unlink()
            backup.symlink_to(self.root / 'private')
            self.assertEqual(self.run_setup('--force')[0], 5)
            self.assertTrue(backup.is_symlink())
            self.assertFalse((self.root / 'private').exists())

    def test_unknown_flags_still_return_json(self):
        self.assertEqual(self.run_setup('--not-a-real-option')[0], 2)


class SkillRouting(unittest.TestCase):
    def test_git_ignores_local_config_but_keeps_a_required_test_log(self):
        with tempfile.TemporaryDirectory() as t:
            root = Path(t)
            subprocess.run(['git', 'init', '--quiet', str(root)], check=True)
            (root / '.gitignore').write_text((ROOT / '.gitignore').read_text())
            for name, ignored in [('plugin/.mcp.json', True),
                                  ('rust-port/tests/fixtures/fslicer_walls_reference/collapse-slicer.log', False)]:
                result = subprocess.run(['git', '-C', str(root), 'check-ignore', '-q', '--no-index', name])
                self.assertEqual(result.returncode == 0, ignored, name)

    def test_missing_skill_checker_returns_a_recoverable_error(self):
        with tempfile.TemporaryDirectory() as t:
            root = Path(t)
            (root / '3dp').write_text('')
            env = os.environ.copy()
            env['THREEDP_ROOT'] = str(root)
            env['THREEDP_CLI'] = str(root / 'missing-cli')
            env['SOURCE_DATE_EPOCH'] = '1700000000'
            script = ROOT / 'plugin/skills/3dprint/scripts/validate.py'
            result = subprocess.run([sys.executable, str(script), '--json'], env=env,
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 3)
            payload = json.loads(result.stdout)
            self.assertEqual(payload['error']['code'], 'environment_unavailable')
            self.assertTrue(payload['recovery'])
            self.assertEqual(payload['contract_version'], '1.1')
            self.assertEqual(payload['meta']['utc'], '2023-11-14T22:13:20Z')
            self.assertTrue(payload['meta']['deterministic'])
            self.assertEqual(len(payload['meta']['run_id']), 12)

    def test_bundle_uses_codex_home_and_reports_vendor_exit(self):
        with tempfile.TemporaryDirectory() as t:
            env = os.environ.copy()
            env.update(HOME=t, CODEX_HOME=str(Path(t) / 'separate-codex'))
            command = 'source "$1"; run_vendor bash -c "exit 23"; printf "%s\\n%s\\n" "$CODEX_CACHE" "$VENDOR_FAILURES"'
            result = subprocess.run(['bash', '-c', command, 'test', str(ROOT / 'kernel/bundle-common.sh')],
                                    env=env, text=True, capture_output=True, check=True)
            self.assertEqual(result.stdout.splitlines(), [str(Path(t) / 'separate-codex/plugins/cache/3dprint-local'), '1'])
            self.assertIn('exit 23', result.stderr)

    def test_skill_references_survive_a_standalone_plugin_copy(self):
        cache = tempfile.TemporaryDirectory()
        self.addCleanup(cache.cleanup)
        skills = Path(cache.name) / 'cache' / 'bundle' / 'skills'
        shutil.copytree(ROOT / 'plugin/skills', skills,
                        ignore=lambda directory, names: [n for n in names if (Path(directory) / n).is_symlink()])
        for skill in ('3dprint', 'kicad-board'):
            directory = skills / skill
            for document in directory.rglob('*.md'):
                links = re.findall(r'\]\(([^)]+)\)', document.read_text())
                for link in links:
                    target = link.split('#', 1)[0]
                    if not target or '://' in target:
                        continue
                    with self.subTest(document=document, target=target):
                        self.assertTrue((document.parent / target).resolve().is_relative_to(skills))
                        self.assertTrue((document.parent / target).is_file(), target)
                for target in re.findall(r'`(docs/[^ `]+\.md)`', document.read_text()):
                    self.assertTrue((ROOT / target).is_file(), target)


if __name__ == '__main__':unittest.main()
