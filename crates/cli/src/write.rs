//! The commands that change the Project: `new`, `edit`, `journal`, `adr status`, `repin`,
//! `remove`, `restore` and `erase`. Text comes from `$EDITOR`.

use std::io::{self, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};
use mcp_docs_core::document::{AdrStatus, Kind};
use mcp_docs_core::ops::{
    AppendJournalRequest, CreateRequest, Engine, EraseRequest, ReadRequest, ReadResponse,
    RemoveRequest, RepinRequest, RestoreRequest, ReviseRequest, SetAdrStatusRequest, WarningCode,
    WriteResponse,
};

use crate::context::Global;
use crate::editor::{self, Draft};
use crate::output::{self, Usage, report};

const ADR_TEMPLATE: &str = "## Context\n\n\n## Decision\n\n\n## Consequences\n";
const TITLE_LINE: &str = "# ";

#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Create a Doc or an ADR, composed in $EDITOR
    New(New),
    /// Revise a Document's body in $EDITOR
    Edit(Target),
    /// Append a Journal Entry
    Journal(Journal),
    /// Change an ADR
    #[command(subcommand)]
    Adr(Adr),
    /// Record that a Document still holds for the files it references
    Repin(Target),
    /// Hide a Doc, a proposed ADR or a Journal
    Remove(Remove),
    /// Bring back a removed Document
    Restore(Restore),
    /// Destroy the content of one Revision or Journal Entry, which cannot be undone
    ///
    /// The Change Log keeps who wrote it and that it was erased. Titles, Slugs, tags and
    /// reasons stay in the log, and copies outside mcp-docs, such as bucket versioning,
    /// backups and exports, are not reached.
    Erase(Erase),
}

#[derive(Debug, clap::Args)]
pub struct Erase {
    /// kind/slug, or an id
    #[arg(value_name = "SLUG")]
    document: String,
    /// The Revision or Journal Entry, as `history` lists it
    #[arg(long)]
    revision: String,
    /// One line, kept in the history; do not repeat what is being destroyed
    #[arg(long)]
    reason: Option<String>,
    /// Do not ask first. Needed when not run in a terminal
    #[arg(long)]
    yes: bool,
}

#[derive(Debug, clap::Args)]
pub struct Target {
    /// kind/slug, such as adr/use-postgres, or an id
    #[arg(value_name = "SLUG")]
    document: String,
}

#[derive(Debug, clap::Args)]
pub struct New {
    /// doc or adr
    kind: Kind,
    /// Without it, the first line of the text must be `# Title`
    #[arg(long)]
    title: Option<String>,
    /// Made from the title unless given
    #[arg(long)]
    slug: Option<String>,
    /// Repeatable
    #[arg(long = "tag", value_name = "TAG")]
    tags: Vec<String>,
    /// ADRs only: the older ADR this one replaces
    #[arg(long, value_name = "SLUG")]
    supersedes: Option<String>,
    /// Take the body from a file, or from stdin for `-`, instead of $EDITOR. Stdin is also
    /// read when it is not a terminal
    #[arg(long, value_name = "FILE")]
    body_file: Option<PathBuf>,
}

#[derive(Debug, clap::Args)]
pub struct Journal {
    /// The Entry; without it, stdin, or $EDITOR in a terminal
    text: Vec<String>,
    /// A topic such as release, instead of the current branch's Journal
    #[arg(long)]
    journal: Option<String>,
    /// Repeatable
    #[arg(long = "tag", value_name = "TAG")]
    tags: Vec<String>,
    /// The Entry this one corrects
    #[arg(long, value_name = "ENTRY")]
    corrects: Option<String>,
}

#[derive(Debug, clap::Subcommand)]
pub enum Adr {
    /// Accept, reject or deprecate an ADR
    Status {
        /// adr/slug, or an id
        #[arg(value_name = "SLUG")]
        document: String,
        /// accepted, rejected or deprecated
        status: AdrStatus,
    },
}

