//! The two config files (spec §2, ADR 0004).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::store::ProjectId;

/// The committed file in a repository that names its Project.
pub const PROJECT_CONFIG: &str = ".mcp-docs.toml";

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {}: {source}. Fix its permissions and retry", path.display())]
    Read { path: PathBuf, source: io::Error },
    #[error("{} is not valid: {reason}. Fix the file and retry", path.display())]
    Parse { path: PathBuf, reason: String },
}

/// The per-user, never-committed config. Keys it does not know, such as credentials, are
/// left for later versions to read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct UserConfig {
    pub default_store: Option<String>,
    #[serde(default)]
    pub stores: BTreeMap<String, StoreConfig>,
    /// Project id to Store name.
    #[serde(default)]
    pub projects: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StoreConfig {
    pub url: String,
}

impl UserConfig {
    /// `$XDG_CONFIG_HOME/mcp-docs/config.toml`, else under `~/.config`.
    pub fn default_path() -> Option<PathBuf> {
        config_path(std::env::var_os("XDG_CONFIG_HOME"), std::env::home_dir())
    }

    /// A missing file is an empty config.
    pub fn load(path: Option<&Path>) -> Result<Self, ConfigError> {
        match path {
            Some(path) => Ok(read_toml(path)?.unwrap_or_default()),
            None => Ok(Self::default()),
        }
    }
}

fn config_path(xdg: Option<OsString>, home: Option<PathBuf>) -> Option<PathBuf> {
    // The XDG specification says to ignore a relative value.
    let base = xdg
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| Some(home?.join(".config")))?;
    Some(base.join("mcp-docs").join("config.toml"))
}

/// The Project Config holds identity only, so anything else in it is a mistake.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfig {
    pub project: ProjectId,
    /// A display name.
    pub name: Option<String>,
}

impl ProjectConfig {
    /// The Project Config of the worktree at `root`, if it has one.
    pub fn load(root: &Path) -> Result<Option<Self>, ConfigError> {
        read_toml(&root.join(PROJECT_CONFIG))
    }
}

fn read_toml<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, ConfigError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ConfigError::Read {
                path: path.to_owned(),
                source,
            });
        }
    };
    toml::from_str(&text)
        .map(Some)
        .map_err(|error| ConfigError::Parse {
            path: path.to_owned(),
            reason: error.to_string(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_user_config_honours_xdg_config_home() {
        let home = Some(PathBuf::from("/home/test"));
        let under_home = Some(PathBuf::from("/home/test/.config/mcp-docs/config.toml"));
        assert_eq!(
            config_path(Some("/xdg".into()), home.clone()),
            Some(PathBuf::from("/xdg/mcp-docs/config.toml"))
        );
        assert_eq!(config_path(None, home.clone()), under_home);
        assert_eq!(
            config_path(Some("relative".into()), home.clone()),
            under_home
        );
        assert_eq!(config_path(Some("".into()), home), under_home);
        assert_eq!(config_path(None, None), None);
    }

    #[test]
    fn the_user_config_ignores_what_it_does_not_know_yet() {
        let config: UserConfig = toml::from_str(
            r#"
            default_store = "personal"
            [stores.personal]
            url = "s3://bucket/mcp-docs"
            region = "auto"
            credentials = { helper = "wrangler" }
            [projects]
            mcp-docs = "personal"
            "#,
        )
        .unwrap();
        assert_eq!(config.default_store.as_deref(), Some("personal"));
        assert_eq!(config.stores["personal"].url, "s3://bucket/mcp-docs");
        assert_eq!(config.projects["mcp-docs"], "personal");
    }

    #[test]
    fn the_project_config_holds_identity_only() {
        let named: ProjectConfig = toml::from_str("project = \"demo\"\nname = \"Demo\"").unwrap();
        assert_eq!(named.project.as_str(), "demo");
        for bad in [
            "",
            "project = \"Not A Slug\"",
            "project = \"demo\"\nstore = \"elsewhere\"",
        ] {
            assert!(toml::from_str::<ProjectConfig>(bad).is_err(), "{bad:?}");
        }
    }
}
