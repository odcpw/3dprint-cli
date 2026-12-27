"""Hash-bound file input and no-replace JSON output for Python engine workers."""

import ctypes
import errno
import hashlib
import json
import os
from pathlib import Path
import uuid


class Failure(Exception):
    def __init__(self, code, message, exit_code=4, hint=None, field=None):
        super().__init__(message)
        self.code, self.exit_code, self.hint, self.field = code, exit_code, hint, field


def digest(path):
    value = hashlib.sha256()
    with Path(path).open('rb') as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b''):
            value.update(chunk)
    return value.hexdigest()


def artifact(path):
    path = Path(path).resolve()
    if not path.is_file() or not path.stat().st_size:
        raise Failure('missing_artifact', f'Missing or empty artifact: {path}')
    return {'path': str(path), 'sha256': digest(path)}


def verify(item):
    path = Path(item['path'])
    if not path.is_file() or digest(path) != item['sha256']:
        raise Failure('artifact_changed', f'Artifact changed or disappeared: {path}', 5,
                      'Import the changed file as a new job; old checks cannot be reused.')
    return path


def read_json(path):
    try:
        return json.loads(Path(path).read_text(encoding='utf-8'))
    except (json.JSONDecodeError, UnicodeError) as error:
        raise Failure('invalid_json', f'Cannot read JSON from {path}: {error}', 2,
                      'Preserve the partial record; it does not count as completed evidence.') from error


def publish_file(source, destination):
    if os.name == 'nt':
        os.rename(source, destination)
        return
    libc = ctypes.CDLL(None, use_errno=True)
    rename = getattr(libc, 'renameat2', None)
    if rename is None:
        raise Failure('atomic_publish_unavailable', 'libc lacks renameat2; temporary record retained.', 3)
    rename.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
    rename.restype = ctypes.c_int
    if rename(-100, os.fsencode(source), -100, os.fsencode(destination), 1):
        code = ctypes.get_errno()
        if code in (errno.ENOSYS, errno.EINVAL, errno.EOPNOTSUPP):
            raise Failure('atomic_publish_unavailable',
                          f'Filesystem cannot publish exclusively; temporary record retained at {source}', 3)
        raise OSError(code, os.strerror(code), str(destination))


def write_json(path, data):
    serialized = json.dumps(data, indent=2, allow_nan=False) + '\n'
    path = Path(path)
    temporary = path.with_name('.' + path.name + '.' + uuid.uuid4().hex + '.pending')
    with temporary.open('x', encoding='utf-8') as stream:
        stream.write(serialized)
        stream.flush()
        os.fsync(stream.fileno())
    publish_file(temporary, path)
    if hasattr(os, 'O_DIRECTORY'):
        handle = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(handle)
        finally:
            os.close(handle)
