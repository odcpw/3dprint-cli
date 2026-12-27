"""Fixed-camera Blender renders used by external analysis experiments."""

from pathlib import Path

from kernel.shared.evidence import artifact, digest, verify
from .runtime import ROOT, blender, require_engine, run_engine

VIEWS = ['front', 'back', 'left', 'right', 'three_quarter']


def render(mesh, directory, name, records, colour='single', cameras=None, lighting='studio', transform=None):
    directory = Path(directory)
    script = ROOT / 'kernel/blender/render-views.py'
    camera_args = ['--cameras-in', verify(cameras)] if cameras else []
    transform_args = ['--mesh-transform', verify(transform)] if transform else []
    key = [mesh['sha256'], colour, digest(script), 768, 'smooth', lighting, True, 'mm',
           cameras['sha256'] if cameras else None, transform['sha256'] if transform else None]
    for previous in reversed(records):
        for cached in previous.get('renders', []):
            if cached['key'] == key:
                for image in cached['images'].values():
                    verify(image)
                verify(cached['cameras'])
                verify(cached['sidecar'])
                return cached
    out = directory / name
    result = run_engine(blender('kernel/blender/render-views.py', '--mesh', verify(mesh),
                                '--out-dir', out, '--prefix', 'view', '--views', ','.join(VIEWS),
                                '--size', 768, '--ortho', '--color', colour, '--surface-normals', 'smooth',
                                '--units', 'mm', '--transparent', '--lighting', lighting,
                                *camera_args, *transform_args),
                        directory, 'render-' + name, timeout=90, memory_gib=3)
    require_engine(result)
    images = {view: artifact(out / ('view-' + {'left': 'right', 'right': 'left'}.get(view, view) + '.png'))
              for view in VIEWS}
    return {'key': key, 'images': images, 'sidecar': artifact(out / 'view-views.json'),
            'cameras': artifact(out / 'view-cameras.json')}
