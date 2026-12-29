// SPDX-License-Identifier: AGPL-3.0-only

const u64 = n => typeof n === 'bigint' && n >= 0n && n <= 0xffffffffffffffffn;
const dimension = n => Number.isInteger(n) && n > 0 && n <= 8192;
const bounds = ({ width, height }) => ({ x: 0, y: 0, width, height });
const inside = ({ x, y, width, height }, parent) => Number.isInteger(x) && x >= 0 &&
  Number.isInteger(y) && y >= 0 && dimension(width) && dimension(height) &&
  x + width <= parent.width && y + height <= parent.height;
const intersects = (a, b) => a.x < b.x + b.width && b.x < a.x + a.width &&
  a.y < b.y + b.height && b.y < a.y + a.height;

function grant({ revision = 0n, canView, expiresAt }) {
  if (!u64(revision) || typeof canView !== 'function' ||
      (expiresAt !== undefined && !Number.isSafeInteger(expiresAt))) throw TypeError('grant');
  return { revision, canView, expiresAt, sequence: -1n, revoked: false };
}

// Exclusive fixed-size canvas. Sources: {id,width,height,canView,revision?,expiresAt?}.
// Nodes: {id,width,height,layout:[{id,x,y,width?,height?}, ...]} back to front.
// Integer magnification keeps damage pixel-exact through every level. The root
// is a node id. A shared child is rendered once per synchronous transaction.
export function nestedCompositor({ canvas, sources, nodes, root }) {
  if (!Array.isArray(sources) || !sources.length || !Array.isArray(nodes) ||
      !nodes.length || sources.length + nodes.length > 64) throw RangeError('graph size');
  const graph = new Map(), leaves = new Map(), order = [];
  let pixels = 0, edges = 0;
  function add({ id, width, height }) {
    if (graph.has(id) || !(typeof id === 'string' && id.length && id.length <= 256 ||
        Number.isSafeInteger(id) && id >= 0 || u64(id))) throw TypeError('graph id');
    if (!dimension(width) || !dimension(height) || (pixels += width * height) > 16 * 1024 * 1024)
      throw RangeError('graph pixels');
    const item = { id, width, height, damage: [], depth: 0, paths: 1 };
    graph.set(id, item);
    return item;
  }
  for (const source of sources) {
    const leaf = Object.assign(add(source), grant(source));
    leaves.set(leaf.id, leaf);
  }
  for (const node of nodes) add(node);
  for (const { id, layout } of nodes) {
    const node = graph.get(id);
    if (!Array.isArray(layout) || !layout.length || (edges += layout.length) > 128)
      throw RangeError('graph edges');
    node.layers = Array.from(layout, entry => {
      const child = graph.get(entry.id);
      if (!child) throw TypeError('unknown child');
      const { x, y, width = child.width, height = child.height } = entry;
      const layer = { child, x, y, width, height };
      if (!inside(layer, node) || width % child.width || height % child.height)
        throw RangeError('placement');
      return layer;
    });
  }
  const output = graph.get(root);
  if (!output?.layers || output.width !== canvas.width || output.height !== canvas.height)
    throw RangeError('root');
  function visit(node) {
    if (node.visiting) throw TypeError('cycle');
    if (node.done) return;
    node.visiting = true;
    if (node.layers) {
      node.paths = 0;
      for (const { child } of node.layers) {
        visit(child);
        node.depth = Math.max(node.depth, child.depth + 1);
        // Bound expanded damage even for repeated diamonds in a small DAG.
        if (node.depth > 8 || (node.paths += child.paths) > 128) throw RangeError('graph expansion');
      }
      order.push(node);
    }
    node.visiting = false;
    node.done = true;
  }
  visit(output);
  if ([...graph.values()].some(n => !n.done)) throw TypeError('unreachable input');

  function allocate(node) {
    const image = node === output ? canvas :
      canvas.ownerDocument?.createElement('canvas') ?? new OffscreenCanvas(node.width, node.height);
    image.width = node.width;
    image.height = node.height;
    const ctx = image.getContext('2d');
    if (!ctx) throw Error('2d canvas required');
    ctx.imageSmoothingEnabled = false;
    Object.assign(node, { image, ctx });
  }
  for (const node of order) allocate(node);
  let closed = false, busy = false, timer, last = [];

  function close() {
    if (closed) return;
    closed = true;
    clearTimeout(timer);
    for (const node of graph.values()) if (node.image && node !== output) node.image.width = 0;
    canvas.width = canvas.width;
    graph.clear(); leaves.clear(); order.length = 0; last = [];
  }

  function discard(leaf) {
    leaf.revoked = true;
    if (!leaf.image) return;
    leaf.image.width = 0;
    leaf.image = leaf.ctx = undefined;
    leaf.damage = [bounds(leaf)];
  }

  // One union clip per node avoids double blending overlapping dirty rectangles.
  function render() {
    for (const node of order) {
      const { layers, damage, ctx } = node;
      for (const { child, x, y, width, height } of layers) {
        const sx = width / child.width, sy = height / child.height;
        for (const r of child.damage) damage.push({ x: x + sx * r.x, y: y + sy * r.y,
          width: sx * r.width, height: sy * r.height });
      }
      if (!damage.length) continue;
      ctx.save();
      ctx.beginPath();
      for (const r of damage) ctx.rect(r.x, r.y, r.width, r.height);
      ctx.clip();
      ctx.clearRect(0, 0, node.width, node.height);
      for (const layer of layers) {
        if (layer.child.image && damage.some(r => intersects(r, layer)))
          ctx.drawImage(layer.child.image, layer.x, layer.y, layer.width, layer.height);
      }
      ctx.restore();
      last.push({ id: node.id, damage });
    }
    for (const node of graph.values()) node.damage = [];
  }

  function update(target, action) {
    if (closed || busy) return false;
    if (canvas.width !== output.width || canvas.height !== output.height) { close(); return false; }
    busy = true;
    last = [];
    clearTimeout(timer);
    try {
      for (const leaf of leaves.values()) {
        if (leaf.revoked || (!leaf.image && leaf !== target)) continue;
        const { canView } = leaf;
        let allowed = false;
        try { allowed = canView() === true; } catch { /* deny this source */ }
        if (closed) return false;
        if (!allowed || Date.now() >= leaf.expiresAt) discard(leaf);
      }
      const result = action?.();
      let next = Infinity;
      for (const leaf of leaves.values()) {
        if (!leaf.image) continue;
        if (Date.now() >= leaf.expiresAt) discard(leaf);
        else next = Math.min(next, leaf.expiresAt ?? Infinity);
      }
      render();
      if (next !== Infinity) timer = setTimeout(tick, Math.min(0x7fffffff, Math.max(0, next - Date.now())));
      return result && !target?.revoked;
    } catch (error) {
      close();
      throw error;
    } finally { busy = false; }
  }

  // Frame is borrowed only for this call. Optional dirty rectangles refer to
  // source coordinates in a complete frame; first frames always seed all pixels.
  function push(id, sequence, frame, revision = 0n, dirty) {
    const leaf = leaves.get(id);
    return update(leaf, () => {
      if (!leaf || leaf.revoked || revision !== leaf.revision || !u64(sequence) ||
          sequence <= leaf.sequence) return false;
      if (dirty !== undefined && (!Array.isArray(dirty) || !dirty.length || dirty.length > 32 ||
          !Array.from(dirty).every(r => r && inside(r, leaf)))) return false;
      leaf.damage = leaf.image && dirty ? dirty.map(({ x, y, width, height }) => ({ x, y, width, height })) : [bounds(leaf)];
      if (!leaf.image) allocate(leaf);
      const { ctx, width, height } = leaf;
      ctx.save();
      ctx.beginPath();
      for (const r of leaf.damage) ctx.rect(r.x, r.y, r.width, r.height);
      ctx.clip();
      ctx.clearRect(0, 0, width, height);
      ctx.drawImage(frame, 0, 0, width, height);
      ctx.restore();
      leaf.sequence = sequence;
      return true;
    });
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
  return { push, revoke, renew, tick, close, lastRender: () => structuredClone(last) };
}
