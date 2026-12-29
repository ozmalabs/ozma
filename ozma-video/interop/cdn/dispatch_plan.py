# SPDX-License-Identifier: AGPL-3.0-only
"""Small batch planner for independently authorized viewers of one clip."""
from itertools import product


def plan(viewers, costs, *, compute_us, storage, egress, slots, retained=()):
    def valid(n):
        return type(n) is int and n >= 0
    if not 1 <= len(viewers) <= 8 or not 1 <= len(costs) <= 3:
        raise ValueError('batch size')
    if not all(valid(n) for n in (compute_us, storage, egress, slots)):
        raise ValueError('capacity')
    for us, size in costs.values():
        if not valid(us) or not valid(size) or not size:
            raise ValueError('cost')
    choices = []
    for viewer in viewers:
        cap = viewer['bytes']
        if not valid(cap) or viewer.get('authorized') is not True:
            return None
        choices.append([c for c in costs if c in viewer['compatible'] and costs[c][1] <= cap])
    best = None
    for assignment in product(*choices):
        needed = set(assignment).difference(retained)
        if len(needed)>slots:
            continue
        work = sum(costs[c][0] for c in needed)
        memory = sum(costs[c][1] for c in needed)
        wire = sum(costs[c][1] for c in assignment)
        if work>compute_us or memory>storage or wire>egress:
            continue
        # Prefer ready content. Otherwise minimize the largest fraction of
        # any remaining budget consumed, then bytes, then CPU time.
        score = (bool(needed), max(work/max(1,compute_us), memory/max(1,storage),
                 wire/max(1,egress)), wire, work, assignment)
        if best is None or score<best[0]:
            best = score, dict(routes=assignment, encoders=sorted(needed), computeUs=work,
                               storageBytes=memory, egressBytes=wire)
    return best and best[1]
