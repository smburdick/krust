#!/usr/bin/env python3
"""Export a Stim detector error model (DEM) in krust's plain-text format.

Generates a rotated surface code memory experiment with Stim, takes its
detector error model, and writes it as a file the decoder crate can parse
without Stim (decoder/src/dem.rs), on krust, Linux or FreeRTOS alike.

    python3 tools/dem_export.py --distance 5 --rounds 5 --p 0.001 -o d5.dem
    python3 tools/dem_export.py --distance 5 --rounds 5 --p 0.02 --noise phenom -o d5p.dem
    python3 tools/dem_export.py ... --reference 100000   # also decode with PyMatching

Noise models (all at strength p):
  circuit  depolarization after every Clifford gate and before each round on
           the data qubits, flips after reset and before measurement
           (Stim's standard circuit-level model)
  phenom   data depolarization before each round and measurement flips only:
           phenomenological noise, whose union-find threshold is published

Output format (one record per line, '#' starts a comment):
  detectors N          number of detectors (vertices 0..N-1; vertex N is the
                       boundary)
  D <round>            one per detector, in index order: its round (the last
                       detector coordinate), for cutting windows
  E <u> <v|B> <p> <o>  one per graph edge, in index order: its endpoints (B =
                       the boundary), the combined probability of the
                       mechanisms containing it, o = 1 if it flips the
                       logical observable
  M <p> <e1> [<e2>..]  one per error mechanism: its probability and the edges
                       it flips together (a decomposed hyperedge flips several)

Needs stim (pip install stim); --reference also needs pymatching.
"""
import argparse
import sys

import stim


def generate(distance, rounds, p, noise):
    if noise == "circuit":
        kw = dict(
            after_clifford_depolarization=p,
            before_round_data_depolarization=p,
            after_reset_flip_probability=p,
            before_measure_flip_probability=p,
        )
    elif noise == "phenom":
        kw = dict(
            before_round_data_depolarization=p,
            before_measure_flip_probability=p,
        )
    else:
        raise ValueError(noise)
    return stim.Circuit.generated(
        "surface_code:rotated_memory_z", distance=distance, rounds=rounds, **kw
    )


def components(targets):
    """Split an error's targets at '^' separators into (detectors, flips_logical)."""
    comps, dets, obs = [], [], False
    for t in targets:
        if t.is_separator():
            comps.append((dets, obs))
            dets, obs = [], False
        elif t.is_relative_detector_id():
            dets.append(t.val)
        elif t.is_logical_observable_id():
            obs = not obs  # an observable listed twice cancels
        else:
            raise ValueError(f"unexpected DEM target {t!r}")
    comps.append((dets, obs))
    return comps


# TODO(test, P2): convert() and write() on a few hand-written DEMs (Stim can
# parse them from text): repeated edges merge with the right combined
# probability, a one-detector error goes to the boundary, a decomposed error
# keeps all its pieces, and an undecomposed one is refused.
def convert(dem):
    """Graph edges and mechanisms from a flattened DEM."""
    n = dem.num_detectors
    if dem.num_observables != 1:
        sys.exit(f"dem_export: expected 1 observable, got {dem.num_observables}")
    edge_index = {}  # (u, v, obs) -> edge id; v = n is the boundary
    edges = []  # [u, v, p, obs]
    mechanisms = []  # (p, [edge ids])
    for inst in dem.flattened():
        if inst.type != "error":
            continue  # detector / logical_observable annotations
        p = inst.args_copy()[0]
        ids = []
        for dets, obs in components(inst.targets_copy()):
            if len(dets) == 0:
                # flips the logical with no detection event: undetectable,
                # so no decoder could correct it; shouldn't occur for d >= 3
                sys.exit("dem_export: error component with no detectors")
            if len(dets) > 2:
                sys.exit(f"dem_export: component with {len(dets)} detectors "
                         "(decomposition failed); is the circuit graphlike?")
            u, v = (sorted(dets) + [n])[:2]  # one detector: edge to the boundary
            key = (u, v, obs)
            if key not in edge_index:
                edge_index[key] = len(edges)
                edges.append([u, v, 0.0, obs])
            e = edge_index[key]
            # probability that an odd number of independent mechanisms fire
            q = edges[e][2]
            edges[e][2] = q * (1 - p) + p * (1 - q)
            ids.append(e)
        mechanisms.append((p, ids))
    coords = dem.get_detector_coordinates()
    rounds = [int(round(coords[i][-1])) if coords.get(i) else 0 for i in range(n)]
    return n, rounds, edges, mechanisms


def write(f, header, n, rounds, edges, mechanisms):
    f.write(f"# krust DEM v1: {header}\n")
    f.write(f"# {n} detectors, {len(edges)} edges, {len(mechanisms)} mechanisms\n")
    f.write(f"detectors {n}\n")
    for r in rounds:
        f.write(f"D {r}\n")
    for u, v, p, obs in edges:
        vs = "B" if v == n else str(v)
        f.write(f"E {u} {vs} {p!r} {int(obs)}\n")
    for p, ids in mechanisms:
        f.write(f"M {p!r} " + " ".join(map(str, ids)) + "\n")


def reference(circuit, dem, shots):
    """Logical error rate of PyMatching on the same DEM, for comparison."""
    import numpy as np
    import pymatching

    dets, obs = circuit.compile_detector_sampler().sample(shots, separate_observables=True)
    pred = pymatching.Matching.from_detector_error_model(dem).decode_batch(dets)
    fails = int(np.sum(np.any(pred != obs, axis=1)))
    return fails


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--distance", "-d", type=int, required=True)
    ap.add_argument("--rounds", "-r", type=int, help="noisy rounds (default: distance)")
    ap.add_argument("--p", type=float, required=True, help="physical error rate")
    ap.add_argument("--noise", choices=["circuit", "phenom"], default="circuit")
    ap.add_argument("-o", "--output", required=True, help="file to write ('-' for stdout)")
    ap.add_argument("--reference", type=int, metavar="SHOTS",
                    help="also decode SHOTS shots with PyMatching and print its failures")
    a = ap.parse_args()
    rounds = a.rounds or a.distance

    circuit = generate(a.distance, rounds, a.p, a.noise)
    dem = circuit.detector_error_model(decompose_errors=True)
    n, det_rounds, edges, mechanisms = convert(dem)

    header = (f"surface_code:rotated_memory_z d={a.distance} rounds={rounds} "
              f"noise={a.noise} p={a.p} stim={stim.__version__}")
    out = sys.stdout if a.output == "-" else open(a.output, "w")
    write(out, header, n, det_rounds, edges, mechanisms)
    if out is not sys.stdout:
        out.close()
    print(f"dem_export: {n} detectors, {len(edges)} edges, {len(mechanisms)} mechanisms, "
          f"rounds 0..{max(det_rounds)}", file=sys.stderr)

    if a.reference:
        fails = reference(circuit, dem, a.reference)
        print(f"dem_export: PyMatching: {fails} / {a.reference} logical failures "
              f"({fails / a.reference:.3e})", file=sys.stderr)


if __name__ == "__main__":
    main()
