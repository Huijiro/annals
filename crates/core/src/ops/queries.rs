//! `search`, `read`, `history` and the Document resources.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use annals_git::Repo;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde::Serialize;
use ulid::Ulid;

use super::engine::{Engine, Session};
use super::staleness::{Judged, is_stale, stale_warning, tracks_staleness};
use super::types::{
    Erasure, Export, ExportFile, ExportRequest, FrontmatterOutput, HistoryItem, HistoryRequest,
    HistoryResponse, IndexRequest, IndexState, LogItem, LogRequest, LogResponse, Operation,
    ReadRequest, ReadResponse, ReferenceOutput, SearchRequest, SearchResponse, SearchRow, Warning,
    WarningCode,
};
use super::{OpsError, Result};
use crate::change::Change;
use crate::document::{DocRef, Kind};
use crate::index::SearchQuery;
use crate::project::{Frontmatter, Reading};
use crate::reference::RepoRef;
use crate::revision::Revision;
use crate::state::{Document, ProjectState};
use crate::store::{DocId, Entry, RevId, Seq};

pub const RESOURCE_SCHEME: &str = "annals://";

const SEARCH_LIMIT: u32 = 20;
const SEARCH_LIMIT_MAX: u32 = 100;
const HISTORY_LIMIT: u32 = 50;
const HISTORY_LIMIT_MAX: u32 = 200;
const LOG_LIMIT: u32 = 20;
const LOG_LIMIT_MAX: u32 = 1000;
/// A Journal resource shows this many of its latest Entries.
const RESOURCE_ENTRIES: usize = 50;

/// A Document as an MCP resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DocumentResource {
    pub uri: String,
    /// kind/slug.
    pub name: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResourceList {
    pub resources: Vec<DocumentResource>,
}

pub(super) fn name_of(document: &Document) -> String {
    format!("{}/{}", document.kind, document.slug)
}

pub(super) fn parse_target(text: &str) -> Result<DocRef> {
    text.parse()
        .map_err(|error: crate::document::NameError| OpsError::InvalidInput(error.to_string()))
}

pub(super) fn parse_revision(field: &str, text: &str) -> Result<RevId> {
    Ulid::from_string(text).map(RevId).map_err(|_| {
        OpsError::InvalidInput(format!(
            "{field} {text:?} is not a Revision id. Use `current_revision` from `read`, or one \
             listed by `history`"
        ))
    })
}

/// Finds a Document by id or Slug. Removed ones are only found when `include_removed` is set,
/// and a live Document holding a Slug wins over removed ones that had it.
pub(super) fn find<'a>(
    state: &'a ProjectState,
    target: &DocRef,
    include_removed: bool,
) -> Result<&'a Document> {
    let removed = |document: &Document, reason: &str| OpsError::Removed {
        document: name_of(document),
        id: document.id,
        reason: reason.to_owned(),
    };
    match state.resolve(target) {
        Ok(document) => match &document.removed {
            Some(reason) if !include_removed => Err(removed(document, reason)),
            _ => Ok(document),
        },
        Err(rejection) => {
            let DocRef::Slug(kind, slug) = target else {
                return Err(rejection.into());
            };
            // Removal frees the Slug, so removed Documents are found by looking at them all.
            let gone: Vec<&Document> = state
                .documents()
                .filter(|document| {
                    document.removed.is_some()
                        && document.kind == *kind
                        && (document.slug == *slug || document.aliases.contains(slug))
                })
                .collect();
            match gone.as_slice() {
                [] => Err(rejection.into()),
                [document] if include_removed => Ok(document),
                [.., document] if !include_removed => Err(removed(
                    document,
                    document.removed.as_deref().unwrap_or_default(),
                )),
                _ => Err(ambiguous(target, &gone)),
            }
        }
    }
}

