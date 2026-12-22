#!/usr/bin/env python3
"""Independent check of the union-find results, shot by shot.

Builds the distance-d rotated surface code from its textbook definition (it
does not use the Rust code), recomputes every syndrome and logical outcome,
and decodes each shot with an exact minimum-weight decoder (blossom matching,
networkx). Reads the shots written by the `replay` example:

    cargo run --release -p bench --example replay -- 13 50000 100000 1 shots.txt
    python3 bench/mwpm_check.py 13 shots.txt

Checks, on every shot: the union-find correction has the right syndrome; its
logical outcome matches the one Rust recorded; the residual error is in the
code space; and union-find never beats the minimum weight. Then compares the
two decoders' failure counts. Needs networkx (pip3 install networkx).
About 2 s per 1,000 shots at d = 13.
"""
# TODO(test, P2): run this automatically on a few hundred shots (d = 5 takes
# seconds). It's the only check of the decoder that shares no code with it.
# Then do the same for a DEM, with PyMatching.

import argparse
import sys
from collections import deque

import networkx as nx

ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
ap.add_argument("d", type=int, help="code distance (odd)")
ap.add_argument("shots", help="file written by the replay example")
ap.add_argument("--first", type=int, default=0, help="first shot to check")
ap.add_argument("--last", type=int, default=None, help="one past the last shot to check")
args = ap.parse_args()
d = args.d
Q = lambda r, c: r * d + c
nq = d * d

# Rotated surface code on a d x d grid of data qubits, q = r*d + c. Stabilizers
# sit on the corners (i, j), 0 <= i, j <= d, of the grid; each acts on the up
# to four qubits around its corner. Z checks (they detect the X errors decoded
# here): i + j even, 1 <= j <= d-1. X checks: i + j odd, 1 <= i <= d-1.
def face(i, j):
    return [Q(r, c) for r, c in [(i-1, j-1), (i-1, j), (i, j-1), (i, j)] if 0 <= r < d and 0 <= c < d]

zf = [face(i, j) for i in range(d + 1) for j in range(1, d) if (i + j) % 2 == 0]
xf = [face(i, j) for i in range(1, d) for j in range(d + 1) if (i + j) % 2 == 1]
assert len(zf) == len(xf) == (d * d - 1) // 2
assert all(len(set(a) & set(b)) % 2 == 0 for a in zf for b in xf), "stabilizers must commute"
zl = [Q(r, 0) for r in range(d)]        # a Z logical: column 0
zl2 = [Q(r, d // 2) for r in range(d)]  # another representative: the middle column
xl = [Q(0, c) for c in range(d)]        # an X logical: row 0
for L in (zl, zl2):
    assert all(len(set(L) & set(b)) % 2 == 0 for b in xf), "Z logical must commute with X checks"
assert all(len(set(xl) & set(a)) % 2 == 0 for a in zf) and len(set(xl) & set(zl)) % 2 == 1

# Decoding graph for X errors: Z checks plus one boundary node; each qubit is
# an edge between the checks it touches (or a check and the boundary).
nz = len(zf)
B = nz
qf = [[] for _ in range(nq)]
for f, qs in enumerate(zf):
    for q in qs:
        qf[q].append(f)
assert all(1 <= len(fs) <= 2 for fs in qf)
edges = [(fs[0], fs[1]) if len(fs) == 2 else (fs[0], B) for fs in qf]
adj = [[] for _ in range(nz + 1)]
for q, (u, v) in enumerate(edges):
    adj[u].append((v, q))
    adj[v].append((u, q))
dist, via = [], []  # BFS from every node: distances, and the edge used to arrive
for s in range(nz + 1):
    dd = [-1] * (nz + 1)
    pe = [None] * (nz + 1)
    dd[s] = 0
    dq = deque([s])
    while dq:
        x = dq.popleft()
        for y, q in adj[x]:
            if dd[y] < 0:
                dd[y] = dd[x] + 1
                pe[y] = (x, q)
                dq.append(y)
    dist.append(dd)
    via.append(pe)

def path(s, t):
    out, x = set(), t
    while x != s:
        p, q = via[s][x]
        out ^= {q}
        x = p
    return out

def syndrome(qs):
    s = set()
    for q in qs:
        for f in qf[q]:
            s ^= {f}
    return s

def flips(resid, L):
    return len(resid & set(L)) % 2 == 1

def min_weight(defs):
    """Exact minimum-weight correction: each defect pairs with another defect
    or with the boundary (through its own boundary copy; copies pair freely)."""
    defs = sorted(defs)
    k = len(defs)
    if k == 0:
        return set()
    G = nx.Graph()
    C = 10 * nq  # maximise C - distance == minimise total distance
    for a in range(k):
        G.add_edge(("d", a), ("b", a), weight=C - dist[defs[a]][B])
        for b in range(a + 1, k):
            G.add_edge(("d", a), ("d", b), weight=C - dist[defs[a]][defs[b]])
            G.add_edge(("b", a), ("b", b), weight=C)
    corr = set()
    for u, v in nx.max_weight_matching(G, maxcardinality=True):
        if u[0] == "b" and v[0] == "b":
            continue
        if u[0] == "b":
            u, v = v, u
        corr ^= path(defs[u[1]], B if v[0] == "b" else defs[v[1]])
    return corr

n = uf_fail = mw_fail = heavier = worst = 0
gaps = {}
for idx, line in enumerate(open(args.shots)):
    if idx < args.first:
        continue
    if args.last is not None and idx >= args.last:
        break
    f, e, c = line.rstrip("\n").split(" ")
    err = set(map(int, e.split(","))) if e else set()
    uf = set(map(int, c.split(","))) if c else set()
    s = syndrome(err)
    assert syndrome(uf) == s, f"shot {idx}: union-find correction has the wrong syndrome"
    r = err ^ uf
    assert flips(r, zl) == flips(r, zl2), f"shot {idx}: residual is not in the code space"
    assert flips(r, zl) == (f == "1"), f"shot {idx}: logical outcome disagrees with Rust"
    mw = min_weight(s)
    assert syndrome(mw) == s, f"shot {idx}: matching produced a wrong correction"
    assert len(mw) <= len(uf), f"shot {idx}: union-find beat the minimum weight"
    g = len(uf) - len(mw)
    gaps[g] = gaps.get(g, 0) + 1
    heavier += g > 0
    worst = max(worst, g)
    n += 1
    uf_fail += f == "1"
    mw_fail += flips(err ^ mw, zl)

print(f"d={d}: {n} shots checked, every union-find correction valid and its outcome confirmed")
print(f"  logical failures: union-find {uf_fail}, minimum weight {mw_fail}")
print(f"  union-find heavier than minimum on {heavier} shots (by up to {worst} qubits)")
print("  extra qubits -> shots:", dict(sorted(gaps.items())))