#[derive(Debug, clap::Args)]
pub struct Remove {
    /// kind/slug, or an id
    #[arg(value_name = "SLUG")]
    document: String,
    /// One line, kept in the history
    #[arg(long)]
    reason: String,
}

#[derive(Debug, clap::Args)]
pub struct Restore {
    /// The removed Document's id, or the kind/slug it had
    #[arg(value_name = "SLUG")]
    document: String,
    /// A new Slug, needed when its own has been taken since
    #[arg(long)]
    slug: Option<String>,
}

pub async fn run(global: &Global, command: Command) -> anyhow::Result<()> {
    let engine = global.engine()?;
    let written = match command {
        Command::New(new) => create(&engine, new).await?,
        Command::Edit(target) => edit(&engine, target.document).await?,
        Command::Journal(journal) => append(&engine, journal).await?,
        Command::Adr(Adr::Status { document, status }) => {
            let base = current(&engine, document).await?;
            let request = SetAdrStatusRequest {
                repo_path: None,
                document: base.id.to_string(),
                base_revision: base.current_revision.to_string(),
                status,
            };
            engine.set_adr_status(&[], request).await?
        }
        Command::Repin(target) => {
            let base = current(&engine, target.document).await?;
            let request = RepinRequest {
                repo_path: None,
                document: base.id.to_string(),
                base_revision: base.current_revision.to_string(),
            };
            engine.repin(&[], request).await?
        }
        Command::Remove(remove) => {
            let base = current(&engine, remove.document).await?;
            let request = RemoveRequest {
                repo_path: None,
                document: base.id.to_string(),
                base_revision: base.current_revision.to_string(),
                reason: remove.reason,
            };
            engine.remove(&[], request).await?
        }
        Command::Restore(restore) => {
            let request = RestoreRequest {
                repo_path: None,
                document: restore.document,
                slug: restore.slug,
            };
            engine.restore(&[], request).await?
        }
        Command::Erase(args) => erase(&engine, args).await?,
    };
    report(global, &written)
}

async fn erase(engine: &Engine, args: Erase) -> anyhow::Result<WriteResponse> {
    let interactive = io::stdin().is_terminal() && io::stderr().is_terminal();
    if !args.yes && !interactive {
        bail!(Usage(
            "erasing cannot be undone, and there is no terminal to confirm it in. Pass --yes"
                .to_owned()
        ));
    }
    let request = EraseRequest {
        repo_path: None,
        document: args.document,
        revision: args.revision,
        reason: args.reason,
    };
    if !args.yes {
        let found = engine.read_to_erase(&[], &request).await?;
        relay(&found);
        confirm(&found)?;
    }
    Ok(engine.erase(&[], request).await?)
}

fn confirm(found: &ReadResponse) -> anyhow::Result<()> {
    eprintln!(
        "Revision {} of {} ({:?}), written by {} at {:.0}.",
        found.revision, found.document, found.title, found.envelope.author.name, found.envelope.at
    );
    match &found.erased {
        Some(erased) => eprintln!(
            "It was erased in Change Log entry {}; this makes sure nothing of it is left.",
            erased.seq
        ),
        None => eprintln!("Its content will be destroyed for good."),
    }
    eprint!("Erase it? [y/N]: ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if matches!(answer.trim(), "y" | "Y" | "yes") {
        Ok(())
    } else {
        bail!("aborted: nothing was erased")
    }
}

fn naming(document: String) -> ReadRequest {
    ReadRequest {
        document,
        ..ReadRequest::default()
    }
}

/// Passes on what a read that precedes a write had to say. Staleness is left to the write's
/// own answer, which judges what it leaves behind.
fn relay(reading: &ReadResponse) {
    let warnings: Vec<_> = reading
        .meta
        .warnings
        .iter()
        .filter(|warning| warning.code != WarningCode::Stale)
        .cloned()
        .collect();
    output::warn(&warnings);
}

/// The Document as it is now, whose Revision a change is then based on.
async fn current(engine: &Engine, document: String) -> anyhow::Result<ReadResponse> {
    let reading = engine.read(&[], naming(document)).await?;
    relay(&reading);
    Ok(reading)
}

