//! Which repository a request is about, which Project that is, and which Store holds it
//! (spec §2, ADR 0004).

use std::path::{Path, PathBuf};

use annals_git::{GitError, Repo, normalize_remote};

use super::config::{ProjectConfig, StoreConfig, UserConfig};
use super::{OpsError, Result};
use crate::document::slugify;
use crate::store::ProjectId;

/// The folder of the In-repo Store, in the main worktree.
const IN_REPO_DIR: &str = ".annals";

#[derive(Debug)]
pub(super) struct Resolution {
    pub repo: Repo,
    pub project: ProjectId,
    pub store: Location,
}

#[derive(Debug)]
pub(super) enum Location {
    InRepo {
        root: PathBuf,
    },
    /// A Store named by the User Config. `base` is what a relative folder is relative to.
    Configured {
        config: Box<StoreConfig>,
        base: Option<PathBuf>,
    },
}

/// Runs git, so it blocks.
pub(super) fn resolve(
    config: &UserConfig,
    cwd: &Path,
    roots: &[PathBuf],
    repo_path: Option<&str>,
) -> Result<Resolution> {
    resolve_under(config, cwd, roots, repo_path, true)
}

/// Where the Project's memory is before a move, which may be the In-repo Store even if the
/// Project insists on another by now.
pub(super) fn resolve_to_move(
    config: &UserConfig,
    cwd: &Path,
    roots: &[PathBuf],
    repo_path: Option<&str>,
) -> Result<Resolution> {
    resolve_under(config, cwd, roots, repo_path, false)
}

fn resolve_under(
    config: &UserConfig,
    cwd: &Path,
    roots: &[PathBuf],
    repo_path: Option<&str>,
    policy: bool,
) -> Result<Resolution> {
    let repo = find_repo(cwd, roots, repo_path)?;
    let own = ProjectConfig::load(repo.root())?;
    let required = policy && own.as_ref().is_some_and(ProjectConfig::requires_store);
    let named = match own {
        Some(config) => Some(config.project),
        // A remote that cannot be spelled as a Project id names nothing.
        None => repo
            .remote_url(None)?
            .and_then(|url| normalize_remote(&url))
            .and_then(|remote| ProjectId::new(remote).ok()),
    };
    let (project, store) = locate(config, &repo, named, required)?;
    Ok(Resolution {
        repo,
        project,
        store,
    })
}

/// The Project and the Store that holds it, for a repository that names itself `named`, or
/// not at all. With `required`, only a Store that the User Config names will do.
pub(super) fn locate(
    config: &UserConfig,
    repo: &Repo,
    named: Option<ProjectId>,
    required: bool,
) -> Result<(ProjectId, Location)> {
    let store_name = named
        .as_ref()
        .and_then(|id| config.projects.get(id.as_str()))
        .or(config.default_store.as_ref());
    let configured = match store_name {
        Some(name) => Some((
            name,
            config
                .stores
                .get(name)
                .ok_or_else(|| OpsError::UnknownStore { name: name.clone() })?,
        )),
        None if required => {
            return Err(OpsError::StoreRequired {
                project: named.map(|id| id.to_string()).unwrap_or_default(),
            });
        }
        None => None,
    };
    let shared = configured.filter(|(_, store)| !is_in_repo_url(&store.url));
    Ok(match shared {
        // Only an In-repo Store may name its Project after a directory: in a shared Store that
        // could silently join two unrelated repositories.
        Some((name, store)) => {
            let project = named.ok_or_else(|| OpsError::UnresolvedProject {
                store: name.clone(),
            })?;
            let location = Location::Configured {
                config: Box::new(store.clone()),
                base: is_relative_folder(store)
                    .then(|| repo.main_worktree_root())
                    .transpose()?,
            };
            (project, location)
        }
        None => {
            let main = repo.main_worktree_root()?;
            let project = match named {
                Some(project) => project,
                None => directory_name(&main)?,
            };
            let location = Location::InRepo {
                root: main.join(IN_REPO_DIR),
            };
            (project, location)
        }
    })
}

/// The Store the User Config calls `name`. A relative folder is the one of the repository
/// concerned.
pub(super) fn named(
    config: &UserConfig,
    cwd: &Path,
    repo_path: Option<&str>,
    name: String,
) -> Result<Location> {
    let Some(store) = config.stores.get(&name) else {
        return Err(OpsError::UnknownStore { name });
    };
    let base = is_relative_folder(store)
        .then(|| main_worktree(cwd, repo_path))
        .transpose()?;
    Ok(Location::Configured {
        config: Box::new(store.clone()),
        base,
    })
}

fn main_worktree(cwd: &Path, repo_path: Option<&str>) -> Result<PathBuf> {
    Ok(find_repo(cwd, &[], repo_path)?.main_worktree_root()?)
}

fn is_relative_folder(store: &StoreConfig) -> bool {
    store
        .url
        .strip_prefix("file://")
        .is_some_and(|path| !Path::new(path).has_root())
}

/// The repository named by the request, else the first of the client's roots that is in one,
/// else the one the server runs in.
fn find_repo(cwd: &Path, roots: &[PathBuf], repo_path: Option<&str>) -> Result<Repo> {
    if let Some(path) = repo_path {
        return discover(&cwd.join(path));
    }
    for root in roots {
        match Repo::discover(root) {
            Ok(repo) => return Ok(repo),
            Err(GitError::NotARepository { .. }) => {}
            Err(error) => return Err(error.into()),
        }
    }
    discover(cwd)
}

pub(super) fn discover(path: &Path) -> Result<Repo> {
    Repo::discover(path).map_err(|error| match error {
        GitError::NotARepository { path } => OpsError::NotARepository { path },
        other => other.into(),
    })
}

fn is_in_repo_url(url: &str) -> bool {
    url.strip_prefix("file://")
        .is_some_and(|path| path.trim_start_matches("./").trim_end_matches('/') == IN_REPO_DIR)
}

pub(super) fn directory_name(main: &Path) -> Result<ProjectId> {
    let name = main
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    slugify(&name)
        .and_then(|slug| ProjectId::new(slug.as_str()).ok())
        .ok_or(OpsError::UnnameableDirectory { name })
}
