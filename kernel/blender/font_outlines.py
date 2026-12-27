"""Export editable Blender font curves and sampled contours for solid lettering."""
import argparse
import json
from pathlib import Path
import sys

import bpy
from mathutils.geometry import interpolate_bezier

ROOT=Path(__file__).resolve().parents[2]
sys.path.insert(0,str(ROOT))
from kernel.shared.evidence import artifact,read_json,verify,write_json


def main():
    p=argparse.ArgumentParser();p.add_argument('--request',type=Path,required=True)
    p.add_argument('--output',type=Path,required=True)
    args=p.parse_args(sys.argv[sys.argv.index('--')+1:]);r=read_json(args.request)
    if not isinstance(r['content'],str) or not 1<=len(r['content'])<=64:raise ValueError('Use 1–64 characters')
    if not isinstance(r['height_mm'],(int,float)) or not 1<=r['height_mm']<=100:raise ValueError('Height must be 1–100 mm')
    bpy.ops.wm.read_factory_settings(use_empty=True)
    curve=bpy.data.curves.new('Editable exact lettering','FONT');curve.body=r['content']
    curve.font=bpy.data.fonts.load(str(verify(r['font'])));curve.font.pack()
    curve.align_x='CENTER';curve.align_y='BOTTOM_BASELINE';curve.size=1;curve.resolution_u=24
    obj=bpy.data.objects.new('Editable exact lettering',curve);bpy.context.collection.objects.link(obj)
    bpy.context.view_layer.update();curve.size=r['height_mm']/obj.dimensions.y;bpy.context.view_layer.update()
    copy=obj.copy();copy.data=obj.data.copy();bpy.context.collection.objects.link(copy)
    bpy.context.view_layer.objects.active=copy;copy.select_set(True);bpy.ops.object.convert(target='CURVE')
    outline=bpy.context.object;contours=[]
    for spline in outline.data.splines:
        if not spline.use_cyclic_u:raise ValueError('Open font outline')
        points=[]
        if spline.type=='BEZIER':
            nodes=spline.bezier_points
            for a,b in zip(nodes,list(nodes[1:])+[nodes[0]]):
                points.extend([[float(v.x),float(v.y)] for v in interpolate_bezier(a.co,a.handle_right,b.handle_left,b.co,25)[:-1]])
        else:points=[[float(v.co.x),float(v.co.y)] for v in spline.points]
        contours.append(points)
    if not contours or sum(map(len,contours))>100000:raise ValueError('Invalid contour budget')
    args.output.mkdir();outline.hide_render=True;outline.hide_set(True)
    bpy.ops.wm.save_as_mainfile(filepath=str(args.output/'editable-font.blend'))
    write_json(args.output/'outlines.json',{'schema':'3dp/font-outlines/1','request':artifact(args.request),
        'font':r['font'],'content':r['content'],'height_mm':r['height_mm'],'contours':contours,
        'editable':artifact(args.output/'editable-font.blend'),'sampling':'24 points per cubic Bezier segment'})


if __name__=='__main__':main()
