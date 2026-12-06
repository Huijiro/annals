mod serve;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "mcp-docs", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serve MCP over stdio
    Serve {
        /// Offer no write tools, and never write to a Store
        #[arg(long)]
        read_only: bool,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Command::Serve { read_only } => serve::run(read_only).await,
    }
}
