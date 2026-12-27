import * as THREE from 'three';
import {upperBound,headAt,frameAt,beadState,thermalBracket,fractionAt,section,validatePlayback} from './playback-data.js';
const $=id=>document.getElementById(id);
const ring=14,vertices=ring*2+2,indicesPerBead=ring*12;
export async function createPlayer(studio,report,cutPlane,onMode) {
  const response=await fetch(report.playback.path);if(!response.ok)throw Error('Playback metadata is unavailable');
  const data=await response.json(),binary=await fetch(data.samples.path);if(!binary.ok)throw Error('Thermal history is unavailable');
  const samples=new Float32Array(await binary.arrayBuffer());validatePlayback(data,samples,report);
  const n=data.beads.length,xyz=new Float32Array(n*vertices*3),colour=new Float32Array(xyz.length),indices=new Uint32Array(n*indicesPerBead);
  const base=new Float32Array(n*vertices*3),thermal=new Float32Array(n*vertices*4);
  for(let k=0;k<n;k++) {
    const b=data.beads[k],dx=b[2]-b[0],dy=b[3]-b[1],length=Math.hypot(dx,dy),nx=-dy/length,ny=dx/length,p=section(b),v=k*vertices;
    for(let end=0;end<2;end++)for(let j=0;j<ring;j++){
      const offset=(v+end*ring+j)*3;
      base.set([b[end*2]+nx*p[j][0],b[end*2+1]+ny*p[j][0],b[4]+p[j][1]],offset);
    }
    base.set([b[0],b[1],b[4]],(v+ring*2)*3);base.set([b[2],b[3],b[4]],(v+ring*2+1)*3);
    let o=k*indicesPerBead;
    for(let j=0;j<ring;j++){
      const next=(j+1)%ring;
      // Double-sided material; consistent winding gives stable vertex normals.
      indices.set([v+j,v+next,v+ring+j,v+next,v+ring+next,v+ring+j,
        v+ring*2,v+next,v+j,v+ring*2+1,v+ring+j,v+ring+next],o);o+=12;
    }
  }
  xyz.set(base);
  const geometry=new THREE.BufferGeometry();geometry.setAttribute('position',new THREE.BufferAttribute(xyz,3).setUsage(THREE.DynamicDrawUsage));geometry.setAttribute('color',new THREE.BufferAttribute(colour,3).setUsage(THREE.DynamicDrawUsage));geometry.setIndex(new THREE.BufferAttribute(indices,1));geometry.computeVertexNormals();geometry.setDrawRange(0,0);
  const mesh=new THREE.Mesh(geometry,new THREE.MeshStandardMaterial({vertexColors:true,roughness:.63,side:THREE.DoubleSide,clippingPlanes:[cutPlane]}));
  geometry.setAttribute('thermalState',new THREE.BufferAttribute(thermal,4).setUsage(THREE.DynamicDrawUsage));
  const displayClock={value:0},thermalEnabled={value:1};
  const palette=['#427d99','#e5bf57','#dc4934','#969d9b'].map(s=>new THREE.Color(s));
  mesh.material.onBeforeCompile=shader=>{
    shader.uniforms.replayTime=displayClock;shader.uniforms.thermalEnabled=thermalEnabled;
    for(let i=0;i<palette.length;i++)shader.uniforms[`thermalPalette${i}`]={value:palette[i]};
    shader.vertexShader=`
      attribute vec4 thermalState;
      uniform float replayTime; uniform float thermalEnabled;
      uniform vec3 thermalPalette0,thermalPalette1,thermalPalette2,thermalPalette3;
    `+shader.vertexShader;
    shader.vertexShader=shader.vertexShader.replace('#include <color_vertex>',`
      #include <color_vertex>
      if(thermalEnabled>0.5) {
        float duration=thermalState.w-thermalState.z;
        float f=duration>0.0?clamp((replayTime-thermalState.z)/duration,0.0,1.0):0.0;
        float t=mix(thermalState.x,thermalState.y,f);
        vColor.rgb=t < -999.0 ? thermalPalette3 : (t<100.0?
          mix(thermalPalette0,thermalPalette1,clamp((t-35.0)/65.0,0.0,1.0)):
          mix(thermalPalette1,thermalPalette2,clamp((t-100.0)/120.0,0.0,1.0)));
      }
    `);
  };
  mesh.frustumCulled=false;mesh.visible=false;studio.scene.add(mesh);
  const head=new THREE.Group();
  // Schematic head locator. Only the tip location and nominal 0.4 mm outlet carry dimensions.
  const nozzle=new THREE.Mesh(new THREE.CylinderGeometry(.75,.2,1.5,16),new THREE.MeshStandardMaterial({color:0x9d7042,metalness:.55,roughness:.38}));
  nozzle.rotation.x=Math.PI/2;nozzle.position.z=.75;head.add(nozzle);
  const cage=new THREE.LineSegments(new THREE.EdgesGeometry(new THREE.BoxGeometry(3,3,2)),new THREE.LineBasicMaterial({color:0x345c62,transparent:true,opacity:.5}));cage.position.z=2.5;head.add(cage);head.visible=false;studio.scene.add(head);
  let active=false,playing=false,time=0,lastStamp=null,raf=0,previousCount=0,lastFrame=null,selected=null;
  const end=data.frames.at(-1).time_s,printEnd=data.timing.known_time_s;
  $('timeline').max=Math.ceil(end*100)/100;$('playback').hidden=false;$('playback-scope').textContent=data.scope;
  $('playback-timing').textContent=data.timing.complete?'Resolved G-code clock':`Lower-bound clock · unresolved: ${data.timing.gaps.map(g=>`${g.name} (line ${g.line})`).join(', ')}`;
  const cold=new THREE.Color('#427d99'),warm=new THREE.Color('#e5bf57'),hot=new THREE.Color('#dc4934'),unknown=new THREE.Color('#969d9b'),white=new THREE.Color('#e6e3d8'),c=new THREE.Color();
  function paint(k,state) {
    const t=state.temperature;
    if($('thermal-colour').checked){if(!Number.isFinite(t))c.copy(unknown);else if(t<100)c.copy(cold).lerp(warm,Math.max(0,Math.min(1,(t-35)/65)));else c.copy(warm).lerp(hot,Math.max(0,Math.min(1,(t-100)/120)));}else c.copy(white);
    const bracket=thermalBracket(data,samples,k,time).map(v=>Number.isFinite(v)?v:-1000);
    for(let j=0;j<vertices;j++){const o=(k*vertices+j)*3;colour[o]=c.r;colour[o+1]=c.g;colour[o+2]=c.b;xyz[o+2]=base[o+2]-state.drop;thermal.set(bracket,(k*vertices+j)*4);}
  }
  function resetEnd(k) { for(let j=0;j<vertices;j++){const o=(k*vertices+j)*3;xyz[o]=base[o];xyz[o+1]=base[o+1];} }
  function probe(k) {
    selected=k;const b=data.beads[k],state=beadState(data,samples,k,time);if(!state)return;
    $('picked').hidden=false;$('picked').textContent=`Line ${b[12]} · ${Number.isFinite(state.temperature)?state.temperature.toFixed(1)+' °C':'temperature unavailable'} · ${(b[16]*100).toFixed(1)}% flow`;
    $('probe-title').textContent=`Playback bead ${k+1} · G-code line ${b[12]}`;
    $('probe-help').textContent=state.to>state.from?`Temperature reconstructed between ${state.from.toFixed(2)} and ${state.to.toFixed(2)} s. Centre-cell estimate.`:state.birth?'Fresh deposition temperature; first thermal snapshot pending.':`Thermal sample at ${state.sampledAt.toFixed(2)} s. Centre-cell estimate.`;
    $('probe').replaceChildren();
    for(const [label,value] of [['Temperature',Number.isFinite(state.temperature)?`${state.temperature.toFixed(1)} °C`:'No thermal cell'],['Live strand drop',`${state.drop.toFixed(3)} mm`],['Delivered / commanded flow',`${(b[16]*100).toFixed(1)} %`],['Support at deposition',`${(b[15]*100).toFixed(0)} %`],['Deposited area',`${b[17].toFixed(4)} mm²`]]){const dt=document.createElement('dt'),dd=document.createElement('dd');dt.textContent=label;dd.textContent=value;$('probe').append(dt,dd);}
  }
  function show(force=false) {
    displayClock.value=time;thermalEnabled.value=$('thermal-colour').checked?1:0;
    const count=upperBound(data.beads,time,b=>b[8]),f=frameAt(data,time);
    if(previousCount)resetEnd(previousCount-1);
    const fullUpdate=force||f!==lastFrame||count<previousCount;
    if(fullUpdate)for(let k=0;k<count;k++)paint(k,beadState(data,samples,k,time));
    else for(let k=previousCount;k<count;k++)paint(k,beadState(data,samples,k,time));
    if(count){const k=count-1,b=data.beads[k],fraction=fractionAt(data,b,time);for(let j=0;j<ring;j++){const o=(k*vertices+ring+j)*3;xyz[o]-=(1-fraction)*(b[2]-b[0]);xyz[o+1]-=(1-fraction)*(b[3]-b[1]);}const o=(k*vertices+ring*2+1)*3;xyz[o]-=(1-fraction)*(b[2]-b[0]);xyz[o+1]-=(1-fraction)*(b[3]-b[1]);}
    geometry.setDrawRange(0,count*indicesPerBead);
    const from=fullUpdate?0:Math.max(0,Math.min(previousCount,count)-1),to=Math.max(previousCount,count);
    geometry.attributes.position.clearUpdateRanges();geometry.attributes.position.addUpdateRange(from*vertices*3,(to-from)*vertices*3);geometry.attributes.position.needsUpdate=true;
    if(fullUpdate||count>previousCount){const start=fullUpdate?0:previousCount;geometry.attributes.color.clearUpdateRanges();geometry.attributes.color.addUpdateRange(start*vertices*3,(count-start)*vertices*3);geometry.attributes.color.needsUpdate=true;geometry.attributes.thermalState.clearUpdateRanges();geometry.attributes.thermalState.addUpdateRange(start*vertices*4,(count-start)*vertices*4);geometry.attributes.thermalState.needsUpdate=true;}
    const h=headAt(data,time);head.visible=active&&$('show-head').checked&&!!h.position&&time<=printEnd;
    if(h.position)head.position.set(...h.position);
    $('timeline').value=time;$('play-time').textContent=`${time.toFixed(1)} / ${end.toFixed(1)} s`;
    $('play-state').textContent=`${time>printEnd?'Cooling after known print end':h.move?`${h.move.macro?`${h.move.macro} · head position unresolved`:h.move.role||h.move.kind} · line ${h.move.line}`:'Before known motion'} · ${count.toLocaleString()} deposited elements`;
    const next=data.frames[upperBound(data.frames,time,f=>f.time_s)];
    $('sample-state').textContent=data.temperature_reconstruction==='linear_heat_input_gated'&&next?`Continuous temperature · recorded states ${f?f.time_s.toFixed(1):'birth'} → ${next.time_s.toFixed(1)} s`:f?`Recorded thermal state ${f.time_s.toFixed(1)} s`:'Awaiting first thermal frame';
    $('surface-label').textContent=`${playing?'Playing':'Paused'} · ${time.toFixed(1)} s · ${count.toLocaleString()} beads`;
    $('legend').textContent=$('thermal-colour').checked?'Cell temperature: blue 35 °C · gold 100 °C · red 220 °C · grey unavailable':'Deposition sections + recorded live strand bending';
    document.body.dataset.playbackTime=time.toFixed(3);document.body.dataset.visibleBeads=count;
    previousCount=count;lastFrame=f;if(selected!==null){if(selected<count)probe(selected);else{selected=null;$('picked').hidden=true;$('probe').replaceChildren();$('probe-title').textContent='Click a deposited bead';$('probe-help').textContent='The previously selected bead has not been deposited yet.';}}studio.render();
  }
  function pause(){playing=false;lastStamp=null;cancelAnimationFrame(raf);$('play').textContent='Play';if(active)show();}
  function tick(stamp){if(!playing)return;if(lastStamp!==null)time=Math.min(end,time+Math.min(.25,(stamp-lastStamp)/1000)*Number($('speed').value));lastStamp=stamp;show();if(time>=end)pause();else raf=requestAnimationFrame(tick);}
  function mode(value){pause();active=value;mesh.visible=value;head.visible=false;onMode(value);$('mode').value=value?'playback':'final';if(value)show(true);else studio.render();}
  function seek(value){pause();time=Number.isFinite(value)?Math.max(0,Math.min(end,value)):0;if(!active)mode(true);show(true);}
  $('mode').onchange=()=>mode($('mode').value==='playback');
  $('play').onclick=()=>{if(playing){pause();return;}if(!active)mode(true);if(time>=end)time=0;playing=true;lastStamp=null;$('play').textContent='Pause';raf=requestAnimationFrame(tick);};
  $('seek-form').onsubmit=e=>{e.preventDefault();seek(Number($('seek-time').value));};
  $('timeline').oninput=()=>seek(Number($('timeline').value));$('restart').onclick=()=>seek(0);
  $('first-material').onclick=()=>seek(data.beads.find(b=>b[13]<=3)?.[8]||0);
  $('print-end').onclick=()=>seek(printEnd);$('thermal-colour').onchange=()=>{if(!active)mode(true);show(true);};$('show-head').onchange=()=>{if(!active)mode(true);show();};
  document.addEventListener('visibilitychange',()=>{if(document.hidden)pause();});
  window.addEventListener('pagehide',pause);
  return {data,mesh,seek,mode,get active(){return active;},get time(){return time;},probeHit(hit){pause();probe(Math.floor(hit.faceIndex/(indicesPerBead/3)));},replayLine(line){const b=data.beads.find(b=>b[12]===line);if(b)seek(Math.max(0,b[8]-.05));}};
}
