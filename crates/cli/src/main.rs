//! theligi-cli: CLI entry point.

use clap::{Parser, Subcommand};

/// theligi CLI.
#[derive(Parser, Debug)]
#[command(name = "theligi")]
#[command(about = "TheLiGI CLI", long_about = None)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Run the server.
    Serve,
    /// Run the desktop.
    Desktop,
    /// Run the terminal UI.
    Tui,
    /// Run the beta-readiness certification gates.
    Certify,
}

pub async fn run() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Serve => {
            println!("Starting server...");
            Ok(())
        }
        Commands::Desktop => {
            theligi_tui::run_unconfigured().await?;
            Ok(())
        }
        Commands::Tui => {
            theligi_tui::run_unconfigured().await?;
            Ok(())
        }
        Commands::Certify => {
            let report = theligi_certification::certify_beta();
            println!("{}", serde_json::to_string_pretty(&report)?);
            if report.is_passed() {
                Ok(())
            } else {
                Err(anyhow::anyhow!("beta certification did not pass"))
            }
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    run().await
}
