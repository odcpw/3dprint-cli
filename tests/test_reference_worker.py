"""Behavioral checks for immutable photo measurements and model comparison."""
import importlib.util
import json
from pathlib import Path
import shutil
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'vendor/print3d-reference/src'))
spec = importlib.util.spec_from_file_location('reference_worker', ROOT / 'kernel/reference/worker.py')
worker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(worker)
from PIL import Image, ImageDraw


def cube(path, size=20):
    # Closed outward-oriented box; actual STL geometry is read by the upstream comparator.
    a=[(0,0,0),(size,0,0),(size,size,0),(0,size,0),
       (0,0,size),(size,0,size),(size,size,size),(0,size,size)]
    faces=[(0,3,2,1),(4,5,6,7),(0,1,5,4),(1,2,6,5),(2,3,7,6),(3,0,4,7)]
    lines=['solid cube']
    for x,y,z,w in faces:
        for i,j,k in ((x,y,z),(x,z,w)):
            lines += ['facet normal 0 0 0','outer loop',*(f'vertex {a[v][0]} {a[v][1]} {a[v][2]}' for v in (i,j,k)),'endloop','endfacet']
    path.write_text('\n'.join(lines+['endsolid cube'])+'\n')

class ReferenceWorkflow(unittest.TestCase):
    def setUp(self):
        self.tmp=tempfile.TemporaryDirectory(prefix='3dp-reference-test-');self.addCleanup(self.tmp.cleanup)
        self.root=Path(self.tmp.name);self.counter=0
        self.photo=self.root/'photo.png'; im=Image.new('RGB',(200,200),'white')
        ImageDraw.Draw(im).rectangle((30,30,130,130),fill='black');im.save(self.photo)
        self.mesh=self.root/'cube.stl';cube(self.mesh)
    def apply(self,request,parent=None):
        self.counter+=1;p=self.root/f'request-{self.counter}.json';p.write_text(json.dumps(request))
        return worker.run(p,parent,self.root/f'attempt-{self.counter}')
    def test_measure_compare_and_hash_bound_history(self):
        a=self.apply({'action':'scale','photo':str(self.photo),'view':'front','reference':20,'points':[[30,30],[130,30]]})
        b=self.apply({'action':'measure','view':'front','name':'width','points':[[30,30],[130,30]]},a['record']['path'])
        self.assertEqual(b['result']['mm'],20.0);self.assertGreater(b['result']['tolerance_mm'],0)
        c=self.apply({'action':'outline','view':'front','points':[[30,30],[130,30],[130,130],[30,130]]},b['record']['path'])
        d=self.apply({'action':'compare','mesh':str(self.mesh)},c['record']['path'])
        self.assertTrue(d['passed']);self.assertGreater(d['result']['comparisons'][0]['iou'],0.9)
        self.assertTrue(Path(d['result']['comparisons'][0]['overlay']).is_file())
        self.assertIn('2D silhouette only',d['result']['scope'])
        wrong=self.root/'wrong.stl';cube(wrong,35)
        negative=self.apply({'action':'compare','mesh':str(wrong)},c['record']['path'])
        self.assertFalse(negative['passed'])
        custom=self.apply({'action':'compare','mesh':str(self.mesh),'thresholds':{'warn':0.85,'error':0.75}},c['record']['path'])
        self.assertEqual(custom['result']['thresholds'],{'warn':0.85,'error':0.75})
        with self.assertRaises(worker.Failure):self.apply({'action':'compare','mesh':str(self.mesh)},b['record']['path'])
        self.photo.write_bytes(b'changed')
        with self.assertRaises(worker.Failure) as error:
            self.apply({'action':'inspect'},c['record']['path'])
        self.assertEqual((error.exception.code,error.exception.exit_code),('artifact_changed',5))
    def test_rejects_invalid_reference_and_never_overwrites(self):
        for ref in (0,-1):
            with self.assertRaises(worker.Failure):self.apply({'action':'scale','photo':str(self.photo),'view':'front','reference':ref,'points':[[30,30],[130,30]]})
        request=self.root/'reuse.json';request.write_text('{"action":"inspect"}')
        target=self.root/'existing';target.mkdir();(target/'keep').write_text('original')
        with self.assertRaises(worker.Failure) as error:worker.run(request,None,target)
        self.assertEqual(error.exception.exit_code,5);self.assertEqual((target/'keep').read_text(),'original')
    def test_listing_rectification_and_explicit_unknowns(self):
        a=self.apply({'action':'listing','url':'https://shop.example/item','name':'bracket'})
        b=self.apply({'action':'listing_dimension','name':'width','mm':20,'quote':'width 20 mm','tolerance_mm':0.5},a['record']['path'])
        scaled=self.apply({'action':'scale','photo':str(self.photo),'view':'front','reference':'dim:width','points':[[30,30],[130,30]]},b['record']['path'])
        measured=self.apply({'action':'measure','view':'front','name':'height','points':[[30,30],[30,130]]},scaled['record']['path'])
        self.assertEqual(measured['result']['mm'],20.0);self.assertGreater(measured['result']['tolerance_mm'],0.5)
        c=self.apply({'action':'rectify','view':'front','photo':str(self.photo),'corners':[[30,30],[130,30],[130,130],[30,130]],'size_mm':[20,20]},b['record']['path'])
        self.assertTrue(Path(c['result']['photo']).is_file())
        d=self.apply({'action':'unknown','text':'Depth is not visible'},c['record']['path'])
        record=json.loads(Path(d['record']['path']).read_text());self.assertEqual(record['spec']['dims']['width']['source'],'listing')
        self.assertIn('Depth is not visible',record['spec']['unknowns'])
        with self.assertRaises(ValueError):self.apply({'action':'listing_dimension','name':'depth','mm':10},a['record']['path'])
        with self.assertRaises(ValueError):self.apply({'action':'meet','edge_a':[[0,0],[1,0]],'edge_b':[[0,1],[1,1]]})
    def test_fit_requires_context_and_bound_calibration_evidence(self):
        request={'action':'fits','pairs':[{'a':'a','b':'b','contact':False,'clearance_mm':0.2,'interference_mm':0}],
                 'declared':[{'a':'a','b':'b','kind':'slide'}],
                 'context':{'printer':'example','material':'PLA','process':'draft','nozzle_mm':0.4},
                 'clearances':{'press':0.05,'snug':0.1,'slide':0.2,'free':0.35}}
        a=self.apply(request);self.assertEqual(a['result']['pairs'][0]['verdict'],'ok');self.assertFalse(a['result']['calibrated'])
        request['calibrated']=True
        with self.assertRaises(worker.Failure):self.apply(request)
        evidence=self.root/'observation.json';evidence.write_text('{"measured":true}')
        request['evidence']=str(evidence);b=self.apply(request)
        self.assertTrue(b['result']['calibrated']);self.assertEqual(b['result']['evidence']['sha256'],worker.digest(evidence))

    def test_gcode_modes_and_unresolved_extrusion(self):
        gcode=self.root/'print.gcode'
        gcode.write_text('M82\nG92 E10\nG1 Z0.2\nG1 X1 E10.5\nG91\nG1 Z0.2\nG1 X1 E11.5\n')
        result=self.apply({'action':'analyze','mesh':str(self.mesh),'gcode':str(gcode)})['result']
        self.assertEqual(result['slice']['unresolved'],[])
        self.assertEqual([layer['z'] for layer in result['slice']['layers']],[0.2,0.4])
        self.assertAlmostEqual(result['slice']['total_extruded_mm'],1.5)
        gcode.write_text('G1 Z0.2\nG1 X1 E1\n')
        result=self.apply({'action':'analyze','mesh':str(self.mesh),'gcode':str(gcode)})['result']
        self.assertTrue(result['slice']['unresolved'])
        self.assertTrue(any(a['code']=='slice_unresolved' for a in result['advice']))
        gcode.write_text('G21\nM83\nT0\nG1 X1 E1\nT1\nG1 X2 E1\n')
        result=self.apply({'action':'analyze','mesh':str(self.mesh),'gcode':str(gcode)})['result']
        self.assertIn('multiple tool extrusion state is not supported',result['slice']['unresolved'])
        self.assertTrue(any(a['code']=='slice_unresolved' for a in result['advice']))

    @unittest.skipUnless(shutil.which('blender'),'Blender not installed')
    def test_model_slice_plan_and_handoff_artifact_integrity(self):
        script=self.root/'model.py'
        script.write_text('''import bpy\nfor name, x, color in [("body",0,"white"),("cap",25,"black")]:\n    bpy.ops.mesh.primitive_cube_add(size=10, location=(x,0,0))\n    part(bpy.context.active_object,name,color=color)\n''')
        request=self.root/'model-request.json';request.write_text(json.dumps({'action':'model','script':str(script)}))
        model=worker.run(request,None,self.root/'model-output',shutil.which('blender'))
        self.assertEqual({p['name'] for p in model['result']['parts']},{'body','cap'})
        plan=self.apply({'action':'slice_plan','route':'prusa','object':'body'},model['record']['path'])
        self.assertTrue(Path(plan['result']['model']).is_file())
        slice_dir=self.root/'slice';slice_dir.mkdir()
        gcode=slice_dir/'plate_1.gcode';gcode.write_text('M83\nG1 X1 E1\n')
        summary=slice_dir/'summary.json';summary.write_text(json.dumps({'schema':'3dp/slice-bundle/1','route':'prusaslicer',
            'source_model':{'path':plan['result']['model'],'sha256':plan['result']['sha256']},
            'gcode':{'path':'plate_1.gcode','sha256':worker.digest(gcode)}}))
        (slice_dir/'slice-record.json').write_text(json.dumps({'schema':'3dp/1','command':'slice','ok':True,'route':'prusaslicer',
            'model':{'sha256':plan['result']['sha256']},'summary':{'sha256':worker.digest(summary)},'config':'chosen.ini'}))
        handoff=self.apply({'action':'handoff','slice_summary':str(summary)},plan['record']['path'])
        self.assertTrue(Path(handoff['result']['handoff']).is_file())
        self.assertEqual(handoff['result']['slice']['profile']['config'],'chosen.ini')
        gcode.write_text('changed')
        with self.assertRaises(worker.Failure) as error:self.apply({'action':'handoff','slice_summary':str(summary)},plan['record']['path'])
        self.assertEqual(error.exception.code,'artifact_changed')
        Path(plan['result']['model']).write_bytes(b'changed')
        with self.assertRaises(worker.Failure) as error:self.apply({'action':'handoff'},plan['record']['path'])
        self.assertEqual(error.exception.code,'artifact_changed')

    @unittest.skipUnless(shutil.which('blender'),'Blender not installed')
    def test_multicolor_fused_object_is_not_flattened(self):
        script=self.root/'model.py'
        script.write_text('''import bpy\nfor name, x, color in [("a",0,"white"),("b",5,"black")]:\n    bpy.ops.mesh.primitive_cube_add(size=10, location=(x,0,0))\n    part(bpy.context.active_object,name,color=color,group="combined")\n''')
        request=self.root/'model-request.json';request.write_text(json.dumps({'action':'model','script':str(script)}))
        model=worker.run(request,None,self.root/'model-output',shutil.which('blender'))
        for route in ('prusa','qidi'):
            with self.assertRaises(worker.Failure) as error:self.apply({'action':'slice_plan','route':route,'object':'combined'},model['record']['path'])
            self.assertEqual(error.exception.code,'unsupported_color_mapping')

    @unittest.skipUnless(shutil.which('blender'),'Blender not installed')
    def test_multipart_overlap_is_reported(self):
        script=self.root/'model.py'
        script.write_text('''import bpy\nfor name, x in [("a",0),("b",5),("c",15)]:\n    bpy.ops.mesh.primitive_cube_add(size=10, location=(x,0,0))\n    part(bpy.context.active_object,name)\nfit("a","b","slide")\n''')
        request=self.root/'model-request.json';request.write_text(json.dumps({'action':'model','script':str(script)}))
        model=worker.run(request,None,self.root/'model-output',shutil.which('blender'))
        self.assertTrue(model['result']['fits'])
        pair=next(p for p in model['result']['fits'] if (p['a'],p['b'])==('a','b'))
        self.assertEqual(pair['overlap_status'],'checked')
        self.assertGreater(pair['intersection_volume_mm3'],0)
        touching=next(p for p in model['result']['fits'] if (p['a'],p['b'])==('b','c'))
        self.assertEqual(touching['intersection_volume_mm3'],0)
        request={'action':'fits','pairs':model['result']['fits'],'declared':model['result']['declared_fits'],
                 'context':{'printer':'example','material':'PLA','process':'draft','nozzle_mm':0.4},
                 'clearances':{'press':0.05,'snug':0.1,'slide':0.2,'free':0.35}}
        self.assertFalse(self.apply(request)['passed'])

if __name__=='__main__':unittest.main()