/// The Document that restoring `target` is about. By Slug, that is the removed Document that
/// had it, even when a live one has taken it since, so that restoring says so.
pub(super) fn find_removed<'a>(state: &'a ProjectState, target: &DocRef) -> Result<&'a Document> {
    if let DocRef::Slug(kind, slug) = target {
        let gone: Vec<&Document> = state
            .documents()
            .filter(|document| {
                document.removed.is_some()
                    && document.kind == *kind
                    && document.slugs().any(|had| had == slug)
            })
            .collect();
        match gone.as_slice() {
            [] => {}
            [document] => return Ok(document),
            several => return Err(ambiguous(target, several)),
        }
    }
    find(state, target, true)
}

fn ambiguous(target: &DocRef, gone: &[&Document]) -> OpsError {
    OpsError::Ambiguous {
        document: target.to_string(),
        ids: gone
            .iter()
            .map(|document| document.id.to_string())
            .collect::<Vec<_>>()
            .join(", "),
    }
}

impl Session {
    /// Catches up for a request that reads from the Project itself, to which a failing
    /// Index is only worth a warning. Returns whether the catch-up was skipped as recent.
    pub(super) async fn catch_up_to_read(&mut self, force: bool) -> Result<bool> {
        let caught_up = self.catch_up(force).await?;
        if let Some(error) = caught_up.index_error {
            self.warn(super::types::Warning::new(
                WarningCode::IndexNotUpdated,
                format!("search is out of date, because the Index could not be updated: {error}"),
            ));
        }
        Ok(caught_up.skipped)
    }

    /// The Project's state with the Document in it. A name that a recent catch-up does not
    /// know may have been written since, so it is looked for again.
    pub(super) async fn locate(
        &mut self,
        target: &DocRef,
        include_removed: bool,
    ) -> Result<(ProjectState, Document)> {
        let skipped = self.catch_up_to_read(false).await?;
        let mut state = self.handle.project.state().await;
        if skipped && find(&state, target, include_removed).is_err() {
            self.catch_up_to_read(true).await?;
            state = self.handle.project.state().await;
        }
        let document = find(&state, target, include_removed)?.clone();
        Ok((state, document))
    }

    /// The Project's state, now or as of an earlier Change Log entry.
    async fn state_at(&mut self, as_of: Option<Seq>) -> Result<ProjectState> {
        let skipped = self.catch_up_to_read(false).await?;
        let mut state = self.handle.project.state().await;
        let Some(seq) = as_of else {
            return Ok(state);
        };
        if skipped && state.head() < Some(seq) {
            self.catch_up_to_read(true).await?;
            state = self.handle.project.state().await;
        }
        if seq < Seq::FIRST || state.head() < Some(seq) {
            return Err(OpsError::NotFound {
                what: format!("Change Log entry {seq}"),
            });
        }
        if state.head() == Some(seq) {
            return Ok(state);
        }
        Ok(self.handle.project.state_as_of(seq).await?)
    }

    pub(super) fn read_response(mut self, reading: Reading) -> ReadResponse {
        let references: Vec<ReferenceOutput> = reading
            .references
            .into_iter()
            .map(|reference| ReferenceOutput {
                path: reference.path,
                staleness: reference.staleness,
                pin: reference.pin,
            })
            .collect();
        let document = reading.document;
        let name = name_of(&document);
        if let Some(warning) = stale_warning(
            document.kind,
            document.removed.is_some(),
            &name,
            &references,
        ) {
            self.warn(warning);
        }
        ReadResponse {
            meta: self.meta(Some(reading.as_of)),
            id: document.id,
            document: name,
            kind: document.kind,
            slug: document.slug,
            aliases: document.aliases.into_iter().collect(),
            title: document.title,
            tags: document.tags,
            status: document.adr_status,
            superseded_by: reading.superseded_by,
            removed: document.removed,
            revision: reading.revision,
            current_revision: document.current,
            revisions: document.revisions.len(),
            frontmatter: match reading.frontmatter {
                Frontmatter::Document(frontmatter) => FrontmatterOutput::Document(frontmatter),
                Frontmatter::JournalEntry(frontmatter) => {
                    FrontmatterOutput::JournalEntry(frontmatter)
                }
            },
            body: reading.body,
            envelope: reading.envelope,
            references,
            erased: reading.erased.map(erasure),
        }
    }
}

