import test from 'node:test';
import assert from 'node:assert/strict';
import {validateRun, stateAt, periodicVertex, surfaceVertices, isLayered, profileAt, temperatureField, temperatureRange} from './material-patch-data.js';

const frame = (time, height, temperature) => ({time_s: time, height_mm: height, temperature_c: temperature,
  volume_mm3: 30, thermal_energy_j: time * 2, boundary_heat_j: time * 2, mass_relative_error: 0, energy_residual_j: 0,
  relief_mm: Math.max(...height) - Math.min(...height)});
const run = () => ({schema: 'f3dprintsim/material-patch/1', request: {nx: 3, ny: 2, dx_mm: 2, dy_mm: 2.5},
  frames: [frame(0, [1, 2, 3, 1, 2, 3], [20, 30, 40, 20, 30, 40]), frame(10, [2, 2, 2, 2, 2, 2], [60, 70, 80, 60, 70, 80])]});

test('recorded-state interpolation supports backward seeking without changing solver data', () => {
  const data = validateRun(run()), before = structuredClone(data);
  assert.deepEqual(stateAt(data, 5).height_mm, [1.5, 2, 2.5, 1.5, 2, 2.5]);
  assert.deepEqual(stateAt(data, 5).temperature_c, [40, 50, 60, 40, 50, 60]);
  assert.equal(stateAt(data, 10).thermal_energy_j, 20);
  assert.deepEqual(stateAt(data, 0).height_mm, data.frames[0].height_mm);
  assert.deepEqual(stateAt(data, -100).height_mm, data.frames[0].height_mm);
  assert.deepEqual(stateAt(data, 100).height_mm, data.frames[1].height_mm);
  assert.deepEqual(data, before);
  assert.deepEqual(stateAt(data, 5).bracket, [0, 10]);
});

test('periodic boundary reconstruction closes both seams without expanding or scaling the domain', () => {
  const data = run(), state = stateAt(data, 0);
  const {positions} = surfaceVertices(data.request, state);
  assert.equal(periodicVertex(state.height_mm, 3, 2, 0, 0), 2);
  for (let y = 0; y <= 2; y++) assert.equal(positions[(y * 4) * 3 + 2], positions[(y * 4 + 3) * 3 + 2]);
  for (let x = 0; x <= 3; x++) assert.equal(positions[x * 3 + 2], positions[(8 + x) * 3 + 2]);
  assert.deepEqual([...positions.slice(-3)], [6, 5, 2]);
  assert.deepEqual([...positions.slice(0, 3)], [0, 0, 2]);
  // A uniform 1 mm solver height remains 1 mm in the rendered Z coordinate.
  const uniform = surfaceVertices(data.request, {...state, height_mm: Array(6).fill(1)});
  for (let i = 2; i < uniform.positions.length; i += 3) assert.equal(uniform.positions[i], 1);
});

test('corrupted histories fail instead of displaying invented geometry', () => {
  for (const mutate of [
    d => { d.schema = 'other'; }, d => { d.frames[1].time_s = 0; },
    d => { d.frames[0].height_mm.pop(); }, d => { d.frames[0].height_mm[0] = -1; },
    d => { d.frames[0].temperature_c[0] = NaN; }, d => { d.request.dx_mm = 0; },
    d => { d.frames[0].volume_mm3 = Infinity; },
  ]) { const data = run(); mutate(data); assert.throws(() => validateRun(data)); }
});

const layeredRun = () => {
  const data = run();
  data.schema = 'f3dprintsim/material-patch/2';
  data.request.thermal_model = 'layered'; data.request.vertical_cells = 2;
  for (const f of data.frames) {
    f.surface_temperature_c = Array.from({length: 6}, (_, i) => 210 + i + f.time_s);
    f.bottom_surface_temperature_c = Array.from({length: 6}, (_, i) => 90 + i + f.time_s);
    f.layer_temperature_c = Array.from({length: 6}, (_, i) => [100 + i + f.time_s, 200 + i + f.time_s]).flat();
    f.bed_heat_j = 3 * f.time_s; f.convection_heat_j = -.6 * f.time_s; f.radiation_heat_j = -.4 * f.time_s;
  }
  return data;
};

test('schema 2 interpolates each recorded thermal field and signed heat channel independently', () => {
  const data = validateRun(layeredRun()), before = structuredClone(data);
  assert.equal(isLayered(data), true);
  const state = stateAt(data, 5);
  assert.deepEqual(state.surface_temperature_c, [215, 216, 217, 218, 219, 220]);
  assert.deepEqual(state.bottom_surface_temperature_c, [95, 96, 97, 98, 99, 100]);
  assert.deepEqual(state.layer_temperature_c.slice(4, 8), [107, 207, 108, 208]);
  assert.equal(state.bed_heat_j, 15);
  assert.equal(state.convection_heat_j, -3);
  assert.equal(state.radiation_heat_j, -2);
  assert.equal(state.boundary_heat_j, 10);
  assert.deepEqual(stateAt(data, 0).layer_temperature_c, data.frames[0].layer_temperature_c);
  assert.deepEqual(data, before);
});

