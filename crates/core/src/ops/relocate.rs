//! `move` (spec §13), which only the CLI offers: everything up to the User Config and the
//! Index, which are the caller's to change once the handover has happened.

use std::path::PathBuf;

use annals_git::Repo;

use super::config::UserConfig;
use super::engine::{Engine, Place, ignore_itself, place};
use super::resolve::{Location, named, resolve_to_move};
use super::types::{Meta, MoveRequest, MoveResponse, StoreInfo};
use super::{OpsError, Result};
use crate::project::{Project, WriteContext};
use crate::store::{ProjectId, StoreError};

/// Where a move is from and to.
struct Route {
    repo: Repo,
    project: ProjectId,
    source: Place,
    target: Place,
    /// The target is the repository's own folder, which has to ignore itself.
    in_repo: bool,
}

impl Engine {
    /// Moves the repository's Project to a Store of the User Config. The caller then maps the
    /// Project to it there; until it has, running this again finishes what was interrupted.
    pub async fn move_project(
        &self,
        roots: &[PathBuf],
        request: MoveRequest,
    ) -> Result<MoveResponse> {
        if self.read_only() {
            return Err(OpsError::ReadOnly);
        }
        let Route {
            repo,
            project,
            source,
            target,
            in_repo,
        } = self.route(roots, &request).await?;
        if source.same_as(&target) {
            return Err(OpsError::InvalidInput(format!(
                "Project {project} already resolves to the Store {:?}, because the User Config \
                 maps it there or names that Store as default_store. Undo that first so the \
                 Project resolves to where its memory is now (for the In-repo Store, remove \
                 both), then run the move: it updates the User Config itself. If an earlier move \
                 left a copy behind, map the Project to the old Store and run the same move with \
                 --remove-source",
                request.to
            )));
        }
        let context = tokio::task::spawn_blocking(move || WriteContext::from_repo(repo)).await??;
        let from = match self
            .open_at(&source.url, source.folder, source.config, false)
            .await
        {
            Err(OpsError::StoreMissing { url }) => {
                return Err(OpsError::InvalidInput(format!(
                    "there is no Store at {url}, so Project {project} has nothing to move"
                )));
            }
            opened => opened?,
        };
        let to = self
            .open_at(&target.url, target.folder, target.config, true)
            .await?;
        if in_repo && let Some(folder) = &to.folder {
            ignore_itself(folder).map_err(|error| OpsError::Open {
                url: target.url.clone(),
                source: Box::new(StoreError::Backend(Box::new(error))),
            })?;
        }
        let (from_id, to_id) = (from.store.id(), to.store.id());
        let old = Project::open(from.store, project.clone()).await?;
        let new = Project::open(to.store, project.clone()).await?;
        let handover = old.move_to(&context, &new).await?;
        let removed = if request.remove_source {
            Some(old.remove_moved_content().await?)
        } else {
            None
        };
        Ok(MoveResponse {
            meta: Meta {
                project,
                store: StoreInfo {
                    id: to_id.to_string(),
                    url: target.url,
                },
                as_of: new.sync().await?,
                warnings: Vec::new(),
            },
            from: StoreInfo {
                id: from_id.to_string(),
                url: source.url,
            },
            name: request.to,
            moved_entry: handover.seq,
            entries: handover.entries,
            revisions: handover.revisions,
            checkpoints: handover.checkpoints,
            resumed: handover.resumed,
            removed,
            store_ids: (from_id, to_id),
        })
    }

    /// Where the Project is now, and where it would be once mapped to the named Store.
    async fn route(&self, roots: &[PathBuf], request: &MoveRequest) -> Result<Route> {
        let config_path = self.settings.config_path.clone();
        let cwd = self.settings.cwd.clone();
        let roots = roots.to_vec();
        let repo_path = request.repo_path.clone();
        let name = request.to.clone();
        tokio::task::spawn_blocking(move || {
            let mut config = UserConfig::load(config_path.as_deref())?;
            let now = resolve_to_move(&config, &cwd, &roots, repo_path.as_deref())?;
            let wanted = place(named(&config, &cwd, repo_path.as_deref(), name.clone())?)?;
            config
                .projects
                .insert(now.project.to_string(), name.clone());
            let then = resolve_to_move(&config, &cwd, &roots, repo_path.as_deref())?;
            let in_repo = matches!(then.store, Location::InRepo { .. });
            let target = place(then.store)?;
            // Only a Project whose id does not depend on the Store it is in can be mapped.
            if then.project != now.project || !target.same_as(&wanted) {
                return Err(OpsError::UnresolvedProject { store: name });
            }
            Ok(Route {
                repo: now.repo,
                project: now.project,
                source: place(now.store)?,
                target,
                in_repo,
            })
        })
        .await?
    }
}