impl Engine {
    pub async fn search(
        &self,
        roots: &[PathBuf],
        request: SearchRequest,
    ) -> Result<SearchResponse> {
        let limit = limit(request.limit, SEARCH_LIMIT, SEARCH_LIMIT_MAX)?;
        let since = request
            .since
            .as_deref()
            .map(|text| parse_time("since", text, false))
            .transpose()?;
        let until = request
            .until
            .as_deref()
            .map(|text| parse_time("until", text, true))
            .transpose()?;
        let mut session = self.session(roots, request.repo_path.as_deref()).await?;
        if let Some(error) = session.catch_up(false).await?.index_error {
            return Err(error.into());
        }
        let references_path = request
            .references_path
            .as_deref()
            .map(|path| repo_relative(&session.repo, path))
            .transpose()?;
        let state = session.handle.project.state().await;
        let only_docs = if request.stale_only {
            Some(stale_documents(&session.repo, &state, request.include_removed).await?)
        } else {
            None
        };
        let page = session
            .handle
            .index
            .search(&SearchQuery {
                text: request.query.filter(|query| !query.trim().is_empty()),
                kinds: request.kinds,
                adr_statuses: request.statuses,
                tags: request.tags,
                branch: request.branch,
                since,
                until,
                references_path,
                only_docs,
                include_superseded: request.include_superseded,
                include_removed: request.include_removed,
                limit,
                cursor: request.cursor,
            })
            .await?;
        if page.may_be_behind {
            session.may_be_behind();
        }
        if page.partial {
            session.warn(Warning::new(
                WarningCode::PartialMatch,
                "nothing holds every word of the query, so these hold only some of them, best \
                 match first"
                    .to_owned(),
            ));
        }
        let judged = Judged::new(&session.repo, page.hits.iter().flat_map(|hit| &hit.pins)).await?;
        let results = page
            .hits
            .into_iter()
            .map(|hit| {
                let document = format!("{}/{}", hit.kind, hit.slug);
                if let Some(warning) = stale_warning(
                    hit.kind,
                    hit.removed,
                    &document,
                    &judged.references(&hit.pins),
                ) {
                    session.warn(warning);
                }
                SearchRow {
                    id: hit.doc,
                    document,
                    kind: hit.kind,
                    slug: hit.slug,
                    title: hit.title,
                    status: hit.adr_status,
                    superseded: hit.superseded,
                    removed: hit.removed,
                    entry: hit.journal_entry,
                    branch: hit.branch,
                    at: hit.at,
                    tags: hit.tags,
                    snippet: hit.snippet,
                    staleness: judged.counts(&hit.pins),
                }
            })
            .collect();
        Ok(SearchResponse {
            meta: session.meta(page.as_of),
            results,
            next_cursor: page.next_cursor,
        })
    }

    pub async fn read(&self, roots: &[PathBuf], request: ReadRequest) -> Result<ReadResponse> {
        let target = parse_target(&request.document)?;
        let revision = request
            .revision
            .as_deref()
            .map(|text| parse_revision("revision", text))
            .transpose()?;
        let mut session = self.session(roots, request.repo_path.as_deref()).await?;
        let (_, found) = session.locate(&target, request.include_removed).await?;
        let reading = session
            .handle
            .project
            .read_synced(&DocRef::Id(found.id), revision, Some(&session.repo))
            .await?;
        Ok(session.read_response(reading))
    }

