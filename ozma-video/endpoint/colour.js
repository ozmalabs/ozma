// SPDX-License-Identifier: AGPL-3.0-only

// D65 matrices and display-light conventions from ozma-media composition/colour.rs.
const matrices = {
  rec709: [0.4123907993, 0.3575843394, 0.1804807884, 0.2126390059, 0.7151686788,
    0.0721923154, 0.0193308187, 0.1191947798, 0.9505321522],
  'display-p3': [0.4865709486, 0.2656676932, 0.1982172852, 0.2289745641, 0.6917385218,
    0.0792869141, 0, 0.0451133819, 1.0439443689],
  rec2020: [0.6369580483, 0.1446169036, 0.1688809752, 0.2627002120, 0.6779980715,
    0.0593017165, 0, 0.0280726930, 1.0609850577]
};

function inverse([a,b,c,d,e,f,g,h,i]) {
  const adj = [e*i-f*h, c*h-b*i, b*f-c*e, f*g-d*i, a*i-c*g, c*d-a*f,
    d*h-e*g, b*g-a*h, a*e-b*d];
  const det = a*adj[0] + b*adj[3] + c*adj[6];
  return adj.map(x => x / det);
}

const m1 = 2610 / 16384, m2 = 2523 / 32, c1 = 3424 / 4096, c2 = 2413 / 128, c3 = 2392 / 128;
const A = 0.17883277, B = 1 - 4*A, C = 0.55991073;
const unit = x => x >= 0 && x <= 1 && Number.isFinite(x);
const clamp = (x, max) => Math.min(max, Math.max(0, x));

function profile({ primaries, transfer, whiteNits, unitNits, exponent, peakNits, systemGamma }) {
  if (typeof primaries !== 'string' || !Object.hasOwn(matrices, primaries)) throw TypeError('primaries');
  const matrix = matrices[primaries];
  let decode, encode, max = whiteNits;
  switch (transfer) {
    case 'linear':
      max = unitNits;
      decode = x => x * unitNits;
      encode = x => x / unitNits;
      break;
    case 'srgb':
      decode = x => whiteNits * (x <= 0.04045 ? x / 12.92 : ((x + 0.055) / 1.055) ** 2.4);
      encode = x => x <= 0.0031308 ? 12.92*x : 1.055*x**(1/2.4) - 0.055;
      break;
    case 'gamma':
      if (!Number.isFinite(exponent) || exponent < 0.1 || exponent > 10) throw RangeError('exponent');
      decode = x => whiteNits * x**exponent;
      encode = x => x**(1/exponent);
      break;
    case 'pq':
      max = 10000;
      decode = x => {
        const p = x**(1/m2);
        return 10000 * (Math.max(0, p-c1) / (c2-c3*p))**(1/m1);
      };
      encode = x => {
        const p = x**m1;
        return ((c1+c2*p) / (1+c3*p))**m2;
      };
      break;
    case 'hlg':
      max = peakNits;
      if (!Number.isFinite(systemGamma) || systemGamma < 1 || systemGamma > 3) throw RangeError('system gamma');
      decode = x => x <= 0.5 ? x*x/3 : (Math.exp((x-C)/A)+B)/12;
      encode = x => x <= 1/12 ? Math.sqrt(3*x) : A*Math.log(12*x-B)+C;
      break;
    default: throw TypeError('transfer');
  }
  if (!Number.isFinite(max) || max < 0.001 || max > 10000) throw RangeError('profile nits');
  return { matrix, transfer, decode, encode, max, systemGamma };
}

// Borrow straight RGBA float samples or full-range bytes. Decode once at ingress.
function ingest(data, { width, height, colour }) {
  const bytes = data instanceof Uint8ClampedArray || data instanceof Uint8Array;
  const size = width * height * 4;
  if (!(bytes || data instanceof Float32Array || data instanceof Float64Array) || data.length !== size)
    return null;
  const { matrix: m, transfer, decode, max, systemGamma } = colour;
  const light = new Float64Array(size), divisor = bytes ? 255 : 1;
  const valid = transfer === 'linear' ? x => Math.abs(x) <= 65504 : unit;
  for (let i = 0; i < size; i += 4) {
    const u = data[i]/divisor, v = data[i+1]/divisor, w = data[i+2]/divisor, a = data[i+3]/divisor;
    if (!unit(a) || !valid(u) || !valid(v) || !valid(w)) return null;
    const r = decode(u), g = decode(v), b = decode(w);
    const y = m[3]*r + m[4]*g + m[5]*b;
    // HLG's OOTF depends on scene luminance, shared across all three channels.
    const scale = transfer === 'hlg' ? a * max * y**(systemGamma-1) : a;
    light[i] = (m[0]*r + m[1]*g + m[2]*b) * scale;
    light[i+1] = y * scale;
    light[i+2] = (m[6]*r + m[7]*g + m[8]*b) * scale;
    light[i+3] = a;
  }
  return light;
}

