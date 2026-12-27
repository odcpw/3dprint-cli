import {test} from 'node:test';
import assert from 'node:assert/strict';
import {readPrintMesh, nearestBead} from './mesh-data.js';

function mesh(index=2) {
  const attributes=[{name:'colour',size:3},{name:'part',size:1},{name:'risk',size:3}];
  const header=new TextEncoder().encode(JSON.stringify({schema:'3dp/print-mesh/1',vertices:3,triangles:1,attributes}));
  const buffer=new ArrayBuffer(12+header.length+9*4+3*4+21*4), view=new DataView(buffer);
  new Uint8Array(buffer).set(new TextEncoder().encode('3DPMESH1'));view.setUint32(8,header.length,true);new Uint8Array(buffer).set(header,12);
  let offset=12+header.length;
  for(const n of [1,2,3,4,5,6,7,8,9]){view.setFloat32(offset,n,true);offset+=4;}
  for(const n of [0,1,index]){view.setUint32(offset,n,true);offset+=4;}
  for(let i=0;i<21;i++){view.setFloat32(offset,.5,true);offset+=4;}
  return buffer;
}
test('mesh reader preserves numerical coordinates and validates indices and truncation',()=>{
  const bytes=mesh(), parsed=readPrintMesh(bytes);
  assert.deepEqual([...parsed.position],[1,2,3,4,5,6,7,8,9]);
  assert.deepEqual([...parsed.indices],[0,1,2]);
  assert.equal(parsed.attributes.colour.length,9);
  assert.throws(()=>readPrintMesh(mesh(3)),/triangle index/);
  assert.throws(()=>readPrintMesh(bytes.slice(0,-4)),/Truncated/);
});
test('probe selects the local layer and does not attribute a distant string to a bead',()=>{
  const first=[0,0,0,10,0,.1,.4,.2,0,0,210,1,1,1,12,1,0];
  const second=[1,0,0,10,0,.3,.4,.2,0,0,215,1,1,1,14,2,0];
  assert.equal(nearestBead([first,second],{x:5,y:0,z:.4}),second);
  assert.equal(nearestBead([first,second],{x:5,y:0,z:.05}),first);
  assert.equal(nearestBead([first,second],{x:50,y:0,z:.4}),null);
});

const {targetContext,comparePredictions}=await import('./inspection-data.js');
test('span profile keeps short anchors, physical distances, and chain identity',()=>{
  const b=(id,start,end,support,chain=7)=>[id,start,0,end,0,.3,.4,.2,0,0,215,1,support,1,10,2,3,chain,.4];
  const beads=[b(0,0,2,1,6),b(1,0,1,1),b(2,1,1.2,0),b(3,1.2,1.3,1),b(4,1.3,3,0)];
  const rows=targetContext(beads,{chain:7,first:2,last:2},.05);
  assert.deepEqual(rows.map(r=>r.bead[0]),[1,2,3]);
  assert.ok(Math.abs(rows[2].to-rows[2].from-.1)<1e-12);
  assert.equal(rows[2].bead[12],1);
  assert.deepEqual(targetContext(beads,{chain:8,first:2,last:2}),[]);
});
test('refinement comparison refuses changed input or physics settings',()=>{
  const a={source:{sha256:'abc'},model:{profile_sha256:'def'},numerics:{thermal_mode:'field',ambient_c:35,post_print_cooling_s:240,element_mm:.5,raster_mm:.1},summary:{elements:200,bridge_spans:2,longest_bridge_mm:5,max_bridge_sag_mm:.02,max_substrate_c:100},runtime_executable_sha256:'x'};
  const b=structuredClone(a);b.numerics.element_mm=1;b.summary.elements=100;
  const r=comparePredictions(a,b);assert.equal(r.rows[0][2],1);assert.equal(r.rows[0][3],.5);assert.equal(r.sameExecutable,true);
  b.source.sha256='different';assert.match(comparePredictions(a,b).error,/Different G-code/);
  b.source.sha256='abc';b.numerics.ambient_c=45;assert.match(comparePredictions(a,b).error,/ambient/);
  b.numerics.ambient_c=35;b.numerics.bed_boundary='heater_target_floored_at_ambient_no_inertia';assert.match(comparePredictions(a,b).error,/bed boundary/);
});
