//! Differential test: the recorded insights-pack SPARQL answers,
//! reproduced through [`OxigraphSparqlExecutor`].
//!
//! The medallion-cycles-insights pack (2026-12-30) ran its SPARQL
//! gap queries through pyoxigraph from Python and recorded the
//! answers in `results/sparql_results.json` / `results/graph_results.json`.
//! This module rebuilds the identical RDF graph from the same source
//! data (cycle bronze/receipts/gold JSONL + policy-checker reports),
//! using the identical triple construction as the pack's
//! `src/graph_sparql.py`, runs the identical queries through this
//! crate's executor, and asserts the recorded answers come back:
//! headline checks are the rule PASS total of 52 and the pipeline
//! single point of failure `[enumerate]` (the latter answered with
//! SPARQL ASK + property paths over per-stage "avoid" named graphs).
//!
//! Data location: `$METIS_FINISH_DIR`, defaulting to the finish-pack
//! tree relative to this crate. Missing data is a hard failure — a
//! differential that silently skips proves nothing.

use crate::executor::OxigraphSparqlExecutor;
use crate::{SparqlExecutor as _, SparqlQuery};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

const BASE: &str = "https://metis.local/insight#";
const REPOS: [&str; 9] = [
    "mitred",
    "theDAF",
    "theSix",
    "economic-prv",
    "directus-rs",
    "theLiGI",
    "theMQL",
    "seven",
    "Metis-Avionics",
];
const STAGES: [&str; 9] = [
    "scope",
    "enumerate",
    "assess",
    "intel",
    "framework",
    "scan",
    "verify",
    "quantify",
    "report",
];

fn finish_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("METIS_FINISH_DIR") {
        return PathBuf::from(dir);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn read_jsonl(path: &PathBuf) -> Vec<Value> {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("differential data missing at {}: {e}", path.display()));
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("jsonl line parses"))
        .collect()
}

fn read_json(path: &PathBuf) -> Value {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("differential data missing at {}: {e}", path.display()));
    serde_json::from_str(&text).expect("json parses")
}

fn underscored(s: &str) -> String {
    s.replace('-', "_")
}