function destination(options) {
  const { matrix, transfer, encode, max, systemGamma } = profile(options);
  const { peakNits: peak, toneMap, kneeNits: knee } = options;
  if (!Number.isFinite(peak) || peak < 0.001 || peak > (transfer === 'linear' ? 10000 : max))
    throw RangeError('output peak');
  if (toneMap !== 'clip' && !(toneMap === 'shoulder' && Number.isFinite(knee) && knee >= 0 && knee < peak))
    throw TypeError('tone mapping');
  const m = inverse(matrix);
  return (light, data) => {
    for (let i = 0; i < light.length; i += 4) {
      const a = light[i+3];
      if (!a) { data.fill(0, i, i+4); continue; }
      const y = light[i+1]/a;
      let scale = 1;
      if (toneMap === 'shoulder' && y > knee) {
        const span = peak - knee;
        scale = (knee + span * ((y-knee)/(span+(y-knee)))) / y;
      }
      const x = light[i]/a, z = light[i+2]/a;
      const r = clamp((m[0]*x + m[1]*y + m[2]*z)*scale, peak);
      const g = clamp((m[3]*x + m[4]*y + m[5]*z)*scale, peak);
      const b = clamp((m[6]*x + m[7]*y + m[8]*z)*scale, peak);
      let factor = transfer === 'linear' ? 1 : 1/max;
      if (transfer === 'hlg') {
        const luma = (matrix[3]*r + matrix[4]*g + matrix[5]*b)/max;
        factor = luma ? luma**(1/systemGamma-1)/max : 0;
      }
      const limit = transfer === 'linear' ? Infinity : 1;
      data[i] = clamp(encode(r*factor), limit);
      data[i+1] = clamp(encode(g*factor), limit);
      data[i+2] = clamp(encode(b*factor), limit);
      data[i+3] = a;
    }
  };
}

function blend(node) {
  const dst = node.light;
  dst.fill(0);
  for (const { child, x, y, width, height, opacity } of node.layers) {
    const src = child.light;
    if (!src || !opacity) continue;
    for (let row = 0; row < height; row++) {
      const offset = Math.floor(row * child.height / height) * child.width;
      let d = ((y+row)*node.width+x)*4;
      for (let col = 0; col < width; col++, d += 4) {
        const s = (offset + Math.floor(col * child.width / width))*4;
        const keep = 1 - src[s+3]*opacity;
        for (let j = 0; j < 4; j++) dst[d+j] = src[s+j]*opacity + dst[d+j]*keep;
      }
    }
  }
}

const u64 = x => typeof x === 'bigint' && x >= 0n && x <= 0xffffffffffffffffn;
const dimension = x => Number.isInteger(x) && x > 0 && x <= 8192;
function grant({ canView, revision = 0n, expiresAt }) {
  if (typeof canView !== 'function' || !u64(revision) ||
      (expiresAt !== undefined && !Number.isSafeInteger(expiresAt))) throw TypeError('grant');
  return { canView, revision, expiresAt, sequence: -1n, revoked: false };
}

