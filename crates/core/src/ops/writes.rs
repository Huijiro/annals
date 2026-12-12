//! The operations that commit to a Project.

use std::path::PathBuf;

use super::engine::{Engine, Session};
use super::queries::{find, find_removed, name_of, parse_revision, parse_target};
use super::staleness::{Judged, stale_warning};
use super::types::{
    AppendJournalRequest, CreateRequest, EraseRequest, ReadResponse, RemoveRequest, RepinRequest,
    RestoreRequest, ReviseRequest, SetAdrStatusRequest, Warning, WarningCode, WriteResponse,
};
use super::{OpsError, Result, edit};
use crate::change::Change;
use crate::document::{DocRef, Kind, Slug, slugify};
use crate::project::{
    Committed, NewDocument, NewEntry, Project, ProjectError, Revise, Warning as CommitWarning,
    WriteContext,
};
use crate::state::ProjectState;
use crate::store::RevId;

fn parse_slug(text: &str) -> Result<Slug> {
    Slug::new(text).map_err(|error| OpsError::InvalidInput(error.to_string()))
}

/// A Journal may be named by its topic alone.
fn parse_journal(text: &str) -> Result<DocRef> {
    match Slug::new(text) {
        Ok(topic) if parse_target(text).is_err() => Ok(DocRef::Slug(Kind::Journal, topic)),
        _ => parse_target(text),
    }
}

/// Syncs for a write that has to look at the Project first. Unlike a read, it cannot make do
/// with a halted log.
async fn current(project: &Project, target: &DocRef) -> Result<ProjectState> {
    project.sync().await?;
    let state = project.state().await;
    find(&state, target, false)?;
    Ok(state)
}

pub(super) fn commit_warning_code(warning: &CommitWarning) -> WarningCode {
    match warning {
        CommitWarning::Checkpoint(_) => WarningCode::CheckpointNotWritten,
        CommitWarning::CurrentView(_) => WarningCode::CurrentViewNotUpdated,
        CommitWarning::UnusableCheckpoint { .. } => WarningCode::UnusableCheckpoint,
        CommitWarning::AlreadyErased(_) => WarningCode::AlreadyErased,
    }
}

impl Engine {
    pub(super) async fn writer(
        &self,
        roots: &[PathBuf],
        repo_path: Option<&str>,
    ) -> Result<(Session, WriteContext)> {
        if self.read_only() {
            return Err(OpsError::ReadOnly);
        }
        let session = self.session(roots, repo_path).await?;
        let repo = session.repo.clone();
        let context = tokio::task::spawn_blocking(move || WriteContext::from_repo(repo)).await??;
        Ok((session, context))
    }

    /// Describes what a commit did, after bringing the Index up to it. The commit stands
    /// whatever fails from here on.
    async fn committed(
        &self,
        mut session: Session,
        result: std::result::Result<Committed, ProjectError>,
    ) -> Result<WriteResponse> {
        let committed = match result {
            Ok(committed) => committed,
            Err(error) => {
                // A refusal means others have written; the retry must see what they did.
                session.handle.forget_sync().await;
                let state = session.handle.project.state().await;
                return Err(OpsError::from_project(error, &state));
            }
        };
        for warning in &committed.warnings {
            session.warn(Warning::new(
                commit_warning_code(warning),
                warning.to_string(),
            ));
        }
        let index_failure = match session.catch_up(true).await {
            Ok(caught_up) => caught_up.index_error.map(|error| error.to_string()),
            Err(error) => Some(error.to_string()),
        };
        if let Some(failure) = index_failure {
            session.warn(Warning::new(
                WarningCode::IndexNotUpdated,
                format!("the change is committed, but search does not show it yet: {failure}"),
            ));
        }
        let state = session.handle.project.state().await;
        let document = committed
            .entry
            .change
            .doc()
            .and_then(|doc| state.document(doc))
            .ok_or_else(|| OpsError::NotFound {
                what: format!("the Document of Change Log entry {}", committed.entry.seq),
            })?;
        let name = name_of(document);
        let references = match Judged::new(&session.repo, &document.pins).await {
            Ok(judged) => judged.references(&document.pins),
            Err(error) => {
                session.warn(Warning::new(
                    WarningCode::Stale,
                    format!(
                        "the change is committed, but its Repo References were not checked: {error}"
                    ),
                ));
                Vec::new()
            }
        };
        if let Some(warning) = stale_warning(
            document.kind,
            document.removed.is_some(),
            &name,
            &references,
        ) {
            session.warn(warning);
        }
        Ok(WriteResponse {
            meta: session.meta(state.head()),
            id: document.id,
            document: name,
            kind: document.kind,
            slug: document.slug.clone(),
            title: document.title.clone(),
            status: document.adr_status,
            removed: document.removed.is_some(),
            committed: committed.entry.seq,
            revision: committed.entry.change.revision(),
            erased: match committed.entry.change {
                Change::Erased { rev, .. } => Some(rev),
                _ => None,
            },
            current_revision: document.current,
            references,
        })
    }