/// Build the insights RDF graph exactly as `graph_sparql.py` does.
fn build_insights_executor() -> OxigraphSparqlExecutor {
    let finish = finish_dir();
    let dataset = finish.join("mitred-cycles-medallion-polars-2026-12-29/dataset");
    let bronze = read_jsonl(&dataset.join("bronze.jsonl"));
    let receipts = read_jsonl(&dataset.join("receipts.jsonl"));
    let gold = read_jsonl(&dataset.join("gold.jsonl"));

    let reports_dir = finish.join("policy-complexity-poweroften-release-2026-12-30/reports");
    let mut report_files: Vec<PathBuf> = std::fs::read_dir(&reports_dir)
        .expect("reports dir readable")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.to_string_lossy().ends_with(".report.json"))
        .collect();
    report_files.sort();

    let mut triples: Vec<String> = Vec::new();
    let mut t = |s: &str, p: &str, o: &str, lit: bool| {
        let pred = if p == "type" {
            "<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>".to_string()
        } else {
            format!("<{BASE}{p}>")
        };
        let obj = if lit {
            format!("\"{o}\"")
        } else {
            format!("<{BASE}{o}>")
        };
        triples.push(format!("<{BASE}{s}> {pred} {obj} ."));
    };

    for r in &bronze {
        let repo = underscored(r["repo"].as_str().expect("bronze repo"));
        let stage = r["stage"].as_str().expect("bronze stage");
        let rec = format!("rec_{repo}_{stage}");
        t(&rec, "type", "BronzeRecord", false);
        t(&rec, "ofRepo", &format!("repo_{repo}"), false);
        t(&rec, "atStage", &format!("stage_{stage}"), false);
    }
    for rc in &receipts {
        let hash = rc["hash"].as_str().expect("receipt hash");
        let rid = format!("receipt_{}", &hash[..12]);
        let target = underscored(rc["target"].as_str().expect("receipt target"));
        let stage = rc["stage"].as_str().expect("receipt stage");
        t(&rid, "type", "Receipt", false);
        t(&rid, "ofRepo", &format!("repo_{target}"), false);
        t(&rid, "atStage", &format!("stage_{stage}"), false);
    }
    for g in &gold {
        let repo = underscored(g["repo"].as_str().expect("gold repo"));
        let node = format!("gold_{repo}");
        t(&node, "type", "GoldRecord", false);
        t(&node, "ofRepo", &format!("repo_{repo}"), false);
    }
    for path in &report_files {
        let rep = read_json(path);
        let repo = rep["repo"].as_str().expect("report repo");
        let rn = underscored(repo);
        let cert = format!("cert_{rn}");
        t(&cert, "type", "Certificate", false);
        t(&cert, "ofRepo", &format!("repo_{rn}"), false);
        t(
            &cert,
            "status",
            rep["certificate"].as_str().expect("certificate status"),
            true,
        );
        for (rule, v) in rep["rules"].as_object().expect("rules object") {
            let rl = underscored(rule);
            let eval = format!("eval_{rn}_{rl}");
            t(&eval, "type", "RuleEval", false);
            t(&eval, "ofRepo", &format!("repo_{rn}"), false);
            t(&eval, "forRule", &format!("rule_{rl}"), false);
            t(
                &eval,
                "status",
                v["status"].as_str().expect("rule status"),
                true,
            );
            t(&format!("rule_{rl}"), "type", "SpecRule", false);
        }
    }
    // PRODUCES map from graph_sparql.py (None -> stage_NONE).
    for (rule, stage) in [
        ("pe_1", Some("verify")),
        ("pe_2", None),
        ("pe_3", Some("quantify")),
        ("pe_4", Some("framework")),
        ("pe_5", None),
    ] {
        t(
            &format!("rule_{rule}"),
            "evidenceFromStage",
            &format!("stage_{}", stage.unwrap_or("NONE")),
            false,
        );
    }

    let exec = OxigraphSparqlExecutor::try_new().expect("store");
    exec.load_ntriples(&triples.join("\n"))
        .expect("insights triples load");
    exec
}

fn recorded_sparql() -> Value {
    read_json(
        &finish_dir().join("medallion-cycles-insights-2026-12-30/results/sparql_results.json"),
    )
}

/// Recorded values look like `<rule_pot_9>`; executor values are full
/// IRIs. Both normalise to the local name.
fn local_name(value: &str) -> String {
    value
        .trim_matches(|c| c == '<' || c == '>')
        .rsplit('#')
        .next()
        .unwrap_or(value)
        .to_string()
}

fn result_set(exec: &OxigraphSparqlExecutor, query: &str, var: &str) -> BTreeSet<String> {
    let result = exec
        .execute_sync(&SparqlQuery::new(query))
        .expect("recorded query executes");
    result
        .solutions
        .iter()
        .filter_map(|s| s.values.get(var).and_then(|v| v.as_str()).map(local_name))
        .collect()
}

fn recorded_set(recorded: &Value, key: &str) -> BTreeSet<String> {
    recorded[key]
        .as_array()
        .expect("recorded array")
        .iter()
        .map(|v| local_name(v.as_str().expect("recorded string")))
        .collect()
}

