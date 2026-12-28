//! The [`Engine`]: the Stores, Projects and Indexes a process has open, and keeping them
//! caught up.

use std::collections::HashMap;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use annals_git::Repo;
use tokio::sync::Mutex;

use super::config::{StoreConfig, UserConfig};
use super::resolve::{Location, Resolution, named, resolve};
use super::seen::{Seen, default_seen};
use super::types::{Meta, StoreInfo, Warning, WarningCode};
use super::{OpsError, Result, sweep};
use crate::credentials::Host;
use crate::index::{Index, IndexError};
use crate::project::{Halt, HaltCause, Project, ProjectError};
use crate::store::{
    GitBackend, GitLocation, LAYOUT_VERSION, MARKER, ObjectBackend, ProjectId, Seq, Store,
    StoreError, StoreId, default_mirrors, folder_of, open_s3, open_store,
};

/// Reads and searches within this long of the last catch-up use what it found.
pub const SYNC_INTERVAL: Duration = Duration::from_secs(2);

/// Makes the Index of one Project in one Store. Async because opening SQLite retries
/// while another process holds the database.
pub type IndexFactory = Arc<
    dyn Fn(
            StoreId,
            ProjectId,
        )
            -> futures::future::BoxFuture<'static, std::result::Result<Arc<dyn Index>, IndexError>>
        + Send
        + Sync,
>;

pub struct Settings {
    /// What credential sources see of the machine.
    pub host: Arc<Host>,
    /// Where requests that name no repository, and have no workspace roots, are about.
    pub cwd: PathBuf,
    /// The User Config; read on every request, so edits apply at once.
    pub config_path: Option<PathBuf>,
    /// Never write to a Store.
    pub read_only: bool,
    pub index: IndexFactory,
    pub sync_interval: Duration,
    /// Where the time of each Store's last sweep is noted. Without it, Stores are only swept
    /// on request.
    pub sweep_stamps: Option<PathBuf>,
    /// Where this machine notes which Store it last found each Project in. Without it, a Store
    /// that disappears between two runs goes unnoticed.
    pub seen: Option<PathBuf>,
    /// Where this machine keeps its copies of git Stores. Without it, there can be none.
    pub mirrors: Option<PathBuf>,
    /// The version of the agent skill this binary installs, so that the Brief can say when
    /// the installed one has fallen behind.
    pub skill_version: Option<u32>,
}

impl Settings {
    pub fn new(cwd: PathBuf, index: IndexFactory) -> Self {
        Self {
            host: Arc::new(Host::current()),
            cwd,
            config_path: UserConfig::default_path(),
            read_only: false,
            index,
            sync_interval: SYNC_INTERVAL,
            sweep_stamps: sweep::default_stamps(),
            seen: default_seen(),
            mirrors: default_mirrors(),
            skill_version: None,
        }
    }
}

/// Everything the operations need that outlives one request.
pub struct Engine {
    pub(super) settings: Settings,
    opened: Mutex<Opened>,
}

/// Keyed by the Store's URL, with relative folders resolved.
#[derive(Default)]
struct Opened {
    stores: HashMap<String, OpenedStore>,
    projects: HashMap<(String, ProjectId), Arc<Handle>>,
}

#[derive(Clone)]
pub(super) struct OpenedStore {
    pub store: Arc<dyn Store>,
    pub folder: Option<PathBuf>,
    /// The User Config entry it was opened from; none for an In-repo Store.
    config: Option<StoreConfig>,
}

impl OpenedStore {
    fn disappeared(&self) -> bool {
        self.folder
            .as_ref()
            .is_some_and(|folder| !folder.join(MARKER).is_file())
    }
}

/// One open Project and its Index.
pub(super) struct Handle {
    pub project: Project,
    pub store: Arc<dyn Store>,
    pub index: Arc<dyn Index>,
    /// Writes go one at a time, from reading what they change to indexing the commit.
    pub writes: Mutex<()>,
    synced: Mutex<Option<Synced>>,
    seen: Option<Seen>,
    /// Reported once, with the next response.
    notices: std::sync::Mutex<Vec<Warning>>,
}

#[derive(Clone)]
struct Synced {
    at: Instant,
    halt: Option<Halt>,
    may_be_behind: bool,
}

impl Handle {
    fn notify(&self, warning: Warning) {
        self.notices
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(warning);
    }

    /// Makes the next request catch up, however recently the last one did.
    pub async fn forget_sync(&self) {
        *self.synced.lock().await = None;
    }
}