test('profile maps column-major bottom-to-top temperatures to actual changing physical depth', () => {
  const data = validateRun(layeredRun()), state = stateAt(data, 0);
  const profile = profileAt(data.request, state, 4);
  assert.deepEqual([profile.x, profile.y, profile.x_mm, profile.y_mm], [1, 1, 3, 3.75]);
  assert.equal(profile.height_mm, 2);
  assert.deepEqual(profile.layers, [
    {index: 0, bottom_mm: 0, top_mm: 1, z_mm: .5, temperature_c: 104},
    {index: 1, bottom_mm: 1, top_mm: 2, z_mm: 1.5, temperature_c: 204},
  ]);
  assert.equal(profile.surface_c, 214); assert.equal(profile.bottom_c, 94);
  assert.equal(profile.mean_c, 30);
  const later = profileAt(data.request, stateAt(data, 10), 2);
  assert.equal(later.height_mm, 2);
  assert.deepEqual(later.layers.map(p => p.z_mm), [.5, 1.5]);
  assert.throws(() => profileAt(data.request, state, -1));
  assert.throws(() => profileAt(data.request, state, 6));
});

test('colour fields select distinct solver quantities without rescaling XYZ geometry', () => {
  const data = validateRun(layeredRun()), state = stateAt(data, 5);
  assert.deepEqual(temperatureField(state, 'surface'), state.surface_temperature_c);
  assert.deepEqual(temperatureField(state, 'bottom'), state.bottom_surface_temperature_c);
  assert.deepEqual(temperatureField(state, 'mean'), state.temperature_c);
  assert.throws(() => temperatureField(state, 'made-up'));
  const surface = surfaceVertices(data.request, state, 'surface');
  const bottom = surfaceVertices(data.request, state, 'bottom');
  const mean = surfaceVertices(data.request, state, 'mean');
  assert.deepEqual(surface.positions, bottom.positions);
  assert.deepEqual(surface.positions, mean.positions);
  assert.notDeepEqual(surface.temperatures, bottom.temperatures);
  assert.notDeepEqual(surface.temperatures, mean.temperatures);
  assert.deepEqual([...surface.positions.slice(-3)], [6, 5, 2]);
});

test('fixed recording temperature range includes hidden layers and both boundary surfaces', () => {
  const data = layeredRun();
  data.frames[0].layer_temperature_c[3] = -10;
  data.frames[1].layer_temperature_c[7] = 400;
  assert.deepEqual(temperatureRange(validateRun(data)), [-10, 400]);
  data.frames[1].bottom_surface_temperature_c[0] = 450;
  assert.deepEqual(temperatureRange(validateRun(data)), [-10, 450]);
});

test('legacy recordings and schema 2 height-averaged comparison retain mean-only semantics', () => {
  for (const schema of ['f3dprintsim/material-patch/1', 'f3dprintsim/material-patch/2']) {
    const data = run(); data.schema = schema;
    if (schema.endsWith('/2')) {data.request.thermal_model = 'height-averaged'; data.request.vertical_cells = 1;}
    validateRun(data);
    const state = stateAt(data, 5);
    assert.equal(state.layered, false);
    assert.deepEqual(temperatureField(state, 'surface'), state.temperature_c);
    const profile = profileAt(data.request, state, 0);
    assert.deepEqual(profile.layers, []);
    assert.equal(profile.surface_c, null); assert.equal(profile.bottom_c, null);
    assert.equal(profile.mean_c, 40);
    assert.deepEqual(temperatureRange(data), [20, 80]);
  }
});

test('incomplete schema 2 depth states fail instead of inventing a thermal profile', () => {
  for (const mutate of [
    d => {d.request.vertical_cells = 0;}, d => {d.request.thermal_model = 'unknown';},
    d => {d.frames[0].layer_temperature_c.pop();}, d => {d.frames[1].surface_temperature_c[0] = Infinity;},
    d => {delete d.frames[0].bottom_surface_temperature_c;}, d => {delete d.frames[1].radiation_heat_j;},
  ]) {const data = layeredRun(); mutate(data); assert.throws(() => validateRun(data));}
});


test('closed boundary reconstruction preserves distinct edges and actual-clock seeking', () => {
  const data = run(); data.request.lateral_boundary = 'closed';
  data.frames[0].time_s = 30; data.frames[1].time_s = 40;
  validateRun(data);
  const mesh = surfaceVertices(data.request, stateAt(data, 30));
  assert.deepEqual([...mesh.positions.slice(0, 3)], [0, 0, 1]);
  assert.deepEqual([...mesh.positions.slice(-3)], [6, 5, 3]);
  assert.equal(mesh.temperatures[0], 20);
  assert.equal(mesh.temperatures.at(-1), 40);
  assert.equal(mesh.positions[5], 1.5);
  assert.deepEqual(stateAt(data, 0).height_mm, data.frames[0].height_mm);
  assert.deepEqual(stateAt(data, 35).bracket, [30, 40]);
  data.request.lateral_boundary = 'invented';
  assert.throws(() => validateRun(data));
});
