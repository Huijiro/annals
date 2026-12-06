//! `store upgrade` (spec §10, §14, ADR 0009): the only way a Store's layout ever changes.

use super::Result;
use super::engine::Engine;
use super::types::{StoreInfo, UpgradeRequest, UpgradeResponse, UpgradeStatus};
use crate::store::LAYOUT_VERSION;

impl Engine {
    /// Reports a Store's layout version and brings it up to the one this binary writes. Layout 1
    /// is the only one that exists, so nothing is ever rewritten yet.
    pub async fn upgrade_store(&self, request: UpgradeRequest) -> Result<UpgradeResponse> {
        let (url, store) = self
            .existing_store(request.repo_path, request.store)
            .await?;
        let found = store.layout_version();
        let status = match found {
            // Migrations go here, one arm per older layout, each ending in the next layout's
            // marker. A marker never has version 0 (the backend rejects it).
            found if found > LAYOUT_VERSION => UpgradeStatus::NewerLayout,
            _ => UpgradeStatus::Current,
        };
        Ok(UpgradeResponse {
            store: StoreInfo {
                id: store.id().to_string(),
                url,
            },
            layout_version: found,
            supported_layout_version: LAYOUT_VERSION,
            status,
        })
    }
}