/// How a catch-up went.
pub(super) struct CaughtUp {
    /// It was recent enough that nothing was fetched.
    pub skipped: bool,
    pub index_error: Option<IndexError>,
}

/// One request: the checkout it is about and the Project that goes with it.
pub(super) struct Session {
    pub repo: Repo,
    pub handle: Arc<Handle>,
    store: StoreInfo,
    sync_interval: Duration,
    warnings: Vec<Warning>,
}

impl Session {
    /// Brings the Project and its Index up to date, unless that was done moments ago and
    /// `force` is not set. Failing to reach the Store is an error; failing to update the
    /// Index is left to the caller, since not everything needs it.
    pub async fn catch_up(&mut self, force: bool) -> Result<CaughtUp> {
        let handle = self.handle.clone();
        let mut synced = handle.synced.lock().await;
        let recent = synced
            .as_ref()
            .filter(|last| !force && last.at.elapsed() < self.sync_interval);
        let (found, caught_up) = match recent {
            Some(last) => (
                last.clone(),
                CaughtUp {
                    skipped: true,
                    index_error: None,
                },
            ),
            None => {
                *synced = None;
                let halt = handle.project.sync_readable().await?;
                let state = handle.project.state().await;
                if let Some(seen) = &handle.seen
                    && state.head().is_some()
                {
                    seen.record(handle.store.id());
                }
                let (may_be_behind, index_error) =
                    match handle.index.catch_up(handle.store.as_ref(), &state).await {
                        Ok(index) => (index.may_be_behind, None),
                        Err(error) => (true, Some(error)),
                    };
                let found = Synced {
                    at: Instant::now(),
                    halt,
                    may_be_behind,
                };
                if index_error.is_none() {
                    *synced = Some(found.clone());
                }
                (
                    found,
                    CaughtUp {
                        skipped: false,
                        index_error,
                    },
                )
            }
        };
        if let Some(halt) = found.halt {
            // With the Revisions gone from the Store it left, "moved" is the whole answer.
            if let HaltCause::Moved { to } = halt.cause
                && matches!(
                    caught_up.index_error,
                    Some(IndexError::Store(StoreError::NotFound(_)))
                )
            {
                return Err(ProjectError::Moved { seq: halt.seq, to }.into());
            }
            self.halted(&halt);
        }
        if found.may_be_behind {
            self.may_be_behind();
        }
        Ok(caught_up)
    }

    pub fn halted(&mut self, halt: &Halt) {
        let warning = match &halt.cause {
            HaltCause::Unknown { reason } => Warning::new(
                WarningCode::Halted,
                format!(
                    "showing the Project as of before Change Log entry {}, which this annals \
                     cannot understand ({reason}). Writes are refused until you upgrade annals",
                    halt.seq
                ),
            ),
            HaltCause::Moved { to } => Warning::new(
                WarningCode::Moved,
                format!(
                    "Project moved to Store {to}; update your config. Showing it as of before \
                     Change Log entry {}, and writes are refused",
                    halt.seq
                ),
            ),
        };
        self.warn(warning);
    }

    pub fn may_be_behind(&mut self) {
        self.warn(Warning::new(
            WarningCode::MayBeBehind,
            "the Index may be behind the Change Log, so results may be missing recent changes. \
             Retry in a moment",
        ));
    }

    pub fn warn(&mut self, warning: Warning) {
        if !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
    }

