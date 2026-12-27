// Display reconstruction only. All thermal and flow states come from the Rust solver.
export function validateRun(run) {
  if (!['f3dprintsim/material-patch/1', 'f3dprintsim/material-patch/2'].includes(run?.schema)) throw new Error('Unsupported material-patch schema.');
  const r = run.request;
  if (!r || !Number.isInteger(r.nx) || !Number.isInteger(r.ny) || r.nx < 1 || r.ny < 1 || r.nx * r.ny > 1e6)
    throw new Error('Invalid patch grid dimensions.');
  if (![r.dx_mm, r.dy_mm].every(v => Number.isFinite(v) && v > 0)) throw new Error('Invalid patch cell dimensions.');
  if (r.lateral_boundary !== undefined && !['periodic', 'closed'].includes(r.lateral_boundary)) throw new Error('Unknown lateral boundary.');
  if (run.schema.endsWith('/2') && !['layered', 'height-averaged'].includes(r.thermal_model))
    throw new Error('Unknown recorded thermal model.');
  if (isLayered(run) && (!Number.isInteger(r.vertical_cells) || r.vertical_cells < 1 || r.vertical_cells > 256 || r.nx * r.ny * r.vertical_cells > 4e6))
    throw new Error('Invalid recorded vertical resolution.');
  if (!Array.isArray(run.frames) || !run.frames.length) throw new Error('No recorded solver states.');
  let previous = -Infinity;
  for (const f of run.frames) {
    if (!Number.isFinite(f.time_s) || f.time_s < 0 || f.time_s <= previous) throw new Error('Solver times must increase.');
    previous = f.time_s;
    const arrays = ['height_mm', 'temperature_c', ...(isLayered(run) ? ['surface_temperature_c', 'bottom_surface_temperature_c', 'layer_temperature_c'] : [])];
    for (const field of arrays) {
      const count = r.nx * r.ny * (field === 'layer_temperature_c' ? r.vertical_cells : 1);
      if (!Array.isArray(f[field]) || f[field].length !== count || !f[field].every(Number.isFinite))
        throw new Error(`Incomplete or nonfinite ${field} solver state.`);
    }
    if (f.height_mm.some(h => h < 0)) throw new Error('Negative material height.');
    for (const field of ['volume_mm3', 'thermal_energy_j', 'boundary_heat_j', 'mass_relative_error', 'energy_residual_j', 'relief_mm'])
      if (!Number.isFinite(f[field])) throw new Error(`Invalid recorded ${field}.`);
    if (isLayered(run)) for (const field of ['bed_heat_j', 'convection_heat_j', 'radiation_heat_j'])
      if (!Number.isFinite(f[field])) throw new Error(`Invalid recorded ${field}.`);
  }
  return run;
}

export function isLayered(run) {
  return run?.schema === 'f3dprintsim/material-patch/2' && run.request?.thermal_model === 'layered';
}

export function stateAt(run, time) {
  const frames = run.frames;
  const t = Math.max(frames[0].time_s, Math.min(frames.at(-1).time_s, time));
  let lo = 0, hi = frames.length - 1;
  while (hi - lo > 1) {
    const mid = (lo + hi) >> 1;
    if (frames[mid].time_s <= t) lo = mid; else hi = mid;
  }
  if (t === frames[hi].time_s) lo = hi;
  const a = frames[lo], b = frames[hi];
  const alpha = a.time_s === b.time_s ? 0 : (t - a.time_s) / (b.time_s - a.time_s);
  const result = {time_s: t, bracket: [a.time_s, b.time_s], alpha, layered: isLayered(run)};
  for (const field of ['height_mm', 'temperature_c', ...(result.layered ? ['surface_temperature_c', 'bottom_surface_temperature_c', 'layer_temperature_c'] : [])])
    result[field] = a[field].map((v, i) => v + alpha * (b[field][i] - v));
  for (const field of ['volume_mm3', 'thermal_energy_j', 'boundary_heat_j', 'mass_relative_error', 'energy_residual_j', 'relief_mm', ...(result.layered ? ['bed_heat_j', 'convection_heat_j', 'radiation_heat_j'] : [])])
    result[field] = a[field] + alpha * (b[field] - a[field]);
  return result;
}

