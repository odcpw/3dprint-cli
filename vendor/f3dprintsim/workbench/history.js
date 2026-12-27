'use strict';
(() => {
 const root=document.getElementById('history');
 root.innerHTML=`<p class="eyebrow">CONTINUOUS EXPERIMENT / HEAT → FEED → WAIT</p><h2>One hotend. A continuous history.</h2>
 <p>Keep heat and pressure between actions. Edit the sequence, run it, then save a reference and change one thing. Temperatures here are imposed wall temperatures, not Q2 heater setpoints.</p>
 <div class="presets"><button id="sequence-heat">Heat, wait, feed</button><button id="sequence-pulse">Feed, stop, retract</button><button id="sequence-block">Obstruct, then release</button></div>
 <div class="history-params"><label>Initial polymer · °C<input id="history-initial" type="number" min="25" max="300" value="220"></label><label>Initial pressure · MPa<input id="history-pressure" type="number" min="0" max="30" step="0.1" value="0"></label><label>Assumed hydraulic limit · N<input id="history-force" type="number" min="0.5" max="80" step="0.5" value="25"></label></div>
 <div class="table-wrap"><table class="sequence"><thead><tr><th>Duration · s</th><th>Wall · °C</th><th>Feed · mm³/s</th><th>Opening · diameter %</th><th></th></tr></thead><tbody id="sequence-rows"></tbody></table></div>
 <div class="history-actions"><button id="sequence-add">Add step</button><button id="history-run" class="primary">Run sequence</button><button id="history-save" disabled>Save as reference A</button><button id="history-clear" disabled>Clear reference</button><button id="history-export" disabled>Download history · JSON</button></div>
 <details><summary>Dripping, material and geometry assumptions</summary><p class="small">The bore, nozzle, inlet temperature, viscosity and compliance use the controls in the steady-experiments section below. This sequence keeps its own wall temperatures and feed rates. A smaller opening is an equivalent circular restriction; release time is an input, not a predicted fracture.</p>
 <div class="history-params"><label>Gravity<select id="history-gravity"><option value="on">Downward gravity</option><option value="off">Gravity off</option></select></label><label>Surface tension at 200 °C · mN/m<input id="history-gamma" type="number" min="0" max="45" value="26"></label><label>Temperature slope · mN/(m·K)<input id="history-slope" type="number" min="-0.1" max="0" step="0.01" value="-0.06"></label><label>Wetted tip diameter · mm<input id="history-wetted" type="number" min="0.2" max="3" step="0.1" value="0.6"></label><label>Drop correction factor<input id="history-factor" type="number" min="0.3" max="1" step="0.05" value="0.7"></label></div>
 <p class="small">26 mN/m at 200 °C and −0.06 mN/(m·K) come from a published extrapolated PLA estimate, not a measurement of your spool. Set surface tension to zero to isolate its effect. Wetted diameter and drop correction are assumptions. The drop uses a quasi-static weight balance; viscoelastic strands and neck breakup remain unresolved.</p></details>
 <p id="history-status" role="status" aria-live="polite">Ready to calculate your sequence.</p>
 <div id="history-output" hidden><div id="history-warnings" class="notice"></div><div class="playback"><button id="history-play">Play</button><button id="history-rewind">Rewind</button><label>Playback speed<select id="history-speed"><option value="0.25">¼×</option><option value="1" selected>1×</option><option value="4">4×</option><option value="16">16×</option></select></label><output id="history-time">0.0 s</output></div><input id="history-scrub" type="range" min="0" max="45" step="0.05" value="0" aria-label="History time in seconds">
 <div class="history-view"><div><canvas id="history-bore" width="580" height="500" role="img" aria-label="Time-dependent hotend thermal field and equivalent drop volume"></canvas><p class="small">Equivalent bore and drop volume, magnified. The circle represents volume; it does not predict the drop’s neck or shape.</p></div><div><div id="history-live" class="metrics"></div><p id="history-stage"></p><p id="history-geometry" class="small"></p></div></div>
 <div id="history-flow-chart" class="chart"></div><p class="legend"><i class="cyan"></i> Current outlet <i class="amber"></i> Requested feed <i class="violet"></i> Reference A outlet, when saved</p>
 <div id="history-temp-chart" class="chart"></div><p class="legend"><i class="cyan"></i> Current exit mean <i class="amber"></i> Imposed wall <i class="violet"></i> Reference A exit mean</p><div id="history-pressure-chart" class="chart"></div><p class="legend"><i class="cyan"></i> Current pressure <i class="violet"></i> Reference A pressure</p>
 <div id="history-comparison" class="table-wrap"></div><p id="history-accounting" class="small"></p>
 <details><summary>Explore plausible alternatives</summary><p class="small">Run this sequence with shorter/weaker heat transfer, longer/stronger transfer and half/double the zero-shear viscosity. These are selected scenarios, not confidence bounds. Each row changes the named inputs only.</p><button id="history-sensitivity">Calculate four alternatives</button><p id="history-sensitivity-status" role="status"></p><div id="history-sensitivity-table" class="table-wrap"></div></details>
 <details><summary>Calculation assumptions and provenance</summary><ul id="history-assumptions"></ul><pre id="history-identity"></pre></details></div>`;
 let current=null,baseline=null,alternatives=[],version=0,playing=false,clock=0,lastStamp=0,frameId=0,dirty=false;
 let steps=[];
 const input=id=>Number($(id).value);
 const makeStep=(duration_s,wall_c,feed_mm3_s,opening=1)=>({duration_s,wall_c,feed_mm3_s,opening});
 function pause(){playing=false;cancelAnimationFrame(frameId);$('history-play').textContent='Play';}
 function changed(){dirty=true;pause();$('history-status').textContent='Inputs changed. Run sequence to update; displayed results retain their original inputs.';$('history-output').classList.add('stale');$('history-save').disabled=true;}
 function editRows(){
  $('sequence-rows').replaceChildren(...steps.map((s,i)=>{const tr=document.createElement('tr');
   for(const [key,label,min,max,step,mult] of [['duration_s','Duration',.1,60,.1,1],['wall_c','Wall temperature',25,300,1,1],['feed_mm3_s','Feed rate',-20,40,.1,1],['opening','Opening diameter percent',0,100,5,100]]){
    const td=document.createElement('td'),el=document.createElement('input');Object.assign(el,{type:'number',min,max,step,value:s[key]*mult});el.setAttribute('aria-label',`${label}, step ${i+1}`);el.oninput=()=>{s[key]=Number(el.value)/mult;changed();};td.append(el);tr.append(td);
   }
   const td=document.createElement('td'),b=document.createElement('button');b.textContent='×';b.setAttribute('aria-label',`Remove step ${i+1}`);b.disabled=steps.length===1;b.onclick=()=>{steps.splice(i,1);editRows();changed();};td.append(b);tr.append(td);return tr;
  }));$('sequence-add').disabled=steps.length>=16;
 }
 function preset(name){
  if(name==='heat')steps=[makeStep(8,220,8),makeStep(8,250,0),makeStep(8,280,0),makeStep(8,280,8),makeStep(8,220,8),makeStep(.2,220,-9.62),makeStep(4.8,220,0)];
  if(name==='pulse')steps=[makeStep(6,220,8),makeStep(4,220,0),makeStep(.2,220,-9.62),makeStep(3.8,220,0),makeStep(6,220,8)];
  if(name==='block')steps=[makeStep(4,220,8),makeStep(4,250,8,0),makeStep(5,250,0,1),makeStep(7,220,8)];
  editRows();changed();
 }
 for(const name of ['heat','pulse','block'])$('sequence-'+name).onclick=()=>preset(name);
 $('sequence-add').onclick=()=>{steps.push(makeStep(5,220,0));editRows();changed();};
 for(const id of ['initial','pressure','force','gamma','slope','wetted','factor','gravity'])$('history-'+id).addEventListener('input',changed);
 // Shared controls are outside this panel; changes must not relabel old results.
 for(const id of ['inlet_c','heated_length_mm','wall_h_w_m2k','viscosity_scale','compliance_scale','nozzle','reset'])$(id).addEventListener(id==='reset'?'click':'input',changed);
 for(const b of document.querySelectorAll('[data-preset]'))b.addEventListener('click',changed);
 function request(){return {settings:{...settings},initial_c:input('history-initial'),initial_pressure_mpa:input('history-pressure'),force_limit_n:input('history-force'),gravity:$('history-gravity').value==='on',surface_mn_m_at_200:input('history-gamma'),surface_slope_mn_m_k:input('history-slope'),wetted_diameter_mm:input('history-wetted'),drop_factor:input('history-factor'),steps:steps.map(s=>({...s}))};}
 async function calculateHistory(req){const response=await fetch('/api/history',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(req)});const data=await response.json();if(!response.ok)throw Error(data.error||'Calculation failed');return data;}
 $('history-run').onclick=async()=>{
  const rev=++version;pause();$('history-run').disabled=true;$('history-status').textContent='Integrating temperature, pressure and material transport…';
  try {const req=request(),d=await calculateHistory(req);if(rev!==version)return;current=d;alternatives=[];dirty=JSON.stringify(req)!==JSON.stringify(request());clock=0;renderHistory();$('history-output').classList.toggle('stale',dirty);$('history-status').textContent=dirty?'Inputs changed during calculation. Run again to apply them.':'Sequence calculated. Play or scrub through its history.';$('history-save').disabled=dirty;$('history-export').disabled=false;}
  catch(e){$('history-status').textContent=`Calculation failed: ${e.message}. Previous results remain labelled with their original inputs.`;$('history-output').classList.add('stale');$('history-save').disabled=true;}
  finally{if(rev===version)$('history-run').disabled=false;}
 };
 function at(d,t){if(!d||t>d.summary.duration_s+1e-6)return null;let lo=0,hi=d.rows.length;while(lo+1<hi){const mid=(lo+hi)>>1;if(d.rows[mid].t<=t)lo=mid;else hi=mid;}return d.rows[lo];}
 function renderHistory(){
  $('history-output').hidden=false;$('history-scrub').max=current.summary.duration_s;
  $('history-warnings').replaceChildren(...current.warnings.map(v=>{const p=document.createElement('p');p.textContent=v;return p;}));
  const rows=current.rows.map(r=>{const a=at(baseline,r.t);return {...r,ref_out:a?.out??null,ref_temp:a?.mean_c??null,ref_pressure:a?.pressure_mpa??null};});
  chart('history-flow-chart',rows,'t',[{key:'out',color:'cyan'},{key:'command',color:'amber',dash:true},{key:'ref_out',color:'violet'}],{xlabel:'Time · s',ylabel:'Flow · mm³/s'});
  chart('history-temp-chart',rows,'t',[{key:'mean_c',color:'cyan'},{key:'wall_c',color:'amber',dash:true},{key:'ref_temp',color:'violet'}],{xlabel:'Time · s',ylabel:'Temperature · °C'});
  chart('history-pressure-chart',rows,'t',[{key:'pressure_mpa',color:'cyan'},{key:'ref_pressure',color:'violet'}],{xlabel:'Time · s',ylabel:'Stored pressure · MPa'});
  for(const id of ['history-flow-chart','history-temp-chart','history-pressure-chart']){const line=document.createElementNS('http://www.w3.org/2000/svg','line');for(const [k,v]of Object.entries({y1:25,y2:195,stroke:'#ecf1ed','stroke-dasharray':'3 5','data-playhead':'true'}))line.setAttribute(k,v);$(id).firstElementChild.append(line);}
  const entries=[[baseline,'Reference A'],[current,baseline?'Current B':'Current run']].filter(([d])=>d);
  table('history-comparison',['Run','Duration','Net accepted feed','Outlet total','Feed limited','Cold-domain time'],entries.map(([d,label])=>[label,`${fmt(d.summary.duration_s)} s`,`${fmt(d.summary.accepted_net_mm3)} mm³`,`${fmt(d.summary.output_mm3)} mm³`,`${fmt(d.summary.feed_limited_s)} s`,`${fmt(d.summary.liquid_model_limited_s)} s`]));
  const s=current.summary;$('history-accounting').textContent=`Maximum volume residual ${s.mass_balance_max_mm3.toExponential(2)} mm³. Polymer enthalpy residual ${s.enthalpy_balance_max_j.toExponential(2)} J (storage = wall heat + net transported enthalpy). Pressure work, viscous heating and surface energy are excluded; this is a numerical conservation check, not physical validation.`;
  $('history-assumptions').replaceChildren(...current.assumptions.map(v=>{const li=document.createElement('li');li.textContent=v;return li;}));$('history-identity').textContent=JSON.stringify({inputs:current.request,identity:current.identity},null,2);
  $('history-geometry').textContent=`This run: ${current.request.settings.nozzle_mm} mm nozzle, ${current.request.settings.heated_length_mm} mm heated length, wall conductance ${current.request.settings.wall_h_w_m2k} W/m²K, inlet ${current.request.settings.inlet_c} °C. Source-linked assumptions are in the export.`;
  $('history-sensitivity-table').replaceChildren();$('history-sensitivity-status').textContent='';$('history-sensitivity').disabled=false;drawFrame();
 }
 function drawFrame(){if(!current)return;const r=at(current,clock)||current.rows.at(-1);$('history-scrub').value=clock;$('history-time').textContent=`${fmt(clock)} / ${fmt(current.summary.duration_s)} s`;
  $('history-live').replaceChildren(...[['Exit mean',`${fmt(r.mean_c)} °C`],['Core',`${fmt(r.core_c)} °C`],['Outlet',`${fmt(r.out,2)} mm³/s`],['Pressure',`${fmt(r.pressure_mpa,3)} MPa`],['Accepted feed',`${fmt(r.accepted,2)} mm³/s`],['Accumulated extrusion',`${fmt(r.output_mm3,2)} mm³`]].map(([label,val])=>{const el=document.createElement('div');el.className='metric';const a=document.createElement('div');a.className='label';a.textContent=label;const b=document.createElement('strong');b.textContent=val;el.append(a,b);return el;}));
  const step=current.request.steps[r.step];$('history-stage').textContent=`Saved state ${fmt(r.t,2)} s · step ${r.step+1}: wall ${step.wall_c} °C, feed ${step.feed_mm3_s} mm³/s, opening ${Math.round(step.opening*100)}%. ${r.liquid_model_limited?'Outside liquid-model domain: outlet held closed.':''} Gravity head ${fmt(r.gravity_pa,0)} Pa; meniscus resistance ${fmt(r.capillary_pa,0)} Pa.`;
  const canvas=$('history-bore'),ctx=canvas.getContext('2d'),{axial:nz,radial:nr}=current.grid;ctx.clearRect(0,0,580,500);
  const x=145,y=40,w=290,h=280;for(let z=0;z<nz;z++)for(let j=0;j<2*nr;j++){const radial=j<nr?nr-1-j:j-nr;const temp=r.field_c[z*nr+radial],f=Math.max(0,Math.min(1,(temp-25)/275));ctx.fillStyle=`rgb(${63+180*f},${148-30*f},${178-106*f})`;ctx.fillRect(x+j*w/(nr*2),y+z*h/nz,w/(nr*2)+1,h/nz+1);}
  ctx.fillStyle='#e9b76a';ctx.fillRect(x-8,y,5,h);ctx.fillRect(x+w+3,y,5,h);ctx.fillStyle='#a5b7b5';ctx.textAlign='center';ctx.font='18px system-ui';ctx.fillText('FILAMENT IN ↓',290,24);
  ctx.fillStyle='#6de0d2';const radius=Math.min(58,Math.cbrt(r.drop_mm3*3/(4*Math.PI))*24);if(radius>0){ctx.beginPath();ctx.arc(290,345+radius,radius,0,2*Math.PI);ctx.fill();}
  ctx.fillStyle='#ecf1ed';ctx.fillText(`${fmt(r.drop_mm3,3)} mm³ attached · ${r.drops} estimated drops`,290,458);ctx.fillStyle='#a5b7b5';ctx.fillText('25 °C  ← colour scale →  300 °C',290,487);
  canvas.setAttribute('aria-label',`At ${fmt(r.t)} seconds, mean exit ${fmt(r.mean_c)} C, core ${fmt(r.core_c)} C, attached volume ${fmt(r.drop_mm3,3)} cubic millimetres.`);
  const px=64+clock/current.summary.duration_s*(640-64-18);for(const l of root.querySelectorAll('[data-playhead]')){l.setAttribute('x1',px);l.setAttribute('x2',px);}
 }
 function animate(stamp){if(!playing)return;if(lastStamp)clock=Math.min(current.summary.duration_s,clock+(stamp-lastStamp)/1000*input('history-speed'));lastStamp=stamp;drawFrame();if(clock>=current.summary.duration_s)pause();else frameId=requestAnimationFrame(animate);}
 $('history-play').onclick=()=>{if(playing){pause();return;}if(!current)return;if(clock>=current.summary.duration_s)clock=0;playing=true;lastStamp=0;$('history-play').textContent='Pause';frameId=requestAnimationFrame(animate);};
 $('history-rewind').onclick=()=>{pause();clock=0;drawFrame();};$('history-scrub').oninput=()=>{pause();clock=input('history-scrub');drawFrame();};
 document.addEventListener('visibilitychange',()=>{if(document.hidden)pause();});
 $('history-save').onclick=()=>{if(!current||dirty)return;baseline=structuredClone(current);$('history-clear').disabled=false;renderHistory();$('history-status').textContent='Reference A saved. Change an input and run again to compare.';};
 $('history-clear').onclick=()=>{baseline=null;$('history-clear').disabled=true;if(current)renderHistory();};
 $('history-export').onclick=()=>{if(!current)return;const url=URL.createObjectURL(new Blob([JSON.stringify({current,reference:baseline,alternatives},null,2)],{type:'application/json'}));const a=document.createElement('a');a.href=url;a.download='hotend-history-comparison.json';a.click();setTimeout(()=>URL.revokeObjectURL(url),1000);};
 $('history-sensitivity').onclick=async()=>{
  if(!current)return;const reference=current;const variants=[['Short / weak transfer',{heated_length_mm:14,wall_h_w_m2k:250}],['Long / strong transfer',{heated_length_mm:36,wall_h_w_m2k:1500}],['Half zero-shear viscosity',{viscosity_scale:Math.max(.25,current.request.settings.viscosity_scale*.5)}],['Double zero-shear viscosity',{viscosity_scale:Math.min(4,current.request.settings.viscosity_scale*2)}]];
  $('history-sensitivity').disabled=true;alternatives=[];
  try{for(const [label,changes]of variants){$('history-sensitivity-status').textContent=`Calculating ${label.toLowerCase()}…`;const req=structuredClone(reference.request);Object.assign(req.settings,changes);const result=await calculateHistory(req);if(current!==reference)return;alternatives.push({label,changes,result});}
   table('history-sensitivity-table',['Scenario','Outlet volume','Final exit mean','Feed limited','Cold-domain time'],[{label:'Current run',result:reference},...alternatives].map(({label,result:d})=>[label,`${fmt(d.summary.output_mm3)} mm³`,`${fmt(d.rows.at(-1).mean_c)} °C`,`${fmt(d.summary.feed_limited_s)} s`,`${fmt(d.summary.liquid_model_limited_s)} s`]));$('history-sensitivity-status').textContent='Four assumption scenarios calculated. Full inputs and provenance are included in the export.';
  }catch(e){$('history-sensitivity-status').textContent=`Alternative failed: ${e.message}`;}finally{$('history-sensitivity').disabled=false;}
 };
 preset('heat');$('history-run').click();
})();
