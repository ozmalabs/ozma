// SPDX-License-Identifier: AGPL-3.0-only

const dimension = n => Number.isSafeInteger(n) && n > 0 && n <= 8192;

function frameSize(width, height) {
  if (!dimension(width) || !dimension(height) || width * height > 16 * 1024 * 1024)
    throw new RangeError('frame dimensions');
  return width * height * 4;
}

function packed(data, size) {
  if (!(data instanceof Uint8Array) || data.length !== size)
    throw new TypeError('packed RGBA8 required');
}

function region(width, height, x, y, w, h, data) {
  if (!Number.isSafeInteger(x) || !Number.isSafeInteger(y) || x < 0 || y < 0 ||
      !dimension(w) || !dimension(h) || x + w > width || y + h > height)
    throw new RangeError('region');
  packed(data, w * h * 4);
}

// WebGPU can report errors asynchronously even when submission succeeds.
async function checked(device, run) {
  const filters = ['internal', 'out-of-memory', 'validation'];
  for (const filter of filters) device.pushErrorScope(filter);
  try {
    run();
  } finally {
    const errors = await Promise.all(filters.map(() => device.popErrorScope()));
    for (const error of errors) if (error) throw error;
  }
}

// Opt in by creating a processor. Compose successive regions by passing the
// previous result as base. Packed RGBA8 replacement never blends or converts.
export async function createProcessor({ width, height }) {
  const size = frameSize(width, height);
  let device, patch, output, busy = false, closed = false;

  function release() {
    patch?.destroy();
    output?.destroy();
    device?.destroy();
    device = patch = output = undefined;
  }

  try {
    const adapter = await globalThis.navigator?.gpu?.requestAdapter();
    if (adapter) {
      device = await adapter.requestDevice();
      device.lost.then(release);
      await checked(device, () => {
        const usage = GPUBufferUsage.COPY_SRC | GPUBufferUsage.COPY_DST;
        patch = device.createBuffer({ size, usage });
        output = device.createBuffer({ size, usage: GPUBufferUsage.COPY_DST | GPUBufferUsage.MAP_READ });
      });
    }
  } catch { release(); }

  async function replace(base, { x, y, width: w, height: h, data }) {
    if (closed) throw new Error('processor closed');
    region(width, height, x, y, w, h, data);
    packed(base, size);

    const result = new Uint8Array(base);
    const stride = w * 4;
    const offset = row => ((y + row) * width + x) * 4;
    // One in-flight readback. Concurrent callers use CPU without queuing frames.
    if (device && !busy) {
      busy = true;
      try {
        data = new Uint8Array(data); // stable fallback even if callers reuse inputs
        await checked(device, () => {
          device.queue.writeBuffer(output, 0, result);
          device.queue.writeBuffer(patch, 0, data);
          const encoder = device.createCommandEncoder();
          for (let row = 0; row < h; row++)
            encoder.copyBufferToBuffer(patch, row * stride, output, offset(row), stride);
          device.queue.submit([encoder.finish()]);
        });
        await output.mapAsync(GPUMapMode.READ);
        result.set(new Uint8Array(output.getMappedRange()));
        output.unmap();
        return result;
      } catch {
        release();
        if (closed) throw new Error('processor closed');
      } finally { busy = false; }
    }

    for (let row = 0; row < h; row++)
      result.set(data.subarray(row * stride, (row + 1) * stride), offset(row));
    return result;
  }

  return {
    get backend() { return device ? 'webgpu' : 'cpu'; },
    replace,
    close() { closed = true; release(); },
  };
}

// Await each operation before the next. Only read() transfers pixels back.
// With no CPU shadow, a lost device requires a new processor and seed.
export async function createResidentProcessor({ width, height }) {
  const size = frameSize(width, height);
  let device, frame, staging, cpu;
  let seeded = false, busy = false, closed = false;

  function release() {
    frame?.destroy();
    staging?.destroy();
    device?.destroy();
    device = frame = staging = cpu = undefined;
  }

  try {
    const adapter = await globalThis.navigator?.gpu?.requestAdapter();
    if (adapter) {
      device = await adapter.requestDevice();
      const current = device;
      device.lost.then(() => { if (device === current) release(); });
      await checked(device, () => {
        frame = device.createBuffer({ size, usage: GPUBufferUsage.COPY_SRC | GPUBufferUsage.COPY_DST });
        staging = device.createBuffer({ size, usage: GPUBufferUsage.COPY_DST | GPUBufferUsage.MAP_READ });
      });
    }
  } catch { release(); }
  if (!device) cpu = new Uint8Array(size);

  function available() {
    if (closed) throw new Error('processor closed');
    if (!device && !cpu) throw new Error('resident frame lost');
  }

  function ready() {
    available();
    if (busy) throw new Error('processor busy');
    if (!seeded) throw new Error('seed required');
  }

  async function submit(run, readback = false) {
    busy = true;
    try {
      await checked(device, run);
      available();
      if (readback) {
        await staging.mapAsync(GPUMapMode.READ);
        available();
        const result = new Uint8Array(staging.getMappedRange()).slice();
        staging.unmap();
        return result;
      }
      seeded = true;
    } catch (error) {
      release();
      throw new Error(closed ? 'processor closed' : 'resident frame lost', { cause: error });
    } finally { busy = false; }
  }

  return {
    get backend() { return device ? 'webgpu' : cpu ? 'cpu' : 'lost'; },
    async seed(rgba) {
      available();
      if (busy) throw new Error('processor busy');
      packed(rgba, size);
      if (device) return submit(() => device.queue.writeBuffer(frame, 0, rgba));
      cpu.set(rgba);
      seeded = true;
    },
    async replace({ x, y, width: w, height: h, data }) {
      ready();
      region(width, height, x, y, w, h, data);
      const stride = w * 4;
      const start = (y * width + x) * 4;
      // writeBuffer snapshots each input synchronously, including offset views.
      if (device) return submit(() => {
        if (w === width) return device.queue.writeBuffer(frame, start, data);
        for (let row = 0; row < h; row++)
          device.queue.writeBuffer(frame, start + row * width * 4, data, row * stride, stride);
      });
      for (let row = 0; row < h; row++)
        cpu.set(data.subarray(row * stride, (row + 1) * stride), start + row * width * 4);
    },
    async read() {
      ready();
      if (cpu) return cpu.slice();
      return submit(() => {
        const encoder = device.createCommandEncoder();
        encoder.copyBufferToBuffer(frame, 0, staging, 0, size);
        device.queue.submit([encoder.finish()]);
      }, true);
    },
    close() { closed = true; release(); },
  };
}