    pub fn meta(&self, as_of: Option<Seq>) -> Meta {
        let mut warnings = std::mem::take(
            &mut *self
                .handle
                .notices
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        if let Some(warning) = self.handle.project.open_warning() {
            warnings.push(Warning::new(
                WarningCode::UnusableCheckpoint,
                warning.to_string(),
            ));
        }
        if self.handle.store.read_only() && self.handle.store.layout_version() > LAYOUT_VERSION {
            warnings.push(Warning::new(
                WarningCode::NewerLayout,
                "the Store has a newer layout than this annals knows, so it is read-only. \
                 Upgrade annals to write to it",
            ));
        }
        warnings.extend(self.warnings.iter().cloned());
        Meta {
            project: self.handle.project.id().clone(),
            store: self.store.clone(),
            as_of,
            warnings,
        }
    }
}

impl Engine {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            opened: Mutex::default(),
        }
    }

    pub fn read_only(&self) -> bool {
        self.settings.read_only
    }

    /// Resolves the request's repository and Project, opening them if this is the first time.
    /// `roots` are the client's workspace roots.
    pub(super) async fn session(
        &self,
        roots: &[PathBuf],
        repo_path: Option<&str>,
    ) -> Result<Session> {
        let config_path = self.settings.config_path.clone();
        let cwd = self.settings.cwd.clone();
        let roots = roots.to_vec();
        let repo_path = repo_path.map(str::to_owned);
        let resolution = tokio::task::spawn_blocking(move || {
            let config = UserConfig::load(config_path.as_deref())?;
            resolve(&config, &cwd, &roots, repo_path.as_deref())
        })
        .await??;
        let Resolution {
            repo,
            project,
            store: location,
        } = resolution;
        let in_repo = matches!(location, Location::InRepo { .. });
        let Place {
            url,
            folder,
            config,
        } = place(location)?;

        let seen = self
            .settings
            .seen
            .as_ref()
            .map(|directory| Seen::new(directory, &project, &url));

        let mut opened = self.opened.lock().await;
        let mut disappeared = false;
        if opened
            .stores
            .get(&url)
            .is_some_and(OpenedStore::disappeared)
        {
            opened.stores.remove(&url);
            opened.projects.retain(|(of, _), _| *of != url);
            disappeared = true;
        }
        // An edited endpoint or credential source applies at once, like the rest of the config.
        if opened
            .stores
            .get(&url)
            .is_some_and(|found| found.folder.is_none() && found.config != config)
        {
            opened.stores.remove(&url);
            opened.projects.retain(|(of, _), _| *of != url);
        }
        let mut first_use = false;
        let store = match opened.stores.get(&url) {
            Some(found) => found.clone(),
            None => {
                let create = !self.settings.read_only;
                let found = match self.open_at(&url, folder, config, create).await {
                    Err(OpsError::StoreMissing { url }) => {
                        return Err(match seen.and_then(|seen| seen.last()) {
                            Some(id) => OpsError::StoreGone { url, id },
                            None => OpsError::StoreMissing { url },
                        });
                    }
                    found => found?,
                };
                if let Some(folder) = &found.folder
                    && in_repo
                    && create
                {
                    ignore_itself(folder).map_err(|error| OpsError::Open {
                        url: url.clone(),
                        source: Box::new(StoreError::Backend(Box::new(error))),
                    })?;
                }
                opened.stores.insert(url.clone(), found.clone());
                first_use = true;
                found
            }
        };
        let key = (url.clone(), project);
        let handle = match opened.projects.get(&key) {
            Some(handle) => handle.clone(),
            None => {
                let handle = Arc::new(self.open_project(store.store, key.1.clone(), seen).await?);
                if !disappeared {
                    warn_if_replaced(&handle, &url).await;
                }
                opened.projects.insert(key, handle.clone());
                handle
            }
        };
        drop(opened);
        if first_use
            && !self.settings.read_only
            && !handle.store.read_only()
            && let Some(stamps) = &self.settings.sweep_stamps
            && let Some(warning) = sweep::automatic(&handle.store, stamps).await
        {
            handle.notify(warning);
        }
        if disappeared {
            handle.notify(Warning::new(
                WarningCode::StoreDisappeared,
                format!(
                    "the Store at {url} disappeared while the server was running, and a new, \
                     empty one has taken its place. `git clean -fdx` deletes an In-repo Store"
                ),
            ));
        }
        Ok(Session {
            repo,
            store: StoreInfo {
                id: handle.store.id().to_string(),
                url,
            },
            handle,
            sync_interval: self.settings.sync_interval,
            warnings: Vec::new(),
        })
    }

    /// The Store a sweep or upgrade is about (a named one, else the repository's), opened
    /// without creating anything.
    pub(super) async fn existing_store(
        &self,
        repo_path: Option<String>,
        name: Option<String>,
    ) -> Result<(String, Arc<dyn Store>)> {
        let config_path = self.settings.config_path.clone();
        let cwd = self.settings.cwd.clone();
        let location = tokio::task::spawn_blocking(move || {
            let config = UserConfig::load(config_path.as_deref())?;
            match name {
                Some(name) => named(&config, &cwd, repo_path.as_deref(), name),
                None => Ok(resolve(&config, &cwd, &[], repo_path.as_deref())?.store),
            }
        })
        .await??;
        let Place {
            url,
            folder,
            config,
        } = place(location)?;
        let found = self.open_at(&url, folder, config, false).await?;
        Ok((url, found.store))
    }

    /// With `create` unset, a Store that is not there is an error and nothing is written.
    pub(super) async fn open_at(
        &self,
        url: &str,
        folder: Option<PathBuf>,
        config: Option<StoreConfig>,
        create: bool,
    ) -> Result<OpenedStore> {
        let failed = |source| OpsError::Open {
            url: url.to_owned(),
            source: Box::new(source),
        };
        let missing = || OpsError::StoreMissing {
            url: url.to_owned(),
        };
        let store: Arc<dyn Store> = match &folder {
            // Opening a folder Store that is not there would create it.
            Some(folder) if !create && !folder.join(MARKER).is_file() => return Err(missing()),
            Some(folder) => Arc::new(
                ObjectBackend::open_folder(folder.clone())
                    .await
                    .map_err(failed)?,
            ),
            None if GitLocation::is_git(url) => {
                let location = GitLocation::parse(url).map_err(failed)?;
                let mirrors = self.settings.mirrors.as_ref().ok_or_else(|| {
                    failed(StoreError::Settings(
                        "there is no home directory to keep a copy of the repository in. Set \
                         XDG_CACHE_HOME"
                            .to_owned(),
                    ))
                })?;
                let found = GitBackend::open(&location, mirrors, create)
                    .await
                    .map_err(failed)?;
                Arc::new(found.ok_or_else(missing)?)
            }
            None => match config.as_ref().filter(|_| url.starts_with("s3://")) {
                Some(config) => {
                    let target = config.s3(self.settings.host.clone()).map_err(failed)?;
                    let found = open_s3(
                        &target.location,
                        &target.settings,
                        target.credentials,
                        create,
                    )
                    .await
                    .map_err(failed)?;
                    Arc::new(found.ok_or_else(missing)?)
                }
                None => open_store(url, None).await.map_err(failed)?,
            },
        };
        Ok(OpenedStore {
            store,
            folder,
            config,
        })
    }

    async fn open_project(
        &self,
        store: Arc<dyn Store>,
        id: ProjectId,
        seen: Option<Seen>,
    ) -> Result<Handle> {
        let read_only = self.settings.read_only;
        let project = if read_only {
            Project::open_read_only(store.clone(), id.clone()).await?
        } else {
            Project::open(store.clone(), id.clone()).await?
        };
        let index = (self.settings.index)(store.id(), id.clone()).await?;
        Ok(Handle {
            project,
            store,
            index,
            writes: Mutex::new(()),
            synced: Mutex::new(None),
            seen,
            notices: std::sync::Mutex::default(),
        })
    }
}