#[test]
fn insights_recorded_sparql_answers_reproduced() {
    let exec = build_insights_executor();
    let recorded = recorded_sparql();
    let prefix = format!("PREFIX : <{BASE}> ");

    // Triple count recorded by pyoxigraph: 1397.
    let count = exec
        .execute_sync(&SparqlQuery::new(
            "SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }",
        ))
        .expect("count executes");
    assert_eq!(
        count.solutions[0].values.get("n"),
        Some(&serde_json::json!(
            recorded["triple_count"].as_i64().expect("recorded count")
        )),
        "triple count must match the recorded graph"
    );

    // Every repo x stage cell has a bronze record: no gaps.
    let stage_vals = STAGES
        .iter()
        .map(|s| format!(":stage_{s}"))
        .collect::<Vec<_>>()
        .join(" ");
    let repo_vals = REPOS
        .iter()
        .map(|r| format!(":repo_{}", underscored(r)))
        .collect::<Vec<_>>()
        .join(" ");
    let gaps = exec
        .execute_sync(&SparqlQuery::new(format!(
            "{prefix} SELECT ?repo ?stage WHERE {{ VALUES ?stage {{ {stage_vals} }} \
             VALUES ?repo {{ {repo_vals} }} \
             FILTER NOT EXISTS {{ ?r :ofRepo ?repo ; :atStage ?stage ; a :BronzeRecord }} }}"
        )))
        .expect("gap query executes");
    assert!(gaps.is_empty(), "recorded repo_stage_gaps is empty");

    // Rules with no PASS in any real repo.
    let failing = result_set(
        &exec,
        &format!(
            "{prefix} SELECT ?rule WHERE {{ ?rule a :SpecRule . \
             FILTER NOT EXISTS {{ ?e :forRule ?rule ; :status \"PASS\" ; :ofRepo ?repo . \
             FILTER(?repo NOT IN (:repo_fixture_clean, :repo_fixture_dirty)) }} }}"
        ),
        "rule",
    );
    assert_eq!(failing, recorded_set(&recorded, "rules_failing_all_repos"));

    // Rules with no producing cycle stage.
    let no_stage = result_set(
        &exec,
        &format!("{prefix} SELECT ?rule WHERE {{ ?rule :evidenceFromStage :stage_NONE }}"),
        "rule",
    );
    assert_eq!(
        no_stage,
        recorded_set(&recorded, "rules_no_producing_stage")
    );

    // Every gold repo has a verify-stage bronze record.
    let gold_no_verify = result_set(
        &exec,
        &format!(
            "{prefix} SELECT ?repo WHERE {{ ?g a :GoldRecord ; :ofRepo ?repo . \
             FILTER NOT EXISTS {{ ?r :ofRepo ?repo ; :atStage :stage_verify ; a :BronzeRecord }} }}"
        ),
        "repo",
    );
    assert!(
        gold_no_verify.is_empty(),
        "recorded gold_without_verify is empty"
    );

    // Per-rule PASS counts; the headline total is 52.
    let counts_result = exec
        .execute_sync(&SparqlQuery::new(format!(
            "{prefix} SELECT ?rule (COUNT(?e) AS ?n) WHERE {{ \
             ?e :forRule ?rule ; :status \"PASS\" ; :ofRepo ?repo . \
             FILTER(?repo NOT IN (:repo_fixture_clean, :repo_fixture_dirty)) }} \
             GROUP BY ?rule ORDER BY ?n"
        )))
        .expect("pass counts execute");
    let mut counts: BTreeMap<String, i64> = BTreeMap::new();
    for s in &counts_result.solutions {
        let rule = local_name(s.values["rule"].as_str().expect("rule iri"));
        let n = s.values["n"].as_i64().expect("count is an integer");
        counts.insert(rule, n);
    }
    let mut recorded_counts: BTreeMap<String, i64> = BTreeMap::new();
    for pair in recorded["rule_pass_counts"]
        .as_array()
        .expect("recorded counts")
    {
        recorded_counts.insert(
            local_name(pair[0].as_str().expect("recorded rule")),
            pair[1].as_i64().expect("recorded n"),
        );
    }
    assert_eq!(counts, recorded_counts, "per-rule PASS counts must match");
    let total: i64 = counts.values().sum();
    assert_eq!(total, 52, "headline: recorded rule PASS total is 52");

    // No certificates were issued.
    let issued = result_set(
        &exec,
        &format!(
            "{prefix} SELECT ?repo WHERE {{ ?c a :Certificate ; :ofRepo ?repo ; :status \"ISSUED\" }}"
        ),
        "repo",
    );
    assert!(issued.is_empty(), "recorded certificates_issued is empty");

    // All nine repos hold gold.
    let with_gold = result_set(
        &exec,
        &format!("{prefix} SELECT ?repo WHERE {{ ?g a :GoldRecord ; :ofRepo ?repo }}"),
        "repo",
    );
    assert_eq!(with_gold, recorded_set(&recorded, "repos_with_gold"));
    assert_eq!(with_gold.len(), 9);
}