    pub async fn create(&self, roots: &[PathBuf], request: CreateRequest) -> Result<WriteResponse> {
        let slug = match &request.slug {
            Some(slug) => parse_slug(slug)?,
            None => slugify(&request.title).ok_or_else(|| {
                OpsError::InvalidInput(format!(
                    "no Slug can be made from the title {:?}. Give a slug",
                    request.title
                ))
            })?,
        };
        let supersedes = request
            .supersedes
            .as_deref()
            .map(parse_target)
            .transpose()?;
        let (session, context) = self.writer(roots, request.repo_path.as_deref()).await?;
        let handle = session.handle.clone();
        let _writing = handle.writes.lock().await;
        let result = handle
            .project
            .create(
                &context,
                NewDocument {
                    kind: request.kind,
                    slug,
                    title: request.title,
                    tags: request.tags,
                    body: request.body,
                    adr_status: request.status,
                    supersedes,
                },
            )
            .await;
        self.committed(session, result).await
    }

    pub async fn revise(&self, roots: &[PathBuf], request: ReviseRequest) -> Result<WriteResponse> {
        let target = parse_target(&request.document)?;
        let base = parse_revision("base_revision", &request.base_revision)?;
        if request.body.is_some() && !request.edits.is_empty() {
            return Err(OpsError::InvalidInput(
                "give either body or edits, not both".to_owned(),
            ));
        }
        if request.body.is_none()
            && request.edits.is_empty()
            && request.title.is_none()
            && request.tags.is_none()
            && request.slug.is_none()
        {
            return Err(OpsError::InvalidInput(
                "there is nothing to change. Give body, edits, title, tags or slug".to_owned(),
            ));
        }
        let slug = request.slug.as_deref().map(parse_slug).transpose()?;
        let (session, context) = self.writer(roots, request.repo_path.as_deref()).await?;
        let handle = session.handle.clone();
        let _writing = handle.writes.lock().await;
        let state = current(&handle.project, &target).await?;
        let document = find(&state, &target, false)?;
        // Checked before the edits, so that a stale base is reported as a conflict rather
        // than as an edit that no longer matches.
        state
            .validate(&Change::Revise {
                doc: document.id,
                rev: RevId::generate(),
                base,
                slug: slug.clone(),
                title: request.title.clone(),
                tags: request.tags.clone(),
            })
            .map_err(|rejection| OpsError::from_project(rejection.into(), &state))?;
        let id = DocRef::Id(document.id);
        let body = match request.body {
            Some(body) => body,
            None => {
                let reading = handle.project.read_synced(&id, Some(base), None).await?;
                edit::apply(&reading.body, &request.edits)?
            }
        };
        let result = handle
            .project
            .revise(
                &context,
                &id,
                Revise {
                    base,
                    body,
                    slug,
                    title: request.title,
                    tags: request.tags,
                },
            )
            .await;
        self.committed(session, result).await
    }

    pub async fn append_journal(
        &self,
        roots: &[PathBuf],
        request: AppendJournalRequest,
    ) -> Result<WriteResponse> {
        if request.body.trim().is_empty() {
            return Err(OpsError::InvalidInput(
                "the body is blank. Say what happened".to_owned(),
            ));
        }
        let journal = request.journal.as_deref().map(parse_journal).transpose()?;
        let corrects = request
            .corrects
            .as_deref()
            .map(|entry| parse_revision("corrects", entry))
            .transpose()?;
        let (session, context) = self.writer(roots, request.repo_path.as_deref()).await?;
        let handle = session.handle.clone();
        let _writing = handle.writes.lock().await;
        let result = handle
            .project
            .append_journal(
                &context,
                NewEntry {
                    journal,
                    body: request.body,
                    tags: request.tags,
                    corrects,
                },
            )
            .await;
        self.committed(session, result).await
    }

