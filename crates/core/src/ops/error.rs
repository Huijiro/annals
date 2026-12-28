//! Every way an operation fails, each with a next step (spec §9).

use std::path::PathBuf;

use annals_git::GitError;

use super::config::{ConfigError, PROJECT_CONFIG};
use crate::index::IndexError;
use crate::project::ProjectError;
use crate::state::{ProjectState, Rejection};
use crate::store::{DocId, RevId, StoreError};

#[derive(Debug, thiserror::Error)]
pub enum OpsError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(
        "{} is not inside a git worktree. Pass repo_path with a directory inside the repository",
        path.display()
    )]
    NotARepository { path: PathBuf },
    #[error(
        "cannot tell which Project this repository is: it has no {PROJECT_CONFIG} and no usable \
         git remote, and the Store {store:?} is shared by several Projects. Run `annals setup`, \
         or commit {PROJECT_CONFIG} with `project = \"<id>\"`"
    )]
    UnresolvedProject { store: String },
    #[error(
        "{PROJECT_CONFIG} says the Project {project:?} needs a shared Store, and this machine's \
         User Config names none for it. Ask whoever set it up where the Store is, then run \
         `annals store add <name> --project {project}`"
    )]
    StoreRequired { project: String },
    #[error(
        "the directory name {name:?} cannot name a Project. Add {PROJECT_CONFIG} with \
         `project = \"<id>\"`"
    )]
    UnnameableDirectory { name: String },
    #[error(
        "the Project id {project:?} is already taken in the Store at {url} by another \
         repository. Choose another with `annals setup --project <id>`, or, if this repository \
         is that Project, commit {PROJECT_CONFIG} with `project = \"{project}\"` yourself"
    )]
    ProjectTaken { project: String, url: String },
    #[error(
        "the User Config records no store_id for the Store at {url}, so its Index cannot be \
         found without reading the Store. Add the Store with `annals store add`"
    )]
    NoStoreId { url: String },
    #[error(
        "the User Config names the Store {name:?} but does not define it. Add [stores.{name}] with \
         a url, or fix the name"
    )]
    UnknownStore { name: String },
    #[error(
        "the Store at {url} cannot be used: {source}. Check its url in the User Config, and that \
         it is reachable"
    )]
    Open {
        url: String,
        source: Box<StoreError>,
    },
    #[error(
        "there is no Store at {url} yet, and nothing here creates one: a read-only server never \
         writes, and a sweep has nothing to do. Point the User Config at an existing Store, or \
         write something to it first, without --read-only"
    )]
    StoreMissing { url: String },
    #[error(
        "the Store at {url} has disappeared: this machine last used Store {id} there, and a \
         read-only server creates no new one. `git clean -fdx` deletes an In-repo Store. Restore \
         it from a backup, or run annals without --read-only to start an empty one"
    )]
    StoreGone { url: String, id: String },
    #[error("this server is read-only. Restart `annals serve` without --read-only to write")]
    ReadOnly,
    #[error(
        "{place} holds what looks like a secret (rule {rule}), so nothing was written: a \
         Project's history keeps what it is given. Leave the value out and say where it is kept \
         instead. If it is no secret, put `gitleaks:allow` on that line"
    )]
    Secret { place: String, rule: String },
    /// The message says what to give instead.
    #[error("{0}")]
    InvalidInput(String),
    #[error(
        "{document} has changed since base_revision: its current Revision is {current}. Read it, \
         reapply your change, and retry with base_revision {current}"
    )]
    Conflict { document: String, current: RevId },
    #[error(
        "edit {number}: {find:?} was found {found} time(s), but expected_count is {expected}. \
         Nothing was changed. Read the Document, then make `find` match exactly what you mean or \
         set expected_count to the real count"
    )]
    EditCount {
        number: usize,
        find: String,
        expected: usize,
        found: usize,
    },
    #[error("edit {number}: {reason}. Nothing was changed. Read the Document and retry")]
    Section { number: usize, reason: String },
    #[error("{what} was not found. Search for it, or check the id or Slug")]
    NotFound { what: String },
    #[error(
        "{document} (id {id}) was removed: {reason}. Read it with include_removed \
         (`--include-removed` on the command line), or restore it first"
    )]
    Removed {
        document: String,
        id: DocId,
        reason: String,
    },
    #[error("several removed Documents have had the Slug {document}: {ids}. Name one by its id")]
    Ambiguous { document: String, ids: String },
    #[error(
        "importing {path} failed after {done} of {total} file(s) were committed, and nothing \
         was removed: {source}. Run the same import again; it skips what is committed"
    )]
    ImportInterrupted {
        path: String,
        done: usize,
        total: usize,
        source: Box<OpsError>,
    },
    #[error(transparent)]
    Rejected(Rejection),
    #[error("{0}. Reads still work, as of the entry before it")]
    Halted(Box<ProjectError>),
    #[error("{error}{next}")]
    Project {
        error: Box<ProjectError>,
        next: &'static str,
    },
    #[error("{0}. Retry; the Index can always be deleted, and is then rebuilt from the Store")]
    Index(Box<IndexError>),
    #[error("git failed: {0}. Fix the git problem and retry")]
    Git(#[from] GitError),
    #[error("an internal task failed: {0}. Retry")]
    Task(#[from] tokio::task::JoinError),
}

impl OpsError {
    /// `state` is used to name Documents the way the caller knows them.
    pub(super) fn from_project(error: ProjectError, state: &ProjectState) -> Self {
        match error {
            ProjectError::Rejected(Rejection::Conflict { doc, current }) => Self::Conflict {
                document: state.document(doc).map_or_else(
                    || format!("Document {doc}"),
                    |document| format!("{}/{}", document.kind, document.slug),
                ),
                current,
            },
            other => other.into(),
        }
    }
}

impl From<ProjectError> for OpsError {
    fn from(error: ProjectError) -> Self {
        let next = match &error {
            ProjectError::Halted { .. } => return Self::Halted(Box::new(error)),
            ProjectError::Rejected(rejection) => return rejection.clone().into(),
            ProjectError::Reference(_)
            | ProjectError::DamagedRevision { .. }
            | ProjectError::MissingRevision { .. }
            | ProjectError::MissingEntry(_)
            | ProjectError::Contended(_)
            | ProjectError::NoIdentity(_)
            | ProjectError::ErasureIncomplete { .. }
            | ProjectError::Moved { .. }
            | ProjectError::Move(_) => "",
            ProjectError::Store(
                StoreError::NewerLayout { .. }
                | StoreError::Unavailable { .. }
                | StoreError::Credentials(_)
                | StoreError::Git(_)
                | StoreError::AccessDenied(_),
            )
            | ProjectError::Store(StoreError::NotFound(_)) => "",
            ProjectError::Store(_) | ProjectError::Replay(_) => ". Check the Store, then retry",
            ProjectError::Git(_) => ". Fix the git problem and retry",
            ProjectError::Checkpoint(_) | ProjectError::Task(_) => ". Retry",
            ProjectError::Frontmatter(_) => ". Check the title and tags",
            ProjectError::LogFull => ". Start a new Project",
        };
        Self::Project {
            error: Box::new(error),
            next,
        }
    }
}

impl From<Rejection> for OpsError {
    fn from(rejection: Rejection) -> Self {
        match rejection {
            Rejection::NotFound { what } => Self::NotFound { what },
            other => Self::Rejected(other),
        }
    }
}

impl From<IndexError> for OpsError {
    fn from(error: IndexError) -> Self {
        match error {
            IndexError::InvalidQuery(reason) => {
                Self::InvalidInput(format!("invalid search query: {reason}. Fix it and retry"))
            }
            other => Self::Index(Box::new(other)),
        }
    }
}