#[test]
fn insights_spof_is_enumerate_via_avoid_graph_asks() {
    let finish = finish_dir();
    let dataset = finish.join("mitred-cycles-medallion-polars-2026-12-29/dataset");
    let receipts = read_jsonl(&dataset.join("receipts.jsonl"));

    // Stage graph from receipt predecessors, as in graph_sparql.py.
    let mut stage_by_hash: BTreeMap<String, String> = BTreeMap::new();
    for rc in &receipts {
        stage_by_hash.insert(
            rc["hash"].as_str().expect("hash").to_string(),
            rc["stage"].as_str().expect("stage").to_string(),
        );
    }
    let mut edges: BTreeSet<(String, String)> = BTreeSet::new();
    for rc in &receipts {
        let stage = rc["stage"].as_str().expect("stage");
        for pred in rc["predecessors"].as_array().expect("predecessors") {
            if let Some(pred_stage) = stage_by_hash.get(pred.as_str().expect("pred hash")) {
                edges.insert((pred_stage.clone(), stage.to_string()));
            }
        }
    }

    let exec = OxigraphSparqlExecutor::try_new().expect("store");
    let mut quads: Vec<String> = Vec::new();
    for (a, b) in &edges {
        quads.push(format!(
            "<{BASE}stage_{a}> <{BASE}edge> <{BASE}stage_{b}> <{BASE}stageGraph> ."
        ));
    }
    // One named graph per stage holding every edge that does not
    // touch that stage: "the graph with stage X removed".
    for removed in STAGES {
        for (a, b) in &edges {
            if a != removed && b != removed {
                quads.push(format!(
                    "<{BASE}stage_{a}> <{BASE}edge> <{BASE}stage_{b}> <{BASE}avoid_{removed}> ."
                ));
            }
        }
    }
    exec.load_nquads(&quads.join("\n"))
        .expect("stage graph loads");

    // A stage is a single point of failure when the avoid-graph has
    // no scope -> report path. Answered purely with ASK + property
    // paths through the executor.
    let mut spofs: Vec<String> = Vec::new();
    for stage in STAGES {
        if stage == "scope" || stage == "report" {
            continue;
        }
        let query = format!(
            "ASK {{ GRAPH <{BASE}avoid_{stage}> {{ <{BASE}stage_scope> <{BASE}edge>+ <{BASE}stage_report> }} }}"
        );
        let result =
            futures_block_on(exec.execute(&SparqlQuery::new(query))).expect("spof ask executes");
        let reachable = result.solutions[0]
            .values
            .get("result")
            .and_then(|v| v.as_bool())
            .expect("ask binds result");
        if !reachable {
            spofs.push(stage.to_string());
        }
    }
    assert_eq!(spofs, vec!["enumerate".to_string()], "headline SPOF");

    let recorded_graph =
        read_json(&finish.join("medallion-cycles-insights-2026-12-30/results/graph_results.json"));
    let recorded_spofs: Vec<String> = recorded_graph["single_points_of_failure_scope_to_report"]
        .as_array()
        .expect("recorded spofs")
        .iter()
        .map(|v| v.as_str().expect("spof name").to_string())
        .collect();
    assert_eq!(spofs, recorded_spofs);
}

/// Tiny block-on (mirrors the executor test helper) so the ASK leg
/// also exercises the async trait surface.
fn futures_block_on<F: std::future::Future>(future: F) -> F::Output {
    use std::task::{Context, Poll, Waker};
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut future = std::pin::pin!(future);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}
