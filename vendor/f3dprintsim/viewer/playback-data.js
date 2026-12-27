// Presentation reads recorded state. Continuous temperature reconstruction is
// explicitly an interpolation of offline solver states, not a browser solver.
export function upperBound(array, time, key) {
  let lo=0,hi=array.length;
  while(lo<hi){const mid=(lo+hi)>>>1;if(key(array[mid])<=time)lo=mid+1;else hi=mid;}
  return lo;
}
export function distanceAt(move,time) {
  let t=Math.max(0,time-move.start_s),d=0;
  for(const [seconds,v0,v1,length] of move.phases){
    if(t<=seconds)return d+v0*t+(v1-v0)*t*t/(2*seconds);
    d+=length;t-=seconds;
  }
  return move.length_mm;
}
export function headAt(data,time) {
  const i=upperBound(data.moves,time,m=>m.start_s)-1;
  if(i<0)return {position:null,move:null};
  const move=data.moves[i];
  // Unknown macros invalidate location. Do not animate a made-up connecting move.
  if(!move.start || !move.end)return {position:null,move};
  const fraction=move.length_mm>0?Math.min(1,distanceAt(move,time)/move.length_mm):1;
  return {position:move.start.map((v,k)=>v+(move.end[k]-v)*fraction),move};
}
export function frameAt(data,time) {
  const i=upperBound(data.frames,time,f=>f.time_s)-1;
  return i<0?null:data.frames[i];
}
export function beadState(data,samples,index,time) {
  const b=data.beads[index];
  if(time<b[8])return null;
  const f=frameAt(data,time);
  const birth=!f || index>=f.count;
  const held={temperature:birth?b[11]:samples[f.offset+index*2],drop:birth?0:samples[f.offset+index*2+1],sampledAt:birth?b[10]:f.time_s,birth};
  if(data.temperature_reconstruction!=='linear_heat_input_gated')return held;
  const bracket=thermalBracket(data,samples,index,time);
  const fraction=bracket[3]>bracket[2]?Math.max(0,Math.min(1,(time-bracket[2])/(bracket[3]-bracket[2]))):0;
  return {...held,temperature:bracket[0]+(bracket[1]-bracket[0])*fraction,from:bracket[2],to:bracket[3]};
}
// [temperature0, temperature1, start_s, end_s], also consumed by the GPU.
export function thermalBracket(data,samples,index,time) {
  const b=data.beads[index],fi=upperBound(data.frames,time,f=>f.time_s)-1;
  const f=data.frames[fi],next=data.frames[fi+1],birth=!f||index>=f.count;
  const t0=birth?b[11]:samples[f.offset+index*2];
  let start=birth?b[10]:f.time_s;
  if(data.temperature_reconstruction!=='linear_heat_input_gated'||!next||index>=next.count)
    return [t0,t0,start,start];
  const t1=samples[next.offset+index*2],end=next.time_s;
  if(!Number.isFinite(t0)||!Number.isFinite(t1))return [t0,t0,start,start];
  // Do not smear a future deposition/bed/fan change backwards across an idle
  // interval. This is a conservative global event gate, not local heat routing.
  if(t1>t0&&Number.isFinite(next.first_heat_input_s))
    start=Math.max(start,next.first_heat_input_s);
  return [t0,t1,start,end];
}
export function fractionAt(data,b,time) {
  if(time<=b[8])return 0;if(time>=b[9])return 1;
  const m=data.moves[b[14]],p=headAt({moves:[m]},time).position;
  if(!p)return 0;
  const dx=b[2]-b[0],dy=b[3]-b[1];
  return Math.max(0,Math.min(1,((p[0]-b[18])*dx+(p[1]-b[19])*dy)/(dx*dx+dy*dy)));
}
// Same zero-fill cross section as physics::bead::profile, six subdivisions per side.
export function section(b) {
  const h=b[6]/2,a=Math.min(h,b[5]/2),c=Math.max(0,b[5]/2-a),s=b[7];
  const p=[[-c*s,h],[c*s,h]];
  for(let k=1;k<6;k++){const beta=Math.PI/2-Math.PI*k/6;p.push([(c+a*Math.cos(beta))*s,h*Math.sin(beta)]);}
  p.push([c*s,-h],[-c*s,-h]);
  for(let k=1;k<6;k++){const beta=-Math.PI/2+Math.PI*k/6;p.push([-(c+a*Math.cos(beta))*s,h*Math.sin(beta)]);}
  return p;
}
export function validatePlayback(data,samples,report) {
  if(data.schema!=='f3dprintsim/playback/1')throw Error('Unsupported playback format');
  if(data.source.sha256!==report.source.sha256 || data.model.profile_sha256!==report.model.profile_sha256)throw Error('Playback belongs to a different G-code or material profile');
  if(data.numerics && JSON.stringify(data.numerics)!==JSON.stringify(report.numerics))throw Error('Playback numerical settings differ from this prediction');
  if(samples.length!==data.samples.count)throw Error('Incomplete thermal history');
  let previous=-Infinity;
  for(const b of data.beads){if(b.length!==20||!b.every(Number.isFinite)||b[8]<previous-1e-8||b[9]<b[8]||b[5]<=0||b[6]<=0||b[7]<=0||Math.hypot(b[2]-b[0],b[3]-b[1])<1e-12)throw Error('Invalid deposition chronology');previous=b[8];}
  previous=-Infinity;
  for(const f of data.frames){if(!Number.isFinite(f.time_s)||f.time_s<previous||!Number.isSafeInteger(f.count)||f.count<0||!Number.isSafeInteger(f.offset)||f.count>data.beads.length||f.offset<0||f.offset+f.count*2>samples.length)throw Error('Invalid thermal frame');previous=f.time_s;}
}
