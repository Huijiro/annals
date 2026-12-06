mod context;
mod editor;
mod export;
mod index;
mod output;
mod read;
mod serve;
mod write;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "mcp-docs", version, about)]
struct Cli {
    #[command(flatten)]
    global: context::Global,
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
    #[command(flatten)]
    Read(read::Command),
    #[command(flatten)]
    Write(write::Command),
    /// Write the Project's Documents to a directory as plain Markdown
    Export(export::Args),
    /// Inspect or rebuild this machine's search Index
    #[command(subcommand)]
    Index(index::Command),
}

#[tokio::main]
async fn main() -> ExitCode {
    let Cli { global, command } = Cli::parse();
    let done = match command {
        Command::Serve { read_only } => serve::run(&global, read_only).await,
        Command::Read(command) => read::run(&global, command).await,
        Command::Write(command) => write::run(&global, command).await,
        Command::Export(args) => export::run(&global, args).await,
        Command::Index(command) => index::run(&global, command).await,
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => output::failure(&error),
    }
}
