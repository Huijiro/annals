mod context;
mod credentials_cmd;
mod editor;
mod export;
mod github;
mod hook;
mod import_cmd;
mod index;
mod move_cmd;
mod output;
mod read;
mod serve;
mod setup;
mod store_cmd;
mod write;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "annals", version, about)]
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
    /// Set up and check Stores
    Store {
        #[command(subcommand)]
        command: store_cmd::StoreCommand,
    },
    /// Set this repository up for annals, or bring it up to date
    Setup(setup::Args),
    /// Run a git hook, as the installed hooks do
    #[command(hide = true)]
    Hook(hook::Args),
    /// Import the repository's Markdown files as Documents
    Import(import_cmd::Args),
    /// Move the Project to another Store
    Move(move_cmd::Args),
    /// Print credentials as AWS `credential_process` JSON
    #[command(hide = true)]
    Credentials {
        #[command(subcommand)]
        command: Box<credentials_cmd::CredentialsCommand>,
    },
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
        Command::Store { command } => store_cmd::run(&global, command).await,
        Command::Setup(args) => setup::run(&global, args).await,
        Command::Hook(args) => hook::run(&global, args).await,
        Command::Import(args) => import_cmd::run(&global, args).await,
        Command::Move(args) => move_cmd::run(&global, args).await,
        Command::Credentials { command } => credentials_cmd::run(*command).await,
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => output::failure(&error),
    }
}
