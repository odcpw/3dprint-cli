// Read the same numerical surface format as the existing comparison viewer.
// No geometric noise, widening, smoothing or defect decoration is added here.
export function readPrintMesh(bytes) {
  if (bytes.byteLength < 12 || new TextDecoder().decode(new Uint8Array(bytes, 0, 8)) !== '3DPMESH1') throw Error('Not a 3dp print mesh');
  const headerLength = new DataView(bytes).getUint32(8, true);
  if (headerLength > 1024 * 1024 || 12 + headerLength > bytes.byteLength) throw Error('Invalid print mesh header');
  const header = JSON.parse(new TextDecoder().decode(new Uint8Array(bytes, 12, headerLength)));
  const {vertices, triangles} = header;
  if (header.schema !== '3dp/print-mesh/1' || !Number.isSafeInteger(vertices) || !Number.isSafeInteger(triangles)
    || vertices < 1 || triangles < 1 || vertices > 12_000_000 || triangles > 24_000_000) throw Error('Invalid mesh dimensions or browser budget exceeded');
  let offset = 12 + headerLength;
  function read(count, Type) {
    if (!Number.isSafeInteger(count) || count < 0 || offset + count * 4 > bytes.byteLength) throw Error('Truncated print mesh');
    const values = new Type(bytes.slice(offset, offset + count * 4)); offset += count * 4;
    return values;
  }
  const position = read(vertices * 3, Float32Array), indices = read(triangles * 3, Uint32Array), attributes = {};
  for (const spec of header.attributes) attributes[spec.name] = read(vertices * spec.size, Float32Array);
  if (offset !== bytes.byteLength || attributes.colour?.length !== vertices * 3 || attributes.risk?.length !== vertices * 3 || attributes.part?.length !== vertices) throw Error('Invalid mesh attributes');
  for (const p of position) if (!Number.isFinite(p)) throw Error('Non-finite surface coordinate');
  for (const i of indices) if (i >= vertices) throw Error('Invalid triangle index');
  return {header, position, indices, attributes};
}

export function nearestBead(beads, point) {
  let best = null, distance = Infinity;
  for (const b of beads) {
    const dx = b[3] - b[1], dy = b[4] - b[2];
    const fraction = Math.max(0, Math.min(1, ((point.x - b[1]) * dx + (point.y - b[2]) * dy) / (dx * dx + dy * dy || 1)));
    const x = b[1] + fraction * dx, y = b[2] + fraction * dy;
    const d = (point.x - x) ** 2 + (point.y - y) ** 2 + (point.z - b[5]) ** 2;
    if (d < distance) { distance = d; best = b; }
  }
  // A string/blob remote from any retained road must not acquire that road's data.
  return best && Math.sqrt(distance) <= Math.hypot(best[6], best[7]) / 2 + 0.05 ? best : null;
}
