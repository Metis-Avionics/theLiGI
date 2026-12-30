# Build queue lane B — theLiGI SPARQL executor (2026-12-30)

Audit item 3 from the designed-not-built audit: `theligi-sparql` was a
175-LOC stub whose executor echoed the query text back as its result,
with 0 tests, while every SPARQL claim in the estate rested on it.
This lane wires the real engine.

## What changed (in theLiGI tree, `finish/theLiGI`, branch main, uncommitted)

| File | Change |
|---|---|
| `crates/sparql/src/executor.rs` | Rewritten. New `OxigraphSparqlExecutor`: Oxigraph store-backed, implements the crate's existing `SparqlExecutor` trait (SELECT/ASK over the graph store). `StubSparqlExecutor` retained as a pinned counter-example. 12 inline tests. |
| `crates/sparql/src/insights_differential.rs` | New. Differential tests reproducing the insights pack's recorded SPARQL answers through the new executor. |
| `crates/sparql/src/lib.rs` | Root re-exports for both executors; differential module wired. Public API otherwise unchanged (`SparqlQuery`, `SparqlSolution`, `SparqlResult`, `SparqlError`, `SparqlExecutor` all kept). |
| `crates/sparql/Cargo.toml` | `oxigraph = { workspace = true }`. |
| `Cargo.toml` (workspace root) | `oxigraph = { version = "0.5", default-features = false }` (in-memory store; the default feature pulls RocksDB, which the executor does not use). |

Spec check (per theLiGI `AGENTS.md`): `@specs/SPEC.toml` names
`theligi-sparql` as the RDF/SPARQL semantic-query authority over the
semantic graph — this implementation matches the spec; no spec
conflict. Tests are inline `#[cfg(test)]` modules, per house rules.
No Python, no subprocess runtime.

Behaviour notes:

- SELECT → one `SparqlSolution` per solution; unbound variables are
  absent from the row (that is how OPTIONAL surfaces). Typed literals
  map to JSON numbers/booleans by datatype; IRIs/blank nodes to strings.
- ASK → exactly one solution binding `result` to a JSON boolean.
- CONSTRUCT/DESCRIBE → fail closed with `SparqlError::Execution`
  (this API is a deterministic solution API, not a graph API).
- Malformed SPARQL → typed `SparqlError::Parse`, never an echoed Ok.
- Loading: `load_ntriples` / `load_turtle` / `load_nquads`
  (named graphs supported), `from_store` for composition-time stores.

## Named tests — each fails against the echo stub, mechanically

Semantic tests run against `OxigraphSparqlExecutor`; the stub's
failure of the same bar is not asserted but *run*, in
`stub_measurably_fails_the_semantic_bar` (join bar, parse bar and ASK
bar all checked against the stub's actual output):

- `join_returns_only_rows_matching_both_patterns`
- `filter_keeps_only_literals_above_threshold`
- `optional_binds_when_present_and_leaves_unbound_when_absent`
- `ask_answers_true_and_false`
- `group_by_count_aggregates_members_per_org`
- `property_path_follows_transitive_edges`
- `invalid_sparql_is_a_typed_parse_error`
- `no_match_returns_zero_solutions_not_an_echo`
- `async_trait_surface_executes_real_queries`
- `limit_offset_page_an_ordered_result`
- `stub_still_echoes_and_evaluates_nothing` (counter-example pinned)
- `stub_measurably_fails_the_semantic_bar` (discrimination proof)

## Differential — insights pack answers reproduced

`insights_differential.rs` rebuilds the medallion-cycles-insights
graph from the same source data with the identical triple
construction as the pack's `graph_sparql.py` (pyoxigraph), runs the
identical recorded queries through `OxigraphSparqlExecutor`, and
compares against the recorded `results/sparql_results.json`:

- triple count **1397** ✓
- `repo_stage_gaps` = [] ✓ · `gold_without_verify` = [] ✓
- `rules_failing_all_repos` = {pot-1, pot-4, pot-5, pot-6, pot-9, pe-2, pe-4, pe-5} ✓
- `rules_no_producing_stage` = {pe-2, pe-5} ✓
- per-rule PASS counts identical; **PASS total = 52** ✓
- `certificates_issued` = [] ✓ · `repos_with_gold` = all 9 ✓
- **SPOF = [enumerate]** ✓ — answered purely through the executor:
  one named graph per stage holding the receipt-predecessor stage
  graph with that stage removed; ASK with an `:edge+` property path
  finds a scope→report path for every stage except `enumerate`,
  matching recorded `graph_results.json`.

## Gates — scope labelled

Standalone crate scope (harness in `work/`, sources byte-identical
to the in-tree crate, verified by `work/sync.sh`; only the manifest
differs — workspace inheritance spelled out):

- `cargo test` — **14 passed / 0 failed, standalone crate scope**
  (12 executor tests + 2 differential tests)
- `cargo fmt --check` — clean
- `cargo clippy --all-targets` — clean except two pre-existing
  manifest warnings (`uuid`, `tracing` declared but unused — both
  predate this lane and are shared workspace declarations)

The in-tree workspace gate was **not** run and is not claimed:
theLiGI's workspace cannot resolve in this sandbox because its root
manifest path-depends on a `../../theMQL` sibling that does not exist
locally — the pre-existing layout blocker recorded against theLiGI
since 2026-12-25, unchanged by this lane. When the sibling layout is
fixed, `cargo test -p theligi-sparql` in-tree is the owed re-run.

Also out of scope, noted: `theligi-knowledge`'s `OxigraphBackend`
remains a fact-store boundary whose `query()` returns
`QueryUnsupported`; wiring it to this executor is a separate lane.

## Cross-check — parallel implementation on PR #7 (flagged, not hidden)

theLiGI PR #7 (branch `swarm/daf-bump-purple-telemetry`, 2026-12-16,
unmerged, conflicted) already carries a `crates/sparql/src/oxigraph_executor.rs`
(~6.5 KB) from an earlier swarm lane — "the real Oxigraph backend one
crate over" in the audit was, if anything, an understatement: a second
executor exists on that branch. This lane was built independently on
`main` (921df35, PR #7's own base), which still ships the echo stub.
When PR #7 is fused or this work lands, the two Oxigraph executors
must be reconciled into one — they cannot both survive. What this
lane adds regardless of which code wins: the named semantic test bar
with mechanical stub-discrimination, and the insights differential
(PASS total 52, SPOF=[enumerate]) as a permanent regression gate.

## Push

Lossy snapshot (one text commit, no history) to theLiGI PR #8 under
`tools/build-queue-sparql-executor-2026-12-30/`, per the standing
push rule. PR #8 is a do-not-merge snapshot PR and stays unmerged;
the real landing route is the local theLiGI tree above once its
workspace resolves.
