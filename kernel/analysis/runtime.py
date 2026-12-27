"""Bounded external engine execution for image and mesh analysis workers."""
import os
from pathlib import Path
import shutil
import subprocess
import time
import uuid

from . import machine
from kernel.shared.evidence import (Failure, artifact, digest, publish_file,
                                    read_json, verify, write_json)

ROOT = Path(__file__).resolve().parents[2]


def python(role='mesh', required=True):
    """The interpreter this machine runs `role`'s kernels with.

    This was a module-level constant pinned to one machine's venv, which made every kernel call on
    any other machine exit 127 and be reported as "engine failed" (exit 4). It is a lookup in
    `profiles/machines/<hostname>.toml` now, and an absent interpreter is exit 3 naming the path it
    looked at (SYSTEM_PLAN R-7). Call it where the command is built, never at import time: a module
    that resolves an interpreter while being imported takes `3dp --help` down with it on a machine
    that lacks one. `required=False` returns None, for evidence that only records the environment.
    """
    return machine.interpreter(role, required=required)


def blender(script, *args):
    return [str(machine.engine('blender')), '--factory-startup', '-b', '-t', '4',
            '--python-exit-code', '1', '--python', str(ROOT / script), '--', *map(str, args)]


def run_engine(argv, directory, name, timeout=180, memory_gib=4):
    """Never runs a shell or stops a service other than this invocation's unit.

    Linux runs the engine in a transient `systemd-run --user` scope; Windows runs it inside a
    Job Object (`_run_engine_windows`). Both write the same execution record: the same memory
    cap, the same task cap, the same timeout, and a kernel that cannot outlive its attempt.
    """
    directory = Path(directory)
    if shutil.disk_usage(directory).free < 2 * 1024**3:
        raise Failure('low_disk', 'Less than 2 GiB free on the job volume.', 3,
                      'Use a job directory on the HDD with at least 2 GiB free.')
    if os.name == 'nt':
        return _run_engine_windows(argv, directory, name, timeout, memory_gib)
    if not shutil.which('systemd-run'):
        raise Failure('missing_runtime', 'This runner requires systemd-run on Linux.', 3)
    unit = '3dp-' + uuid.uuid4().hex
    command = ['systemd-run', '--user', '--wait', '--pipe', '--collect', '--unit', unit,
               '-p', f'MemoryMax={memory_gib}G', '-p', 'MemorySwapMax=0',
               '-p', f'RuntimeMaxSec={timeout}', '-p', 'LimitCORE=0', '-p', 'TasksMax=128',
               'env', 'LIBGL_ALWAYS_SOFTWARE=1', *map(str, argv)]
    log = directory / (name + '.log')
    started = time.monotonic()
    timed_out = False
    try:
        with log.open('x') as stream:
            process = subprocess.run(command, stdout=stream, stderr=subprocess.STDOUT,
                                     timeout=timeout + 20, start_new_session=True)
        rc = process.returncode
    except (subprocess.TimeoutExpired, KeyboardInterrupt) as exc:
        subprocess.run(['systemctl', '--user', 'stop', unit], capture_output=True,
                       timeout=15, check=False)
        if isinstance(exc, KeyboardInterrupt):
            raise
        timed_out, rc = True, 124
    result = {'argv': list(map(str, argv)), 'exit_code': rc, 'log': str(log),
              'seconds': round(time.monotonic() - started, 3),
              'limits': {'memory_gib': memory_gib, 'timeout_s': timeout, 'swap': False},
              'timed_out': timed_out}
    write_json(directory / (name + '-execution.json'), result)
    return result


def _split_env_prefix(argv):
    """`['env', 'K=V', …, command…]` → ({K: V}, [command…]). `env` is not a Windows program.

    Call sites build their argv the POSIX way; on Windows the overrides go into the child's
    environment instead, which is exactly what `env` would have done.
    """
    argv = list(map(str, argv))
    overrides = {}
    if argv and argv[0] == 'env':
        argv = argv[1:]
        while argv and '=' in argv[0] and not argv[0].startswith('-'):
            key, value = argv.pop(0).split('=', 1)
            overrides[key] = value
    return overrides, argv


