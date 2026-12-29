// Synthetic media-sized datagrams: kind, big-endian sequence, padding.
async function run({ url, pin }) {
  const connect = path => new WebTransport(path, {
    serverCertificateHashes: [{ algorithm: 'sha-256', value: new Uint8Array(pin) }],
  });
  async function expectDenied(path) {
    const trial = connect(path);
    trial.closed.catch(() => {});
    try { await trial.ready; } catch { return; }
    throw Error('unexpected admission');
  }
  await expectDenied(url + 'invalid');
  const session = connect(url);
  await session.ready;
  const writer = session.datagrams.writable.getWriter();
  const lanes = [240, 1100].map((size, kind) => ({
    size, kind, cap: kind ? 4 : 2, queue: [], peak: 0, generated: 0,
    overflow: 0, cancelled: 0, submitted: 0, written: 0, blocked: 0,
  }));
  let revoked = false;
  let pumping = false;
  async function pump() {
    if (pumping) return;
    pumping = true;
    try {
      while (!revoked) {
        const lane = lanes.find(l => l.queue.length);
        if (!lane) break;
        await writer.ready;
        if (revoked) break;
        lane.submitted++;
        await writer.write(lane.queue.shift());
        lane.written++;
      }
    } finally { pumping = false; }
  }
  function produce(lane, count) {
    if (revoked) { lane.blocked += count; return; }
    for (let i = 0; i < count; i++) {
      const packet = new Uint8Array(lane.size);
      packet[0] = lane.kind;
      new DataView(packet.buffer).setUint32(1, ++lane.generated);
      if (lane.queue.length === lane.cap) {
        lane.queue.shift();
        lane.overflow++;
      }
      lane.queue.push(packet);
      lane.peak = Math.max(lane.peak, lane.queue.length);
    }
    pump().catch(e => postMessage({ error: e.name }));
  }
  const timers = lanes.map((lane, i) => {
    produce(lane, 12); // deterministic overload before steady traffic
    return setInterval(() => produce(lane, i ? 3 : 1), i ? 33 : 20);
  });
  postMessage({ started: true });
  const control = await session.incomingUnidirectionalStreams.getReader().read();
  const signal = await control.value.getReader().read();
  if (signal.value[0] !== 1) throw Error('invalid revoke');
  revoked = true;
  const stopped = Date.now();
  const before = lanes.map(l => l.submitted);
  for (const lane of lanes) lane.pendingAtRevoke = lane.submitted - lane.written;
  for (const lane of lanes) lane.cancelled = lane.queue.splice(0).length;
  await new Promise(resolve => setTimeout(resolve, 600));
  timers.forEach(clearInterval);
  await expectDenied(url);
  session.close();
  postMessage({ stopped, before, lanes });
}
self.onmessage = event => run(event.data).catch(e => postMessage({ error: e.name + ' ' + e.stack }));
