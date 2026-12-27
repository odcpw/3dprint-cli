"""Exact font coverage preflight for a bounded editable relief request."""
import argparse
import math
from pathlib import Path
import unicodedata

from .evidence import Failure,artifact,read_json,verify,write_json


def validate(request):
    required={'schema','content','geometry_sha256','selection','font','font_license','size_mm',
              'stroke_offset_mm','relief_mm','overlap_mm','text_voxel_mm','frame'}
    if not isinstance(request,dict) or set(request)!=required or request['schema']!='3dp/text-relief/1':
        raise Failure('text_schema','Expected exact 3dp/text-relief/1 fields.',2)
    content=request['content']
    if not isinstance(content,str) or not 1<=len(content)<=128 or not content.strip() or any(unicodedata.category(c).startswith('C') for c in content):
        raise Failure('text_content','Use 1–128 visible UTF-8 characters on one line.',2)
    for name in ('size_mm','relief_mm','overlap_mm','stroke_offset_mm'):
        value=request[name]
        if type(value) not in (float,int) or not math.isfinite(value) or value<0 or value>200 or (name!='stroke_offset_mm' and value==0):
            raise Failure('text_dimension','Invalid physical text dimension: '+name,2)
    pitch=request['text_voxel_mm']
    if type(pitch) not in (int,float) or not .02<=pitch<=.1:
        raise Failure('text_resolution','Text-only voxel pitch must be 0.02–0.1 mm.',2)
    if request['stroke_offset_mm']>=(request['relief_mm']+request['overlap_mm'])/2:
        raise Failure('text_stroke','Rounded stroke radius must be less than half the total relief/overlap depth.',2)
    for name in ('font','font_license','selection'):verify(request[name])
    if Path(request['font']['path']).stat().st_size>32*1024**2:raise Failure('text_font','Font exceeds 32 MiB.',2)
    frame=request['frame']
    if not isinstance(frame,list) or len(frame)!=4 or any(not isinstance(row,list) or len(row)!=4 or any(type(v) not in (int,float) or not math.isfinite(v) for v in row) for row in frame):
        raise Failure('text_frame','Placement requires a finite rigid 4×4 millimetre frame.',2)
    if frame[3]!=[0,0,0,1]:raise Failure('text_frame','Frame must be affine.',2)
    columns=[[frame[i][j] for i in range(3)] for j in range(3)]
    if any(abs(sum(a*b for a,b in zip(columns[i],columns[j]))-(i==j))>1e-5 for i in range(3) for j in range(3)):
        raise Failure('text_frame','Frame axes must be orthonormal; scale is specified separately.',2)
    a,b,c=columns
    determinant=a[0]*(b[1]*c[2]-b[2]*c[1])-a[1]*(b[0]*c[2]-b[2]*c[0])+a[2]*(b[0]*c[1]-b[1]*c[0])
    if determinant<0:raise Failure('text_frame','Reflected lettering frame is not supported.',2)
    return request


def coverage(path,output):
    from fontTools.ttLib import TTFont
    import fontTools
    source=artifact(path);request=validate(read_json(verify(source)))
    with TTFont(verify(request['font'])) as font:
        if 'fvar' in font:raise Failure('text_font','Use an explicit static font instance, not unspecified variable axes.',2)
        mapping=font.getBestCmap() or {}
        missing=[f'U+{ord(c):04X}' for c in request['content'] if ord(c) not in mapping or mapping.get(ord(c))=='.notdef']
        if missing:raise Failure('text_glyphs','Missing font glyphs: '+', '.join(sorted(set(missing))),2)
    verify(source)
    write_json(output,{'schema':'3dp/font-coverage/1','request':source,'font':request['font'],
                       'content':request['content'],'fonttools_version':fontTools.__version__,
                       'glyphs':{f'U+{ord(c):04X}':mapping[ord(c)] for c in request['content']},
                       'scope':'Character coverage only; rendered spelling and cursive joins need visual review.'})


if __name__=='__main__':
    parser=argparse.ArgumentParser();parser.add_argument('--request',type=Path,required=True);parser.add_argument('--output',type=Path,required=True)
    args=parser.parse_args();coverage(args.request,args.output)
