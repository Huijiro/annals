//! The commands that only look: `brief`, `search`, `read`, `history` and `log`.

use mcp_docs_core::document::{AdrStatus, Kind};
use mcp_docs_core::ops::{BriefRequest, HistoryRequest, LogRequest, ReadRequest, SearchRequest};
use mcp_docs_core::store::Seq;

use crate::context::Global;
use crate::output::show;

#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Summarise the Project's memory
    Brief,
    /// Find Documents and Journal Entries
    Search(Search),
    /// Show one Document
    Read(Read),
    /// List the changes to a Document, newest first
    History(History),
    /// List the latest entries of the Change Log
    Log(Page),
}

#[derive(Debug, clap::Args)]
pub struct Search {
    /// Words that must all appear; without any, the newest come first
    query: Vec<String>,
    /// doc, adr or journal; repeatable
    #[arg(long = "kind", value_name = "KIND")]
    kinds: Vec<Kind>,
    /// An ADR status, which leaves out everything but ADRs; repeatable
    #[arg(long = "status", value_name = "STATUS")]
    statuses: Vec<AdrStatus>,
    /// A tag every result must carry; repeatable
    #[arg(long = "tag", value_name = "TAG")]
    tags: Vec<String>,
    /// Only Journal Entries written on this branch
    #[arg(long)]
    branch: Option<String>,
    /// A date (2026-12-05) or an RFC 3339 time
    #[arg(long, value_name = "TIME")]
    since: Option<String>,
    /// A date, which includes the whole day, or an RFC 3339 time
    #[arg(long, value_name = "TIME")]
    until: Option<String>,
    /// Only what has a Repo Reference to this path
    #[arg(long, value_name = "PATH")]
    references_path: Option<String>,
    /// Only Documents with a stale Repo Reference
    #[arg(long)]
    stale_only: bool,
    /// Also show superseded ADRs
    #[arg(long)]
    include_superseded: bool,
    /// Also show removed Documents
    #[arg(long)]
    include_removed: bool,
    #[command(flatten)]
    page: Page,
}

#[derive(Debug, clap::Args)]
pub struct Read {
    /// kind/slug, such as adr/use-postgres, or an id
    #[arg(value_name = "SLUG")]
    document: String,
    /// An earlier Revision, or for a Journal one of its Entries
    #[arg(long)]
    revision: Option<String>,
    /// Show the Document as it was after this Change Log entry
    #[arg(long, value_name = "SEQ", value_parser = clap::value_parser!(u64).range(1..))]
    as_of: Option<u64>,
    /// Show it even if it has been removed
    #[arg(long)]
    include_removed: bool,
}

#[derive(Debug, clap::Args)]
pub struct History {
    /// kind/slug, or an id
    #[arg(value_name = "SLUG")]
    document: String,
    #[command(flatten)]
    page: Page,
}

#[derive(Debug, clap::Args)]
pub struct Page {
    /// How many to show at most
    #[arg(long)]
    limit: Option<u32>,
    /// Continue from where the previous page ended
    #[arg(long)]
    cursor: Option<String>,
}

pub async fn run(global: &Global, command: Command) -> anyhow::Result<()> {
    let engine = global.engine()?;
    match command {
        Command::Brief => show(global, &engine.brief(&[], BriefRequest::default()).await?),
        Command::Search(search) => {
            let request = SearchRequest {
                repo_path: None,
                query: Some(search.query.join(" ")),
                kinds: search.kinds,
                statuses: search.statuses,
                tags: search.tags,
                branch: search.branch,
                since: search.since,
                until: search.until,
                references_path: search.references_path,
                stale_only: search.stale_only,
                include_superseded: search.include_superseded,
                include_removed: search.include_removed,
                limit: search.page.limit,
                cursor: search.page.cursor,
            };
            show(global, &engine.search(&[], request).await?)
        }
        Command::Read(read) => {
            let request = ReadRequest {
                repo_path: None,
                document: read.document,
                revision: read.revision,
                include_removed: read.include_removed,
            };
            let response = match read.as_of {
                Some(seq) => engine.read_as_of(&[], request, Seq(seq)).await?,
                None => engine.read(&[], request).await?,
            };
            show(global, &response)
        }
        Command::History(history) => {
            let request = HistoryRequest {
                repo_path: None,
                document: history.document,
                limit: history.page.limit,
                cursor: history.page.cursor,
            };
            show(global, &engine.history(&[], request).await?)
        }
        Command::Log(page) => {
            let request = LogRequest {
                repo_path: None,
                limit: page.limit,
                cursor: page.cursor,
            };
            show(global, &engine.log(&[], request).await?)
        }
    }
}
