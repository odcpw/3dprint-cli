import * as THREE from 'three';
import {OrbitControls} from 'three/addons/controls/OrbitControls.js';
import {GLTFLoader} from 'three/addons/loaders/GLTFLoader.js';
import {STLLoader} from 'three/addons/loaders/STLLoader.js';

const data=JSON.parse(document.querySelector('#models').textContent);
const params=new URLSearchParams(location.search);
const panes=[];let syncing=false;
function dispose(root){root?.traverse(o=>{o.geometry?.dispose();for(const m of [].concat(o.material||[])){for(const v of Object.values(m))if(v?.isTexture)v.dispose();m.dispose();}});}
for(const [index,element] of [...document.querySelectorAll('.pane')].entries()){
 const canvas=element.querySelector('canvas'),select=element.querySelector('select'),note=element.querySelector('.note');
 const renderer=new THREE.WebGLRenderer({canvas,antialias:true});renderer.setPixelRatio(Math.min(devicePixelRatio,2));
 renderer.outputColorSpace=THREE.SRGBColorSpace;renderer.toneMapping=THREE.ACESFilmicToneMapping;
 const scene=new THREE.Scene();scene.background=new THREE.Color('#e8e5e0');
 const camera=new THREE.PerspectiveCamera(35,1,.01,10000);camera.up.set(0,0,1);
 scene.add(new THREE.HemisphereLight(0xffffff,0x777078,2.5));
 const light=new THREE.DirectionalLight(0xffffff,3);light.position.set(-100,-150,200);scene.add(light);
 const controls=new OrbitControls(camera,canvas);controls.enableDamping=false;
 const pane={renderer,scene,camera,controls,root:null,generation:0,request:null};panes.push(pane);
 for(const item of data.models){const o=document.createElement('option');o.textContent=item.name;select.append(o);}
 const resize=new ResizeObserver(()=>{const {width,height}=canvas.getBoundingClientRect();if(width<1||height<1)return;renderer.setSize(width,height,false);camera.aspect=width/height;camera.updateProjectionMatrix();renderer.render(scene,camera);});resize.observe(canvas);
 function render(){renderer.render(scene,camera);}
 controls.addEventListener('change',()=>{render();if(syncing||!document.querySelector('#sync').checked)return;syncing=true;for(const p of panes)if(p!==pane){p.camera.position.copy(camera.position);p.camera.quaternion.copy(camera.quaternion);p.controls.target.copy(controls.target);p.controls.update();p.renderer.render(p.scene,p.camera);}syncing=false;});
 pane.reset=()=>{const box=new THREE.Box3().setFromObject(pane.root),size=box.getSize(new THREE.Vector3()),center=box.getCenter(new THREE.Vector3());const extent=Math.max(size.x,size.y,size.z);controls.target.copy(center);camera.position.copy(center).add(new THREE.Vector3(extent*.8,-extent*2.5,extent*.65));camera.near=Math.max(.01,extent/1000);camera.far=extent*100;camera.updateProjectionMatrix();controls.update();render();};
 async function load(){const generation=++pane.generation,item=data.models[select.selectedIndex];pane.request?.abort();const request=new AbortController();pane.request=request;const timer=setTimeout(()=>request.abort(),60000);note.textContent='Loading…';try{
  const response=await fetch(item.url,{signal:request.signal});if(!response.ok)throw new Error('Model HTTP '+response.status);const buffer=await response.arrayBuffer();
  let root;if(item.format==='stl'){const g=new STLLoader().parse(buffer);root=new THREE.Mesh(g,new THREE.MeshStandardMaterial({color:0xddd8d0,roughness:.75}));}
  else {const gltf=await new GLTFLoader().parseAsync(buffer,'');root=gltf.scene;root.rotation.x=Math.PI/2;}
  if(generation!==pane.generation){dispose(root);return;}if(pane.root){scene.remove(pane.root);dispose(pane.root);}root.traverse(o=>{for(const m of [].concat(o.material||[]))m.wireframe=document.querySelector('#wire').checked;});pane.root=root;scene.add(root);note.textContent=item.note;pane.reset();document.body.dataset.loaded=String(panes.filter(p=>p.root).length);
 }catch(error){if(generation===pane.generation){note.textContent='Could not load model: '+error.message;document.body.dataset.error=error.message;}}finally{clearTimeout(timer);}}
 const initial=Number(params.get(index===0?'before':'after')??index);
 select.selectedIndex=Number.isInteger(initial)&&initial>=0&&initial<data.models.length?initial:Math.min(index,data.models.length-1);
 select.addEventListener('change',()=>{const url=new URL(location.href);url.searchParams.set(index===0?'before':'after',select.selectedIndex);history.replaceState(null,'',url);load();});canvas.addEventListener('dblclick',pane.reset);load();
 window.addEventListener('pagehide',()=>{pane.request?.abort();resize.disconnect();controls.dispose();dispose(pane.root);renderer.dispose();renderer.forceContextLoss();},{once:true});
}
document.querySelector('#reset').onclick=()=>panes[0].reset();
document.querySelector('#wire').onchange=e=>{for(const p of panes){p.root?.traverse(o=>{for(const m of [].concat(o.material||[]))m.wireframe=e.target.checked;});p.renderer.render(p.scene,p.camera);}};
document.querySelector('#hide').onclick=()=>document.body.classList.toggle('hide');
