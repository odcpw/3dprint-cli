import * as THREE from 'three';
import {OrbitControls} from 'three/addons/controls/OrbitControls.js';
import {GLTFLoader} from 'three/addons/loaders/GLTFLoader.js';
import {STLLoader} from 'three/addons/loaders/STLLoader.js';

const data=JSON.parse(document.querySelector('#project-data').textContent);
const $=selector=>document.querySelector(selector);
const panes=[];
let syncing=false;

function dispose(root){
 root?.traverse(object=>{
  object.geometry?.dispose();
  for(const material of [].concat(object.material||[])){
   for(const value of Object.values(material))if(value?.isTexture)value.dispose();
   material.dispose();
  }
 });
}

function setupPane(canvas){
 const renderer=new THREE.WebGLRenderer({canvas,antialias:true});
 renderer.setPixelRatio(Math.min(devicePixelRatio,2));
 renderer.toneMapping=THREE.ACESFilmicToneMapping;
 renderer.toneMappingExposure=1.35;
 renderer.outputColorSpace=THREE.SRGBColorSpace;
 const scene=new THREE.Scene();
 scene.background=new THREE.Color('#dce6df');
 const camera=new THREE.PerspectiveCamera(36,1,.01,100000);
 camera.up.set(0,0,1);
 scene.add(new THREE.HemisphereLight(0xffffff,0x64847e,2.1));
 const key=new THREE.DirectionalLight(0xffffff,3.0);
 key.position.set(-100,-140,210);scene.add(key);
 const rim=new THREE.DirectionalLight(0x8acfc9,1.2);
 rim.position.set(160,90,120);scene.add(rim);
 const controls=new OrbitControls(camera,canvas);
 controls.enableDamping=false;
 const pane={canvas,renderer,scene,camera,controls,root:null};
 panes.push(pane);
 pane.render=()=>renderer.render(scene,camera);
 pane.frame=()=>{
  if(!pane.root)return;
  const box=new THREE.Box3().setFromObject(pane.root);
  if(box.isEmpty())return;
  const center=box.getCenter(new THREE.Vector3());
  const size=box.getSize(new THREE.Vector3());
  const extent=Math.max(size.x,size.y,size.z,1);
  controls.target.copy(center);
  camera.position.copy(center).add(new THREE.Vector3(extent*1.15,-extent*3.1,extent*1.1));
  camera.near=Math.max(.001,extent/10000);
  camera.far=extent*150;
  camera.updateProjectionMatrix();controls.update();pane.render();
 };
 const resize=new ResizeObserver(()=>{
  const {width,height}=canvas.getBoundingClientRect();
  if(width<2||height<2)return;
  const w=Math.round(width),h=Math.round(height);
  if(canvas.width!==Math.round(w*renderer.getPixelRatio())||canvas.height!==Math.round(h*renderer.getPixelRatio()))renderer.setSize(w,h,false);
  camera.aspect=width/height;camera.updateProjectionMatrix();pane.render();
 });
 resize.observe(canvas);
 controls.addEventListener('change',()=>{
  pane.render();
  if(syncing||!$('#sync').checked)return;
  syncing=true;
  for(const other of panes)if(other!==pane&&other.root){
   other.camera.position.copy(camera.position);
   other.camera.quaternion.copy(camera.quaternion);
   other.camera.near=camera.near;other.camera.far=camera.far;
   other.camera.updateProjectionMatrix();
   other.controls.target.copy(controls.target);
   other.controls.update();other.render();
  }
  syncing=false;
 });
 canvas.addEventListener('dblclick',pane.frame);
 window.addEventListener('pagehide',()=>{
  resize.disconnect();controls.dispose();dispose(pane.root);
  renderer.dispose();renderer.forceContextLoss();
 },{once:true});
 return pane;
}

const designPane=setupPane($('#design-canvas'));
const simPane=setupPane($('#simulation-canvas'));
function frameBoth(){
 if(!designPane.root||!simPane.root){simPane.root?simPane.frame():designPane.frame();return;}
 if(!$('#sync').checked){designPane.frame();simPane.frame();return;}
 const box=new THREE.Box3().setFromObject(designPane.root).union(simPane.root.userData.modelBox||new THREE.Box3().setFromObject(simPane.root));
 const center=box.getCenter(new THREE.Vector3()),size=box.getSize(new THREE.Vector3());
 const extent=Math.max(size.x,size.y,size.z,1);
 syncing=true;
 for(const pane of panes){
  pane.controls.target.copy(center);
  pane.camera.position.copy(center).add(new THREE.Vector3(extent*1.15,-extent*3.1,extent*1.1));
  pane.camera.near=Math.max(.001,extent/10000);pane.camera.far=extent*150;
  pane.camera.updateProjectionMatrix();pane.controls.update();pane.render();
 }
 syncing=false;
}
$('#reset').onclick=frameBoth;
$('#details').onclick=()=>document.body.classList.toggle('hide-details');

