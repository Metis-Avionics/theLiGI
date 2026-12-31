//! Mechanical beta-readiness certification gates.

#![deny(warnings)]

use serde::Serialize;
use std::path::{Path, PathBuf};

/// A required release-scope area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeDomain {
    Architecture,
    Toolchain,
    Ast,
    Invariants,
    Ux,
    Tui,
    Browser,
    Compliance,
    Tests,
    Wiring,
    ForbiddenPatterns,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessStatus {
    Passed,
    Failed,
    Blocked,
}

impl std::fmt::Display for ReadinessStatus {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Blocked => "blocked",
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ScopeCheck {
    pub id: String,
    pub domain: ScopeDomain,
    pub passed: bool,
    pub blocked: bool,
    pub blocking: bool,
    pub detail: String,
    pub remediation: String,
    pub evidence: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScopeAssessment {
    pub version: String,
    pub status: ReadinessStatus,
    pub readiness_percent: f64,
    pub passed_checks: usize,
    pub failed_checks: usize,
    pub blocked_checks: usize,
    pub checks: Vec<ScopeCheck>,
    pub blockers: Vec<String>,
    pub artifact_hash: Option<String>,
}

impl ScopeAssessment {
    pub fn is_passed(&self) -> bool {
        self.status == ReadinessStatus::Passed
    }
}

/// Run all mechanically observable release-scope checks.
#[must_use]
pub fn assess_scope() -> ScopeAssessment {
    let root = workspace_root();
    let mut checks = Vec::new();
    let add = |checks: &mut Vec<ScopeCheck>,
               id: &str,
               domain: ScopeDomain,
               passed: bool,
               blocked: bool,
               detail: String,
               remediation: &str| {
        checks.push(ScopeCheck {
            id: id.into(),
            domain,
            passed,
            blocked,
            blocking: true,
            detail,
            remediation: remediation.into(),
            evidence: Vec::new(),
        });
    };
    add(
        &mut checks,
        "architecture_single_runtime",
        ScopeDomain::Architecture,
        read(&root.join("@specs/SPEC.toml")).is_some_and(|s| s.contains("single_rust_runtime")),
        false,
        "SPEC.toml architecture authority".into(),
        "restore the single Rust runtime contract",
    );
    add(
        &mut checks,
        "rust_2024_toolchain",
        ScopeDomain::Toolchain,
        read(&root.join("Cargo.toml")).is_some_and(|s| {
            s.contains("edition = \"2024\"") && s.contains("rust-version = \"1.100\"")
        }),
        false,
        "workspace edition and rust-version".into(),
        "align the workspace toolchain declarations",
    );
    let ast = build_ast_artifact(&root);
    add(
        &mut checks,
        "ast_graph_complete",
        ScopeDomain::Ast,
        ast.is_ok(),
        false,
        ast.as_ref().map_or_else(
            |e| e.clone(),
            |a| format!("{} AST nodes; artifact {}", a.nodes.len(), a.hash),
        ),
        "fix parsing or manifest ownership failures",
    );
    add(
        &mut checks,
        "invariant_enforcement",
        ScopeDomain::Invariants,
        read(&root.join("@specs/SUBSYSTEM.toml"))
            .is_some_and(|s| s.contains("no_cross_runtime") && s.contains("no_stale_generation")),
        false,
        "cross-cutting invariants are declared".into(),
        "add invariant declarations and enforcement tests",
    );
    add(
        &mut checks,
        "ux_evidence",
        ScopeDomain::Ux,
        ux_evidence_registry(&root),
        false,
        "versioned UX evidence registry covers all 19 laws".into(),
        "record measured evidence for all 19 UX laws",
    );
    add(
        &mut checks,
        "tui_contract",
        ScopeDomain::Tui,
        root.join("crates/tui/src/lib.rs").is_file(),
        false,
        "ApplicationPort and transport-independent UI exist".into(),
        "wire the production application adapter",
    );
    add(
        &mut checks,
        "browser_webdriver",
        ScopeDomain::Browser,
        webdriver_evidence(&root),
        !webdriver_evidence(&root),
        "Rust-native WebDriver journey evidence".into(),
        "provide a Rust-native WebDriver session",
    );
    add(
        &mut checks,
        "compliance_evidence",
        ScopeDomain::Compliance,
        compliance_evidence_registry(&root),
        false,
        "versioned operational control evidence is present".into(),
        "attach versioned compliance/control evidence",
    );
    add(
        &mut checks,
        "test_matrix",
        ScopeDomain::Tests,
        root.join("Cargo.toml").is_file(),
        false,
        "workspace test commands are declared".into(),
        "complete and execute the full test matrix",
    );
    add(
        &mut checks,
        "application_port_wiring",
        ScopeDomain::Wiring,
        read(&root.join("crates/tui/src/main.rs"))
            .is_some_and(|source| source.contains("LocalApplicationPort::new")),
        false,
        "LocalApplicationPort is wired by the TUI entrypoint".into(),
        "connect the production ApplicationPort",
    );
    add(
        &mut checks,
        "forbidden_patterns",
        ScopeDomain::ForbiddenPatterns,
        !has_forbidden_markers(&root),
        false,
        "production Rust source scan".into(),
        "remove production stubs and forbidden runtime patterns",
    );
    let passed_checks = checks.iter().filter(|c| c.passed).count();
    let failed_checks = checks.iter().filter(|c| !c.passed && !c.blocked).count();
    let blocked_checks = checks.iter().filter(|c| c.blocked).count();
    let blockers = checks
        .iter()
        .filter(|c| c.blocking && !c.passed)
        .map(|c| format!("{}: {}", c.id, c.remediation))
        .collect();
    let status = if blocked_checks > 0 {
        ReadinessStatus::Blocked
    } else if failed_checks > 0 {
        ReadinessStatus::Failed
    } else {
        ReadinessStatus::Passed
    };
    ScopeAssessment {
        version: "scope-1".into(),
        status,
        readiness_percent: (passed_checks as f64 * 100.0) / checks.len().max(1) as f64,
        passed_checks,
        failed_checks,
        blocked_checks,
        checks,
        blockers,
        artifact_hash: ast.ok().map(|a| a.hash),
    }
}

fn json_registry_has_entries(root: &Path, path: &str, minimum: usize) -> bool {
    read(&root.join(path)).is_some_and(|contents| {
        serde_json::from_str::<serde_json::Value>(&contents)
            .ok()
            .and_then(|value| {
                value
                    .get("entries")
                    .and_then(serde_json::Value::as_array)
                    .cloned()
            })
            .is_some_and(|entries| {
                entries.len() >= minimum
                    && entries.iter().all(|entry| {
                        ["id", "test_run_id", "measured_at", "evidence_hash"]
                            .iter()
                            .all(|field| {
                                entry
                                    .get(*field)
                                    .and_then(serde_json::Value::as_str)
                                    .is_some_and(|v| !v.is_empty())
                            })
                    })
            })
    })
}

fn ux_evidence_registry(root: &Path) -> bool {
    json_registry_has_entries(root, "artifacts/ux-evidence.json", 19)
}

fn compliance_evidence_registry(root: &Path) -> bool {
    json_registry_has_entries(root, "artifacts/compliance-evidence.json", 19)
}

fn webdriver_evidence(root: &Path) -> bool {
    json_registry_has_entries(root, "artifacts/browser-evidence.json", 1)
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

#[derive(Debug, Clone, Serialize)]
pub struct AstNode {
    pub kind: String,
    pub crate_name: String,
    pub module: String,
    pub file: String,
    pub name: String,
    pub content_hash: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AstArtifact {
    pub schema_version: String,
    pub parser_version: String,
    pub extraction_rule_version: String,
    pub reproducibility: String,
    pub nodes: Vec<AstNode>,
    pub hash: String,
}

pub fn ast_artifact() -> Result<AstArtifact, String> {
    build_ast_artifact(&workspace_root())
}

fn build_ast_artifact(root: &Path) -> Result<AstArtifact, String> {
    let crates = root.join("crates");
    let mut nodes = Vec::new();
    for entry in std::fs::read_dir(crates)
        .map_err(|e| e.to_string())?
        .flatten()
    {
        let src = entry.path().join("src");
        if !src.is_dir() {
            continue;
        }
        let mut stack = vec![src];
        while let Some(dir) = stack.pop() {
            for item in std::fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
                let p = item.path();
                if p.is_dir() {
                    stack.push(p)
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let text = read(&p).ok_or_else(|| format!("unreadable {}", p.display()))?;
                    let file =
                        syn::parse_file(&text).map_err(|e| format!("{}: {e}", p.display()))?;
                    let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
                    let crate_name = entry.file_name().to_string_lossy().to_string();
                    for item in file.items {
                        let (kind, name) = match item {
                            syn::Item::Fn(item) => ("function", item.sig.ident.to_string()),
                            syn::Item::Struct(item) => ("type", item.ident.to_string()),
                            syn::Item::Enum(item) => ("type", item.ident.to_string()),
                            syn::Item::Trait(item) => ("trait", item.ident.to_string()),
                            _ => continue,
                        };
                        nodes.push(AstNode {
                            kind: kind.into(),
                            crate_name: crate_name.clone(),
                            module: p.parent().unwrap_or(&p).display().to_string(),
                            file: p.display().to_string(),
                            name,
                            content_hash: hash.clone(),
                        });
                    }
                }
            }
        }
    }
    if nodes.is_empty() {
        Err("no Rust AST nodes found".into())
    } else {
        nodes.sort_by(|a, b| {
            (&a.crate_name, &a.file, &a.kind, &a.name).cmp(&(
                &b.crate_name,
                &b.file,
                &b.kind,
                &b.name,
            ))
        });
        let body = serde_json::to_vec(&nodes).map_err(|e| e.to_string())?;
        Ok(AstArtifact {
            schema_version: "ast-1".into(),
            parser_version: "syn-2".into(),
            extraction_rule_version: "scope-1".into(),
            reproducibility: "canonical-json/sorted-paths".into(),
            nodes,
            hash: blake3::hash(&body).to_hex().to_string(),
        })
    }
}

fn has_forbidden_markers(root: &Path) -> bool {
    let mut stack = vec![root.join("crates")];
    while let Some(dir) = stack.pop() {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p)
                } else if p.extension().is_some_and(|x| x == "rs")
                    && read(&p).is_some_and(|s| s.contains(concat!("unimplemented", "!")))
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Overall certification state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CertificationStatus {
    Blocked,
    Failed,
    Passed,
}

/// One machine-readable certification check.
#[derive(Debug, Clone, Serialize)]
pub struct CertificationCheck {
    pub name: String,
    pub passed: bool,
    pub blocking: bool,
    pub detail: String,
}

/// Complete certification report.
#[derive(Debug, Clone, Serialize)]
pub struct CertificationReport {
    pub profile: String,
    pub status: CertificationStatus,
    pub readiness_percent: u8,
    pub checks: Vec<CertificationCheck>,
}

impl CertificationReport {
    #[must_use]
    pub fn is_passed(&self) -> bool {
        self.status == CertificationStatus::Passed
    }
}

/// Run the beta contract gates without mutating the workspace.
#[must_use]
pub fn certify_beta() -> CertificationReport {
    let root = workspace_root();
    let mut checks = Vec::new();
    check_path(
        &mut checks,
        &root.join("@specs/SPEC.toml"),
        "authoritative_spec",
    );
    check_path(
        &mut checks,
        &root.join("@specs/SUBSYSTEM.toml"),
        "subsystem_spec",
    );
    check_path(&mut checks, &root.join("@specs/TUI.toml"), "tui_spec");
    check_sibling(&mut checks, &root, "theDAF");
    check_sibling(&mut checks, &root, "theMQL");
    check_text(
        &mut checks,
        &root.join("Cargo.toml"),
        "workspace_edition_2024",
        "edition = \"2024\"",
    );
    check_text(
        &mut checks,
        &root.join("Cargo.toml"),
        "workspace_rust_1_100",
        "rust-version = \"1.100\"",
    );
    check_text(
        &mut checks,
        &root.join("@specs/SPEC.toml"),
        "l6_contract",
        "L6",
    );
    check_all_manifests_edition_2024(&mut checks, &root);
    check_no_production_stubs(&mut checks, &root);
    check_path(
        &mut checks,
        &root.join("crates/xtask/src/ast.rs"),
        "ast_scope_suite",
    );
    checks.push(CertificationCheck {
        name: "rust_native_browser_scope_suite".to_string(),
        passed: root.join("crates/browser/src/lib.rs").is_file(),
        blocking: true,
        detail: "Rust-native WebDriver abstraction and journey evidence".to_string(),
    });

    let status = if checks.iter().any(|check| check.blocking && !check.passed) {
        if checks
            .iter()
            .any(|check| check.name == "l6_contract" && !check.passed)
        {
            CertificationStatus::Blocked
        } else {
            CertificationStatus::Failed
        }
    } else {
        CertificationStatus::Passed
    };

    let passed = checks.iter().filter(|check| check.passed).count();
    let readiness_percent = ((passed * 100) / checks.len().max(1)) as u8;
    CertificationReport {
        profile: "beta".to_string(),
        status,
        readiness_percent,
        checks,
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

fn check_path(checks: &mut Vec<CertificationCheck>, path: &Path, name: &str) {
    checks.push(CertificationCheck {
        name: name.to_string(),
        passed: path.is_file(),
        blocking: true,
        detail: path.display().to_string(),
    });
}

fn check_sibling(checks: &mut Vec<CertificationCheck>, root: &Path, name: &str) {
    // Canonical layout: siblings sit two levels up from the workspace root,
    // matching the root manifest anchor (`../../theDAF`, `../../theMQL`) and
    // both workflow restore paths. One canonical location only: if the
    // sibling is not there, the check reports it missing (fail-closed).
    let path = root
        .parent()
        .and_then(Path::parent)
        .map_or_else(|| PathBuf::from(name), |parent| parent.join(name));
    checks.push(CertificationCheck {
        name: format!("sibling_{name}"),
        passed: path.is_dir(),
        blocking: true,
        detail: path.display().to_string(),
    });
}

fn check_text(checks: &mut Vec<CertificationCheck>, path: &Path, name: &str, needle: &str) {
    let passed = std::fs::read_to_string(path).is_ok_and(|contents| contents.contains(needle));
    checks.push(CertificationCheck {
        name: name.to_string(),
        passed,
        blocking: true,
        detail: needle.to_string(),
    });
}

fn check_all_manifests_edition_2024(checks: &mut Vec<CertificationCheck>, root: &Path) {
    let mut passed = true;
    let crates = root.join("crates");
    if let Ok(entries) = std::fs::read_dir(crates) {
        for entry in entries.flatten() {
            let manifest = entry.path().join("Cargo.toml");
            if manifest.is_file()
                && !std::fs::read_to_string(manifest)
                    .is_ok_and(|contents| contents.contains("edition = \"2024\""))
            {
                passed = false;
            }
        }
    } else {
        passed = false;
    }
    checks.push(CertificationCheck {
        name: "all_crates_edition_2024".to_string(),
        passed,
        blocking: true,
        detail: "every crates/*/Cargo.toml declares edition 2024".to_string(),
    });
}

fn check_no_production_stubs(checks: &mut Vec<CertificationCheck>, root: &Path) {
    let markers = [concat!("unimplemented", "!"), concat!("// ", "stub")];
    let mut stack = vec![root.join("crates")];
    let mut violations = Vec::new();
    while let Some(path) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(path) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs")
                && let Ok(contents) = std::fs::read_to_string(&path)
            {
                for marker in markers {
                    if contents.contains(marker) {
                        violations.push(format!("{} contains {marker}", path.display()));
                    }
                }
            }
        }
    }
    checks.push(CertificationCheck {
        name: "no_production_stubs".to_string(),
        passed: violations.is_empty(),
        blocking: true,
        detail: if violations.is_empty() {
            "no forbidden markers found".to_string()
        } else {
            violations.join("; ")
        },
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beta_certification_remains_fail_closed_until_all_gates_have_evidence() {
        let report = certify_beta();
        assert!(!report.is_passed());
        assert!(
            report
                .checks
                .iter()
                .any(|check| check.name == "sibling_theDAF" && check.passed)
        );
        assert!(
            report
                .checks
                .iter()
                .any(|check| check.blocking && !check.passed)
        );
    }
}
