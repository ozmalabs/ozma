// SPDX-License-Identifier: AGPL-3.0-only

const MAX_PIXELS = 16 * 1024 * 1024;
const MAX_REGIONS = 4096;
// Bound command encoding overhead; dense or fragmented updates use one copy.
const MAX_READBACK_ROWS = 1024;
const dimension = n => Number.isSafeInteger(n) && n > 0 && n <= 8192;

function packed(bytes, size) {
  if (!(bytes instanceof Uint8Array) || bytes.length !== size)
    throw new TypeError('packed RGBA8 required');
}

function plan(width, height, regions) {
  if (!Array.isArray(regions)) throw new TypeError('regions array required');
  const count = regions.length;
  if (count > MAX_REGIONS) throw new RangeError('too many regions');
  const moves = [];
  let pixels = 0, offset = 0;
  for (let i = 0; i < count; i++) {
    const { x, y, width: w, height: h, dx, dy, correction } = regions[i];
    if (![x, y, dx, dy].every(Number.isSafeInteger) || !dimension(w) || !dimension(h) ||
        x < 0 || y < 0 || x + w > width || y + h > height ||
        x + dx < 0 || y + dy < 0 || x + dx + w > width || y + dy + h > height)
      throw new RangeError('motion region');
    pixels += w * h;
    if (pixels > MAX_PIXELS) throw new RangeError('motion pixel budget');
    const dst = y * width + x, src = dst + dy * width + dx;
    if (correction !== undefined) packed(correction, w * h * 4);
    moves.push({ src, dst, w, h, offset, correction });
    if (correction) offset += w * h;
  }
  return moves;
}

const shader = `
struct Move { src: u32, dst: u32, w: u32, h: u32, pitch: u32, offset: u32, corrected: u32 }
@group(0) @binding(0) var<storage, read> prior: array<u32>;
@group(0) @binding(1) var<storage, read_write> result: array<u32>;
@group(0) @binding(2) var<storage, read> delta: array<u32>;
@group(0) @binding(3) var<uniform> m: Move;

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3u) {
  if (id.x >= m.w || id.y >= m.h) { return; }
  let index = id.y * m.pitch + id.x;
  var pixel = prior[m.src + index];
  if (m.corrected != 0u) {
    let d = delta[m.offset + id.y * m.w + id.x];
    let shifts = vec4u(0, 8, 16, 24);
    let channels = (((vec4u(pixel) >> shifts) + (vec4u(d) >> shifts)) & vec4u(255)) << shifts;
    pixel = channels.x | channels.y | channels.z | channels.w;
  }
  result[m.dst + index] = pixel;
}`;

// Read packed pixels directly, including rows without 256-byte alignment.
const displayShader = `
@group(0) @binding(0) var<storage, read> pixels: array<u32>;
override pitch: u32;
@vertex fn vertex(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
  let xy = array(vec2f(-1, -1), vec2f(3, -1), vec2f(-1, 3));
  return vec4f(xy[i], 0, 1);
}
@fragment fn fragment(@builtin(position) pos: vec4f) -> @location(0) vec4f {
  let rgba = unpack4x8unorm(pixels[u32(pos.y) * pitch + u32(pos.x)]);
  return vec4f(rgba.rgb * rgba.a, rgba.a);
}`;

async function checked(device, run) {
  const filters = ['internal', 'out-of-memory', 'validation'];
  for (const filter of filters) device.pushErrorScope(filter);
  try { run(); } finally {
    const errors = await Promise.all(filters.map(() => device.popErrorScope()));
    for (const error of errors) if (error) throw error;
  }
}

/**
 * await processor.apply(prior, [{x,y,width,height,dx,dy,correction?}, ...])
 * returns a fresh packed RGBA8 Uint8Array. Each destination reads (x+dx,y+dy)
 * from prior, then adds optional unpacked region-sized Uint8Array deltas mod
 * 256 per channel (including alpha). Later destinations win. Inputs may be
 * reused immediately. At most 4096 regions and 16 Mi pixels total per call.
 * For a temporal chain, await seed(bytes), then await update(regions) per
 * frame. Both return opaque references. readback(ref = latest) copies a
 * frame to CPU; only latest and its predecessor survive. For the latest
 * frame, readback(ref, {ref: previousRef, pixels}) can reuse the caller's
 * exact CPU copy of its predecessor outside the update destinations. Reseeding, GPU
 * loss and close invalidate both. Await each chain operation before starting
 * another; overlap rejects as busy. Stateless apply never changes the chain.
 * WebGPU present(canvas, ref) owns one exact-size WebGPU canvas until
 * replacement, device loss or close. The caller controls frame authorization.
 * backend: 'webgpu' or 'cpu'; close() is final. No packet parsing.
 */
