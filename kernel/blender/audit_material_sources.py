"""Read-only closure audit for mixed-material evaluated scene objects.

Run under bounded Blender with `-- source.blend construction-recipe.json report.json`.
This identifies when a painted face patch cannot define an interior volume.
"""
import bpy
import hashlib
import json
from mathutils import Matrix,Vector
from pathlib import Path
import sys

sys.path.insert(0,str(Path(__file__).resolve().parent))
from construct_scene import audit_mixed_material_solids

source,recipe_path,report_path=map(Path,sys.argv[sys.argv.index('--')+1:])
recipe=json.loads(recipe_path.read_text())
bpy.ops.wm.open_mainfile(filepath=str(source))
scene=bpy.context.scene
if scene.unit_settings.system!='METRIC' or abs(scene.unit_settings.scale_length-.001)>1e-8:
    raise ValueError('Source needs explicit metric millimetre units')
depsgraph=bpy.context.evaluated_depsgraph_get()
material_order=recipe['material_order']
copies=[]
for name in recipe['objects']:
    original=scene.objects[name]
    used={material.name if material else '__unassigned__'
          for material in original.data.materials}
    if len(used)<2:
        continue
    mesh=bpy.data.meshes.new_from_object(original.evaluated_get(depsgraph),depsgraph=depsgraph)
    source_slots=[material.name if material else '__unassigned__'
                  for material in original.data.materials]
    indices=[face.material_index for face in mesh.polygons]
    for face,index in zip(mesh.polygons,indices):
        face.material_index=material_order.index(recipe['source_material_map'][source_slots[index]])
    copy=bpy.data.objects.new(name,mesh)
    copy['3dp_source_name']=name
    scene.collection.objects.link(copy)
    copy.matrix_world=(Matrix.Translation(Vector(recipe.get('translations_mm',{}).get(name,[0,0,0])))
                       @ original.matrix_world)
    copies.append(copy)
audit=audit_mixed_material_solids(copies,material_order)
audit['source']={'path':str(source),'sha256':hashlib.sha256(source.read_bytes()).hexdigest()}
audit['recipe']={'path':str(recipe_path),'sha256':hashlib.sha256(recipe_path.read_bytes()).hexdigest()}
report_path.write_text(json.dumps(audit,indent=2)+'\n')
print(json.dumps({'mixed_objects':len(audit['mixed_objects']),
                  'closed_by_material':audit['closed_by_material'],
                  'report':str(report_path)}),flush=True)
