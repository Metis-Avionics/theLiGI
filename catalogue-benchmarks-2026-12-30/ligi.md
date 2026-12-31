# daf-ligi / theLiGI — graph build and traversal vs graph size

Scope: catalogue-bench harness, this session, two runs, sandbox VM.
Records are synthetic finding records (chain `escalates_to` +
skip `enables`, ~2 edges/record). Shim pair = `daf_ligi::build_graph`
vs the identical two-pass construction hand-written on
`theligi-graph`.

## Graph build cost

| N records | SHIM per call | DIRECT per call | SHIM per record | DIRECT per record |
|---|---|---|---|---|
| 100 | 536 / 533 µs | 633 / 627 µs | 5.4 µs | 6.3 µs |
| 1,000 | 15.15 / 11.46 ms | 10.82 / 13.68 ms | 11–15 µs | 11–14 µs |
| 5,000 | 63.2 / 81.9 ms | 64.9 / 79.3 ms | 13–16 µs | 13–16 µs |

**Verdict: no shim overhead detected.** At N=100 the shim is
consistently ~15% *faster* (its property projection copies fewer
fields); at N=1000 the pair flips sign between runs; at N=5000 they
are indistinguishable. Build cost per record roughly triples from
N=100 to N=1000 and then flattens (~13–16 µs/record) — HashMap +
JSON-clone scaling, in both implementations equally, because the
cost lives in the graph store and record cloning, not the shim.

## Traversal / query latency

| Operation (N=5000 chain graph) | Run 1 | Run 2 |
|---|---|---|
| SHIM `daf_ligi::reachable` (BFS, full chain) | 1,295 µs | 1,338 µs |
| DIRECT `theligi_graph::traversal::bfs` | 1,293 µs | 1,339 µs |

**Forwarding cost ≈ 0** (≤0.1% run 1, ≤0.1% run 2): the shim's
traversal functions are true forwards. BFS over a 5,000-node chain
costs ~1.3 ms either way (~0.26 µs/node visited).

## Not measured

- SPARQL query latency: `theligi-sparql`'s executor is a stub in
  this clone — no honest number exists. **OWED** once Oxigraph
  wiring lands: `cargo bench -p theligi-sparql` (no bench target
  exists yet).
- theLiGI workspace benches generally: the workspace does not load
  in this layout (path-dep sibling layout, known CI blocker) —
  **OWED** after the layout fix: `cargo bench --workspace` in
  `~/workspace/metis/finish/theLiGI` (currently zero bench targets).