const conceptSelect=$('#concept-select');
for(const view of data.concepts)conceptSelect.add(new Option(view.name,view.url));
const conceptImage=$('#concept-image');
let zoom=1,panX=0,panY=0,drag=null;
function placeConcept(){conceptImage.style.transform=`translate(${panX}px,${panY}px) scale(${zoom})`;}
function showConcept(){
 const view=data.concepts[conceptSelect.selectedIndex];
 conceptImage.src=view.url;
 conceptImage.alt=`${view.name} concept art`;
 $('#concept-note').textContent=`${view.name} · reference image · ${view.sha256.slice(0,12)}`;
 zoom=1;panX=0;panY=0;placeConcept();
}
conceptSelect.onchange=showConcept;showConcept();
const imageStage=$('.image-stage');
imageStage.addEventListener('wheel',event=>{
 event.preventDefault();zoom=Math.max(1,Math.min(6,zoom*Math.exp(-event.deltaY*.001)));
 if(zoom===1){panX=0;panY=0;}placeConcept();
},{passive:false});
imageStage.addEventListener('pointerdown',event=>{
 if(zoom<=1)return;drag=[event.clientX-panX,event.clientY-panY];imageStage.setPointerCapture(event.pointerId);
});
imageStage.addEventListener('pointermove',event=>{
 if(!drag)return;panX=event.clientX-drag[0];panY=event.clientY-drag[1];placeConcept();
});
imageStage.addEventListener('pointerup',()=>{drag=null;});
imageStage.addEventListener('dblclick',()=>{zoom=1;panX=0;panY=0;placeConcept();});

function boxText(box){
 const s=box.getSize(new THREE.Vector3());
 return `${s.x.toFixed(1)} × ${s.y.toFixed(1)} × ${s.z.toFixed(1)} mm`;
}

function chosenScale(designBox,simulationBox,format){
 if(format==='stl')return 1;
 const d=designBox.getSize(new THREE.Vector3());
 const s=simulationBox.getSize(new THREE.Vector3());
 const error=scale=>['x','y','z'].reduce((sum,axis)=>sum+(d[axis]>0&&s[axis]>0?Math.abs(Math.log(d[axis]*scale/s[axis])):0),0);
 return error(1000)<error(1)?1000:1;
}

let alignedOnce=false;
function alignDesign(){
 if(!designPane.root||!simPane.root)return;
 if(alignedOnce)return;
 const design=designPane.root;
 design.position.set(0,0,0);design.scale.setScalar(1);
 const raw=new THREE.Box3().setFromObject(design);
 const print=simPane.root.userData.modelBox||new THREE.Box3().setFromObject(simPane.root);
 const scale=chosenScale(raw,print,data.design.format);
 design.scale.setScalar(scale);
 const sized=new THREE.Box3().setFromObject(design);
 const dc=sized.getCenter(new THREE.Vector3()),pc=print.getCenter(new THREE.Vector3());
 design.position.set(pc.x-dc.x,pc.y-dc.y,print.min.z-sized.min.z);
 designPane.scene.updateMatrixWorld(true);
 const aligned=new THREE.Box3().setFromObject(design);
 const ds=aligned.getSize(new THREE.Vector3()),ps=print.getSize(new THREE.Vector3());
 const mismatch=['x','y','z'].some(axis=>ds[axis]>.05&&ps[axis]>.05&&Math.max(ds[axis]/ps[axis],ps[axis]/ds[axis])>1.8);
 if(mismatch)$('#sync').checked=false;
 $('#design-note').textContent=`Interactive design · ${boxText(aligned)} · source ${data.design.sha256.slice(0,12)} · unit scale ×${scale}. ${mismatch?'Design and simulated model extents differ; cameras are separate. Check the selected object, slice or simulation region.':'Centred in XY and on the print bed for linked comparison.'}`;
 $('#design-note').classList.toggle('stale',mismatch);
 alignedOnce=true;frameBoth();
}

