//! The two config files (spec §2, ADR 0004).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use std::sync::Arc;

use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::hooks::PrePushMode;
use crate::credentials::{CredentialsConfig, Host, StoreCredentials};
use crate::store::{Addressing, ProjectId, S3Location, S3Settings, StoreError, StoreId};

/// The committed file in a repository that names its Project.
pub const PROJECT_CONFIG: &str = ".annals.toml";

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {}: {source}. Fix its permissions and retry", path.display())]
    Read { path: PathBuf, source: io::Error },
    #[error("{} is not valid: {reason}. Fix the file and retry", path.display())]
    Parse { path: PathBuf, reason: String },
}

/// The per-user, never-committed config. Keys it does not know are left for later versions to
/// read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct UserConfig {
    pub default_store: Option<String>,
    #[serde(default)]
    pub stores: BTreeMap<String, StoreConfig>,
    /// Project id to Store name.
    #[serde(default)]
    pub projects: BTreeMap<String, String>,
    #[serde(default)]
    pub hooks: HookSettings,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct HookSettings {
    pub pre_push: Option<PrePushMode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StoreConfig {
    pub url: String,
    /// The Store ID, recorded by `store add` so that cached credentials are found before the
    /// Store has been read.
    pub store_id: Option<StoreId>,
    /// The S3 endpoint; none for AWS itself.
    pub endpoint: Option<String>,
    pub region: Option<String>,
    pub addressing: Option<Addressing>,
    pub credentials: Option<CredentialsConfig>,
}

/// Everything needed to open an `s3://` Store.
#[derive(Debug)]
pub struct S3Target {
    pub location: S3Location,
    pub settings: S3Settings,
    pub credentials: Arc<StoreCredentials>,
}

impl StoreConfig {
    pub fn s3(&self, host: Arc<Host>) -> Result<S3Target, StoreError> {
        let location = S3Location::parse(&self.url)?;
        let credentials = self.credentials.clone().ok_or_else(|| {
            StoreError::Settings(format!(
                "the Store at {} has no `credentials` in the User Config. Add them, or set the \
                 Store up with `annals store add`",
                self.url
            ))
        })?;
        let settings = S3Settings {
            endpoint: self.endpoint.clone(),
            region: self.region.clone(),
            addressing: self.addressing.unwrap_or_default(),
        };
        let destination = format!("{location:?}\n{settings:?}");
        let credentials = Arc::new(StoreCredentials::new(
            credentials,
            location.scope(),
            &destination,
            self.store_id,
            host,
        ));
        Ok(S3Target {
            location,
            settings,
            credentials,
        })
    }
}

impl UserConfig {
    /// `$XDG_CONFIG_HOME/annals/config.toml`, else under `~/.config`.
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
    Some(base.join("annals").join("config.toml"))
}

/// Whether a Project may be kept in the In-repo Store of whoever has configured no other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorePolicy {
    /// It may not: without a Store in the User Config, every operation fails.
    Required,
}

/// The Project Config holds identity, and whether that identity needs a shared Store. Where
/// the Store is stays out of it, so anything else in it is a mistake.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectConfig {
    pub project: ProjectId,
    /// A display name.
    pub name: Option<String>,
    pub store: Option<StorePolicy>,
}

impl ProjectConfig {
    pub fn requires_store(&self) -> bool {
        self.store == Some(StorePolicy::Required)
    }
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
            reason: locate(&text, &error),
        })
}

/// The line and message of a parse error, without quoting the line: a mistake may have put a
/// secret on it.
fn locate(text: &str, error: &toml::de::Error) -> String {
    match error.span() {
        Some(span) => {
            let before = &text.as_bytes()[..span.start.min(text.len())];
            let line = before.iter().filter(|byte| **byte == b'\n').count() + 1;
            format!("line {line}: {}", error.message())
        }
        None => error.message().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_user_config_honours_xdg_config_home() {
        let home = Some(PathBuf::from("/home/test"));
        let under_home = Some(PathBuf::from("/home/test/.config/annals/config.toml"));
        assert_eq!(
            config_path(Some("/xdg".into()), home.clone()),
            Some(PathBuf::from("/xdg/annals/config.toml"))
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
            url = "s3://bucket/annals"
            region = "auto"
            credentials = { helper = "wrangler", account_id = "a", parent_access_key_id = "p" }
            added_later = true
            [projects]
            annals = "personal"
            "#,
        )
        .unwrap();
        assert_eq!(config.default_store.as_deref(), Some("personal"));
        assert_eq!(config.stores["personal"].url, "s3://bucket/annals");
        assert_eq!(config.projects["annals"], "personal");
    }

    #[test]
    fn a_bad_user_config_is_reported_without_quoting_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[stores.s]\nurl = \"s3://b\"\ncredentials = { secret_access_key = \
             \"THISISAVERYLONGANDVERYOBVIOUSTESTSECRET\" }\n",
        )
        .unwrap();
        let error = UserConfig::load(Some(&path)).unwrap_err().to_string();
        assert!(error.contains("line 3"), "{error}");
        assert!(error.contains("never written"), "{error}");
        assert!(!error.contains("OBVIOUSTEST"), "{error}");
    }

    #[test]
    fn an_s3_store_needs_credentials() {
        let mut config: StoreConfig = toml::from_str("url = \"s3://bucket/prefix\"").unwrap();
        let host = Arc::new(Host::current());
        let error = config.s3(host.clone()).unwrap_err();
        assert!(matches!(error, StoreError::Settings(_)), "{error}");
        config.credentials = Some(CredentialsConfig::Env(Default::default()));
        let target = config.s3(host).unwrap();
        assert_eq!(target.location.prefix, "prefix");
        assert_eq!(target.settings.addressing, Addressing::Path);
    }

    #[test]
    fn the_project_config_holds_identity_only() {
        let named: ProjectConfig = toml::from_str("project = \"demo\"\nname = \"Demo\"").unwrap();
        assert_eq!(named.project.as_str(), "demo");
        assert!(!named.requires_store());
        let strict: ProjectConfig =
            toml::from_str("project = \"demo\"\nstore = \"required\"").unwrap();
        assert!(strict.requires_store());
        for bad in [
            "",
            "project = \"Not A Slug\"",
            "project = \"demo\"\nstore = \"elsewhere\"",
        ] {
            assert!(toml::from_str::<ProjectConfig>(bad).is_err(), "{bad:?}");
        }
    }
}
