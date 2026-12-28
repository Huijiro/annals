//! The operations layer: typed requests and responses for everything a caller can ask of a
//! Project. The MCP tools and the CLI commands are thin adapters over [`Engine`] (spec §1).

mod brief;
mod config;
mod edit;
mod engine;
mod error;
mod hooks;
mod import;
mod markdown;
mod queries;
mod relocate;
mod resolve;
mod seen;
mod setup;
mod staleness;
mod sweep;
mod types;
mod upgrade;
mod writes;

pub use brief::BRIEF_LIMIT;
pub use config::{ConfigError, PROJECT_CONFIG, ProjectConfig, S3Target, StoreConfig, UserConfig};
pub use engine::{Engine, IndexFactory, SYNC_INTERVAL, Settings};
pub use error::OpsError;
pub use hooks::{PrePushMode, PushCheck, StaleDocument};
pub use markdown::Markdown;
pub use queries::{DocumentResource, RESOURCE_SCHEME, ResourceList};
pub use types::*;

pub type Result<T> = std::result::Result<T, OpsError>;
