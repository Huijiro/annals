use clap::Parser;

#[derive(Parser)]
#[command(name = "mcp-docs", version, about)]
struct Cli {}

fn main() -> anyhow::Result<()> {
    Cli::parse();
    Ok(())
}
