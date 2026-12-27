import * as THREE from 'three';
import {OrbitControls} from 'three/addons/controls/OrbitControls.js';

const data=JSON.parse(document.querySelector('#path-data').textContent);
const panes=[];let syncing=false;
const flag=id=>document.querySelector('#'+id).checked;
for(const [n,element] of [...document.querySelectorAll('.pane')].entries()){
 const model=data.models[n],canvas=element.querySelector('canvas'),slider=element.querySelector('input'),select=element.querySelector('select'),note=element.querySelector('.note');
 const renderer=new THREE.WebGLRenderer({canvas,antialias:true});renderer.setPixelRatio(Math.min(devicePixelRatio,2));
 const scene=new THREE.Scene();scene.background=new THREE.Color('#354546');
 const camera=new THREE.PerspectiveCamera(40,1,.01,10000);camera.up.set(0,0,1);
 const controls=new OrbitControls(camera,canvas);const group=new THREE.Group();scene.add(group);
 const pane={renderer,scene,camera,controls};panes.push(pane);
 let generation=0,request=null,first=true;
 const cache=new Map();
 function render(){renderer.render(scene,camera);}
 function reset(){const box=new THREE.Box3().setFromObject(group);if(box.isEmpty())return;const c=box.getCenter(new THREE.Vector3()),s=box.getSize(new THREE.Vector3()),extent=Math.max(s.x,s.y,s.z,4);controls.target.copy(c);camera.position.copy(c).add(new THREE.Vector3(extent*.8,-extent*1.4,extent));camera.far=extent*100;camera.updateProjectionMatrix();controls.update();render();}
 controls.addEventListener('change',()=>{render();if(syncing||!flag('sync'))return;syncing=true;for(const p of panes)if(p!==pane){p.camera.position.copy(camera.position);p.camera.quaternion.copy(camera.quaternion);p.controls.target.copy(controls.target);p.controls.update();p.renderer.render(p.scene,p.camera);}syncing=false;});
 function clear(){while(group.children.length){const o=group.children[0];group.remove(o);o.geometry.dispose();o.material.dispose();}}
 const resize=new ResizeObserver(()=>{const {width,height}=canvas.getBoundingClientRect();renderer.setSize(width,height,false);camera.aspect=width/height;camera.updateProjectionMatrix();render();});resize.observe(canvas);
 select.add(new Option('Choose a finding…','-1'));
 for(const [i,f] of model.findings.entries())select.add(new Option(`${f.kind||'Unrooted component'} · layer ${f.layer} · line ${f.first_line}`,String(i)));
 slider.max=String(model.layers.length-1);slider.value='0';
 async function update(){
  const turn=++generation;request?.abort();request=new AbortController();const signal=request.signal;const idx=Number(slider.value),current=model.layers[idx],finding=model.findings[Number(select.value)];
  element.querySelector('output').textContent=`${current.layer} / ${model.layers.at(-1).layer} · Z ${current.z_mm.toFixed(3)} mm`;
  note.textContent='Loading complete layer paths…';
  try{
   const indices=Array.from({length:flag('previous')?Math.min(3,idx)+1:1},(_,i)=>idx-i);
   const values=await Promise.all(indices.map(async i=>{if(!cache.has(i)){const response=await fetch(model.layers[i].url,{signal});if(!response.ok)throw Error('Layer file '+response.status);cache.set(i,await response.json());}return cache.get(i);}));
   if(turn!==generation)return;
   for(const k of cache.keys())if(!indices.includes(k))cache.delete(k);
   clear();let visible=0;
   values.forEach((paths,age)=>{
    const buckets=[[],[],[]];
    for(const p of paths){if((p[7]&&!flag('support'))||(!p[7]&&!flag('model')))continue;
     const f=finding,b=f?.xy_bounds_mm;
     const hit=age===0&&f&&p[6]>=f.first_line&&p[6]<=f.last_line&&Math.max(p[0],p[3])>=b[0]&&Math.min(p[0],p[3])<=b[2]&&Math.max(p[1],p[4])>=b[1]&&Math.min(p[1],p[4])<=b[3];
     buckets[hit?2:p[7]].push(...p.slice(0,6));visible++;
    }
    buckets.forEach((vertices,i)=>{if(!vertices.length)return;const geo=new THREE.BufferGeometry();geo.setAttribute('position',new THREE.Float32BufferAttribute(vertices,3));const mat=new THREE.LineBasicMaterial({color:[0xf7f0df,0x67b5de,0xff6e67][i],transparent:age>0,opacity:age?0.16:1,depthWrite:!age});group.add(new THREE.LineSegments(geo,mat));});
   });
   note.textContent=`${current.paths.toLocaleString()} paths on this layer · ${visible.toLocaleString()} visible incl. context. Foundation: ${model.audit_status}; ${model.finding_count} findings. ${model.complete&&model.audit_complete?'Full file analysed.':'INCOMPLETE analysis — inspect reported parser/budget issues.'}`;
   if(first){reset();first=false;}else render();
   element.dataset.loaded='true';element.dataset.visiblePaths=String(visible);document.body.dataset.loaded=String(document.querySelectorAll('[data-loaded="true"]').length);
  }catch(e){if(e.name!=='AbortError'){note.textContent='Cannot load layer: '+e.message+'. Serve this folder on localhost.';note.classList.add('error');document.body.dataset.error=e.message;}}
 }
 slider.addEventListener('input',update);select.addEventListener('change',()=>{const f=model.findings[Number(select.value)];if(f){const i=model.layers.findIndex(l=>l.layer===f.layer);if(i>=0)slider.value=String(i);}update();});
 element.querySelector('[data-frame=layer]').addEventListener('click',reset);
 element.querySelector('[data-frame=finding]').addEventListener('click',()=>{const f=model.findings[Number(select.value)];if(!f)return;const b=f.xy_bounds_mm,c=new THREE.Vector3((b[0]+b[2])/2,(b[1]+b[3])/2,f.z_mm),extent=Math.max(b[2]-b[0],b[3]-b[1],3);controls.target.copy(c);camera.position.copy(c).add(new THREE.Vector3(extent*.8,-extent*1.4,extent));controls.update();render();});
 canvas.addEventListener('dblclick',reset);
 for(const id of ['model','support','previous'])document.querySelector('#'+id).addEventListener('change',update);
 if(model.findings.length){select.value='0';const i=model.layers.findIndex(l=>l.layer===model.findings[0].layer);if(i>=0)slider.value=String(i);}
 window.addEventListener('pagehide',()=>{request?.abort();resize.disconnect();controls.dispose();clear();renderer.dispose();},{once:true});
 update();
}