async function loadDesign(){
 try{
  const response=await fetch(data.design.url);
  if(!response.ok)throw Error(`HTTP ${response.status}`);
  const bytes=await response.arrayBuffer();
  let root;
  if(data.design.format==='stl'){
   const geometry=new STLLoader().parse(bytes);
   root=new THREE.Mesh(geometry,new THREE.MeshStandardMaterial({color:0xd9c8ae,roughness:.58}));
  }else{
   root=(await new GLTFLoader().parseAsync(bytes,'')).scene;
   root.rotation.x=Math.PI/2;
  }
  designPane.root=root;designPane.scene.add(root);designPane.frame();
  $('#design-note').textContent=`Interactive design · source ${data.design.sha256.slice(0,12)} · waiting for simulation frame…`;
  document.body.dataset.designLoaded='true';alignDesign();
 }catch(error){$('#design-note').textContent=`Design could not load: ${error.message}`;document.body.dataset.error=error.message;}
}

function typedView(bytes,offset,count,kind){
 const length=count*4;
 const view=offset%4===0?new kind(bytes,offset,count):new kind(bytes.slice(offset,offset+length));
 return view.slice();
}

function parsePrintMesh(bytes){
 const view=new DataView(bytes);
 if(bytes.byteLength<12||String.fromCharCode(...new Uint8Array(bytes,0,8))!=='3DPMESH1')throw Error('Not a 3dp print mesh');
 const headerLength=view.getUint32(8,true);
 if(headerLength>1024*1024||12+headerLength>bytes.byteLength)throw Error('Invalid print mesh header');
 const header=JSON.parse(new TextDecoder().decode(new Uint8Array(bytes,12,headerLength)));
 if(header.schema!=='3dp/print-mesh/1')throw Error('Unrecognized print mesh');
 const vertices=header.vertices,triangles=header.triangles;
 if(!Number.isSafeInteger(vertices)||!Number.isSafeInteger(triangles)||vertices<1||triangles<1||vertices>12_000_000||triangles>24_000_000)throw Error('Print mesh exceeds browser budget');
 let offset=12+headerLength;
 const position=typedView(bytes,offset,vertices*3,Float32Array);offset+=vertices*12;
 const indices=typedView(bytes,offset,triangles*3,Uint32Array);offset+=triangles*12;
 const attributes={};
 for(const spec of header.attributes){
  const count=vertices*spec.size;
  if(offset+count*4>bytes.byteLength)throw Error('Truncated print mesh');
  if(['colour','part','risk'].includes(spec.name))attributes[spec.name]=typedView(bytes,offset,count,Float32Array);
  offset+=count*4;
 }
 if(!attributes.colour||!attributes.part||!attributes.risk)throw Error('Missing print colour or support fields');
 if(offset!==bytes.byteLength)throw Error('Print mesh byte count does not match header');
 let modelCount=0;
 for(let i=0;i<indices.length;i+=3){
  const a=indices[i],b=indices[i+1],c=indices[i+2];
  if(a>=vertices||b>=vertices||c>=vertices)throw Error('Invalid print triangle index');
  if(attributes.part[a]!==1&&attributes.part[a]!==4)modelCount+=3;
 }
 const ordered=new Uint32Array(indices.length);
 let modelAt=0,supportAt=modelCount;
 for(let i=0;i<indices.length;i+=3){
  const isSupport=attributes.part[indices[i]]===1||attributes.part[indices[i]]===4;
  const at=isSupport?supportAt:modelAt;
  ordered.set(indices.subarray(i,i+3),at);
  if(isSupport)supportAt+=3;else modelAt+=3;
 }
 const geometry=new THREE.BufferGeometry();
 geometry.setAttribute('position',new THREE.BufferAttribute(position,3));
 geometry.setAttribute('color',new THREE.BufferAttribute(attributes.colour,3));
 geometry.setIndex(new THREE.BufferAttribute(ordered,1));
 geometry.addGroup(0,modelCount,0);
 geometry.addGroup(modelCount,indices.length-modelCount,1);
 geometry.computeVertexNormals();
 const materials=[
  new THREE.MeshStandardMaterial({vertexColors:true,roughness:.45,metalness:0,side:THREE.DoubleSide}),
  new THREE.MeshStandardMaterial({color:0x70afbd,roughness:.72,side:THREE.DoubleSide})
 ];
 const mesh=new THREE.Mesh(geometry,materials);
 const modelBox=new THREE.Box3();
 for(let i=0;i<vertices;i++)if(attributes.part[i]!==1&&attributes.part[i]!==4){
  const x=position[i*3],y=position[i*3+1],z=position[i*3+2];
  modelBox.min.x=Math.min(modelBox.min.x,x);modelBox.min.y=Math.min(modelBox.min.y,y);modelBox.min.z=Math.min(modelBox.min.z,z);
  modelBox.max.x=Math.max(modelBox.max.x,x);modelBox.max.y=Math.max(modelBox.max.y,y);modelBox.max.z=Math.max(modelBox.max.z,z);
 }
 if(modelBox.isEmpty())throw Error('Simulation mesh has no model surface');
 mesh.userData={filament:attributes.colour,risk:attributes.risk,modelBox,
  supportTriangles:(indices.length-modelCount)/3,vertices,triangles};
 return mesh;
}

