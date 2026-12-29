// SPDX-License-Identifier: AGPL-3.0-only

const dimension = n => Number.isInteger(n) && n > 0 && n <= 8192;
const u64 = n => typeof n === 'bigint' && n >= 0n && n <= 0xffffffffffffffffn;
const budget = 16 * 1024 * 1024;

// D65 linear RGB -> linear Rec.709, rows padded for WGSL uniforms.
const gamut = {
  rec709: [1,0,0,0, 0,1,0,0, 0,0,1,0],
  'display-p3': [1.22494,-.22494,0,0, -.042057,1.042057,0,0, -.019638,-.078636,1.098274,0],
  rec2020: [1.660491,-.587641,-.07285,0, -.12455,1.1329,-.00835,0, -.018151,-.100579,1.11873,0],
};

const shader = `
@vertex fn vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
  let p = array(vec2f(-1,-1), vec2f(3,-1), vec2f(-1,3));
  return vec4f(p[i], 0, 1);
}
struct Layer { r: vec4f, g: vec4f, b: vec4f, rect: vec4f, gain: vec4f }
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var<uniform> layer: Layer;

// The sRGB texture format decodes RGB before multiplication by straight alpha.
@fragment fn blend(@builtin(position) p: vec4f) -> @location(0) vec4f {
  let xy = vec2i((p.xy-layer.rect.xy)/layer.rect.zw);
  let s = textureLoad(image, xy, 0);
  // Group textures already hold premultiplied linear Rec.709 at output scale.
  if (layer.gain.z > 0) { return s * layer.gain.x; }
  let rgb = vec3f(dot(layer.r.xyz,s.rgb), dot(layer.g.xyz,s.rgb), dot(layer.b.xyz,s.rgb));
  let a = s.a * layer.gain.x;
  return vec4f(rgb * layer.gain.y * a, a);
}
@fragment fn display(@builtin(position) p: vec4f) -> @location(0) vec4f {
  let s = textureLoad(image, vec2i(p.xy), 0);
  if (s.a <= 0) { return vec4f(0); }
  let rgb = saturate(s.rgb / s.a);
  let encoded = select(1.055 * pow(rgb, vec3f(1./2.4)) - .055, 12.92 * rgb, rgb <= vec3f(.0031308));
  return vec4f(encoded * s.a, s.a);
}`;

function grant({ canView, revision = 0n, expiresAt }) {
  if (typeof canView !== 'function' || !u64(revision) ||
      (expiresAt !== undefined && !Number.isSafeInteger(expiresAt))) throw TypeError('grant');
  return { canView, revision, expiresAt, revoked: false, sequence: -1n };
}

function tiles(source, updates) {
  if (!Array.isArray(updates) || updates.length > 4096) return null;
  const plan = [];
  let area = 0;
  for (const tile of updates) {
    const { x, y, width, height, pixels } = tile ?? {};
    if (!Number.isInteger(x) || x < 0 || !Number.isInteger(y) || y < 0 ||
        !dimension(width) || !dimension(height) || x + width > source.width || y + height > source.height ||
        (area += width * height) > budget || !(pixels instanceof Uint8Array || pixels instanceof Uint8ClampedArray) ||
        pixels.length !== width * height * 4) return null;
    plan.push({ x, y, width, height, pixels });
  }
  return plan;
}

