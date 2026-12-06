mod credentials_cmd;
mod serve;
mod store_cmd;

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
    /// Set up and check Stores
    Store {
        #[command(subcommand)]
        command: store_cmd::StoreCommand,
    },
    /// Print credentials as AWS `credential_process` JSON
    #[command(hide = true)]
    Credentials {
        #[command(subcommand)]
        command: Box<credentials_cmd::CredentialsCommand>,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Command::Serve { read_only } => serve::run(read_only).await,
        Command::Store { command } => store_cmd::run(command).await,
        Command::Credentials { command } => credentials_cmd::run(*command).await,
    }
}
