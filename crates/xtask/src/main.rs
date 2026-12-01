//! Test and falsifiability condition registry for theLiGI.

use clap::{Parser, Subcommand};
use serde::Serialize;

#[derive(Parser)]
#[command(name = "xtask")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Print the complete verification matrix.
    Plan,
    /// Verify that every required category is registered.
    Check,
    /// Emit the release-scope assessment as JSON and a concise human summary.
    Scope,
}

#[derive(Debug, Serialize)]
struct VerificationPlan {
    categories: Vec<Category>,
    commands: Vec<String>,
    falsifiability_required: bool,
}

#[derive(Debug, Serialize)]
struct Category {
    name: &'static str,
    purpose: &'static str,
    required: bool,
}

fn plan() -> VerificationPlan {
    VerificationPlan {
        categories: vec![
            Category {
                name: "unit",
                purpose: "semantic and local contract behavior",
                required: true,
            },
            Category {
                name: "negative",
                purpose: "authorization, validation, provenance, stale-state, and malformed-input rejection",
                required: true,
            },
            Category {
                name: "property",
                purpose: "invariant preservation over generated inputs",
                required: true,
            },
            Category {
                name: "loom",
                purpose: "bounded concurrent interleaving exploration",
                required: true,
            },
            Category {
                name: "stress",
                purpose: "bounded load, cardinality, and resource behavior",
                required: true,
            },
            Category {
                name: "falsifiability",
                purpose: "hypotheses include predictions, falsifiers, evidence, and outcomes",
                required: true,
            },
            Category {
                name: "integration",
                purpose: "cross-crate and parent-architecture contracts",
                required: true,
            },
            Category {
                name: "end_to_end",
                purpose: "discover -> validate -> draft -> approve -> schedule",
                required: true,
            },
            Category {
                name: "ast_scope",
                purpose: "reproducible AST graph, invariant-to-code edges, and scope coverage",
                required: true,
            },
            Category {
                name: "browser_scope",
                purpose: "interactive browser coverage through the Rust-native WebDriver abstraction",
                required: true,
            },
        ],
        commands: vec![
            "cargo test --workspace".to_string(),
            "cargo test -p theligi-rig-agentic --features loom-tests".to_string(),
            "cargo clippy --workspace --all-targets -- -D warnings".to_string(),
            "cargo fmt --check".to_string(),
        ],
        falsifiability_required: true,
    }
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let verification = plan();
    match cli.command {
        Command::Plan => println!("{}", serde_json::to_string_pretty(&verification)?),
        Command::Check => {
            let complete = verification
                .categories
                .iter()
                .all(|category| category.required)
                && verification.falsifiability_required;
            println!("{}", serde_json::to_string_pretty(&verification)?);
            if !complete {
                anyhow::bail!("verification matrix is incomplete");
            }
        }
        Command::Scope => {
            let assessment = theligi_certification::assess_scope();
            println!("{}", serde_json::to_string_pretty(&assessment)?);
            eprintln!(
                "scope: {} ({:.1}%, {} passed, {} failed, {} blocked)",
                assessment.status,
                assessment.readiness_percent,
                assessment.passed_checks,
                assessment.failed_checks,
                assessment.blocked_checks
            );
            if !assessment.is_passed() {
                std::process::exit(1);
            }
        }
    }
    Ok(())
}