// Exclusive WebGPU canvas. Supply either a flat layout or colourCompositor's
// nodes and root. Back-to-front layers, integer magnification, group opacity.
// Profiles: linear/unitNits or srgb/whiteNits; output Rec.709 sRGB, clip at
// whiteNits. push(id, sequence, updates, revision) consumes regionalLink's
// updatesOnly tiles synchronously. Unwritten pixels start transparent. Call
// tick on permission changes; revoke and expiry also redraw without new data.
export async function residentCompositor({ canvas, sources, layout, nodes, root, whiteNits = 100 }) {
  const { width, height } = canvas;
  const nits = n => Number.isFinite(n) && n >= 1 && n <= 10000;
  if (!dimension(width) || !dimension(height) || width * height > budget || !nits(whiteNits) ||
      !Array.isArray(sources) || !sources.length || sources.length > 64) throw RangeError('resident layout');
  const flat = layout !== undefined;
  if (flat) {
    if (nodes !== undefined || root !== undefined) throw TypeError('ambiguous layout');
    root = Symbol();
    nodes = [{ id: root, width, height, layout }];
  } else if (!Array.isArray(nodes) || !nodes.length || sources.length + nodes.length > 64) {
    throw RangeError('graph size');
  }
  const validId = id => typeof id === 'string' && id.length && id.length <= 256 ||
    Number.isSafeInteger(id) && id >= 0 || u64(id);
  const leaves = new Map();
  let pixels = 0, samples = 0;
  for (const source of sources) {
    const { id, width, height, profile } = source;
    if (leaves.has(id) || !validId(id)) throw TypeError('source id');
    if (!dimension(width) || !dimension(height) || (pixels += width * height) > budget)
      throw RangeError('source size');
    const { primaries, transfer } = profile;
    const scale = transfer === 'linear' ? profile.unitNits : transfer === 'srgb' ? profile.whiteNits : null;
    if (!nits(scale) || typeof primaries !== 'string' || !Object.hasOwn(gamut, primaries))
      throw TypeError('source profile');
    leaves.set(id, { ...grant(source), width, height, scale: scale / whiteNits, matrix: gamut[primaries],
      format: transfer === 'linear' ? 'rgba8unorm' : 'rgba8unorm-srgb' });
  }
  const graph = new Map(leaves), order = [], layers = [];
  let groupPixels = 0;
  for (const { id, width, height, layout } of nodes) {
    if (graph.has(id) || (!flat && !validId(id))) throw TypeError('graph id');
    if (!dimension(width) || !dimension(height) || (groupPixels += width*height) > budget)
      throw RangeError('group size');
    graph.set(id, { width, height, layout, layers: [], dirty: true, depth: 0 });
  }
  const top = graph.get(root);
  if (!top?.layers || top.width !== width || top.height !== height) throw TypeError('canvas root');
  function visit(node) {
    if (node.visiting) throw TypeError('cycle');
    if (node.done) return;
    node.visiting = true;
    if (!Array.isArray(node.layout) || !node.layout.length || node.layout.length > 128)
      throw RangeError('resident layout');
    for (const entry of node.layout) {
      const source = graph.get(entry.id);
      if (!source) throw TypeError('unknown source');
      if (source.layers) visit(source);
      else source.done = true;
      node.depth = Math.max(node.depth, (source.depth ?? 0) + 1);
      if (node.depth > 8 || layers.length >= 128) throw RangeError('graph depth or edges');
      const { x, y, width: w = source.width, height: h = source.height, opacity = 1 } = entry;
      if (!Number.isInteger(x) || x < 0 || !Number.isInteger(y) || y < 0 ||
          !dimension(w) || !dimension(h) || x+w > node.width || y+h > node.height ||
          w % source.width || h % source.height || !Number.isFinite(opacity) || opacity < 0 || opacity > 1 ||
          (samples += w*h) > budget) throw RangeError('placement');
      const layer = { source, x, y, w, h, params: new Float32Array([...(source.matrix ?? gamut.rec709), x, y,
        w/source.width, h/source.height, opacity, source.scale ?? 1, source.layers ? 1 : 0, 0]) };
      node.layers.push(layer);
      layers.push(layer);
    }
    delete node.layout;
    node.visiting = false;
    node.done = true;
    order.push(node);
  }
  visit(top);
  if (!flat && [...graph.values()].some(item => !item.done)) throw TypeError('unreachable input');
  const adapter = await globalThis.navigator?.gpu?.requestAdapter();
  if (!adapter) throw Error('WebGPU unavailable');
  const device = await adapter.requestDevice();
  let ctx, blend, display, output, closed = false, busy = false, dirty = true, timer;
  const stats = { uploadBytes: 0, tiles: 0, presentations: 0 };
  function close() {
    if (closed) return;
    closed = true;
    clearTimeout(timer);
    ctx?.unconfigure();
    device.destroy();
  }
  device.lost.then(close);
  device.addEventListener('uncapturederror', close);
  function discard(source) {
    source.revoked = true;
    if (!source.texture) return;
    source.texture.destroy();
    source.texture = null;
    for (const layer of layers) if (layer.source === source) layer.group = null;
    source.dirty = dirty = true;
  }
  function allocate(source) {
    source.texture = device.createTexture({ size: [source.width, source.height], format: source.format ?? 'rgba16float',
      usage: GPUTextureUsage.TEXTURE_BINDING | (source.layers ? GPUTextureUsage.RENDER_ATTACHMENT : GPUTextureUsage.COPY_DST) });
    const resource = source.texture.createView();
    for (const layer of layers) if (layer.source === source) {
      layer.group = device.createBindGroup({ layout: blend.getBindGroupLayout(0), entries: [
        { binding: 0, resource }, { binding: 1, resource: { buffer: layer.buffer } }] });
    }
    return resource;
  }
  function draw(deadline) {
    const encoder = device.createCommandEncoder();
    function begin(view, pipeline) {
      const pass = encoder.beginRenderPass({ colorAttachments: [{ view, loadOp: 'clear',
        clearValue: [0,0,0,0], storeOp: 'store' }] });
      pass.setPipeline(pipeline);
      return pass;
    }
    // Child-first order propagates changes through every path of a shared DAG.
    // Keep dirty flags until submission in case an expiry interrupts encoding.
    for (const node of order) {
      node.dirty ||= node.layers.some(layer => layer.source.dirty);
      if (!node.dirty) continue;
      const pass = begin(node.view, blend);
      for (const { group, x, y, w, h } of node.layers) if (group) {
        pass.setScissorRect(x, y, w, h);
        pass.setBindGroup(0, group);
        pass.draw(3);
      }
      pass.end();
    }
    const screen = begin(ctx.getCurrentTexture().createView(), display);
    screen.setBindGroup(0, output);
    screen.draw(3);
    screen.end();
    const commands = encoder.finish();
    if (Date.now() >= deadline) return false;
    device.queue.submit([commands]);
    for (const item of graph.values()) item.dirty = false;
    stats.presentations++;
    dirty = false;
    return true;
  }
  function update(target, action) {
    if (closed || busy) return false;
    busy = true;
    clearTimeout(timer);
    try {
      for (const source of leaves.values()) {
        if (source.revoked || (!source.texture && source !== target)) continue;
        let allowed = false;
        try { const { canView } = source; allowed = canView() === true; } catch { /* deny */ }
        if (closed) return false;
        if (!allowed || Date.now() >= source.expiresAt) discard(source);
      }
      const accepted = action?.();
      if (closed || canvas.width !== width || canvas.height !== height) { close(); return false; }
      // Encoding can cross a grant deadline. Drop those commands and rebuild
      // without the expired source before submitting anything to the canvas.
      let next;
      do {
        next = Infinity;
        for (const source of leaves.values()) if (source.texture) {
          if (Date.now() >= source.expiresAt) discard(source);
          else next = Math.min(next, source.expiresAt ?? Infinity);
        }
      } while (dirty && !draw(next));
      if (next !== Infinity) timer = setTimeout(tick, Math.min(0x7fffffff, Math.max(0, next-Date.now())));
      return target ? accepted && !target.revoked : true;
    } catch (error) { close(); throw error; }
    finally { busy = false; }
  }
  function tick() { return update(); }
  function push(id, sequence, updates, revision = 0n) {
    const source = leaves.get(id);
    if (!source) { tick(); return false; }
    return update(source, () => {
      if (source.revoked || revision !== source.revision || !u64(sequence) || sequence <= source.sequence)
        return false;
      const plan = tiles(source, updates);
      if (!plan || source.revoked || closed) return false;
      if (plan.length && !source.texture) allocate(source);
      for (const { x, y, width, height, pixels } of plan) {
        device.queue.writeTexture({ texture: source.texture, origin: [x,y] }, pixels,
          { bytesPerRow: width*4 }, [width,height]);
        stats.uploadBytes += pixels.byteLength;
        stats.tiles++;
        source.dirty = dirty = true;
      }
      source.sequence = sequence;
      return true;
    });
  }
  function revoke(id) {
    const source = leaves.get(id);
    if (closed || !source || source.revoked) return false;
    discard(source);
    tick();
    return true;
  }
  function renew(id, options) {
    const source = leaves.get(id);
    if (closed || busy || !source) return false;
    const next = grant(options);
    if (next.revision <= source.revision) return false;
    discard(source);
    Object.assign(source, next);
    return tick();
  }
  try {
    const format = navigator.gpu.getPreferredCanvasFormat();
    const module = device.createShaderModule({ code: shader });
    const pipeline = (entryPoint, target) => device.createRenderPipelineAsync({ layout: 'auto',
      vertex: { module, entryPoint: 'vertex' }, fragment: { module, entryPoint, targets: [target] } });
    const over = { srcFactor: 'one', dstFactor: 'one-minus-src-alpha' };
    [blend, display] = await Promise.all([
      pipeline('blend', { format: 'rgba16float', blend: { color: over, alpha: over } }),
      pipeline('display', { format })]);
    if (closed) throw Error('WebGPU lost');
    for (const layer of layers) {
      layer.buffer = device.createBuffer({ size: layer.params.byteLength, usage: GPUBufferUsage.UNIFORM, mappedAtCreation: true });
      new Float32Array(layer.buffer.getMappedRange()).set(layer.params);
      layer.buffer.unmap();
    }
    for (const node of order) node.view = allocate(node);
    output = device.createBindGroup({ layout: display.getBindGroupLayout(0), entries: [{ binding: 0, resource: top.view }] });
    ctx = canvas.getContext('webgpu');
    ctx.configure({ device, format, alphaMode: 'premultiplied', colorSpace: 'srgb' });
    if (!tick()) throw Error('canvas changed');
    return { backend: 'webgpu', push, revoke, renew, tick, close, stats: () => ({ ...stats, closed }) };
  } catch (error) { close(); throw error; }
}