/// Warns when the Store has nothing of the Project and this machine used another one here
/// before.
async fn warn_if_replaced(handle: &Handle, url: &str) {
    if handle.project.state().await.head().is_some() {
        return;
    }
    let Some(last) = handle.seen.as_ref().and_then(Seen::last) else {
        return;
    };
    if last != handle.store.id().to_string() {
        handle.notify(Warning::new(
            WarningCode::StoreDisappeared,
            format!(
                "the Store this machine last used at {url} (Store {last}) has disappeared, and an \
                 empty one has taken its place, so this Project's memory is not here. `git clean \
                 -fdx` deletes an In-repo Store. Tell the user before writing: a backup can still \
                 be put back, and this warning stops at the first write"
            ),
        ));
    }
}

/// Where a Store is: its URL, with a relative folder resolved, and the User Config entry it
/// comes from, if any.
pub(super) struct Place {
    pub url: String,
    pub folder: Option<PathBuf>,
    pub config: Option<StoreConfig>,
}

impl Place {
    /// Whether both name one Store, however a folder is spelled.
    pub fn same_as(&self, other: &Place) -> bool {
        match (&self.folder, &other.folder) {
            (Some(one), Some(other)) => one == other,
            _ => self.url == other.url,
        }
    }
}

pub(super) fn place(location: Location) -> Result<Place> {
    Ok(match location {
        Location::InRepo { root } => Place {
            url: format!("file://{}", root.display()),
            folder: Some(root),
            config: None,
        },
        Location::Configured { config, base } => {
            let url = config.url.clone();
            let folder = folder_of(&url, base.as_deref()).map_err(|source| OpsError::Open {
                url: url.clone(),
                source: Box::new(source),
            })?;
            let url = folder
                .as_ref()
                .map_or(url, |folder| format!("file://{}", folder.display()));
            Place {
                url,
                folder,
                config: Some(*config),
            }
        }
    })
}

/// Keeps an In-repo Store out of the repository without touching the repository's own
/// `.gitignore`.
pub(super) fn ignore_itself(root: &Path) -> io::Result<()> {
    match std::fs::File::create_new(root.join(".gitignore")) {
        Ok(mut file) => file.write_all(b"*\n"),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}