// The finite-volume values live at cell centres. At domain edges the neighbouring
// centre belongs to the opposite periodic edge; no extra material is drawn.
export function periodicVertex(values, nx, ny, ix, iy) {
  const at = (x, y) => values[((y % ny + ny) % ny) * nx + ((x % nx + nx) % nx)];
  return (at(ix - 1, iy - 1) + at(ix, iy - 1) + at(ix - 1, iy) + at(ix, iy)) / 4;
}

// Reflective closed boundaries repeat the adjacent cell, never the opposite edge.
export function closedVertex(values, nx, ny, ix, iy) {
  const at = (x, y) => values[Math.max(0, Math.min(ny - 1, y)) * nx + Math.max(0, Math.min(nx - 1, x))];
  return (at(ix - 1, iy - 1) + at(ix, iy - 1) + at(ix - 1, iy) + at(ix, iy)) / 4;
}

export function temperatureField(state, mode = 'surface') {
  if (!state.layered || mode === 'mean') return state.temperature_c;
  if (mode === 'surface') return state.surface_temperature_c;
  if (mode === 'bottom') return state.bottom_surface_temperature_c;
  throw new Error('Unknown temperature colour field.');
}

export function surfaceVertices(request, state, mode = 'surface') {
  const {nx, ny, dx_mm: dx, dy_mm: dy} = request;
  const positions = new Float32Array((nx + 1) * (ny + 1) * 3);
  const temperatures = new Float32Array((nx + 1) * (ny + 1));
  const field = temperatureField(state, mode);
  const vertex = request.lateral_boundary === 'closed' ? closedVertex : periodicVertex;
  for (let y = 0; y <= ny; y++) for (let x = 0; x <= nx; x++) {
    const i = y * (nx + 1) + x;
    positions.set([x * dx, y * dy, vertex(state.height_mm, nx, ny, x, y)], i * 3);
    temperatures[i] = vertex(field, nx, ny, x, y);
  }
  return {positions, temperatures};
}

// A sigma layer occupies h/nz physical depth; samples are cell-centred. Surface
// boundary values remain separate from first/last cell temperatures.
export function profileAt(request, state, cell) {
  if (!Number.isInteger(cell) || cell < 0 || cell >= request.nx * request.ny) throw new Error('Selected cell is outside the recorded domain.');
  const x = cell % request.nx, y = Math.floor(cell / request.nx), h = state.height_mm[cell];
  const layers = state.layered ? Array.from({length: request.vertical_cells}, (_, l) => ({
    index: l, bottom_mm: h * l / request.vertical_cells, top_mm: h * (l + 1) / request.vertical_cells,
    z_mm: h * (l + .5) / request.vertical_cells, temperature_c: state.layer_temperature_c[cell * request.vertical_cells + l],
  })) : [];
  return {cell, x, y, x_mm: (x + .5) * request.dx_mm, y_mm: (y + .5) * request.dy_mm,
    height_mm: h, mean_c: state.temperature_c[cell], layered: state.layered,
    surface_c: state.layered ? state.surface_temperature_c[cell] : null,
    bottom_c: state.layered ? state.bottom_surface_temperature_c[cell] : null, layers};
}

export function temperatureRange(run) {
  let min = Infinity, max = -Infinity;
  for (const frame of run.frames) for (const field of ['temperature_c', 'surface_temperature_c', 'bottom_surface_temperature_c', 'layer_temperature_c']) {
    if (!frame[field]) continue;
    for (const value of frame[field]) {min = Math.min(min, value); max = Math.max(max, value);}
  }
  return [min, max];
}

export function range(values) {
  let min = Infinity, max = -Infinity;
  for (const v of values) { min = Math.min(min, v); max = Math.max(max, v); }
  return [min, max];
}
