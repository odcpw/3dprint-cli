"""Planar editable text relief with checked attachment to an explicitly selected surface."""
import argparse
import json
from pathlib import Path
import sys
import tomllib

import bpy
import numpy as np
from mathutils import Matrix,Vector
from mathutils.bvhtree import BVHTree

ROOT=Path(__file__).resolve().parents[2]
sys.path.insert(0,str(ROOT));sys.path.insert(0,str(Path(__file__).resolve().parent))
from kernel.shared.evidence import artifact,read_json,verify,write_json
from kernel.shared.text import validate
import solidify
import select_region


def apply(base,request,selected):
    """Frame +Z points out of the surface. All text footprint samples must overlap selection."""
    try:solidify.require_closed_surface(base)
    except ValueError as exc:raise ValueError('Text attachment requires a closed outward base; inspect and repair the selected candidate first') from exc
    vertices,faces,_,_,_=select_region.canonical(base)
    bvh=BVHTree.FromPolygons(vertices.tolist(),faces.tolist(),all_triangles=True)
    allowed=set(int(i) for i in selected)
    curve=bpy.data.curves.new('Editable relief source','FONT');curve.body=request['content']
    curve.font=bpy.data.fonts.load(str(verify(request['font'])));curve.align_x='CENTER';curve.align_y='BOTTOM_BASELINE'
    curve.size=1;curve.fill_mode='BOTH';curve.resolution_u=16
    text=bpy.data.objects.new('Editable relief source',curve);bpy.context.collection.objects.link(text)
    bpy.context.view_layer.update()
    if text.dimensions.y<=0:raise ValueError('Text has no visible outlines')
    scale=request['size_mm']/text.dimensions.y
    radius=request['stroke_offset_mm']
    half_depth=(request['relief_mm']+request['overlap_mm'])/2
    if radius>=half_depth:raise ValueError('Rounded stroke radius must be smaller than half the total relief/overlap depth')
    # A mitered 2D offset extends sharp font tips into new thin spikes. Rounded 3D bevels
    # thicken the glyph while keeping the requested total front/back relief extent.
    curve.bevel_depth=radius/scale;curve.bevel_resolution=4
    curve.extrude=(half_depth-radius)/scale
    frame=Matrix(request['frame']);mid=(request['relief_mm']-request['overlap_mm'])/2
    text.matrix_world=frame @ Matrix.Translation((0,0,mid)) @ Matrix.Scale(scale,4)
    bpy.context.view_layer.update()
    mesh=bpy.data.meshes.new_from_object(text.evaluated_get(bpy.context.evaluated_depsgraph_get()))
    operand=bpy.data.objects.new('Relief solid',mesh);bpy.context.collection.objects.link(operand)
    mesh.transform(text.matrix_world);mesh.update();mesh.calc_loop_triangles()
    if not len(mesh.polygons) or len(mesh.loop_triangles)>100000:raise ValueError('Text mesh is empty or exceeds 100,000 triangles')
    normal=frame.to_3x3() @ Vector((0,0,1));inverse=frame.inverted()
    # Project unique footprint vertices and front triangle centroids back onto the selected body.
    points={tuple(round(x,5) for x in (inverse @ v.co)[:2]) for v in mesh.vertices}
    for triangle in mesh.loop_triangles:
        centre=sum((inverse @ mesh.vertices[i].co for i in triangle.vertices),Vector())/3
        points.add((round(centre.x,5),round(centre.y,5)))
    if len(points)>200000:raise ValueError('Attachment exceeds the 200,000-point sample budget')
    misses=[]
    for x,y in sorted(points):
        origin=frame @ Vector((x,y,request['relief_mm']+.01))
        hit,_,face,distance=bvh.ray_cast(origin,-normal,request['relief_mm']+request['overlap_mm'])
        if hit is None or face not in allowed or distance>request['relief_mm']+request['overlap_mm']-.01:
            if len(misses)<12:misses.append([x,y])
    if misses:raise ValueError('Text footprint is not fully attached within the selected surface/overlap: '+str(misses))
    # Rounded glyphs and overlapping cursive joins can contain crossing walls. Reconstruct only
    # the newly generated text at the explicit requested pitch; the existing body is never remeshed.
    lo,hi=solidify.dims(operand)
    cells=int(np.prod(np.ceil(np.array(hi-lo)/request['text_voxel_mm'])+4))
    print(json.dumps({'stage':'text-only-reconstruction','bounds_mm':list(hi-lo),'bounding_voxels':cells}),file=sys.stderr,flush=True)
    if cells>2000000:
        raise ValueError('Text-only reconstruction exceeds the measured 2 million bounding-voxel budget; use a coarser permitted pitch or smaller text')
    solidify.voxel_remesh(operand,request['text_voxel_mm'])
    solidify.require_closed_surface(operand)
    original=base.copy();original.data=base.data.copy();original.name='Unmodified base source';bpy.context.collection.objects.link(original)
    original.hide_render=True;original.hide_set(True);text.hide_render=True;text.hide_set(True)
    before=solidify.check(base,128)
    mod=base.modifiers.new('Exact attached relief','BOOLEAN');mod.operation='UNION';mod.solver='EXACT';mod.object=operand;mod.use_self=True
    solidify.apply_modifier(base,mod)
    solidify.weld_seams(base,1e-7);solidify.triangulate_for_export(base)
    solidify.require_closed_surface(base)
    after=solidify.check(base,6000)
    if after['islands']!=before['islands'] or after['volume_mm3']<=before['volume_mm3']:
        raise ValueError('Union left floating text components or did not add relief volume')
    operand.hide_render=True;operand.hide_set(True)
    base['3dp_text_request']=json.dumps(request);curve.font.pack()
    return {'base':base,'source_text':text,'operand':operand,'checks':after,
            'attachment_samples':len(points),'original':original}


