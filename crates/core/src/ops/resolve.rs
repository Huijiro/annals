//! Which repository a request is about, which Project that is, and which Store holds it
//! (spec §2, ADR 0004).

use std::path::{Path, PathBuf};

use mcp_docs_git::{GitError, Repo, normalize_remote};

use super::config::{ProjectConfig, StoreConfig, UserConfig};
use super::{OpsError, Result};
use crate::document::slugify;
use crate::store::{ProjectId, folder_of};

/// The folder of the In-repo Store, in the main worktree.
const IN_REPO_DIR: &str = ".mcp-docs";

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
    let repo = find_repo(cwd, roots, repo_path)?;
    let named = match ProjectConfig::load(repo.root())? {
        Some(config) => Some(config.project),
        // A remote that cannot be spelled as a Project id names nothing.
        None => repo
            .remote_url(None)?
            .and_then(|url| normalize_remote(&url))
            .and_then(|remote| ProjectId::new(remote).ok()),
    };
    let (project, store) = locate(config, &repo, named)?;
    Ok(Resolution {
        repo,
        project,
        store,
    })
}

/// The Project and the Store that holds it, for a repository that names itself `named`, or
/// not at all.
pub(super) fn locate(
    config: &UserConfig,
    repo: &Repo,
    named: Option<ProjectId>,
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
            let relative = store
                .url
                .strip_prefix("file://")
                .is_some_and(|path| !Path::new(path).has_root());
            let location = Location::Configured {
                config: Box::new(store.clone()),
                base: relative.then(|| repo.main_worktree_root()).transpose()?,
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

impl Location {
    /// The Store's URL with a relative folder resolved, the folder if it is one, and the
    /// User Config entry it comes from.
    pub fn address(self) -> Result<Address> {
        Ok(match self {
            Location::InRepo { root } => Address {
                url: format!("file://{}", root.display()),
                folder: Some(root),
                config: None,
            },
            Location::Configured { config, base } => {
                let folder =
                    folder_of(&config.url, base.as_deref()).map_err(|source| OpsError::Open {
                        url: config.url.clone(),
                        source: Box::new(source),
                    })?;
                let url = folder.as_ref().map_or_else(
                    || config.url.clone(),
                    |folder| format!("file://{}", folder.display()),
                );
                Address {
                    url,
                    folder,
                    config: Some(*config),
                }
            }
        })
    }
}

#[derive(Debug)]
pub(super) struct Address {
    pub url: String,
    pub folder: Option<PathBuf>,
    /// None for an In-repo Store.
    pub config: Option<StoreConfig>,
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
