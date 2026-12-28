//! Choosing a Project id for `annals setup`, and checking it against the Store (spec §2).
//! Nothing here writes: use a read-only [`Engine`], so that no Store is created either.

use annals_git::{Repo, normalize_remote};

use super::config::UserConfig;
use super::engine::Engine;
use super::engine::place;
use super::resolve::{Location, directory_name, discover, locate};
use super::{OpsError, Result};
use crate::document::slugify;
use crate::store::{Entry, ProjectId, Seq};

impl Engine {
    /// The id to give a repository that has no Project Config: the one it already keeps
    /// memory under, else the repository's name.
    pub async fn propose_project_id(&self) -> Result<ProjectId> {
        let (config, repo) = self.checkout().await?;
        let remote = remote(&repo)?;
        let today = remote
            .as_deref()
            .and_then(|remote| ProjectId::new(remote).ok());
        match locate(&config, &repo, today, false) {
            Ok((id, location)) => {
                if self.first_entry(&id, location).await?.1.is_some() {
                    return Ok(id);
                }
            }
            // A repository that names nothing keeps no memory in a shared Store.
            Err(OpsError::UnresolvedProject { .. } | OpsError::UnnameableDirectory { .. }) => {}
            Err(error) => return Err(error),
        }
        let named = remote
            .as_deref()
            .and_then(|remote| remote.rsplit('/').next())
            .and_then(slugify)
            .and_then(|name| ProjectId::new(name.as_str()).ok());
        match named {
            Some(id) => Ok(id),
            None => directory_name(&repo.main_worktree_root()?),
        }
    }

    /// Fails when `id` already holds another repository's memory, or when it needs a Store and
    /// none is configured. Returns the URL of the Store the Project will live in.
    pub async fn check_project_id(&self, id: &ProjectId, required: bool) -> Result<String> {
        let (config, repo) = self.checkout().await?;
        let (_, location) = locate(&config, &repo, Some(id.clone()), required)?;
        // An In-repo Store holds this repository's one Project, whatever it is called.
        let in_repo = matches!(location, Location::InRepo { .. });
        let (url, first) = self.first_entry(id, location).await?;
        let ours = remote(&repo)?;
        match first {
            Some(entry) if !in_repo && (ours.is_none() || entry.envelope.repo != ours) => {
                Err(OpsError::ProjectTaken {
                    project: id.to_string(),
                    url,
                })
            }
            _ => Ok(url),
        }
    }

    /// Fails when the User Config names no Store for the Project.
    pub async fn require_store(&self, id: &ProjectId) -> Result<()> {
        let (config, repo) = self.checkout().await?;
        locate(&config, &repo, Some(id.clone()), true).map(|_| ())
    }

    async fn checkout(&self) -> Result<(UserConfig, Repo)> {
        let config_path = self.settings.config_path.clone();
        let cwd = self.settings.cwd.clone();
        tokio::task::spawn_blocking(move || {
            let config = UserConfig::load(config_path.as_deref())?;
            Ok((config, discover(&cwd)?))
        })
        .await?
    }

    /// The Store's URL, and the first Change Log entry of the Project in it, if any.
    async fn first_entry(
        &self,
        id: &ProjectId,
        location: Location,
    ) -> Result<(String, Option<Entry>)> {
        let address = place(location)?;
        let url = address.url;
        // Checking an id must not create the Store it would live in.
        let opened = match self
            .open_at(&url, address.folder, address.config, false)
            .await
        {
            Ok(opened) => opened,
            Err(OpsError::StoreMissing { .. }) => return Ok((url, None)),
            Err(error) => return Err(error),
        };
        match opened.store.entry(id, Seq::FIRST).await {
            Ok(entry) => Ok((url, entry)),
            Err(source) => Err(OpsError::Open {
                url,
                source: Box::new(source),
            }),
        }
    }
}

fn remote(repo: &Repo) -> Result<Option<String>> {
    Ok(repo
        .remote_url(None)?
        .and_then(|url| normalize_remote(&url)))
}
