//! `mcp-docs import`: the repository's Markdown files as Documents.

use mcp_docs_core::document::Kind;
use mcp_docs_core::ops::{Engine, ImportRequest};

use crate::context::Global;
use crate::output::report;

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Files and directories of the repository; directories are searched for *.md files
    #[arg(required = true)]
    paths: Vec<String>,
    /// Import everything as this Kind (doc, adr or journal). Without it, records in
    /// docs/adr, doc/adr or docs/decisions become ADRs and other files Docs
    #[arg(long)]
    kind: Option<Kind>,
    /// Delete the files once all of them are committed, for you to commit
    #[arg(long)]
    remove: bool,
    /// Only show what would be imported, and how
    #[arg(long)]
    dry_run: bool,
}

pub async fn run(global: &Global, args: Args) -> anyhow::Result<()> {
    let engine = Engine::new(global.settings()?);
    let request = ImportRequest {
        repo_path: None,
        paths: args.paths,
        kind: args.kind,
        remove: args.remove,
        dry_run: args.dry_run,
    };
    report(global, &engine.import(&[], request).await?)
}