const simCache=new Map();
let currentSupport='kept',requestId=0;
async function loadSimulation(state){
 if(!data.simulation){
  $('#simulation-note').textContent='No simulation supplied yet. Slice and simulate this revision, then rebuild the page.';
  $('#support-state').disabled=true;$('#show-supports').disabled=true;$('#risk-colour').disabled=true;
  return;
 }
 if(state==='removed'&&!data.simulation.removed){
  $('#simulation-note').textContent='This simulation has no separate support-removed mesh.';
  $('#support-state').value='kept';state='kept';
 }
 const turn=++requestId;
 $('#simulation-note').textContent='Loading physical simulation…';
 try{
  let root=simCache.get(state);
  if(!root){
   const response=await fetch(data.simulation[state]);
   if(!response.ok)throw Error(`HTTP ${response.status}`);
   root=parsePrintMesh(await response.arrayBuffer());
   simCache.set(state,root);
  }
  if(turn!==requestId)return;
  if(simPane.root)simPane.scene.remove(simPane.root);
  simPane.root=root;simPane.scene.add(root);currentSupport=state;
  root.material[1].visible=$('#show-supports').checked;
  root.geometry.setAttribute('color',new THREE.BufferAttribute($('#risk-colour').checked?root.userData.risk:root.userData.filament,3));
  const s=data.simulation;
  const calibration=s.calibrated?'calibrated':'uncalibrated';
  const stale=s.stale_for_design?'DESIGN CHANGED: this is the previous slice prediction. Re-slice and simulate to compare the new design. · ':'';
  const provenance=s.design_source_status==='exact_source'?'Design is the hash-bound sliced model.':
   s.design_source_status==='different_asset'?'Design differs from the hash-bound sliced model; check the conversion and selected object.':
   'Design-to-slice identity is unverified.';
  $('#simulation-note').textContent=`${stale}${state==='kept'?'As printed, with supports':'Predicted after support removal'} · ${boxText(new THREE.Box3().setFromObject(root))} · ${root.userData.supportTriangles.toLocaleString()} support/nub faces · ${s.support_contacts} saved contact findings · ${calibration} ${s.model||'model'} · slice ${String(s.gcode_sha256||'').slice(0,12)} · verdict ${s.verdict||'unknown'}. ${provenance}`;
  $('#simulation-note').classList.toggle('stale',Boolean(s.stale_for_design));
  if(!alignedOnce)simPane.frame();alignDesign();simPane.render();
  document.body.dataset.simulationLoaded='true';
 }catch(error){$('#simulation-note').textContent=`Simulation could not load: ${error.message}`;document.body.dataset.error=error.message;}
}

$('#support-state').onchange=event=>loadSimulation(event.target.value);
$('#show-supports').onchange=event=>{if(simPane.root){simPane.root.material[1].visible=event.target.checked;simPane.render();$('#simulation-note').dataset.supportGeometry=event.target.checked?'shown':'hidden';}};
$('#risk-colour').onchange=event=>{
 if(!simPane.root)return;
 simPane.root.geometry.setAttribute('color',new THREE.BufferAttribute(event.target.checked?simPane.root.userData.risk:simPane.root.userData.filament,3));
 simPane.render();
};
if(!data.simulation?.removed)$('#support-state').querySelector('[value="removed"]').disabled=true;
Promise.all([loadDesign(),loadSimulation('kept')]);

const renders=$('#renders');
for(const shot of data.renders){
 const img=new Image();img.src=shot.url;img.alt=shot.name;img.title=`${shot.name} · click to enlarge`;
 img.loading='lazy';img.onclick=()=>{
  const dialog=document.createElement('dialog');
  dialog.style.cssText='border:0;padding:8px;background:#173d3d;max-width:95vw;max-height:95vh';
  const large=new Image();large.src=shot.url;large.alt=shot.name;large.style.cssText='max-width:90vw;max-height:85vh;display:block';
  dialog.append(large);dialog.addEventListener('click',()=>dialog.close());
  dialog.addEventListener('close',()=>dialog.remove());document.body.append(dialog);dialog.showModal();
 };
 renders.append(img);
}
window.addEventListener('pagehide',()=>{for(const mesh of simCache.values())if(mesh!==simPane.root)dispose(mesh);},{once:true});