    /// `read` as the Project was once Change Log entry `as_of` was committed: the Slugs,
    /// metadata and current Revisions are the ones of then. Staleness is still judged
    /// against the files as they are now.
    pub async fn read_as_of(
        &self,
        roots: &[PathBuf],
        request: ReadRequest,
        as_of: Seq,
    ) -> Result<ReadResponse> {
        let target = parse_target(&request.document)?;
        let revision = request
            .revision
            .as_deref()
            .map(|text| parse_revision("revision", text))
            .transpose()?;
        let mut session = self.session(roots, request.repo_path.as_deref()).await?;
        let state = session.state_at(Some(as_of)).await?;
        let id = find(&state, &target, request.include_removed)?.id;
        let reading = session
            .handle
            .project
            .read_in(&state, &DocRef::Id(id), revision, Some(&session.repo))
            .await?;
        Ok(session.read_response(reading))
    }

    /// The current Revision of a Document that can be revised, so that a caller composing
    /// a new body learns that it cannot before doing the work.
    pub async fn read_to_revise(
        &self,
        roots: &[PathBuf],
        request: ReadRequest,
    ) -> Result<ReadResponse> {
        if self.read_only() {
            return Err(OpsError::ReadOnly);
        }
        let target = parse_target(&request.document)?;
        let mut session = self.session(roots, request.repo_path.as_deref()).await?;
        session.catch_up_to_read(true).await?;
        let state = session.handle.project.state().await;
        let document = find(&state, &target, false)?;
        state
            .validate(&Change::Revise {
                doc: document.id,
                rev: RevId::generate(),
                base: document.current,
                slug: None,
                title: None,
                tags: None,
            })
            .map_err(|rejection| OpsError::from_project(rejection.into(), &state))?;
        let reading = session
            .handle
            .project
            .read_synced(&DocRef::Id(document.id), None, Some(&session.repo))
            .await?;
        Ok(session.read_response(reading))
    }

