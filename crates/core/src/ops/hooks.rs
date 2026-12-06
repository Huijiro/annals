//! What the git hooks need of a Project (spec §11). The pre-push check reads only git and
//! the local Index, never the Change Log, so it needs no credentials and cannot hang on a
//! network.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;

use serde::Deserialize;

use super::config::UserConfig;
use super::engine::{Engine, place};
use super::resolve::{Resolution, resolve};
use super::staleness::{Judged, stale_paths};
use super::{OpsError, Result};
use crate::document::Kind;
use crate::index::sqlite::SqliteIndex;
use crate::index::{Index, SearchQuery};
use crate::reference::Pin;
use crate::store::{Seq, folder_store_id};

/// What the pre-push hook does about a stale Document.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrePushMode {
    #[default]
    Warn,
    /// Stop the push.
    Block,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleDocument {
    /// kind/slug.
    pub document: String,
    /// Which of the pushed files it no longer matches, and how.
    pub paths: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushCheck {
    /// The last Change Log entry the Index had applied.
    pub as_of: Seq,
    pub stale: Vec<StaleDocument>,
}

impl Engine {
    /// The Documents with a stale Repo Reference to one of the `changed` files, or to a
    /// directory holding one. `None` when this machine has no Index of the Project yet.
    pub async fn check_push(&self, changed: &[PathBuf]) -> Result<Option<PushCheck>> {
        let config_path = self.settings.config_path.clone();
        let cwd = self.settings.cwd.clone();
        let found = tokio::task::spawn_blocking(move || {
            let config = UserConfig::load(config_path.as_deref())?;
            let Resolution {
                repo,
                project,
                store,
            } = resolve(&config, &cwd, &[], None)?;
            let address = place(store)?;
            let recorded = address.config.as_ref().and_then(|config| config.store_id);
            let store = match (recorded, &address.folder) {
                (Some(id), _) => Some(id),
                // The marker of a folder on this machine only says which Index is its own.
                (None, Some(folder)) => {
                    folder_store_id(folder).map_err(|source| OpsError::Open {
                        url: address.url.clone(),
                        source: Box::new(source),
                    })?
                }
                (None, None) => return Err(OpsError::NoStoreId { url: address.url }),
            };
            Ok::<_, OpsError>((repo, project, store))
        })
        .await??;
        let (repo, project, Some(store)) = found else {
            return Ok(None);
        };
        let path = SqliteIndex::default_path(store, &project)?;
        // Opening would create it.
        if !path.is_file() {
            return Ok(None);
        }
        let index = SqliteIndex::open(path, project).await?;

        let paths = referable(changed);
        let mut documents = BTreeSet::new();
        for path in &paths {
            documents.extend(index.referencing(path).await?);
        }
        let page = index
            .search(&SearchQuery {
                kinds: vec![Kind::Doc, Kind::Adr],
                limit: documents.len().max(1),
                only_docs: Some(documents.into_iter().collect()),
                ..SearchQuery::default()
            })
            .await?;
        let Some(as_of) = page.as_of else {
            return Ok(None);
        };
        let pushed = |pins: &[Pin]| -> Vec<Pin> {
            pins.iter()
                .filter(|pin| paths.contains(&pin.path))
                .cloned()
                .collect()
        };
        let hits: Vec<_> = page
            .hits
            .into_iter()
            .map(|hit| (format!("{}/{}", hit.kind, hit.slug), pushed(&hit.pins)))
            .collect();
        let judged = Judged::new(&repo, hits.iter().flat_map(|(_, pins)| pins)).await?;
        let mut stale: Vec<StaleDocument> = hits
            .into_iter()
            .filter_map(|(document, pins)| {
                let references = judged.references(&pins);
                let paths = stale_paths(
                    references
                        .iter()
                        .map(|reference| (reference.path.as_str(), &reference.staleness)),
                )?;
                Some(StaleDocument { document, paths })
            })
            .collect();
        stale.sort_by(|a, b| a.document.cmp(&b.document));
        Ok(Some(PushCheck { as_of, stale }))
    }

    /// `hooks.pre_push` of the User Config.
    pub fn configured_pre_push(&self) -> Result<Option<PrePushMode>> {
        Ok(UserConfig::load(self.settings.config_path.as_deref())?
            .hooks
            .pre_push)
    }
}

/// Every Repo Reference path that covers one of the changed files: the file, each directory
/// holding it, and the repository itself.
fn referable(changed: &[PathBuf]) -> HashSet<String> {
    let mut paths = HashSet::new();
    // A name that is not UTF-8 cannot be written in a Document.
    for file in changed.iter().filter_map(|file| file.to_str()) {
        paths.insert(".".to_owned());
        paths.insert(file.to_owned());
        paths.extend(
            file.match_indices('/')
                .map(|(end, _)| file[..end].to_owned()),
        );
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_covered_by_itself_and_every_directory_above_it() {
        let mut paths: Vec<String> = referable(&[PathBuf::from("a/b/c.rs")])
            .into_iter()
            .collect();
        paths.sort_unstable();
        assert_eq!(paths, [".", "a", "a/b", "a/b/c.rs"]);
        assert!(referable(&[]).is_empty());
    }
}
