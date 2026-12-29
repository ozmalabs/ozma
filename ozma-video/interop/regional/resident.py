"""Local measured AVC dispatch for the fixed 1080p QP24 synthetic profile."""
import json
from pathlib import Path
from time import monotonic_ns

import av
from keyframe import SOURCE, W, H, open_encoder, verify


class Pool:
    """Single owner. Each provider has one slot; only the same grant can reuse it."""
    def __init__(self, measurements, permitted):
        self.costs = measurements
        self.permitted = permitted
        self.slots = {}

    def withdraw(self, grant):
        for name, (owner, _, _) in list(self.slots.items()):
            if grant is owner:
                del self.slots[name]

    def choose(self, grant, deadline, max_bytes):
        now = monotonic_ns()
        choices = []
        for name, (stamp, cold, warm, size) in self.costs.items():
            if not self.permitted(grant, name) or not 0 <= now-stamp < 60_000_000_000:
                continue
            slot = self.slots.get(name)
            if slot and slot[0] is not grant:
                continue
            cost = warm if slot else cold
            if 0 < cost <= deadline-now and 0 < size <= max_bytes:
                choices.append((cost, name))
        if not choices:
            raise PermissionError('no available authorised provider within budget')
        return min(choices)

    def refresh(self, grant, frame, tick, deadline, max_bytes):
        if (frame.width, frame.height, frame.format.name) != (W, H, 'yuv420p'):
            raise ValueError('profile')
        cost, name = self.choose(grant, deadline, max_bytes)
        slot = self.slots.get(name)
        start = monotonic_ns()
        if type(tick) is not int or tick < 0 or any(
                owner is grant and tick <= last for owner, _, last in self.slots.values()):
            raise ValueError('stale source')
        ctx = slot[1] if slot else open_encoder(name)[0]
        try:
            if not self.permitted(grant, name) or monotonic_ns() >= deadline:
                raise PermissionError('withdrawn or expired')
            frame.pts, frame.time_base = tick, ctx.time_base
            frame.pict_type = av.video.frame.PictureType.I
            packet, = ctx.encode(frame)
            data = bytes(packet)
            if packet.pts != tick or not packet.is_keyframe or not 0 < len(data) <= max_bytes:
                raise ValueError('output contract')
            if not self.permitted(grant, name) or monotonic_ns() >= deadline:
                raise PermissionError('late or withdrawn output')
            self.slots[name] = grant, ctx, tick
            return data, dict(provider=name, resident=bool(slot), predicted_us=cost//1000,
                              elapsed_us=(monotonic_ns()-start)//1000, bytes=len(data), tick=tick)
        except Exception:
            self.slots.pop(name, None)
            raise


def main():
    # CUDA_VISIBLE_DEVICES must identify one device before importing PyAV.
    import os
    gpu = os.environ.get('CUDA_VISIBLE_DEVICES','')
    if not gpu.startswith('GPU-') or ',' in gpu:
        raise ValueError('select one GPU by UUID')
    with av.open(SOURCE,format='lavfi') as src:
        frames = list(src.decode(video=0))
    cpu, hw = 'libx264', 'h264_nvenc'
    costs = {}
    for name in (cpu, hw):
        from keyframe import measure
        stamp = monotonic_ns()
        row = measure(name)
        costs[name] = (stamp, int(row['cold_total_ms']*1e6), int(row['warm_p95_ms']*1e6), max(row['idr_bytes']))
    a,b = object(),object()
    grants = {a:{hw}, b:{cpu,hw}}
    pool = Pool(costs, lambda grant,name: name in grants.get(grant,()))
    trials, denied = [], []
    def request(owner, tick, budget=2_000_000_000, limit=512*1024):
        data, info = pool.refresh(owner,frames[tick%len(frames)],tick,monotonic_ns()+budget,limit)
        verify([data])
        trials.append(info)
        return info
    def deny(label, fn):
        try:
            fn()
        except (PermissionError,ValueError):
            denied.append(label)
            return
        raise AssertionError(label)
    request(a,0)
    grants[a].add(cpu)
    choice = request(a,1)
    assert choice['provider'] == min((costs[hw][2],hw),(costs[cpu][1],cpu))[1]
    deny('deadline',lambda: request(a,2,1))
    deny('bytes',lambda: request(a,2,limit=1))
    deny('stale tick',lambda: request(a,1))
    grants[b] = {hw}
    deny('foreign slot',lambda: request(b,3))
    grants.pop(a)
    pool.withdraw(a)
    deny('withdrawn',lambda: request(a,4))
    assert not pool.slots
    grants[b].add(cpu)
    first = request(b,5)
    assert first['provider']==min(costs,key=lambda k:costs[k][1]) and not first['resident']
    for tick in range(6,26):
        request(b,tick)
    pool.withdraw(b)
    assert not pool.slots
    pool.costs = {name:(monotonic_ns()-61_000_000_000,*costs[name][1:]) for name in costs}
    deny('expired observations', lambda: request(b,26))
    Path('/tmp/opencode/fd-provider.json').write_text(json.dumps(dict(gpu=gpu,
        costs={n:dict(cold_ns=c,warm_ns=w,max_bytes=s) for n,(_,c,w,s) in costs.items()},
        trials=trials,denied=denied,final_slots=len(pool.slots)),indent=2)+'\n')


if __name__ == '__main__':
    main()
