//! `mcp-docs index`: what this machine's Index of the Project holds, and building it again.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::{Context as _, anyhow};
use jiff::Timestamp;
use mcp_docs_core::index::sqlite::SqliteIndex;
use mcp_docs_core::index::{Index, IndexError};
use mcp_docs_core::ops::{
    Engine, IndexFactory, IndexRequest, IndexState, Markdown, Meta, OpsError,
};
use mcp_docs_core::store::Seq;
use serde::Serialize;

use crate::context::Global;
use crate::output::report;

/// SQLite keeps these beside a database in WAL mode.
const COMPANIONS: [&str; 2] = ["-wal", "-shm"];

#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Show where the Index is and how far it has come
    Status,
    /// Empty the Index and build it again from the Store
    Rebuild,
}

#[derive(Debug, Serialize)]
struct Status {
    /// `as_of` is the Index's.
    #[serde(flatten)]
    meta: Meta,
    path: PathBuf,
    /// In bytes, with the write-ahead log.
    size: u64,
    /// The last entry of the Change Log.
    head: Option<Seq>,
    may_be_behind: bool,
    /// Where a file that was no database was moved to.
    #[serde(skip_serializing_if = "Option::is_none")]
    set_aside: Option<PathBuf>,
}

impl Markdown for Status {
    fn meta(&self) -> &Meta {
        &self.meta
    }

    fn content(&self) -> String {
        let entry =
            |seq: Option<Seq>| seq.map_or_else(|| "none".to_owned(), |seq| format!("entry {seq}"));
        let mut text = format!(
            "Project {}\n\nIndex: {}\nSize: {} bytes\nAs of: {}\nChange Log head: {}\n",
            self.meta.project,
            self.path.display(),
            self.size,
            entry(self.meta.as_of),
            entry(self.head),
        );
        text.push_str(if self.may_be_behind {
            "The Index may be behind.\n"
        } else {
            "The Index is up to date.\n"
        });
        if let Some(aside) = &self.set_aside {
            // Writing to a String cannot fail.
            let _ = writeln!(
                text,
                "The old file was not a database; it is now {}",
                aside.display()
            );
        }
        text
    }
}

pub async fn run(global: &Global, command: Command) -> anyhow::Result<()> {
    let status = match command {
        Command::Status => status(global).await?,
        Command::Rebuild => rebuild(global).await?,
    };
    report(global, &status)
}

/// An engine that notes which file its Index is, and empties that first when `empty` is set.
fn engine(global: &Global, used: Arc<OnceLock<PathBuf>>, empty: bool) -> io::Result<Engine> {
    let factory: IndexFactory = Arc::new(move |store, project| {
        let used = used.clone();
        Box::pin(async move {
            let path = SqliteIndex::default_path(store, &project)?;
            // One command is about one Project, so there is only ever one path to note.
            let path = used.get_or_init(|| path).clone();
            let index = SqliteIndex::open(path, project).await?;
            if empty {
                index.rebuild().await?;
            }
            let index: Arc<dyn Index> = Arc::new(index);
            Ok(index)
        })
    });
    let mut settings = global.settings()?;
    settings.index = factory;
    Ok(Engine::new(settings))
}

fn described(
    used: &OnceLock<PathBuf>,
    state: IndexState,
    set_aside: Option<PathBuf>,
) -> anyhow::Result<Status> {
    let path = used
        .get()
        .cloned()
        .ok_or_else(|| anyhow!("the Index was never opened. This is a bug in mcp-docs"))?;
    let size = std::iter::once("")
        .chain(COMPANIONS)
        .map(|suffix| file_size(&beside(&path, suffix)))
        .sum::<io::Result<u64>>()
        .with_context(|| format!("cannot measure {}", path.display()))?;
    Ok(Status {
        meta: state.meta,
        path,
        size,
        head: state.head,
        may_be_behind: state.may_be_behind,
        set_aside,
    })
}

async fn status(global: &Global) -> anyhow::Result<Status> {
    let used = Arc::default();
    let engine = engine(global, Arc::clone(&used), false)?;
    let state = engine.index_state(&[], IndexRequest::default()).await?;
    described(&used, state, None)
}

async fn rebuild(global: &Global) -> anyhow::Result<Status> {
    let used: Arc<OnceLock<PathBuf>> = Arc::default();
    // The engine is dropped with the attempt, which closes the file before it is moved.
    let attempt = || async {
        let engine = engine(global, used.clone(), true)?;
        anyhow::Ok(engine.index_catch_up(&[], IndexRequest::default()).await?)
    };
    match attempt().await {
        Ok(state) => described(&used, state, None),
        Err(error) if is_corrupt(&error) => {
            let Some(path) = used.get() else {
                return Err(error);
            };
            let aside = set_aside(path)?;
            let state = attempt().await?;
            described(&used, state, Some(aside))
        }
        Err(error) => Err(error),
    }
}

fn is_corrupt(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<OpsError>(),
        Some(OpsError::Index(inner)) if matches!(**inner, IndexError::Corrupt(_))
    )
}

/// Moves a database that cannot be used out of the way, keeping it for whoever wants to
/// know what happened to it.
fn set_aside(path: &Path) -> anyhow::Result<PathBuf> {
    let stamp = Timestamp::now().strftime("%Y%m%dT%H%M%S%.3fZ");
    let aside = beside(path, &format!(".corrupt-{stamp}"));
    let failed = || format!("cannot move {} out of the way", path.display());
    fs::rename(path, &aside).with_context(failed)?;
    // A write-ahead log left behind would be replayed into the new database.
    for suffix in COMPANIONS {
        match fs::rename(beside(path, suffix), beside(&aside, suffix)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(error).with_context(failed);
            }
            _ => {}
        }
    }
    Ok(aside)
}

/// `path` with `suffix` added to its file name.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(suffix);
    name.into()
}

fn file_size(path: &Path) -> io::Result<u64> {
    match fs::metadata(path) {
        Ok(found) => Ok(found.len()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error),
    }
}
