// Read numerical results only. These helpers neither infer new support contacts
// nor interpolate a final prediction into an earlier physical state.
export function targetContext(beads, target, paddingMm=1) {
  const chain=beads.filter(b=>b[17]===target.chain).sort((a,b)=>a[0]-b[0]);
  let lo=chain.findIndex(b=>b[0]===target.first), hi=chain.findIndex(b=>b[0]===target.last);
  if(lo<0 || hi<lo)return [];
  const length=b=>Math.hypot(b[3]-b[1],b[4]-b[2]);
  for(let reach=0;lo>0 && reach<paddingMm;)reach+=length(chain[--lo]);
  for(let reach=0;hi+1<chain.length && reach<paddingMm;)reach+=length(chain[++hi]);
  let distance=0;
  return chain.slice(lo,hi+1).map(bead=>{const from=distance;distance+=length(bead);return {bead,from,to:distance};});
}
export function comparePredictions(current, reference) {
  if(!current.source?.sha256 || current.source.sha256!==reference.source?.sha256)
    return {error:'Different G-code. Numerical refinement cannot be assessed from this pair.'};
  if(!current.model?.profile_sha256 || current.model.profile_sha256!==reference.model?.profile_sha256)
    return {error:'Different material/machine profiles. This is not a numerical refinement comparison.'};
  for(const key of ['thermal_mode','ambient_c','post_print_cooling_s','bed_boundary','bed_override_c','pressure_advance_smooth_time_s','timelapse'])
    if(current.numerics?.[key]!==reference.numerics?.[key])return {error:`Different ${key.replaceAll('_',' ')}. This is not a numerical refinement comparison.`};
  return {rows:[
    ['Path spacing','mm',reference.numerics.element_mm,current.numerics.element_mm],
    ['Footprint grid','mm',reference.numerics.raster_mm,current.numerics.raster_mm],
    ['Elements','',reference.summary.elements,current.summary.elements],
    ['Bridge spans','',reference.summary.bridge_spans,current.summary.bridge_spans],
    ['Longest bridge','mm',reference.summary.longest_bridge_mm,current.summary.longest_bridge_mm],
    ['Maximum bridge sag','mm',reference.summary.max_bridge_sag_mm,current.summary.max_bridge_sag_mm],
    ['Maximum substrate','°C',reference.summary.max_substrate_c,current.summary.max_substrate_c],
  ], sameExecutable:current.runtime_executable_sha256===reference.runtime_executable_sha256};
}
