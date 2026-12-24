#!/usr/bin/env python3
"""Dummy retained native worker matching fixture/source.js for local tests."""
import json
import sys

store = {}


def step(event):
    op = event[0]
    if op == 0:
        ident = str(event[1])
        tags = [str(tag) for tag in event[3]]
        store[ident] = {'score': event[2], 'tags': tags}
        return len(store)
    if op == 1:
        ident = str(event[1])
        if ident in store:
            del store[ident]
            return 1
        return 0
    if op == 2:
        threshold = event[1]
        tag = str(event[2])
        limit = event[3]
        out = []
        for ident in sorted(store):
            item = store[ident]
            if item['score'] >= threshold and tag in item['tags']:
                out.append(ident)
        if limit > 0:
            out = out[:limit]
        return out
    return 0


for raw_line in sys.stdin:
    raw_line = raw_line.strip()
    if not raw_line:
        continue
    event = json.loads(raw_line)
    value = step(event)
    sys.stdout.write(json.dumps(value, separators=(',', ':')) + '\n')
    sys.stdout.flush()