/// Text given other than through the editor.
fn piped(file: Option<&Path>) -> anyhow::Result<String> {
    match file {
        Some(path) if path != Path::new("-") => {
            std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))
        }
        _ => io::read_to_string(io::stdin()).context("cannot read stdin"),
    }
}

/// Splits a leading `# Title` line from the body under it.
fn split_title(text: &str) -> Option<(String, String)> {
    let text = text.trim_start();
    let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
    let title = first.strip_prefix(TITLE_LINE)?.trim();
    (!title.is_empty()).then(|| {
        (
            title.to_owned(),
            rest.trim_start_matches(['\r', '\n']).to_owned(),
        )
    })
}

async fn create(engine: &Engine, new: New) -> anyhow::Result<WriteResponse> {
    if new.kind == Kind::Journal {
        bail!(Usage(
            "a Journal is not created by hand; `mcp-docs journal --journal <topic>` appends to \
             one, creating it"
                .to_owned()
        ));
    }
    let (text, draft) = if new.body_file.is_some() || !io::stdin().is_terminal() {
        let text = piped(new.body_file.as_deref())?;
        if text.trim().is_empty() {
            bail!("aborted: the body is empty, so nothing was written");
        }
        (text, None)
    } else {
        let sections = if new.kind == Kind::Adr {
            ADR_TEMPLATE
        } else {
            ""
        };
        let template = match new.title {
            Some(_) => sections.to_owned(),
            None => format!("{TITLE_LINE}\n\n{sections}"),
        };
        let draft = editor::compose(&template)?;
        (draft.text.clone(), Some(draft))
    };
    let (title, body) = match new.title {
        Some(title) => (title, text),
        None => match split_title(&text) {
            Some(split) => split,
            None => {
                let missing = "there is no title: give --title, or start the text with a \
                               `# Title` line";
                return Err(match draft {
                    Some(draft) => draft.keep(anyhow::anyhow!(missing)),
                    None => Usage(missing.to_owned()).into(),
                });
            }
        },
    };
    let request = CreateRequest {
        repo_path: None,
        kind: new.kind,
        title,
        slug: new.slug,
        tags: new.tags,
        body,
        status: None,
        supersedes: new.supersedes,
    };
    kept(draft, engine.create(&[], request).await)
}

async fn edit(engine: &Engine, document: String) -> anyhow::Result<WriteResponse> {
    let base = engine.read_to_revise(&[], naming(document)).await?;
    relay(&base);
    let draft = editor::compose(&base.body)?;
    // Named by id, so that a rename made meanwhile is reported as the conflict it is.
    let request = ReviseRequest {
        document: base.id.to_string(),
        base_revision: base.current_revision.to_string(),
        body: Some(draft.text.clone()),
        ..ReviseRequest::default()
    };
    kept(Some(draft), engine.revise(&[], request).await)
}

async fn append(engine: &Engine, journal: Journal) -> anyhow::Result<WriteResponse> {
    let (body, draft) = if !journal.text.is_empty() {
        (journal.text.join(" "), None)
    } else if io::stdin().is_terminal() {
        let draft = editor::compose("")?;
        (draft.text.clone(), Some(draft))
    } else {
        (piped(None)?, None)
    };
    if body.trim().is_empty() {
        bail!("aborted: the Entry is empty, so nothing was written");
    }
    let request = AppendJournalRequest {
        repo_path: None,
        journal: journal.journal,
        body,
        tags: journal.tags,
        corrects: journal.corrects,
    };
    kept(draft, engine.append_journal(&[], request).await)
}

/// A write of composed text: whatever stopped it, the text is kept.
fn kept<T, E: Into<anyhow::Error>>(
    draft: Option<Draft>,
    written: Result<T, E>,
) -> anyhow::Result<T> {
    written.map_err(|error| match draft {
        Some(draft) => draft.keep(error.into()),
        None => error.into(),
    })
}
