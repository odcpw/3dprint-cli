'use strict';
const $=id=>document.getElementById(id);
const defaults={wall_c:220,flow_mm3_s:8,nozzle_mm:0.4,inlet_c:25,heated_length_mm:26,wall_h_w_m2k:474,viscosity_scale:1,compliance_scale:1,retract_mm:0.8};
let settings={...defaults},report=null,revision=0,timer;
const definitions=[['wall_c','Wall temperature',160,300,1,'°C','controls'],['flow_mm3_s','Volumetric feed',0,40,.5,'mm³/s','controls'],['retract_mm','Retraction in pulse test',0,2,.1,'mm','controls'],['inlet_c','Incoming filament',15,65,1,'°C','advanced'],['heated_length_mm','Heated length',14,36,1,'mm','advanced'],['wall_h_w_m2k','Wall conductance',250,1500,10,'W/m²K','advanced'],['viscosity_scale','Zero-shear viscosity',.25,4,.05,'×','advanced'],['compliance_scale','Storage compliance',.1,3,.1,'×','advanced']];
for(const [key,label,min,max,step,unit,parent] of definitions){
 const wrap=document.createElement('label');wrap.className='control';wrap.htmlFor=key;
 const title=document.createElement('span');title.textContent=label;wrap.append(title);
 const value=document.createElement('output');value.className='value';value.id=key+'-value';value.htmlFor=key;wrap.append(value);
 const input=document.createElement('input');Object.assign(input,{id:key,type:'range',min,max,step,value:settings[key]});
 input.addEventListener('input',()=>{settings[key]=Number(input.value);sync();schedule();});wrap.append(input);$(parent).append(wrap);
}
function sync(){for(const [key,,, , ,unit]of definitions){$(key).value=settings[key];$(key+'-value').textContent=`${settings[key]} ${unit}`;}$('nozzle').value=settings.nozzle_mm;}
$('nozzle').addEventListener('change',()=>{settings.nozzle_mm=Number($('nozzle').value);schedule();});
$('reset').onclick=()=>{settings={...defaults};sync();schedule();};
for(const button of document.querySelectorAll('[data-preset]'))button.onclick=()=>{settings={...defaults,...({gentle:{flow_mm3_s:3},fast:{flow_mm3_s:20},hot:{wall_c:260,flow_mm3_s:8}}[button.dataset.preset])};sync();schedule();};
function schedule(){revision++;clearTimeout(timer);document.body.classList.add('pending');$('status').textContent='Calculating…';$('export').disabled=true;timer=setTimeout(()=>calculate(revision),180);}
async function calculate(version){try{const response=await fetch('/api/evaluate',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(settings)});const data=await response.json();if(version!==revision)return;if(!response.ok)throw Error(data.error||'Calculation failed');report=data;render(data);document.body.classList.remove('pending','failed');$('status').textContent='Calculated · assumptions shown below';$('export').disabled=false;}catch(error){if(version!==revision)return;document.body.classList.remove('pending');document.body.classList.add('failed');$('status').textContent=`Calculation failed: ${error.message}. Previous results are dimmed.`;}}
function fmt(v,d=1){return v===null||!Number.isFinite(v)?'—':v.toLocaleString(undefined,{maximumFractionDigits:d,minimumFractionDigits:d});}
const colors={cyan:'#6de0d2',violet:'#b8a4ee',amber:'#e9b76a'};
function chart(id,rows,xkey,series,{xlabel='',ylabel='',marker=null,log=false}={}){
 const w=640,h=235,p={l:64,r:18,t:25,b:40};
 const vals=rows.flatMap(row=>series.map(s=>row[s.key])).filter(v=>Number.isFinite(v)&&(!log||v>0));
 const xs=rows.map(r=>r[xkey]);const xmin=Math.min(...xs),xmax=Math.max(...xs);
 let ymin=log?Math.floor(Math.log10(Math.min(...vals))):Math.min(0,...vals),ymax=log?Math.ceil(Math.log10(Math.max(...vals))):Math.max(...vals)*1.08;
 if(ymax<=ymin)ymax=ymin+1;
 const X=x=>p.l+(x-xmin)/(xmax-xmin)*(w-p.l-p.r),Y=y=>p.t+(ymax-(log?Math.log10(y):y))/(ymax-ymin)*(h-p.t-p.b);
 const ns='http://www.w3.org/2000/svg',svg=document.createElementNS(ns,'svg');svg.setAttribute('viewBox',`0 0 ${w} ${h}`);svg.setAttribute('role','img');svg.setAttribute('aria-label',`${ylabel} against ${xlabel}`);
 const add=(tag,attrs,text)=>{const el=document.createElementNS(ns,tag);for(const[k,v]of Object.entries(attrs))el.setAttribute(k,v);if(text!==undefined)el.textContent=text;svg.append(el);return el;};
 add('title',{},`${ylabel} versus ${xlabel}. ${series.map(s=>s.label||s.key).join(', ')}.`);
 for(let i=0;i<=4;i++){const y=ymin+(ymax-ymin)*i/4,py=p.t+(4-i)/4*(h-p.t-p.b);add('line',{x1:p.l,x2:w-p.r,y1:py,y2:py,class:'grid'});add('text',{x:p.l-9,y:py+4,'text-anchor':'end'},log?fmt(10**y,0):fmt(y,Math.abs(ymax)<10?1:0));const x=xmin+(xmax-xmin)*i/4;add('text',{x:X(x),y:h-18,'text-anchor':'middle'},fmt(x,0));}
 add('text',{x:p.l,y:13},ylabel+(log?' · log scale':''));add('text',{x:w-p.r,y:h-1,'text-anchor':'end'},xlabel);
 if(marker!==null)add('line',{x1:X(marker),x2:X(marker),y1:p.t,y2:h-p.b,stroke:'#96aaa6','stroke-dasharray':'4 4'});
 for(const s of series){let path='',active=false;for(const r of rows){const value=r[s.key];if(!Number.isFinite(value)||(log&&value<=0)){active=false;continue;}path+=`${active?'L':'M'}${X(r[xkey]).toFixed(2)},${Y(value).toFixed(2)} `;active=true;}add('path',{d:path,fill:'none',stroke:colors[s.color],'stroke-width':2.5,...(s.dash?{'stroke-dasharray':'5 4'}:{})});}
 $(id).replaceChildren(svg);
}
function table(id,headers,rows){const table=document.createElement('table'),thead=document.createElement('thead'),tbody=document.createElement('tbody'),tr=document.createElement('tr');for(const label of headers){const th=document.createElement('th');th.textContent=label;tr.append(th);}thead.append(tr);for(const row of rows){const tr=document.createElement('tr');for(const value of row){const td=document.createElement('td');td.textContent=value;tr.append(td);}tbody.append(tr);}table.append(thead,tbody);$(id).replaceChildren(table);}
function thermal(data){const canvas=$('bore'),ctx=canvas.getContext('2d'),w=canvas.width,h=canvas.height;ctx.clearRect(0,0,w,h);ctx.fillStyle='#a5b7b5';ctx.font='22px system-ui';ctx.textAlign='center';ctx.fillText('FILAMENT IN ↓',w/2,30);
 const left=90,top=60,bw=340,bh=410,rows=data.heatmap.length,cols=data.heatmap[0].length;
 for(let z=0;z<rows;z++)for(let r=0;r<cols;r++){const t=data.heatmap[z][r],f=Math.max(0,Math.min(1,(t-25)/275));ctx.fillStyle=`rgb(${Math.round(63+180*f)},${Math.round(148-30*f)},${Math.round(178-106*f)})`;ctx.fillRect(left+r*bw/cols,top+z*bh/rows,bw/cols+1,bh/rows+1);}
 ctx.fillStyle='#e9b76a';ctx.fillRect(left-12,top,8,bh);ctx.fillRect(left+bw+4,top,8,bh);ctx.fillStyle='#ecf1ed';ctx.font='20px system-ui';ctx.fillText(`${fmt(data.settings.wall_c,0)} °C imposed wall`,w/2,510);ctx.fillStyle='#a5b7b5';ctx.fillText(`EXIT ↓ ${fmt(data.selected.mean_c)} °C mean`,w/2,547);
 canvas.setAttribute('aria-label',`Equivalent heated bore: inlet ${data.settings.inlet_c} C, mean exit ${fmt(data.selected.mean_c)} C, centre ${fmt(data.selected.centre_c)} C, wall ${data.settings.wall_c} C.`);
}
function render(d){
 $('warnings').replaceChildren(...d.warnings.map(w=>{const p=document.createElement('p');p.textContent=w;return p;}));
 const a=d.selected;
 const metrics=[['Filament feed',fmt(a.feed_mm_s,2),'mm/s of 1.75 mm filament'],['Mean exit temperature',fmt(a.mean_c),'°C · steady approximation'],['Viscous pressure',fmt(a.pressure_mpa,2),'MPa · not measured'],['Hydraulic force',fmt(a.hydraulic_force_n,1),'N · excludes drive friction'],['Apparent-shear viscosity',fmt(a.viscosity_pa_s,0),'Pa·s at mean exit temperature'],['Heat into polymer',fmt(a.heat_to_polymer_w,1),'W · excludes hotend heat losses']];
 $('metrics').replaceChildren(...metrics.map(([label,value,unit])=>{const el=document.createElement('div');el.className='metric';for(const [tag,text,cl]of [['div',label,'label'],['strong',value,''],['small',unit,'']]){const item=document.createElement(tag);item.textContent=text;item.className=cl;el.append(item);}return el;}));
 thermal(d);const thermalSeries=[{key:'mean_c',color:'cyan',label:'Mean'},{key:'centre_c',color:'violet',label:'Centre'},{key:'surface_c',color:'amber',label:'Polymer at wall'}];
 chart('thermal-chart',d.sweep,'flow_mm3_s',thermalSeries,{xlabel:'Feed · mm³/s',ylabel:'Temperature · °C',marker:d.settings.flow_mm3_s});
 $('residence').textContent=a.residence_s===null?'No flow: the equilibrium temperature equals the imposed wall temperature.':`Nominal residence: ${fmt(a.residence_s,1)} s in the heated bore. Apparent nozzle shear rate: ${fmt(a.apparent_shear_s,0)} s⁻¹.`;
 chart('pressure-chart',d.sweep,'flow_mm3_s',[{key:'pressure_mpa',color:'cyan'}],{xlabel:'Feed · mm³/s',ylabel:'Viscous pressure · MPa',marker:d.settings.flow_mm3_s});
 chart('viscosity-chart',d.viscosity_comparison,'shear',[{key:'generic_180',color:'cyan'},{key:'pla710m_180',color:'amber'}],{xlabel:'Shear rate · s⁻¹',ylabel:'Viscosity · Pa·s',log:true});
 chart('dwell-chart',d.dwell,'t',[{key:'mean',color:'cyan'},{key:'centre',color:'violet'},{key:'surface',color:'amber'}],{xlabel:'Time after wall step · s',ylabel:'Temperature · °C'});
 $('pulse-caption').textContent=`A separate experiment with uniformly molten material held at ${fmt(d.pulse.melt_c,0)} °C throughout. Feed ${fmt(d.settings.flow_mm3_s)} mm³/s, stop, retract ${fmt(d.settings.retract_mm)} mm, then feed again. Compliance is inferred from the existing pressure-advance reference and multiplied by ${fmt(d.settings.compliance_scale)}.`;
 chart('pulse-chart',d.pulse.rows,'t',[{key:'out',color:'cyan'},{key:'input',color:'amber',dash:true}],{xlabel:'Time · s',ylabel:'Volume rate · mm³/s'});
 chart('pulse-pressure-chart',d.pulse.rows,'t',[{key:'pressure',color:'violet'}],{xlabel:'Time · s',ylabel:'Stored pressure · MPa'});
 $('balance').textContent=`Volume balance: net feed ${fmt(d.pulse.input_mm3,3)} = expelled ${fmt(d.pulse.output_mm3,3)} + stored ${fmt(d.pulse.stored_mm3,3)} mm³. Numerical residual ${d.pulse.balance_error_mm3.toExponential(1)} mm³; this checks bookkeeping, not physical accuracy.`;
 table('sensitivity',['Heated length','Conductance','Mean exit','Core exit','Pressure'],d.thermal_alternatives.map(v=>[`${v.length_mm} mm`,`${v.wall_h} W/m²K`,`${fmt(v.point.mean_c)} °C`,`${fmt(v.point.centre_c)} °C`,`${fmt(v.point.pressure_mpa,2)} MPa`]));
 table('reference',['Flow · mm³/s','Published CFD mean','Legacy skin fit','Same model’s mean'],d.reference_comparison.rows.map(v=>[fmt(v.flow_mm3_s,2),`${fmt(v.published_cfd_mean_c)} °C`,`${fmt(v.legacy_skin_c)} °C`,`${fmt(v.model_mean_c)} °C`]));
 $('sources').replaceChildren(...d.sources.map(s=>{const el=document.createElement('div');el.className='source';const title=document.createElement(s.url?'a':'strong');title.textContent=s.title;if(s.url){title.href=s.url;title.target='_blank';title.rel='noopener noreferrer';}const kind=document.createElement('span');kind.textContent=s.kind;const p=document.createElement('p');p.textContent=s.use;el.append(title,kind,p);return el;}));
 $('assumptions').replaceChildren(...d.assumptions.map(s=>{const li=document.createElement('li');li.textContent=s;return li;}));$('identity').textContent=JSON.stringify(d.identity,null,2);
}
$('export').onclick=()=>{if(!report)return;const url=URL.createObjectURL(new Blob([JSON.stringify(report,null,2)],{type:'application/json'}));const a=document.createElement('a');a.href=url;a.download='hotend-experiment.json';a.click();setTimeout(()=>URL.revokeObjectURL(url),1000);};
sync();schedule();