export async function createMotionProcessor({ width, height }) {
  if (!dimension(width) || !dimension(height) || width * height > MAX_PIXELS)
    throw new RangeError('frame dimensions');
  const size = width * height * 4;
  const buffers = new Set();
  let device, pipeline, prior, result, staging, uniforms, delta, stride;
  let current, previous;
  let display, context;
  let busy = false, closed = false;

  function detach() {
    context?.unconfigure();
    context = undefined;
  }

  function release() {
    detach();
    display = undefined;
    for (const buffer of buffers) buffer.destroy();
    buffers.clear();
    device?.destroy();
    current = previous = undefined;
    device = pipeline = prior = result = staging = uniforms = delta = undefined;
  }

  function allocate(size, usage) {
    const buffer = device.createBuffer({ size, usage: usage | GPUBufferUsage.COPY_DST });
    buffers.add(buffer);
    return buffer;
  }

  try {
    const adapter = await globalThis.navigator?.gpu?.requestAdapter();
    if (adapter) {
      device = await adapter.requestDevice();
      const active = device;
      active.lost.then(() => { if (device === active) release(); });
      await checked(device, () => {
        const U = GPUBufferUsage;
        stride = Math.max(32, device.limits.minUniformBufferOffsetAlignment);
        prior = allocate(size, U.STORAGE | U.COPY_SRC);
        result = allocate(size, U.STORAGE | U.COPY_SRC);
        uniforms = allocate(MAX_REGIONS * stride, U.UNIFORM);
        delta = allocate(4, U.STORAGE);
        pipeline = device.createComputePipeline({ layout: 'auto',
          compute: { module: device.createShaderModule({ code: shader }), entryPoint: 'main' } });
      });
    }
  } catch { release(); }

  function dispatch(encoder, prior, result, moves) {
    if (!moves.some(m => m.w === width && m.h === height))
      encoder.copyBufferToBuffer(prior, 0, result, 0, size);
    if (!moves.length) return;
    const params = new Uint32Array(stride * moves.length / 4);
    const last = moves.at(-1);
    const bytes = last.offset * 4 + (last.correction?.length ?? 0);
    if (bytes > delta.size) {
      delta.destroy();
      buffers.delete(delta);
      delta = allocate(bytes, GPUBufferUsage.STORAGE);
    }
    moves.forEach(({ src, dst, w, h, offset, correction }, i) => {
      params.set([src, dst, w, h, width, offset, correction ? 1 : 0], i * stride / 4);
      if (correction) device.queue.writeBuffer(delta, offset * 4, correction);
    });
    device.queue.writeBuffer(uniforms, 0, params);
    const pass = encoder.beginComputePass();
    pass.setPipeline(pipeline);
    const layout = pipeline.getBindGroupLayout(0);
    // Separate dispatches order writes even when destinations overlap.
    moves.forEach(({ w, h }, i) => {
      pass.setBindGroup(0, device.createBindGroup({ layout, entries: [
        { binding: 0, resource: { buffer: prior } },
        { binding: 1, resource: { buffer: result } },
        { binding: 2, resource: { buffer: delta } },
        { binding: 3, resource: { buffer: uniforms, offset: i * stride, size: 32 } },
      ] }));
      pass.dispatchWorkgroups(Math.ceil(w / 8), Math.ceil(h / 8));
    });
    pass.end();
  }

  async function download(frame, { prepare, rows, shadow } = {}) {
    const length = rows ? rows.reduce((sum, row) => sum + row.bytes, 0) : size;
    if (!length) return shadow;
    await checked(device, () => {
      staging ??= allocate(size, GPUBufferUsage.MAP_READ);
      const encoder = device.createCommandEncoder();
      prepare?.(encoder);
      if (rows) {
        let offset = 0;
        for (const { start, bytes } of rows) {
          encoder.copyBufferToBuffer(frame, start, staging, offset, bytes);
          offset += bytes;
        }
      } else encoder.copyBufferToBuffer(frame, 0, staging, 0, size);
      device.queue.submit([encoder.finish()]);
    });
    await staging.mapAsync(GPUMapMode.READ, 0, length);
    try {
      const mapped = new Uint8Array(staging.getMappedRange(0, length));
      if (!rows) return mapped.slice();
      let offset = 0;
      for (const { start, bytes } of rows) {
        shadow.set(mapped.subarray(offset, offset + bytes), start);
        offset += bytes;
      }
      return shadow;
    }
    finally { staging.unmap(); }
  }

  async function apply(base, regions) {
    if (closed) throw new Error('processor closed');
    packed(base, size);
    const moves = plan(width, height, regions);
    if (!moves.length) return new Uint8Array(base);
    // The chain owns both ping-pong buffers once seeded.
    if (device && !busy && !current) {
      base = new Uint8Array(base);
      for (const m of moves) if (m.correction) m.correction = new Uint8Array(m.correction);
      busy = true;
      try {
        const output = await download(result, { prepare(encoder) {
          device.queue.writeBuffer(prior, 0, base);
          dispatch(encoder, prior, result, moves);
        } });
        if (closed) throw new Error('processor closed');
        return output;
      } catch {
        release();
        if (closed) throw new Error('processor closed');
      } finally { busy = false; }
    }
    return cpu(base, moves);
  }

  function cpu(base, moves) {
    const output = new Uint8Array(base);
    for (const { src, dst, w, h, correction } of moves) {
      for (let row = 0; row < h; row++) {
        const from = (src + row * width) * 4, to = (dst + row * width) * 4;
        if (!correction) output.set(base.subarray(from, from + w * 4), to);
        else for (let i = 0; i < w * 4; i++)
          output[to + i] = base[from + i] + correction[row * w * 4 + i];
      }
    }
    return output;
  }

  async function chain(run) {
    if (closed) throw new Error('processor closed');
    if (busy) throw new Error('processor busy');
    busy = true;
    try {
      const value = await run();
      if (closed) throw new Error('processor closed');
      return value;
    }
    finally { busy = false; }
  }

  async function resident(run, commit = value => value) {
    try {
      const value = await run();
      if (!device) throw new Error('GPU device lost');
      return commit(value);
    } catch (error) {
      release();
      if (closed) throw new Error('processor closed');
      throw error;
    }
  }

  function publish(frame, reset, submit, rows) {
    function commit() {
      previous = reset ? undefined : current;
      current = { frame, ref: Symbol(), rows };
      return current.ref;
    }
    if (!device) return commit();
    return resident(async () => {
      await checked(device, submit);
      // Bound queued work even when the producer outruns the GPU.
      await device.queue.onSubmittedWorkDone();
    }, commit);
  }

  function seed(base) {
    return chain(() => {
      packed(base, size);
      const frame = device ? prior : new Uint8Array(base);
      return publish(frame, true, () => device.queue.writeBuffer(frame, 0, base));
    });
  }

  function destinations(moves) {
    // Read final pixels (including any overlapping writes) from the result.
    // dispatch copies all other pixels verbatim from the predecessor.
    if (moves.reduce((n, m) => n + m.w * m.h, 0) >= width * height ||
        moves.reduce((n, m) => n + m.h, 0) > MAX_READBACK_ROWS) return;
    const rows = [];
    for (const { dst, w, h } of moves)
      for (let i = 0; i < h; i++) rows.push({ start: (dst + i * width) * 4, bytes: w * 4 });
    return rows;
  }

  function update(regions) {
    return chain(() => {
      if (!current) throw new Error('motion seed required');
      const moves = plan(width, height, regions);
      const frame = device ? (current.frame === prior ? result : prior) : cpu(current.frame, moves);
      return publish(frame, false, () => {
        const encoder = device.createCommandEncoder();
        dispatch(encoder, current.frame, frame, moves);
        device.queue.submit([encoder.finish()]);
      }, device ? destinations(moves) : undefined);
    });
  }

  function lookup(ref) {
    const entry = [current, previous].find(e => e && e.ref === ref);
    if (!entry) throw new Error('invalid motion reference');
    return entry;
  }

  function readback(ref = current?.ref, shadow) {
    return chain(() => {
      const entry = lookup(ref);
      if (shadow !== undefined) {
        if (entry !== current || !previous || shadow.ref !== previous.ref)
          throw Error('invalid motion predecessor');
        packed(shadow.pixels, size);
        if (device && entry.rows) {
          const pixels = new Uint8Array(shadow.pixels);
          return resident(() => download(entry.frame, { rows: entry.rows, shadow: pixels }));
        }
      }
      return device ? resident(() => download(entry.frame)) : entry.frame.slice();
    });
  }

  function present(canvas, ref = current?.ref, authorize = () => {}) {
    return chain(async () => {
      const { frame } = lookup(ref);
      if (!device) throw Error('WebGPU presentation unavailable');
      if (canvas?.width !== width || canvas.height !== height) throw RangeError('canvas dimensions');
      const target = canvas.getContext('webgpu');
      if (!target) throw Error('WebGPU canvas unavailable');
      const active = device;
      try {
        await checked(active, () => {
          const format = navigator.gpu.getPreferredCanvasFormat();
          if (!display) {
            const module = active.createShaderModule({ code: displayShader });
            display = active.createRenderPipeline({ layout: 'auto',
              vertex: { module, entryPoint: 'vertex' },
              fragment: { module, entryPoint: 'fragment', constants: { pitch: width }, targets: [{ format }] } });
          }
          if (target !== context) {
            detach();
            context = target;
            context.configure({ device: active, format, alphaMode: 'premultiplied' });
          }
          const encoder = active.createCommandEncoder();
          const pass = encoder.beginRenderPass({ colorAttachments: [{
            view: context.getCurrentTexture().createView(), loadOp: 'clear', storeOp: 'store',
          }] });
          pass.setPipeline(display);
          pass.setBindGroup(0, active.createBindGroup({ layout: display.getBindGroupLayout(0),
            entries: [{ binding: 0, resource: { buffer: frame } }] }));
          pass.draw(3);
          pass.end();
          const commands = encoder.finish();
          authorize();
          active.queue.submit([commands]);
        });
        await active.queue.onSubmittedWorkDone();
        if (!device) throw Error(closed ? 'processor closed' : 'GPU device lost');
        authorize();
      } catch (error) {
        detach();
        display = undefined;
        throw error;
      }
    });
  }

  return {
    get backend() { return device ? 'webgpu' : 'cpu'; },
    apply,
    seed, update, readback, present,
    close() { closed = true; release(); },
  };
}
