import test from 'node:test';import assert from 'node:assert/strict';
import {headAt,beadState,thermalBracket,fractionAt,section,validatePlayback} from './playback-data.js';
const move={start_s:1,duration_s:2,start:[0,0,0],end:[10,0,0],length_mm:10,phases:[[1,0,10,5],[1,10,0,5]],line:10};
const b=[0,0,10,0,.1,.4,.2,1,1,3,2,220,10,0,0,1,1,.071,0,0];
test('head follows acceleration and never invents a location across an unknown macro',()=>{
 const d={moves:[move,{start_s:4,start:null,end:null,phases:[],length_mm:0}]};
 assert.equal(headAt(d,.5).position,null);assert.deepEqual(headAt(d,1.5).position,[1.25,0,0]);assert.deepEqual(headAt(d,3).position,[10,0,0]);assert.equal(headAt(d,4).position,null);
 assert.equal(fractionAt({moves:[move]},b,1.5),.125);
});
test('seeking cannot reveal future material, heat, or final bending',()=>{
 const d={beads:[b],frames:[{time_s:2,count:1,offset:0},{time_s:4,count:1,offset:2}]},samples=new Float32Array([150,.01,210,.02]);
 assert.equal(beadState(d,samples,0,.9),null);assert.equal(beadState(d,samples,0,1.5).temperature,220);
 assert.equal(beadState(d,samples,0,3.99).temperature,150);assert.equal(beadState(d,samples,0,4).temperature,210);
 assert.equal(beadState(d,samples,0,2.5).temperature,150); // Seek back after the hot frame.
 const p=section(b);assert.equal(p.length,14);assert.ok(p.every(([x,z])=>Math.abs(x)<=.2+1e-9&&Math.abs(z)<=.1+1e-9));
});
test('a mismatched or truncated history is rejected',()=>{
 const report={source:{sha256:'source'},model:{profile_sha256:'profile'}},d={...report,schema:'f3dprintsim/playback/1',samples:{count:2},beads:[b],frames:[{time_s:2,count:1,offset:0}]};
 validatePlayback(d,new Float32Array(2),report);
 assert.throws(()=>validatePlayback(d,new Float32Array(1),report),/Incomplete/);
 assert.throws(()=>validatePlayback({...d,source:{sha256:'other'}},new Float32Array(2),report),/different/);
});
test('continuous cooling uses temperatures and preserves sample values when seeking',()=>{
 const d={temperature_reconstruction:'linear_heat_input_gated',beads:[b],frames:[{time_s:2,count:1,offset:0},{time_s:4,count:1,offset:2}]},samples=new Float32Array([150,.01,80,.02]);
 for(const [t,expected] of [[2,150],[2.5,132.5],[3,115],[3.5,97.5],[4,80],[3,115]])
   assert.equal(beadState(d,samples,0,t).temperature,expected);
 assert.equal(beadState(d,samples,0,3).drop,samples[1]); // no future anchor/deformation
 assert.deepEqual(thermalBracket(d,samples,0,3),[150,80,2,4]);
 assert.equal(beadState(d,samples,0,.9),null);
});
test('reheating cannot be interpolated before a future heat-input event',()=>{
 const d={temperature_reconstruction:'linear_heat_input_gated',beads:[b],frames:[{time_s:2,count:1,offset:0},{time_s:4,count:1,offset:2,first_heat_input_s:3.5}]},samples=new Float32Array([80,0,140,.02]);
 assert.equal(beadState(d,samples,0,3.49).temperature,80);
 assert.equal(beadState(d,samples,0,3.5).temperature,80);
 assert.equal(beadState(d,samples,0,3.75).temperature,110);
 assert.equal(beadState(d,samples,0,4).temperature,140);
});
