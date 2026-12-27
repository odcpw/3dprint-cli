"""Save native editable Bezier strands beside their independently checked assembly."""
import argparse
from pathlib import Path
import sys
import bpy
from mathutils import Vector,Matrix

ROOT=Path(__file__).resolve().parents[2]
sys.path.insert(0,str(ROOT));sys.path.insert(0,str(Path(__file__).resolve().parent))
from kernel.shared.evidence import artifact,read_json,verify
import solidify


def import_stl(path):
    # solidify.import_mesh deliberately joins all scene meshes and removes curves.
    # A scene retaining construction objects needs an additive import instead.
    if path.suffix.lower()!='.stl':raise ValueError('Editable assembly requires STL inputs')
    bpy.ops.object.select_all(action='DESELECT')
    bpy.ops.wm.stl_import(filepath=str(path))
    return bpy.context.view_layer.objects.active


def main():
    p=argparse.ArgumentParser();p.add_argument('--request',type=Path,required=True)
    p.add_argument('--source',type=Path,required=True);p.add_argument('--assembled',type=Path,required=True)
    p.add_argument('--output',type=Path,required=True)
    p.add_argument('--transform',type=Path,help='Recorded assembly-to-final affine transform')
    a=p.parse_args(sys.argv[sys.argv.index('--')+1:]);request=artifact(a.request);r=read_json(verify(request))
    if artifact(a.source)['sha256']!=r['geometry_sha256']:raise ValueError('Wrong original geometry')
    if a.output.exists() or a.output.with_suffix('.png').exists():raise FileExistsError(a.output)
    transform=Matrix(read_json(a.transform)) if a.transform else Matrix.Identity(4)
    bpy.ops.wm.read_factory_settings(use_empty=True)
    base=import_stl(a.source);base.name='Original crown before lettering replacement'
    base.hide_render=True;base.hide_set(True)
    editable=bpy.data.collections.new('Editable round Bezier lettering and connections');bpy.context.scene.collection.children.link(editable)
    for entry in r['curves']:
        curve=bpy.data.curves.new(entry['name'],'CURVE');curve.dimensions='3D'
        curve.resolution_u=24;curve.bevel_depth=entry['radius_mm'];curve.bevel_resolution=5;curve.use_fill_caps=True
        spline=curve.splines.new('BEZIER');segments=entry['segments_mm'];spline.bezier_points.add(len(segments))
        for index,point in enumerate(spline.bezier_points):
            point.co=segments[index][0] if index<len(segments) else segments[-1][3]
            point.handle_left_type='FREE';point.handle_right_type='FREE'
            point.handle_left=segments[index-1][2] if index else 2*point.co-Vector(segments[0][1])
            point.handle_right=segments[index][1] if index<len(segments) else 2*point.co-Vector(segments[-1][2])
        obj=bpy.data.objects.new(entry['name'],curve);editable.objects.link(obj)
        obj.matrix_world=transform
        obj.hide_render=True;obj.hide_set(True)
    for index,bounds in enumerate(r.get('clear_boxes_mm',[])):
        lo,hi=map(Vector,bounds);bpy.ops.mesh.primitive_cube_add(size=1,location=(lo+hi)/2)
        obj=bpy.context.object;obj.name=f'Explicit old-lettering clearance {index+1}';obj.scale=hi-lo
        obj.hide_render=True;obj.hide_set(True)
    result=import_stl(a.assembled);result.name='Prepared assembly — see inspection report'
    for polygon in result.data.polygons:polygon.use_smooth=True
    bpy.context.scene.unit_settings.system='METRIC';bpy.context.scene.unit_settings.scale_length=.001
    bpy.context.scene.unit_settings.length_unit='MILLIMETERS'
    bpy.context.scene['3dp_curve_request']=str(a.request);bpy.context.scene['3dp_curve_request_sha256']=request['sha256']
    bpy.context.scene['editing_notes']='Final mesh visible. Unhide native Bezier objects to edit control points/radii; original crown and clearance boxes retained. Regenerate and recheck the solid after editing.'
    solidify.select_only(result)
    scene=bpy.context.scene;scene.render.engine='BLENDER_WORKBENCH'
    scene.display.shading.light='STUDIO';scene.display.shading.color_type='SINGLE'
    scene.display.shading.single_color=(.76,.70,.80);scene.display.shading.show_cavity=True
    scene.display.shading.cavity_type='BOTH';scene.display.shading.show_shadows=False
    scene.display.shading.background_type='WORLD';scene.world=bpy.data.worlds.new('Preview background')
    scene.world.color=(.12,.14,.16)
    camera=bpy.data.cameras.new('Front preview');camera.type='ORTHO';camera.ortho_scale=200
    camera.clip_start=.1;camera.clip_end=2000
    cam=bpy.data.objects.new('Front preview',camera);scene.collection.objects.link(cam)
    cam.location=(0,-400,37.5);cam.rotation_euler=(Vector((0,0,37.5))-cam.location).to_track_quat('-Z','Y').to_euler()
    scene.camera=cam;scene.render.resolution_x=1400;scene.render.resolution_y=700
    scene.render.resolution_percentage=100;scene.render.image_settings.file_format='PNG'
    for screen in bpy.data.screens:
        for area in screen.areas:
            if area.type=='VIEW_3D':
                area.spaces.active.region_3d.view_location=Vector((0,0,35));area.spaces.active.region_3d.view_distance=230
                area.spaces.active.clip_end=10000
    bpy.ops.wm.save_as_mainfile(filepath=str(a.output));verify(request)
    scene.render.filepath=str(a.output.with_suffix('.png'));bpy.ops.render.render(write_still=True)


if __name__=='__main__':main()
