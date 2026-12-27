import * as THREE from 'three';
import {createStudio} from './studio.js';
import {validateRun, stateAt, surfaceVertices, range, isLayered, profileAt, temperatureRange} from './material-patch-data.js';

const $ = id => document.getElementById(id);
const fixed = (value, digits = 3) => value.toLocaleString(undefined, {minimumFractionDigits: digits, maximumFractionDigits: digits});
const palette = ['#294b83', '#238d9b', '#8ac79b', '#edcf75', '#d05b48'].map(c => new THREE.Color(c));

$('limits-link').addEventListener('click', () => { $('limits').open = true; });
$('annotations').addEventListener('click', () => {
  const visible = $('annotations').getAttribute('aria-pressed') !== 'true';
  $('annotations').setAttribute('aria-pressed', String(visible));
  $('annotations').textContent = visible ? 'Hide annotations' : 'Show annotations';
  $('geometry-label').hidden = !visible;
  $('temperature-legend').hidden = !visible;
});

async function start() {
  const response = await fetch('run.json');
  if (!response.ok) throw new Error(`Could not load run.json (HTTP ${response.status}).`);
  const run = validateRun(await response.json());
  const layered = isLayered(run);
  const closed = run.request.lateral_boundary === 'closed';
  const boundaryLabel = closed ? 'closed crop edges' : 'periodic edges';
  const {nx, ny, dx_mm, dy_mm} = run.request;
  const width = nx * dx_mm, depth = ny * dy_mm;
  const first = run.frames[0].time_s, last = run.frames.at(-1).time_s;
  let [low, high] = temperatureRange(run), maximumHeight = 0;
  for (const frame of run.frames) {
    maximumHeight = Math.max(maximumHeight, range(frame.height_mm)[1]);
  }
  // Fixed for the entire recording: colours never rescale as the patch warms.
  if (high - low < 1) { low -= .5; high += .5; }
  $('temp-low').textContent = fixed(low, 1);
  $('temp-mid').textContent = fixed((low + high) / 2, 1);
  $('temp-high').textContent = fixed(high, 1);
  $('title').textContent = run.title || 'Supported material layer';
  $('scope-line').textContent = `Supported layer · ${layered ? `${run.request.vertical_cells} resolved depth cells` : 'height-averaged heat'} · ${boundaryLabel}`;
  for (const option of $('colour-field').options) option.disabled = !layered && option.value !== 'mean';
  $('colour-field').value = layered ? 'surface' : 'mean';
  document.title = `${$('title').textContent} · Material layer`;
  $('dimensions').textContent = `${fixed(width, 1)} × ${fixed(depth, 1)} mm domain · Z in mm`;
  $('duration').textContent = `${fixed(last - first, 1)} s recorded`;
  $('reconstruction-note').textContent = `Playback interpolates recorded height and temperature arrays. Cell-centre reconstruction uses ${closed ? 'reflective closed edges' : 'periodic edges'}. The browser does not calculate flow or heat transfer.`;
  if (run.origin) {
    $('source-card').hidden = false;
    const o = run.origin, g = run.request.grid;
    $('source-context').textContent = `Actual G-code through line ${o.source.through_line} · known clock ${fixed(first, 3)} s${o.timing.complete ? '' : ' (unresolved macro time)'} · crop X ${g.origin_mm[0]}–${g.origin_mm[0] + width}, Y ${g.origin_mm[1]}–${g.origin_mm[1] + depth} mm. Subsequent deposition stops here; this branch evolves the deposited material.`;
    $('transfer-note').textContent = `Mapped volume ${fixed(run.transfer.source_volume_mm3, 4)} mm³ · source mass weights ${fixed(run.transfer.source_fraction_min, 3)}–${fixed(run.transfer.source_fraction_max, 3)}. Native column compaction changes represented height by up to ${fixed(run.transfer.max_nominal_to_equivalent_height_change_mm, 4)} mm before flow begins; this is a modelling approximation, not simulated deformation.`;
    $('scope-note').textContent = 'Conservative equivalent film from the cube’s deposited material. The transfer preserves volume and heat; it homogenizes bead-scale voids and shape. Closed crop edges isolate this experiment from the surrounding print.';
  }
  $('parameters').textContent = JSON.stringify(run.request, null, 2);
  $('conditions').textContent = `Bed ${fixed(run.request.bed_c, 1)} °C · air ${fixed(run.request.ambient_c, 1)} °C${layered ? ` · radiation surroundings ${fixed(run.request.radiant_c ?? run.request.ambient_c, 1)} °C` : ''} · flow ${run.request.flow_enabled ? 'enabled' : 'disabled'}`;
  $('cell-x').max = nx - 1; $('cell-y').max = ny - 1;
  $('cell-x').value = Math.floor(nx / 2); $('cell-y').value = Math.floor(ny / 2);
  for (const text of run.scope || []) {
    const li = document.createElement('li'); li.textContent = text; $('scope').append(li);
  }
  for (const source of run.sources || []) {
    const li = document.createElement('li');
    let url;
    try { url = new URL(source.url); } catch { /* A source without a URL is still readable. */ }
    if (url && ['https:', 'http:'].includes(url.protocol)) {
      const a = document.createElement('a'); a.href = url.href; a.textContent = source.title || url.href;
      a.target = '_blank'; a.rel = 'noopener noreferrer'; li.append(a);
    } else li.textContent = source.title || 'Source URL unavailable';
    $('sources').append(li);
  }

  const studio = createStudio($('scene'));
  studio.renderer.toneMapping = THREE.NoToneMapping;
  const {scene, camera, controls, render} = studio;
  const count = (nx + 1) * (ny + 1);
  const top = new THREE.BufferGeometry();
  top.setAttribute('position', new THREE.BufferAttribute(new Float32Array(count * 3), 3));
  top.setAttribute('color', new THREE.BufferAttribute(new Float32Array(count * 3), 3));
  const triangles = [];
  for (let y = 0; y < ny; y++) for (let x = 0; x < nx; x++) {
    const a = y * (nx + 1) + x, b = a + 1, c = a + nx + 1, d = c + 1;
    triangles.push(a, b, d, a, d, c);
  }
  top.setIndex(triangles);
  scene.add(new THREE.Mesh(top, new THREE.MeshBasicMaterial({vertexColors: true, side: THREE.DoubleSide})));

  // Boundary faces are a section through the periodic domain, never a dry front.
  const edges = [];
  for (let x = 0; x < nx; x++) { edges.push([x, x + 1], [ny * (nx + 1) + x, ny * (nx + 1) + x + 1]); }
  for (let y = 0; y < ny; y++) { edges.push([y * (nx + 1), (y + 1) * (nx + 1)], [y * (nx + 1) + nx, (y + 1) * (nx + 1) + nx]); }
  const sides = new THREE.BufferGeometry();
  sides.setAttribute('position', new THREE.BufferAttribute(new Float32Array(edges.length * 18), 3));
  // These are geometric cuts through a periodic domain. A neutral material
  // deliberately avoids painting a top or mean temperature through the depth.
  scene.add(new THREE.Mesh(sides, new THREE.MeshBasicMaterial({color: '#819b94', side: THREE.DoubleSide})));
  const border = new THREE.BufferGeometry();
  border.setAttribute('position', new THREE.BufferAttribute(new Float32Array(edges.length * 6), 3));
  scene.add(new THREE.LineSegments(border, new THREE.LineBasicMaterial({color: '#36584c', transparent: true, opacity: .6})));

  // A one-cell surround exposes the ideal support boundary. Material itself
  // remains strictly inside [0,width] × [0,depth]. This is not printer CAD.
  const bed = new THREE.Mesh(new THREE.PlaneGeometry(width + 2 * dx_mm, depth + 2 * dy_mm), new THREE.MeshBasicMaterial({color: '#a3b6a5', side: THREE.DoubleSide}));
  bed.position.set(width / 2, depth / 2, -.008); scene.add(bed);

  function view(mode) {
    const extent = Math.max(width, depth, maximumHeight, 1);
    // Fit the physical bounding sphere using the current canvas dimensions,
    // including initial load before the shared ResizeObserver has fired.
    const rect = $('scene').getBoundingClientRect();
    if (rect.width > 0 && rect.height > 0) camera.aspect = rect.width / rect.height;
    const halfFov = Math.atan(Math.tan(THREE.MathUtils.degToRad(camera.fov) / 2) * Math.min(camera.aspect, 1));
    const radius = Math.hypot(width + 2 * dx_mm, depth + 2 * dy_mm, maximumHeight) / 2;
    const distance = radius / Math.sin(halfFov) * 1.08;
    const target = new THREE.Vector3(width / 2, depth / 2, maximumHeight / 2);
    const direction = mode === 'top' ? [0, -.0001, 1]
      : mode === 'side' ? [0, -1, 0] : [.55, -1, .22];
    camera.position.copy(target).add(new THREE.Vector3(...direction).normalize().multiplyScalar(distance));
    camera.near = Math.max(.001, extent / 10000); camera.far = extent * 100;
    camera.updateProjectionMatrix(); controls.target.copy(target); controls.update(); render();
    for (const button of document.querySelectorAll('[data-view]')) button.setAttribute('aria-pressed', String(button.dataset.view === mode));
  }
  for (const button of document.querySelectorAll('[data-view]')) button.addEventListener('click', () => view(button.dataset.view));

  const colour = new THREE.Color();
  function rgb(temperature) {
    const t = Math.max(0, Math.min(1, (temperature - low) / (high - low))) * (palette.length - 1);
    const a = Math.min(palette.length - 2, Math.floor(t));
    return colour.copy(palette[a]).lerp(palette[a + 1], t - a);
  }
  let time = first, playing = false, previous = null;
  function depthProfile(state) {
    const selected = (id, limit) => Math.max(0, Math.min(limit - 1, Math.round(Number($(id).value) || 0)));
    const cell = selected('cell-y', ny) * nx + selected('cell-x', nx);
    const profile = profileAt(run.request, state, cell);
    $('profile-caption').textContent = `Cell (${profile.x}, ${profile.y}) · centre (${fixed(profile.x_mm, 3)}, ${fixed(profile.y_mm, 3)}) mm · material depth ${fixed(profile.height_mm, 4)} mm.`;
    $('profile-top').textContent = layered ? `${fixed(profile.surface_c, 2)} °C` : 'Not recorded';
    $('profile-mean').textContent = `${fixed(profile.mean_c, 2)} °C`;
    $('profile-bottom').textContent = layered ? `${fixed(profile.bottom_c, 2)} °C` : 'Not recorded';
    const svg = $('depth-profile'); svg.replaceChildren();
    const add = (tag, attributes, text) => {
      const el = document.createElementNS('http://www.w3.org/2000/svg', tag);
      for (const [key, value] of Object.entries(attributes)) el.setAttribute(key, String(value));
      if (text !== undefined) el.textContent = text;
      svg.append(el); return el;
    };
    if (!layered) {
      add('text', {x: 280, y: 110, 'text-anchor': 'middle'}, 'This recording has one mean temperature per column.');
      add('text', {x: 280, y: 132, 'text-anchor': 'middle'}, 'No resolved depth profile or surface boundary values.');
      $('profile-note').textContent = 'Legacy height-averaged state. No vertical temperature gradient is reconstructed.';
      return;
    }
    const left = 57, right = 530, top = 20, bottom = 190;
    const x = temperature => left + (temperature - low) / (high - low) * (right - left);
    const ceiling = Math.max(maximumHeight, 1e-6);
    const y = z => bottom - z / ceiling * (bottom - top);
    for (const f of [0, .5, 1]) {
      const t = low + f * (high - low), z = f * ceiling;
      add('line', {x1: x(t), x2: x(t), y1: top, y2: bottom, class: 'grid'});
      add('text', {x: x(t), y: 208, 'text-anchor': 'middle'}, fixed(t, 1));
      add('line', {x1: left, x2: right, y1: y(z), y2: y(z), class: 'grid'});
      add('text', {x: left - 9, y: y(z) + 4, 'text-anchor': 'end'}, fixed(z, 3));
    }
    add('text', {x: (left + right) / 2, y: 228, 'text-anchor': 'middle'}, 'Temperature · °C (fixed for recording)');
    add('text', {x: 14, y: 105, transform: 'rotate(-90 14 105)', 'text-anchor': 'middle'}, 'Height above bed · mm');
    const samples = [{z_mm: 0, temperature_c: profile.bottom_c}, ...profile.layers, {z_mm: profile.height_mm, temperature_c: profile.surface_c}];
    add('polyline', {points: samples.map(p => `${x(p.temperature_c)},${y(p.z_mm)}`).join(' '), class: 'profile-line'});
    for (const layer of profile.layers) {
      const point = add('circle', {cx: x(layer.temperature_c), cy: y(layer.z_mm), r: 3.5, fill: `#${rgb(layer.temperature_c).getHexString()}`});
      const title = document.createElementNS('http://www.w3.org/2000/svg', 'title');
      title.textContent = `Layer ${layer.index}: ${fixed(layer.z_mm, 4)} mm, ${fixed(layer.temperature_c, 3)} °C`; point.append(title);
    }
    for (const p of [samples[0], samples.at(-1)]) add('circle', {cx: x(p.temperature_c), cy: y(p.z_mm), r: 4, class: 'surface-point'});
    $('profile-note').textContent = `${profile.layers.length} layer-centre samples, bottom to top. Hollow endpoints are bed-side and top surface boundary solutions. The physical height axis stays fixed for this recording.`;
  }
  function display() {
    const state = stateAt(run, time), surface = surfaceVertices(run.request, state, $('colour-field').value);
    const positions = top.getAttribute('position'), colours = top.getAttribute('color');
    positions.array.set(surface.positions);
    for (let i = 0; i < count; i++) rgb(surface.temperatures[i]).toArray(colours.array, i * 3);
    const sidePositions = sides.getAttribute('position');
    const lines = border.getAttribute('position');
    let index = 0;
    for (const [a, b] of edges) {
      const pa = surface.positions.slice(a * 3, a * 3 + 3), pb = surface.positions.slice(b * 3, b * 3 + 3);
      const ba = [pa[0], pa[1], 0], bb = [pb[0], pb[1], 0];
      sidePositions.array.set([...ba, ...bb, ...pb, ...ba, ...pb, ...pa], index * 18);
      lines.array.set([...pa, ...pb], index * 6); index++;
    }
    for (const attribute of [positions, colours, sidePositions, lines]) attribute.needsUpdate = true;
    top.computeBoundingSphere(); sides.computeBoundingSphere(); border.computeBoundingSphere();
    $('time').textContent = fixed(state.time_s, 2);
    $('elapsed').textContent = `+${fixed(state.time_s - first, 2)} s since this recording began`;
    $('scrub').value = state.time_s;
    $('volume').textContent = `${fixed(state.volume_mm3, 4)} mm³`;
    $('relief').textContent = `${fixed(state.relief_mm, 5)} mm`;
    const displacement = Math.max(...state.height_mm.map((h, i) => Math.abs(h - run.frames[0].height_mm[i])));
    $('displacement').textContent = `${fixed(displacement * 1000, 3)} µm`;
    const [min, max] = range(state.temperature_c);
    $('temperature').textContent = `${fixed(min, 1)}–${fixed(max, 1)} °C`;
    const temperatureText = values => { const [a, b] = range(values); return `${fixed(a, 1)}–${fixed(b, 1)} °C`; };
    $('surface-temperature').textContent = layered ? temperatureText(state.surface_temperature_c) : 'Not recorded';
    $('bottom-temperature').textContent = layered ? temperatureText(state.bottom_surface_temperature_c) : 'Not recorded';
    for (const [id, field] of [['bed-heat', 'bed_heat_j'], ['convection-heat', 'convection_heat_j'], ['radiation-heat', 'radiation_heat_j'], ['boundary-heat', 'boundary_heat_j']])
      $(id).textContent = Number.isFinite(state[field]) ? `${fixed(state[field], 3)} J` : 'Not recorded';
    $('colour-label').textContent = `${{surface: 'Top surface', mean: 'Column mean', bottom: 'Bed-side surface'}[$('colour-field').value]} · °C`;
    $('mass-error').textContent = state.mass_relative_error.toExponential(2);
    $('energy-error').textContent = `${state.energy_residual_j.toExponential(2)} J`;
    const [a, b] = state.bracket;
    $('interpolation').textContent = state.alpha > 0 && state.alpha < 1
      ? `Interpolated recorded states: ${fixed(a, 2)}–${fixed(b, 2)} s. Heights, temperatures and readouts use linear interpolation.`
      : `Recorded solver state at ${fixed(state.time_s, 2)} s. Cell-centre surface reconstruction with ${boundaryLabel}.`;
    depthProfile(state); render();
  }
  function setPlaying(value) {
    playing = value; previous = null; $('play').textContent = value ? 'Pause' : 'Play';
    $('play').setAttribute('aria-pressed', String(value));
  }
  $('scrub').min = first; $('scrub').max = last; $('scrub').disabled = last === first;
  $('play').disabled = last === first;
  $('scrub').addEventListener('input', () => { setPlaying(false); time = Number($('scrub').value); display(); });
  $('play').addEventListener('click', () => { if (!playing && time >= last) { time = first; display(); } setPlaying(!playing); });
  $('colour-field').addEventListener('change', display);
  for (const [id, limit] of [['cell-x', nx], ['cell-y', ny]]) {
    $(id).addEventListener('input', display);
    $(id).addEventListener('change', () => {
      const value = Number($(id).value);
      $(id).value = Number.isFinite(value) ? Math.max(0, Math.min(limit - 1, Math.round(value))) : 0;
      display();
    });
  }
  document.addEventListener('visibilitychange', () => { previous = null; });
  function animate(now) {
    if (playing && !document.hidden) {
      if (previous !== null) {
        time = Math.min(last, time + Math.min((now - previous) / 1000, .25) * Number($('speed').value));
        display(); if (time >= last) setPlaying(false);
      }
      previous = now;
    }
    requestAnimationFrame(animate);
  }
  const queryTime = Number(new URLSearchParams(location.search).get('time'));
  if (Number.isFinite(queryTime)) time = Math.max(first, Math.min(last, queryTime));
  display(); view('orbit'); requestAnimationFrame(animate);
  window.addEventListener('pagehide', () => studio.dispose(), {once: true});
}

start().catch(error => {
  $('error').hidden = false; $('error').textContent = `Replay unavailable: ${error.message}`;
  $('interpolation').textContent = 'No solver states displayed.';
  console.error(error);
});
