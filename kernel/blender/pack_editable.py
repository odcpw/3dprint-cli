"""Save a new self-contained editable copy; never overwrite the source blend."""
import argparse
import hashlib
import json
from pathlib import Path
import sys

import bpy

sys.path.insert(0,str(Path(__file__).resolve().parents[2]))
from kernel.shared.evidence import artifact,verify,write_json


def main():
    parser=argparse.ArgumentParser();parser.add_argument('--source',type=Path,required=True)
    parser.add_argument('--output',type=Path,required=True);parser.add_argument('--report',type=Path,required=True)
    args=parser.parse_args(sys.argv[sys.argv.index('--')+1:]);source=artifact(args.source)
    if args.output.exists() or args.report.exists():raise ValueError('Editable output/report already exists')
    bpy.ops.wm.open_mainfile(filepath=str(verify(source)))
    external=[];fonts=[]
    for kind,items in [('image',bpy.data.images),('font',bpy.data.fonts)]:
        for item in items:
            if kind=='font' and item.filepath and item.filepath!='<builtin>':
                data=bytes(item.packed_file.data) if item.packed_file else Path(bpy.path.abspath(item.filepath)).read_bytes()
                fonts.append({'name':item.name,'sha256':hashlib.sha256(data).hexdigest()})
            if item.packed_file or not item.filepath or item.filepath=='<builtin>':continue
            if kind=='image' and item.source not in ('FILE','SEQUENCE','MOVIE','TILED'):continue
            if kind=='image' and item.source!='FILE':raise ValueError('Animated/tiled external images are not supported in an editable print package')
            path=Path(bpy.path.abspath(item.filepath))
            external.append({'kind':kind,'asset':artifact(path)})
    bpy.ops.file.pack_all()
    for kind,items in [('image',bpy.data.images),('font',bpy.data.fonts)]:
        for item in items:
            if item.filepath and item.filepath!='<builtin>' and not item.packed_file and (kind=='font' or item.source=='FILE'):
                raise ValueError('Required editable asset was not packed: '+item.name)
    bpy.ops.wm.save_as_mainfile(filepath=str(args.output),check_existing=False)
    verify(source)
    write_json(args.report,{'schema':'3dp/editable-package/1','source':source,'output':artifact(args.output),
                            'external_assets_packed':external,'fonts':fonts,'self_contained':True})


if __name__=='__main__':main()