// nestedCompositor graph/grants; layout adds optional group opacity [0,1].
// Each source.profile and output require primaries (rec709/display-p3/rec2020)
// and transfer: linear+unitNits, srgb+whiteNits, gamma+whiteNits+exponent,
// pq (absolute ST 2084), or hlg+peakNits+systemGamma. Output also requires
// peakNits and toneMap: 'clip' or 'shoulder' + kneeNits. read() returns a
// straight Float32 RGBA copy; working() copies premultiplied Float64 XYZA
// (Y in cd/m²). Optional exclusive 2D canvas is for Rec.709/sRGB output only.
export function colourCompositor({ sources, nodes, root, output, canvas }) {
  if (!Array.isArray(sources) || !sources.length || !Array.isArray(nodes) || !nodes.length ||
      sources.length + nodes.length > 64) throw RangeError('graph size');
  const encode = destination(output);
  const graph = new Map(), leaves = new Map(), order = [];
  let pixels = 0, edges = 0, samples = 0;
  function add({ id, width, height }) {
    if (graph.has(id) || !(typeof id === 'string' && id.length && id.length <= 256 ||
        Number.isSafeInteger(id) && id >= 0 || u64(id))) throw TypeError('graph id');
    if (!dimension(width) || !dimension(height) || (pixels += width*height) > 8*1024*1024)
      throw RangeError('graph pixels');
    const item = { width, height, depth: 0 };
    graph.set(id, item);
    return item;
  }
  for (const source of sources) {
    const leaf = Object.assign(add(source), grant(source), { colour: profile(source.profile) });
    leaves.set(source.id, leaf);
  }
  for (const node of nodes) add(node);
  for (const { id, layout } of nodes) {
    const node = graph.get(id);
    if (!Array.isArray(layout) || !layout.length || (edges += layout.length) > 128)
      throw RangeError('graph edges');
    node.layers = Array.from(layout, entry => {
      const child = graph.get(entry.id);
      if (!child) throw TypeError('unknown child');
      const { x, y, width = child.width, height = child.height, opacity = 1 } = entry;
      if (!Number.isInteger(x) || x < 0 || !Number.isInteger(y) || y < 0 || !unit(opacity) ||
          !dimension(width) || !dimension(height) || x+width > node.width || y+height > node.height ||
          width % child.width || height % child.height) throw RangeError('placement');
      if ((samples += width*height) > 16*1024*1024) throw RangeError('blend budget');
      return { child, x, y, width, height, opacity };
    });
  }
  const top = graph.get(root);
  if (!top?.layers) throw TypeError('root');
  function visit(node) {
    if (node.visiting) throw TypeError('cycle');
    if (node.done) return;
    node.visiting = true;
    if (node.layers) {
      for (const { child } of node.layers) {
        visit(child);
        node.depth = Math.max(node.depth, child.depth+1);
        if (node.depth > 8) throw RangeError('graph depth');
      }
      order.push(node);
    }
    node.visiting = false;
    node.done = true;
  }
  visit(top);
  if ([...graph.values()].some(item => !item.done)) throw TypeError('unreachable input');
  let ctx, image;
  if (canvas) {
    if (canvas.width !== top.width || canvas.height !== top.height || output.primaries !== 'rec709' ||
        output.transfer !== 'srgb') throw TypeError('sRGB canvas');
    ctx = canvas.getContext('2d', { colorSpace: 'srgb', alpha: true });
    if (!ctx || ctx.getContextAttributes?.().alpha === false) throw TypeError('canvas alpha');
    canvas.width = top.width;
    image = ctx.createImageData(top.width, top.height);
  }
  for (const node of order) node.light = new Float64Array(node.width*node.height*4);
  let rgba = new Float32Array(top.light.length), dirty = false, closed = false, busy = false, timer;

  function close() {
    if (closed) return;
    closed = true;
    clearTimeout(timer);
    for (const item of graph.values()) item.light = null;
    graph.clear(); leaves.clear(); order.length = 0;
    image = rgba = null;
    if (canvas) canvas.width = canvas.width;
  }
  function discard(leaf) {
    leaf.revoked = true;
    if (leaf.light) dirty = true;
    leaf.light = null;
  }
  function update(target, action) {
    if (closed || busy) return false;
    if (canvas && (canvas.width !== top.width || canvas.height !== top.height)) { close(); return false; }
    busy = true;
    clearTimeout(timer);
    try {
      for (const leaf of leaves.values()) {
        if (leaf.revoked || (!leaf.light && leaf !== target)) continue;
        const { canView } = leaf;
        let allowed = false;
        try { allowed = canView() === true; } catch { /* fail closed per source */ }
        if (closed) return false;
        if (!allowed || Date.now() >= leaf.expiresAt) discard(leaf);
      }
      const accepted = action?.();
      // Rendering may cross a deadline. Each retry removes at least one leaf.
      for (;;) {
        let next = Infinity;
        for (const leaf of leaves.values()) if (leaf.light) {
          if (Date.now() >= leaf.expiresAt) discard(leaf);
          else next = Math.min(next, leaf.expiresAt ?? Infinity);
        }
        if (dirty) {
          for (const node of order) blend(node);
          encode(top.light, rgba);
          if (image) for (let i = 0; i < rgba.length; i++) image.data[i] = rgba[i]*255;
          if (Date.now() >= next) continue;
          if (image) ctx.putImageData(image, 0, 0);
          dirty = false;
        }
        if (next !== Infinity) timer = setTimeout(tick, Math.min(0x7fffffff, Math.max(0, next-Date.now())));
        return target ? accepted && !target.revoked : true;
      }
    } catch (error) {
      close();
      throw error;
    } finally { busy = false; }
  }
  function push(id, sequence, data, revision = 0n) {
    const leaf = leaves.get(id);
    const ok = update(leaf, () => {
      if (!leaf || leaf.revoked || leaf.revision !== revision || !u64(sequence) || sequence <= leaf.sequence)
        return false;
      const light = ingest(data, leaf);
      if (!light) return false;
      leaf.light = light;
      leaf.sequence = sequence;
      dirty = true;
      return true;
    });
    return !!leaf && ok;
  }
  function tick() { update(); }
  function revoke(id) {
    const leaf = leaves.get(id);
    if (!leaf || leaf.revoked) return false;
    discard(leaf);
    tick();
    return true;
  }
  function renew(id, options) {
    const leaf = leaves.get(id);
    if (!leaf || busy) return false;
    const next = grant(options);
    if (next.revision <= leaf.revision) return false;
    discard(leaf);
    Object.assign(leaf, next);
    tick();
    return true;
  }
  return { push, revoke, renew, tick, close, read: () => update() ? rgba.slice() : null,
    working: () => update() ? top.light.slice() : null };
}