class _JobObject:
    """The systemd scope's Windows counterpart: one Job Object per engine run.

    JOB_OBJECT_LIMIT_JOB_MEMORY caps the committed memory of every process in the job (MemoryMax),
    JOB_OBJECT_LIMIT_ACTIVE_PROCESS caps the process count (TasksMax) and
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE makes closing the handle kill whatever is left, so a
    kernel that forks cannot outlive its attempt. Every call is a documented kernel32 entry point.
    A refusal from the kernel (a sandbox that forbids nested jobs, say) is recorded in the
    execution record as `enforced: false`; the run still happens, under the timeout alone.
    """
    LIMIT_ACTIVE_PROCESS = 0x8
    LIMIT_JOB_MEMORY = 0x200
    LIMIT_KILL_ON_JOB_CLOSE = 0x2000
    EXTENDED_LIMIT_INFORMATION = 9

    def __init__(self, memory_gib, tasks):
        import ctypes
        from ctypes import wintypes
        self.ctypes = ctypes
        self.error = None
        self.handle = None
        k32 = self.kernel32 = ctypes.WinDLL('kernel32', use_last_error=True)
        k32.CreateJobObjectW.restype = wintypes.HANDLE
        k32.CreateJobObjectW.argtypes = [ctypes.c_void_p, wintypes.LPCWSTR]
        k32.SetInformationJobObject.restype = wintypes.BOOL
        k32.SetInformationJobObject.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p,
                                                wintypes.DWORD]
        k32.AssignProcessToJobObject.restype = wintypes.BOOL
        k32.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
        k32.TerminateJobObject.restype = wintypes.BOOL
        k32.TerminateJobObject.argtypes = [wintypes.HANDLE, wintypes.UINT]
        k32.CloseHandle.restype = wintypes.BOOL
        k32.CloseHandle.argtypes = [wintypes.HANDLE]

        class Basic(ctypes.Structure):
            _fields_ = [('PerProcessUserTimeLimit', ctypes.c_int64),
                        ('PerJobUserTimeLimit', ctypes.c_int64),
                        ('LimitFlags', wintypes.DWORD),
                        ('MinimumWorkingSetSize', ctypes.c_size_t),
                        ('MaximumWorkingSetSize', ctypes.c_size_t),
                        ('ActiveProcessLimit', wintypes.DWORD),
                        ('Affinity', ctypes.c_size_t),
                        ('PriorityClass', wintypes.DWORD),
                        ('SchedulingClass', wintypes.DWORD)]

        class Counters(ctypes.Structure):
            _fields_ = [(name, ctypes.c_uint64) for name in
                        ('ReadOperationCount', 'WriteOperationCount', 'OtherOperationCount',
                         'ReadTransferCount', 'WriteTransferCount', 'OtherTransferCount')]

        class Extended(ctypes.Structure):
            _fields_ = [('BasicLimitInformation', Basic), ('IoInfo', Counters),
                        ('ProcessMemoryLimit', ctypes.c_size_t),
                        ('JobMemoryLimit', ctypes.c_size_t),
                        ('PeakProcessMemoryUsed', ctypes.c_size_t),
                        ('PeakJobMemoryUsed', ctypes.c_size_t)]

        self.handle = k32.CreateJobObjectW(None, None)
        if not self.handle:
            self.error = str(ctypes.WinError(ctypes.get_last_error()))
            return
        info = Extended()
        info.BasicLimitInformation.LimitFlags = (self.LIMIT_ACTIVE_PROCESS | self.LIMIT_JOB_MEMORY
                                                 | self.LIMIT_KILL_ON_JOB_CLOSE)
        info.BasicLimitInformation.ActiveProcessLimit = tasks
        info.JobMemoryLimit = int(memory_gib * 1024 ** 3)
        if not k32.SetInformationJobObject(self.handle, self.EXTENDED_LIMIT_INFORMATION,
                                           ctypes.byref(info), ctypes.sizeof(info)):
            self.error = str(ctypes.WinError(ctypes.get_last_error()))

    def assign(self, process):
        """Put the child in the job. A refusal is recorded, never hidden."""
        if self.error:
            return False
        if not self.kernel32.AssignProcessToJobObject(self.handle, int(process._handle)):
            self.error = str(self.ctypes.WinError(self.ctypes.get_last_error()))
            return False
        return True

    def terminate(self, code):
        if self.handle and not self.error:
            self.kernel32.TerminateJobObject(self.handle, code)

    def close(self):
        if self.handle:
            self.kernel32.CloseHandle(self.handle)
            self.handle = None


def _run_engine_windows(argv, directory, name, timeout, memory_gib):
    """`run_engine` on Windows: the same record and limits, a Job Object for the scope."""
    overrides, command = _split_env_prefix(argv)
    environment = {**os.environ, 'LIBGL_ALWAYS_SOFTWARE': '1', **overrides}
    log = directory / (name + '.log')
    started = time.monotonic()
    timed_out = False
    job = _JobObject(memory_gib, tasks=128)
    enforced = False
    try:
        with log.open('x') as stream:
            try:
                process = subprocess.Popen(command, stdout=stream, stderr=subprocess.STDOUT,
                                           env=environment)
            except FileNotFoundError as exc:
                stream.write(f'{exc}\n')
                rc = 127
            else:
                enforced = job.assign(process)
                try:
                    rc = process.wait(timeout=timeout)
                except (subprocess.TimeoutExpired, KeyboardInterrupt) as exc:
                    job.terminate(124)
                    process.kill()
                    process.wait(timeout=15)
                    if isinstance(exc, KeyboardInterrupt):
                        raise
                    timed_out, rc = True, 124
    finally:
        job.close()
    limits = {'memory_gib': memory_gib, 'timeout_s': timeout, 'swap': False,
              'runner': 'windows_job_object', 'enforced': enforced}
    if job.error:
        limits['not_enforced_because'] = job.error
    result = {'argv': list(map(str, argv)), 'exit_code': rc, 'log': str(log),
              'seconds': round(time.monotonic() - started, 3), 'limits': limits,
              'timed_out': timed_out}
    write_json(directory / (name + '-execution.json'), result)
    return result


def require_engine(result, allowed=(0,)):
    if result['exit_code'] not in allowed:
        raise Failure('engine_failed', f"Engine exited {result['exit_code']}; see {result['log']}",
                      4, 'Read the retained engine log. Retry creates a new attempt.')