def main():
    parser=argparse.ArgumentParser();parser.add_argument('--source',type=Path,required=True)
    parser.add_argument('--request',type=Path,required=True);parser.add_argument('--coverage',type=Path,required=True)
    parser.add_argument('--output',type=Path,required=True)
    args=parser.parse_args(sys.argv[sys.argv.index('--')+1:])
    source=artifact(args.source);request=validate(read_json(args.request));coverage=read_json(args.coverage)
    if request['geometry_sha256']!=source['sha256']:raise ValueError('Text request targets different geometry')
    if coverage.get('font')!=request['font'] or coverage.get('content')!=request['content']:
        raise ValueError('Font coverage differs from requested text')
    verify(coverage['request'])
    bpy.ops.wm.read_factory_settings(use_empty=True);base=solidify.import_mesh(str(verify(source)))
    selected=select_region.load_selection(base,verify(request['selection']),source['sha256'])
    args.output.mkdir();result=apply(base,request,selected)
    solidify.export_stl(base,str(args.output/'prepared.stl'))
    bpy.ops.wm.save_as_mainfile(filepath=str(args.output/'editable.blend'))
    verify(source)
    with (ROOT/'profiles/thresholds-default.toml').open('rb') as stream:thresholds=tomllib.load(stream)
    write_json(args.output/'text.json',{'schema':'3dp/text-result/1','source':source,'request':artifact(args.request),
        'font_coverage':artifact(args.coverage),'selection':request['selection'],'content':request['content'],
        'prepared':artifact(args.output/'prepared.stl'),'editable':artifact(args.output/'editable.blend'),
        'checks':result['checks'],'attachment_samples':result['attachment_samples'],
        'text_only_reconstruction_pitch_mm':request['text_voxel_mm'],
        'thickness_limits':thresholds['gates'],'attachment':'sampled footprint overlap and closed union with unchanged component count',
        'scope':'Planar attached text; spelling, joins and final manufacturing checks remain separate.'})


if __name__=='__main__':main()