    /// The latest entries of the Change Log, whatever Document they are about.
    pub async fn log(&self, roots: &[PathBuf], request: LogRequest) -> Result<LogResponse> {
        let limit = limit(request.limit, LOG_LIMIT, LOG_LIMIT_MAX)?;
        let before = parse_seq_cursor(request.cursor.as_deref(), "log")?;
        let mut session = self.session(roots, request.repo_path.as_deref()).await?;
        session.catch_up_to_read(false).await?;
        let state = session.handle.project.state().await;
        let head = state.head().map_or(0, |head| head.0);
        let newest = before.map_or(head, |before| head.min(before.0.saturating_sub(1)));
        let seqs: Vec<Seq> = (Seq::FIRST.0..=newest).rev().take(limit).map(Seq).collect();
        let next_cursor = seqs
            .last()
            .filter(|oldest| **oldest > Seq::FIRST)
            .map(ToString::to_string);
        let changes = session
            .handle
            .project
            .entries(&seqs)
            .await?
            .into_iter()
            .map(|entry| {
                let document = entry
                    .change
                    .doc()
                    .and_then(|id| state.document(id))
                    .ok_or_else(|| OpsError::NotFound {
                        what: format!("the Document of Change Log entry {}", entry.seq),
                    })?;
                Ok(LogItem {
                    id: document.id,
                    document: name_of(document),
                    change: history_item(entry, document),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(LogResponse {
            meta: session.meta(state.head()),
            changes,
            next_cursor,
        })
    }

    pub async fn export(&self, roots: &[PathBuf], request: ExportRequest) -> Result<Export> {
        let mut session = self.session(roots, request.repo_path.as_deref()).await?;
        let state = session.state_at(request.as_of).await?;
        let files = session
            .handle
            .project
            .view(&state)
            .await?
            .into_iter()
            .map(|(path, text)| ExportFile { path, text })
            .collect();
        Ok(Export {
            meta: session.meta(state.head()),
            files,
        })
    }

    /// How far the Index has come, without bringing it any further.
    pub async fn index_state(
        &self,
        roots: &[PathBuf],
        request: IndexRequest,
    ) -> Result<IndexState> {
        let mut session = self.session(roots, request.repo_path.as_deref()).await?;
        if let Some(halt) = session.handle.project.sync_readable().await? {
            session.halted(&halt);
        }
        index_state(session).await
    }

    /// Brings the Index up to the Change Log now, however recently it last was.
    pub async fn index_catch_up(
        &self,
        roots: &[PathBuf],
        request: IndexRequest,
    ) -> Result<IndexState> {
        let mut session = self.session(roots, request.repo_path.as_deref()).await?;
        if let Some(error) = session.catch_up(true).await?.index_error {
            return Err(error.into());
        }
        index_state(session).await
    }

    pub async fn history(
        &self,
        roots: &[PathBuf],
        request: HistoryRequest,
    ) -> Result<HistoryResponse> {
        let target = parse_target(&request.document)?;
        let limit = limit(request.limit, HISTORY_LIMIT, HISTORY_LIMIT_MAX)?;
        let before = parse_seq_cursor(request.cursor.as_deref(), "history")?;
        let mut session = self.session(roots, request.repo_path.as_deref()).await?;
        // Removal is part of a Document's history, so removed ones have one too.
        let (state, document) = session.locate(&target, true).await?;
        let mut older = document
            .entries
            .iter()
            .rev()
            .copied()
            .filter(|seq| before.is_none_or(|before| *seq < before));
        let seqs: Vec<Seq> = older.by_ref().take(limit).collect();
        let next_cursor = older
            .next()
            .and_then(|_| seqs.last())
            .map(ToString::to_string);
        let changes = session
            .handle
            .project
            .entries(&seqs)
            .await?
            .into_iter()
            .map(|entry| history_item(entry, &document))
            .collect();
        let name = name_of(&document);
        let judged = Judged::new(&session.repo, &document.pins).await?;
        if let Some(warning) = stale_warning(
            document.kind,
            document.removed.is_some(),
            &name,
            &judged.references(&document.pins),
        ) {
            session.warn(warning);
        }
        Ok(HistoryResponse {
            meta: session.meta(state.head()),
            id: document.id,
            document: name,
            current_revision: document.current,
            changes,
            next_cursor,
        })
    }

    /// The Documents of the Projects in the workspace.
    pub async fn resources(&self, roots: &[PathBuf]) -> Result<ResourceList> {
        let mut resources = Vec::new();
        for mut session in self.workspace(roots).await? {
            session.catch_up_to_read(false).await?;
            let project = session.handle.project.id().clone();
            let state = session.handle.project.state().await;
            resources.extend(
                state
                    .documents()
                    .filter(|document| document.removed.is_none())
                    .map(|document| {
                        let name = name_of(document);
                        DocumentResource {
                            uri: format!("{RESOURCE_SCHEME}{project}/{name}"),
                            title: document.title.clone(),
                            name,
                        }
                    }),
            );
        }
        Ok(ResourceList { resources })
    }

    /// A resource's Markdown: the Document's latest Revision, or a Journal's latest Entries.
    pub async fn read_resource(&self, roots: &[PathBuf], uri: &str) -> Result<String> {
        let invalid = || {
            OpsError::InvalidInput(format!(
                "{uri:?} is not a Document resource. Use {RESOURCE_SCHEME}<project>/<kind>/<slug>"
            ))
        };
        let mut parts = uri
            .strip_prefix(RESOURCE_SCHEME)
            .ok_or_else(invalid)?
            .rsplitn(3, '/');
        let (Some(slug), Some(kind), Some(project)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(invalid());
        };
        let target = parse_target(&format!("{kind}/{slug}"))?;
        let mut session = self
            .workspace(roots)
            .await?
            .into_iter()
            .find(|session| session.handle.project.id().as_str() == project)
            .ok_or_else(|| OpsError::NotFound {
                what: format!("Project {project} in this workspace"),
            })?;
        let (_, document) = session.locate(&target, false).await?;
        let handle = session.handle.clone();
        let mut text = if document.kind == Kind::Journal {
            let skipped = document.revisions.len().saturating_sub(RESOURCE_ENTRIES);
            let mut text = format!("# {}\n\n", document.title);
            if skipped > 0 {
                text.push_str(&format!(
                    "{skipped} earlier Entries are not shown; `history` lists them.\n\n"
                ));
            }
            for record in &document.revisions[skipped..] {
                let entry = handle
                    .project
                    .read_synced(&DocRef::Id(document.id), Some(record.rev), None)
                    .await?;
                text.push_str(&format!(
                    "## {:.0} · {}\n\n{}\n\n",
                    entry.envelope.at,
                    record.rev,
                    shown(&entry)
                ));
            }
            text
        } else {
            let reading = handle
                .project
                .read_synced(&DocRef::Id(document.id), None, None)
                .await?;
            Revision {
                frontmatter: document.frontmatter(),
                body: if reading.erased.is_some() {
                    format!("{}\n", shown(&reading))
                } else {
                    reading.body
                },
            }
            .to_markdown()
            .map_err(|error| OpsError::from(crate::project::ProjectError::from(error)))?
        };
        for warning in session.meta(None).warnings {
            text.push_str(&format!("\n> Warning: {}\n", warning.message));
        }
        Ok(text)
    }

    /// One session for each distinct Project among the workspace roots, or the server's own
    /// directory's when there are none.
    async fn workspace(&self, roots: &[PathBuf]) -> Result<Vec<Session>> {
        let mut sessions: Vec<Session> = Vec::new();
        for root in roots {
            match self.session(std::slice::from_ref(root), None).await {
                Ok(session) => {
                    if !sessions
                        .iter()
                        .any(|seen| Arc::ptr_eq(&seen.handle, &session.handle))
                    {
                        sessions.push(session);
                    }
                }
                Err(OpsError::NotARepository { .. }) => {}
                Err(error) => return Err(error),
            }
        }
        if sessions.is_empty() {
            sessions.push(self.session(&[], None).await?);
        }
        Ok(sessions)
    }
}

/// Documents with a Repo Reference whose current Pin is stale. Journals never count.
pub(super) async fn stale_documents(
    repo: &Repo,
    state: &ProjectState,
    include_removed: bool,
) -> Result<Vec<DocId>> {
    let candidates = || {
        state
            .documents()
            .filter(move |document| include_removed || document.removed.is_none())
            .filter(|document| tracks_staleness(document.kind))
    };
    let judged = Judged::new(repo, candidates().flat_map(|document| &document.pins)).await?;
    Ok(candidates()
        .filter(|document| document.pins.iter().any(|pin| is_stale(&judged.of(pin))))
        .map(|document| document.id)
        .collect())
}

async fn index_state(session: Session) -> Result<IndexState> {
    let head = session.handle.project.state().await.head();
    // Only what every page says is wanted: the entry the Index is as of.
    let page = session
        .handle
        .index
        .search(&SearchQuery {
            include_superseded: true,
            include_removed: true,
            limit: 1,
            ..SearchQuery::default()
        })
        .await?;
    Ok(IndexState {
        may_be_behind: page.may_be_behind || page.as_of < head,
        meta: session.meta(page.as_of),
        head,
    })
}

/// A cursor of a listing of Change Log entries, newest first: the last one shown.
fn parse_seq_cursor(cursor: Option<&str>, listing: &str) -> Result<Option<Seq>> {
    cursor
        .map(|cursor| {
            cursor.parse().map(Seq).map_err(|_| {
                OpsError::InvalidInput(format!(
                    "{cursor:?} is not a cursor of this {listing}. Pass `next_cursor` unchanged"
                ))
            })
        })
        .transpose()
}

/// A Revision's body, or that there is none any more.
fn shown(reading: &Reading) -> String {
    match &reading.erased {
        Some(entry) => format!("*Erased in Change Log entry {}.*", entry.seq),
        None => reading.body.trim_end().to_owned(),
    }
}

/// What the entry that erased a Revision says about it.
fn erasure(entry: Entry) -> Erasure {
    Erasure {
        seq: entry.seq,
        reason: match entry.change {
            Change::Erased { reason, .. } => reason,
            _ => None,
        },
        by: entry.envelope.author,
        at: entry.envelope.at,
    }
}

fn history_item(entry: Entry, document: &Document) -> HistoryItem {
    let (operation, detail) = describe(&entry.change);
    let committed = entry.change.revision();
    HistoryItem {
        seq: entry.seq,
        operation,
        revision: match &entry.change {
            Change::Erased { rev, .. } => Some(*rev),
            _ => committed,
        },
        detail,
        erased: committed.and_then(|rev| document.erased(rev)),
        envelope: entry.envelope,
    }
}

fn describe(change: &Change) -> (Operation, Option<String>) {
    match change {
        Change::Create { slug, .. } => (Operation::Create, Some(format!("as {slug}"))),
        Change::Revise {
            slug, title, tags, ..
        } => {
            let changed: Vec<String> = [
                slug.as_ref().map(|slug| format!("Slug to {slug}")),
                title.as_ref().map(|title| format!("title to {title:?}")),
                tags.as_ref().map(|tags| format!("tags to {tags:?}")),
            ]
            .into_iter()
            .flatten()
            .collect();
            let detail = (!changed.is_empty()).then(|| changed.join(", "));
            (Operation::Revise, detail)
        }
        Change::AppendJournal { corrects, .. } => (
            Operation::AppendJournal,
            corrects.map(|entry| format!("corrects {entry}")),
        ),
        Change::SetAdrStatus { status, .. } => {
            (Operation::SetAdrStatus, Some(format!("to {status}")))
        }
        Change::Repin { .. } => (Operation::Repin, None),
        Change::Remove { reason, .. } => (Operation::Remove, Some(reason.clone())),
        Change::Restore { slug, .. } => (
            Operation::Restore,
            slug.as_ref().map(|slug| format!("as {slug}")),
        ),
        Change::Erased { reason, .. } => (Operation::Erased, reason.clone()),
        Change::Moved { to } => (Operation::Moved, Some(format!("to Store {to}"))),
    }
}

fn limit(given: Option<u32>, default: u32, max: u32) -> Result<usize> {
    let limit = given.unwrap_or(default);
    match usize::try_from(limit) {
        Ok(size) if (1..=max).contains(&limit) => Ok(size),
        _ => Err(OpsError::InvalidInput(format!(
            "limit {limit} is out of range. Use 1 to {max}"
        ))),
    }
}

/// An RFC 3339 time, or a UTC date taken at its start, or at its end for `until`.
fn parse_time(field: &str, text: &str, end_of_day: bool) -> Result<Timestamp> {
    if let Ok(at) = text.parse::<Timestamp>() {
        return Ok(at);
    }
    let day = || -> Option<Timestamp> {
        let date: Date = text.parse().ok()?;
        let time = if end_of_day {
            date.at(23, 59, 59, 999_999_999)
        } else {
            date.at(0, 0, 0, 0)
        };
        TimeZone::UTC.to_timestamp(time).ok()
    };
    day().ok_or_else(|| {
        OpsError::InvalidInput(format!(
            "{field} {text:?} is not a time. Use a date such as 2026-12-05, or an RFC 3339 time"
        ))
    })
}

/// A path as Repo References spell it, from whatever form the caller has it in.
fn repo_relative(repo: &Repo, text: &str) -> Result<String> {
    let invalid = |why: &str| {
        OpsError::InvalidInput(format!(
            "references_path {text:?} {why}. Use a path relative to the repository root"
        ))
    };
    let path = text.strip_prefix("repo:").unwrap_or(text);
    let path = match Path::new(path).strip_prefix(repo.root()) {
        Ok(inside) => inside
            .to_str()
            .filter(|inside| !inside.is_empty())
            .unwrap_or("."),
        Err(_) => path,
    };
    match RepoRef::parse(&format!("repo:{path}")) {
        Some(Ok(reference)) => Ok(reference.path),
        Some(Err(error)) => Err(invalid(error.reason)),
        None => Err(invalid("is not a path")),
    }
}