    pub async fn set_adr_status(
        &self,
        roots: &[PathBuf],
        request: SetAdrStatusRequest,
    ) -> Result<WriteResponse> {
        let target = parse_target(&request.document)?;
        let base = parse_revision("base_revision", &request.base_revision)?;
        let (session, context) = self.writer(roots, request.repo_path.as_deref()).await?;
        let handle = session.handle.clone();
        let _writing = handle.writes.lock().await;
        let result = handle
            .project
            .set_adr_status(&context, &target, base, request.status)
            .await;
        self.committed(session, result).await
    }

    pub async fn repin(&self, roots: &[PathBuf], request: RepinRequest) -> Result<WriteResponse> {
        let target = parse_target(&request.document)?;
        let base = parse_revision("base_revision", &request.base_revision)?;
        let (session, context) = self.writer(roots, request.repo_path.as_deref()).await?;
        let handle = session.handle.clone();
        let _writing = handle.writes.lock().await;
        let result = handle.project.repin(&context, &target, base).await;
        self.committed(session, result).await
    }

    pub async fn remove(&self, roots: &[PathBuf], request: RemoveRequest) -> Result<WriteResponse> {
        let target = parse_target(&request.document)?;
        let base = parse_revision("base_revision", &request.base_revision)?;
        let (session, context) = self.writer(roots, request.repo_path.as_deref()).await?;
        let handle = session.handle.clone();
        let _writing = handle.writes.lock().await;
        let result = handle
            .project
            .remove(&context, &target, base, &request.reason)
            .await;
        self.committed(session, result).await
    }

    pub async fn restore(
        &self,
        roots: &[PathBuf],
        request: RestoreRequest,
    ) -> Result<WriteResponse> {
        let target = parse_target(&request.document)?;
        let slug = request.slug.as_deref().map(parse_slug).transpose()?;
        let (session, context) = self.writer(roots, request.repo_path.as_deref()).await?;
        let handle = session.handle.clone();
        let _writing = handle.writes.lock().await;
        handle.project.sync().await?;
        let doc = find_removed(&handle.project.state().await, &target)?.id;
        let result = handle.project.restore(&context, doc, slug).await;
        self.committed(session, result).await
    }

    /// The Revision an [`Engine::erase`] would destroy, so that a human can be asked about it,
    /// after checking that it may be.
    pub async fn read_to_erase(
        &self,
        roots: &[PathBuf],
        request: &EraseRequest,
    ) -> Result<ReadResponse> {
        if self.read_only() {
            return Err(OpsError::ReadOnly);
        }
        let target = parse_target(&request.document)?;
        let rev = parse_revision("revision", &request.revision)?;
        let mut session = self.session(roots, request.repo_path.as_deref()).await?;
        session.catch_up_to_read(true).await?;
        let state = session.handle.project.state().await;
        let document = find(&state, &target, true)?;
        // Erasing again is allowed, to finish an erasure.
        if document.erased(rev).is_none() {
            state
                .validate(&Change::Erased {
                    doc: document.id,
                    rev,
                    reason: request.reason.clone(),
                })
                .map_err(|rejection| OpsError::from_project(rejection.into(), &state))?;
        }
        let reading = session
            .handle
            .project
            .read_synced(&DocRef::Id(document.id), Some(rev), Some(&session.repo))
            .await?;
        Ok(session.read_response(reading))
    }

    /// Destroys one Revision's content. Only the CLI offers it (ADR 0008).
    pub async fn erase(&self, roots: &[PathBuf], request: EraseRequest) -> Result<WriteResponse> {
        let target = parse_target(&request.document)?;
        let rev = parse_revision("revision", &request.revision)?;
        let (session, context) = self.writer(roots, request.repo_path.as_deref()).await?;
        let handle = session.handle.clone();
        let _writing = handle.writes.lock().await;
        handle.project.sync().await?;
        let doc = find(&handle.project.state().await, &target, true)?.id;
        let result = handle
            .project
            .erase(&context, &DocRef::Id(doc), rev, request.reason.as_deref())
            .await;
        self.committed(session, result).await
    }
}
