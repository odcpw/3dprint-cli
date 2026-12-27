import * as THREE from 'three';
import {createStudio} from './studio.js';
import {readPrintMesh, nearestBead} from './mesh-data.js';
import {targetContext, comparePredictions} from './inspection-data.js';
import {createPlayer} from './preprint-player.js';

const $ = id => document.getElementById(id);
let studio, root, report, inspection, box, bed, cutPlane, marker;
let beads = [], loading = false;
let highlight, comparisonRequest = 0, player;
const cache = new Map();
const number = (v, places=2) => Number.isFinite(v) ? v.toFixed(places) : 'Unknown';
function row(dl, label, value) {
  const dt = document.createElement('dt'), dd = document.createElement('dd');
  dt.textContent = label;dd.textContent = value;dl.append(dt, dd);
}
function para(parent, text) { const p = document.createElement('p');p.textContent = text;parent.append(p);return p; }
async function get(path, binary=false) {
  const response = await fetch(path);if(!response.ok)throw Error(`${path}: HTTP ${response.status}`);
  return binary ? response.arrayBuffer() : response.json();
}
function fail(error) {
  $('error').hidden = false;$('error').textContent = `${error.message}. Serve this prediction directory over local HTTP if opening it as a file.`;
  document.body.dataset.error = error.message;
}
function frame(mode='iso') { if(box)studio.frame(box, mode); }
function showProbe(bead) {
  $('probe').replaceChildren();
  if(!bead){$('probe-title').textContent='No retained bead at this point';$('probe-help').textContent='Strings, blobs and removal scars do not have a separate bead probe.';return;}
  if(player){$('replay-bead').hidden=false;$('replay-bead').onclick=()=>player.replayLine(bead[14]);}
  $('picked').hidden=false;$('picked').textContent=`Line ${bead[14]} · ${number(bead[6])} mm wide · ${number(bead[11]*100,1)}% flow`;
  $('probe-title').textContent = `Bead ${bead[0] + 1} · G-code line ${bead[14]}`;
  $('probe-help').textContent = 'Nearest bead in the model. Temperatures describe deposition; shape values describe the final prediction.';
  for (const [label,value] of [
    ['Width',`${number(bead[6])} mm`],['Height',`${number(bead[7])} mm`],
    ['Melt at deposition',`${number(bead[10],1)} °C`],
    ['Delivered / commanded flow',`${number(bead[11] * 100,1)} %`],
    ['Support beneath bead',`${number(bead[12] * 100,0)} %`],
    ['Strand bending drop',`${number(bead[8],3)} mm`],['Local overhang drop',`${number(bead[9],3)} mm`],
    ['Weld healing index',bead[13] < 0 ? 'Not applicable' : number(bead[13],2)],
    ['Deposited at',`${number(bead[15],1)} s${report.timing.complete ? '' : ' (lower bound)'}`]
  ]) row($('probe'),label,value);
}
function makeMesh(data) {
  const geometry = new THREE.BufferGeometry();
  geometry.setAttribute('position',new THREE.BufferAttribute(data.position,3));
  geometry.setAttribute('color',new THREE.BufferAttribute(data.attributes.colour,3));
  geometry.setIndex(new THREE.BufferAttribute(data.indices,1));geometry.computeVertexNormals();
  const material = new THREE.MeshStandardMaterial({vertexColors:true,roughness:.52,metalness:0,side:THREE.DoubleSide,clippingPlanes:[cutPlane]});
  const mesh = new THREE.Mesh(geometry,material);
  mesh.userData = data;
  return mesh;
}
function setColour() {
  if(!root)return;
  const risk = $('colour').value === 'risk';
  root.geometry.setAttribute('color', new THREE.BufferAttribute(root.userData.attributes[risk ? 'risk' : 'colour'],3));
  $('legend').textContent = risk ? 'Model risk: cream low · amber warning · red high. Uncalibrated thresholds.' : 'Drag to orbit · scroll to zoom · click a bead';
  studio.render();
}
function clearTarget() {
  if(highlight){studio.scene.remove(highlight);highlight.geometry.dispose();highlight.material.dispose();highlight=null;}
  $('target').value='';$('span-detail').hidden=true;$('target-note').textContent='Ranked by maximum bead drop. Selecting a span cuts to its layer and brings it into view.';
}
function setCut(preserveTarget=false) {
  if(!root)return;
  if(!preserveTarget)clearTarget();
  if(marker)marker.visible=false;
  $('picked').hidden=true;
  $('probe').replaceChildren();
  $('probe-title').textContent='Click a deposited bead';
  $('probe-help').textContent='Inspect the nearest retained bead’s calculated dimensions and deposition conditions.';
  const full = Number($('cut').value) >= Number($('cut').max);
  cutPlane.constant = full ? 1e9 : Number($('cut').value);
  $('cut-value').textContent = full ? 'Full object' : `${number(cutPlane.constant)} mm`;
  studio.render();
}
const supportColour = fraction => fraction >= (inspection.support_threshold ?? .75) ? '#317c70' : fraction > 0 ? '#bd7c25' : '#b1483f';
function svgNode(name,attrs,text) {
  const node=document.createElementNS('http://www.w3.org/2000/svg',name);
  for(const [key,value] of Object.entries(attrs))node.setAttribute(key,value);
  if(text!==undefined)node.textContent=text;return node;
}
function selectTarget() {
  if(player?.active)player.mode(false);
  const choice=$('target').value;clearTarget();$('target').value=choice;
  if(choice===''){studio.render();return;}
  const target=report.inspection_targets[Number(choice)], context=targetContext(beads,target);
  if(!context.length){$('target-note').textContent='This span is not retained in the selected surface export.';return;}
  $('cut').value=Math.min(Number($('cut').max),target.z_mm+.01);setCut(true);
  const profile=$('contact-profile');profile.replaceChildren();const total=context.at(-1).to;
  const xyz=[],colours=[],bounds=new THREE.Box3();
  for(const {bead:b,from,to} of context) {
    const colour=supportColour(b[12]), selected=b[0]>=target.first && b[0]<=target.last;
    profile.append(svgNode('rect',{x:18+244*from/total,y:50-32*b[12],width:244*(to-from)/total,height:Math.max(2,32*b[12]),fill:colour}));
    // Keep the quantitative bar unchanged while making zero-contact intervals
    // easy to select: their hit area covers the chart column, not a 2 px line.
    const rect=svgNode('rect',{x:18+244*from/total,y:16,width:244*(to-from)/total,height:38,fill:'transparent',
      tabindex:0,role:'button',class:'contact-bin','aria-label':`Bead ${b[0]+1}, ${number(b[12]*100,0)} percent support, G-code line ${b[14]}`});
    rect.append(svgNode('title',{},`${number(from)}–${number(to)} mm: ${number(b[12]*100,0)}% support`));
    const probe=()=>{showProbe(b);marker.visible=true;marker.position.set((b[1]+b[3])/2,(b[2]+b[4])/2,b[5]+b[7]/2);studio.render();};
    rect.onclick=probe;rect.onkeydown=e=>{if(e.key==='Enter'||e.key===' '){e.preventDefault();probe();}};profile.append(rect);
    if(selected)profile.append(svgNode('rect',{x:18+244*from/total,y:57,width:244*(to-from)/total,height:3,fill:'#223a3b'}));
    const colour3=new THREE.Color(colour);
    for(const p of [[b[1],b[2],b[5]+b[7]/2+.015],[b[3],b[4],b[5]+b[7]/2+.015]]) {
      xyz.push(...p);colours.push(colour3.r,colour3.g,colour3.b);bounds.expandByPoint(new THREE.Vector3(...p));
    }
  }
  profile.append(svgNode('text',{x:18,y:12},'Support fraction · 100% at top'),svgNode('text',{x:18,y:79},'0'),svgNode('text',{x:262,y:79,'text-anchor':'end'},`${number(total)} mm`));
  const geometry=new THREE.BufferGeometry();geometry.setAttribute('position',new THREE.Float32BufferAttribute(xyz,3));geometry.setAttribute('color',new THREE.Float32BufferAttribute(colours,3));
  highlight=new THREE.LineSegments(geometry,new THREE.LineBasicMaterial({vertexColors:true,depthTest:false}));highlight.renderOrder=1;studio.scene.add(highlight);
  $('span-detail').hidden=false;$('span-facts').replaceChildren();
  for(const [key,value] of [['Endpoint distance',`${number(target.chord_mm,3)} mm`],['Unsupported path',`${number(target.path_length_mm,3)} mm`],['Maximum bead drop',`${number(target.deformation_mm,4)} mm`],['Support threshold',`${number((inspection.support_threshold??.75)*100,0)} %`],['Source',`G-code line ${target.gcode_line}`]])row($('span-facts'),key,value);
  $('target-note').textContent='Highlighted centreline is an inspection annotation. The dark bar beneath the profile marks the selected unsupported span; neighbouring anchors are included.';
  bounds.expandByScalar(1.4);studio.frame(bounds);
}
async function compare() {
  const request=++comparisonRequest;
  $('comparison').replaceChildren();$('comparison-note').textContent='Reading reference prediction…';
  try {
    const folder=new URL($('reference').value.trim().replace(/\/?$/,'/'),location.href);
    if(folder.origin!==location.origin)throw Error('Choose a prediction served from this same local server.');
    const reference=await get(new URL('simulation.json',folder));
    if(request!==comparisonRequest)return;
    const result=comparePredictions(report,reference);if(result.error)throw Error(result.error);
    const table=document.createElement('table'),thead=document.createElement('thead'),tr=document.createElement('tr');
    for(const label of ['Metric','Reference','Here']){const th=document.createElement('th');th.textContent=label;th.scope='col';tr.append(th);}thead.append(tr);table.append(thead);
    const tbody=document.createElement('tbody');
    for(const [label,unit,old,value] of result.rows) {
      const tr=document.createElement('tr'),th=document.createElement('th');th.textContent=label;th.scope='row';tr.append(th);
      for(const n of [old,value]){const td=document.createElement('td');td.textContent=`${number(n,unit==='mm'?3:unit==='°C'?1:0)}${unit?' '+unit:''}`;tr.append(td);}tbody.append(tr);
    }
    table.append(tbody);$('comparison').append(table);
    $('comparison-note').textContent=`Same G-code and profile. ${result.sameExecutable?'Same calculation executable.':'Different calculation executables; code changes may contribute.'} These rounded global summaries do not establish convergence or physical agreement. Tiny contact gaps also count as bridge spans.`;
    const link=document.createElement('a');link.href=folder.href;link.textContent='Open reference prediction';$('comparison').append(link);
    const url=new URL(location.href);url.searchParams.set('compare',folder.pathname);history.replaceState(null,'',url);
  } catch(error) {if(request===comparisonRequest)$('comparison-note').textContent=error.message;}
}
async function loadSurface(state) {
  if(loading)return; loading = true;$('supports').disabled = true;
  try {
    if(!cache.has(state)) {
      const path = state === 'keep' ? 'print.mesh' : 'print-removed.mesh';
      cache.set(state,makeMesh(readPrintMesh(await get(path,true))));
    }
    if(root)studio.scene.remove(root);
    root = cache.get(state);studio.scene.add(root);
    if(marker)marker.visible=false;
    beads = state === 'removed' ? inspection.beads.filter(b=>b[16] >= 0 && b[16] <= 3) : inspection.beads;
    $('surface-label').textContent = state === 'keep' ? 'Predicted final surface · supports retained' : 'Predicted surface after modelled support removal';
    setColour();setCut();document.body.dataset.surfaceLoaded = 'true';
  } finally {loading = false;$('supports').disabled = false;}
}
function populate() {
  $('filename').textContent = report.source.path.split(/[\\/]/).pop();
  const {summary,numerics,timing} = report;
  for(const [label,value] of [
    ['Deposited elements',summary.elements.toLocaleString()],
    ['Thermal calculation',numerics.thermal_mode === 'field' ? 'Growing field + reheating' : 'Lumped (no reheating)'],
    ['Resolved print time',`${number(timing.known_time_s,1)} s${timing.complete?'':' + unknown waits'}`],
    ['Path element spacing',`${number(numerics.element_mm)} mm`],
    ['Thermal plan cell',numerics.thermal_cell_mm ? `${number(numerics.thermal_cell_mm,3)} mm` : 'Not used'],
    ['Contact footprint grid',`${number(numerics.raster_mm,3)} mm`],
    ['Contact partition',numerics.support_partition === 'footprint_grid_transitions' ? 'Spatial boundaries' : 'Element average'],
    ['Chamber air assumed',`${number(numerics.ambient_c,0)} °C`],
    ['PA smoothing',numerics.pressure_advance_smooth_time_s?`${number(numerics.pressure_advance_smooth_time_s*1000,1)} ms · across moves`:'Legacy unsmoothed'],
    ['Timelapse assumption',numerics.timelapse||'Historical macro model'],
    ['Bed boundary',numerics.bed_override_c!=null?`${number(numerics.bed_override_c,0)} °C · fixed hypothetical plate`:'From G-code · no plate inertia'],
    ['Q2 physical agreement','Not validated']
  ])row($('facts'),label,value);
  for(const warning of report.warnings)para($('assumptions'),warning.message || warning.code);
  if(timing.gaps.length)para($('assumptions'),`Unresolved timing: ${timing.gaps.map(g=>`${g.name} at line ${g.line}`).join('; ')}.`);
  para($('assumptions'),'Generic PLA rheology, hotend dimensions, fan airflow and bed contact are transfer assumptions. Surface gloss, moisture defects and an exact Q2 surface match are not established.');
  para($('assumptions'),numerics.pressure_advance_smooth_time_s?'The standalone motor plan includes symmetric triangular pressure-advance smoothing across moves. Generic melt compliance and viscosity still limit physical accuracy.':'This prediction uses legacy unsmoothed pressure advance. Sharp corner flow dips and surges can change with firmware smoothing.');
  para($('assumptions'),'The mesh includes bead shape, flow variation, ringing, bridge sag and cantilever droop. Bulk shrinkage and warping are separate estimates. Reheated supported material does not yet undergo bulk collapse or melt flow; a high-temperature geometry must not be read as a shape prediction. Ironing does not yet redistribute the existing surface.');
  for(const phenomenon of report.phenomena) {
    const details = document.createElement('details'), title = document.createElement('summary');
    title.textContent = `${phenomenon.id.replaceAll('_',' ')} · L${phenomenon.level}`;
    details.append(title);para(details,phenomenon.model);para(details,phenomenon.validation);$('physics').append(details);
  }
  const missing = document.createElement('details'), missingTitle = document.createElement('summary');
  missingTitle.textContent='Effects not resolved';missing.append(missingTitle);
  for(const item of report.physics_scope.not_modelled)para(missing,item);$('physics').append(missing);
  para($('sources'),inspection.machine.scope);
  const link = document.createElement('a');link.href=inspection.machine.source;link.textContent='QIDI Q2 manufacturer dimensions';link.target='_blank';link.rel='noopener';$('sources').append(link);
  for(const [name,hash] of [['G-code',report.source.sha256],['Material/machine profile',report.model.profile_sha256],['Calculation executable',report.runtime_executable_sha256]]) {
    if(hash){const p=para($('sources'),`${name} SHA-256: `),code=document.createElement('code');code.textContent=hash;p.append(code);}
  }
  if(report.meshes.removed)$('supports').querySelector('[value=removed]').disabled=false;
  for(const [index,target] of (report.inspection_targets || []).entries()) {
    const option=document.createElement('option');option.value=index;
    option.textContent=`${target.kind==='bridge_sag'?'Bridge':'Free strand'} · ${number(target.chord_mm)} mm · ${number(target.deformation_mm,3)} mm drop · line ${target.gcode_line}`;$('target').append(option);
  }
  $('target').disabled=!(report.inspection_targets?.length);
}
async function main() {
  [report,inspection] = await Promise.all([get('simulation.json'),get('inspection.json')]);
  if(report.schema !== 'f3dprintsim/prediction/1' || inspection.schema !== 'f3dprintsim/inspection/1')throw Error('Unsupported prediction');
  studio=createStudio($('canvas'));cutPlane=new THREE.Plane(new THREE.Vector3(0,0,-1),1e9);
  populate();await loadSurface('keep');
  box=new THREE.Box3();
  const {position,attributes}=root.userData;
  // Frame model beads, excluding purge/travel strings and detached blobs.
  // Those remain rendered and can be inspected with Whole bed.
  for(let i=0;i<position.length/3;i++)if(attributes.part[i]===0)box.expandByPoint(new THREE.Vector3(position[3*i],position[3*i+1],position[3*i+2]));
  if(box.isEmpty())box.setFromObject(root);
  const size=box.getSize(new THREE.Vector3());
  $('size').textContent=`Model bead bounds ${number(size.x)} × ${number(size.y)} × ${number(size.z)} mm`;
  // Manufacturer build area, millimetres. No guessed printhead shell or fan ducts.
  const [width,depth]=inspection.machine.build_mm;
  bed=new THREE.Mesh(new THREE.PlaneGeometry(width,depth),new THREE.MeshStandardMaterial({color:0x9bab9e,roughness:.92,side:THREE.DoubleSide}));
  bed.position.set(width/2,depth/2,-.02);studio.scene.add(bed);
  const grid=new THREE.GridHelper(width,27,0x84978b,0xa6b7aa);grid.rotation.x=Math.PI/2;grid.position.set(width/2,depth/2,-.01);grid.material.transparent=true;grid.material.opacity=.45;studio.scene.add(grid);
  // Visible selection annotation, not deposited material.
  marker=new THREE.Mesh(new THREE.SphereGeometry(.07,12,8),new THREE.MeshBasicMaterial({color:0xb34a29,depthTest:false}));
  marker.visible=false;marker.renderOrder=2;studio.scene.add(marker);
  $('cut').min=Math.max(0,box.min.z).toFixed(3);$('cut').max=(Math.ceil(box.max.z*100)/100+.01).toFixed(2);$('cut').value=$('cut').max;$('cut').disabled=false;
  frame();$('colour').onchange=setColour;$('cut').oninput=()=>setCut();
  $('target').onchange=selectTarget;$('clear-target').onclick=()=>{clearTarget();studio.render();};
  $('compare-form').onsubmit=e=>{e.preventDefault();compare();};
  const reference=new URLSearchParams(location.search).get('compare');if(reference){$('reference').value=reference;compare();}
  $('supports').onchange=()=>loadSurface($('supports').value).catch(fail);
  for(const mode of ['iso','top','side'])$(mode).onclick=()=>frame(mode);
  $('bed').onclick=()=>studio.frame(new THREE.Box3(new THREE.Vector3(0,0,0),new THREE.Vector3(width,depth,Math.max(box.max.z,1))));
  $('hide').onclick=()=>{const hidden=document.body.classList.toggle('hide-panel');$('hide').textContent=hidden?'Show panel':'Hide panel';$('hide').setAttribute('aria-pressed',String(hidden));};
  const ray=new THREE.Raycaster(),pointer=new THREE.Vector2(),canvas=$('canvas');let down=null,lastTap=0,multi=false;
  const pointers=new Set();
  canvas.addEventListener('pointerdown',e=>{pointers.add(e.pointerId);if(pointers.size>1)multi=true;else{multi=false;down=[e.clientX,e.clientY];}});
  canvas.addEventListener('pointercancel',e=>{pointers.delete(e.pointerId);down=null;});
  canvas.addEventListener('pointerup',e=>{
    pointers.delete(e.pointerId);
    if(!down || multi || e.button!==0 || Math.hypot(e.clientX-down[0],e.clientY-down[1])>4)return;
    down=null;
    // event timestamps are gesture detection only, never a simulation clock.
    if(e.pointerType==='touch' && e.timeStamp-lastTap<320){frame();lastTap=0;return;}lastTap=e.timeStamp;
    const rect=canvas.getBoundingClientRect();pointer.set((e.clientX-rect.left)/rect.width*2-1,-(e.clientY-rect.top)/rect.height*2+1);
    ray.setFromCamera(pointer,studio.camera);
    const hit=ray.intersectObject(player?.active?player.mesh:root).find(h=>h.point.z<=cutPlane.constant);
    if(hit&&player?.active){player.probeHit(hit);return;}
    if(hit){const bead=nearestBead(beads,hit.point);showProbe(bead);marker.visible=!!bead;marker.position.copy(hit.point);studio.render();}
  });
  if(report.playback) {
    player=await createPlayer(studio,report,cutPlane,active=>{
      root.visible=!active;clearTarget();marker.visible=false;$('replay-bead').hidden=true;$('picked').hidden=true;
      $('probe').replaceChildren();$('probe-title').textContent='Click a deposited bead';$('probe-help').textContent=active?'Inspect a recorded temperature and live strand displacement at this time.':'Inspect the final shape and its deposition conditions.';
      for(const id of ['supports','colour','target'])$(id).disabled=active;
      if(!active){$('surface-label').textContent=$('supports').value==='removed'?'Predicted surface after modelled support removal':'Predicted final surface · supports retained';setColour();}
    });
    player.mode(true);
    const query=new URLSearchParams(location.search),requestedTime=query.get('time');
    player.seek(requestedTime!==null?Number(requestedTime):(player.data.beads.find(b=>b[13]<=3)?.[8]||0));
    const inspectLine=line=>{
      const b=beads.find(b=>b[14]===line);
      if(!b){$('line-status').textContent=`No retained deposited bead on line ${line}.`;return;}
      player.replayLine(line);
      $('cut').value=Math.min(Number($('cut').max),b[18]+.01);setCut();
      const point=new THREE.Vector3(b[1],b[2],b[18]);
      const local=new THREE.Box3(point.clone().add(new THREE.Vector3(-3,-3,-2)),point.clone().add(new THREE.Vector3(3,3,1)));
      studio.frame(local);
      $('line-status').textContent=`Framed the start of line ${line}. Play to watch the transition; Perspective returns to the whole object.`;
    };
    $('line-form').onsubmit=e=>{e.preventDefault();inspectLine(Number($('seek-line').value));};
    if(query.has('line')){$('speed').value='0.05';$('seek-line').value=query.get('line');inspectLine(Number(query.get('line')));}
  }
  canvas.addEventListener('dblclick',()=>frame());
  window.addEventListener('pagehide',event=>{
    if(event.persisted)return; // Keep a usable canvas when restored from the back/forward cache.
    for(const mesh of cache.values())if(mesh!==root){mesh.geometry.dispose();mesh.material.dispose();}
    studio.dispose();
  });
}
main().catch(fail);
