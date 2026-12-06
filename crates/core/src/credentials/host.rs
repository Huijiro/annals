//! What credential sources see of the machine, gathered so tests can substitute it.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

pub const CLOUDFLARE_API: &str = "https://api.cloudflare.com/client/v4";

/// Where the shared credential cache is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheLocation {
    /// One mode-0600 file per Store in this directory.
    Directory(PathBuf),
    /// The OS keychain, on macOS and Windows.
    Keychain,
    /// Nowhere: this machine has no safe place for it.
    Off,
}

#[derive(Clone)]
pub struct Host {
    /// The environment: variables named by the config, and what commands run with.
    pub vars: BTreeMap<OsString, OsString>,
    /// Commands run here, because several tools pick credentials by working directory.
    pub home: PathBuf,
    pub cloudflare_api: String,
    pub cache: CacheLocation,
    /// Only keys that are already cached may be used, and no source is asked: for a git hook,
    /// which must neither wait nor prompt.
    pub cached_only: bool,
}

/// The environment holds secrets, so it is left out.
impl fmt::Debug for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Host")
            .field("home", &self.home)
            .field("cache", &self.cache)
            .field("cached_only", &self.cached_only)
            .finish_non_exhaustive()
    }
}

impl Host {
    pub fn current() -> Self {
        let vars: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
        let home = std::env::home_dir();
        let cache = default_cache(&vars, home.clone());
        Self {
            home: home.unwrap_or_else(std::env::temp_dir),
            cloudflare_api: CLOUDFLARE_API.to_owned(),
            vars,
            cache,
            cached_only: false,
        }
    }

    /// A variable that is set, readable and not empty.
    pub fn var(&self, name: &str) -> Option<&str> {
        self.vars
            .get(&OsString::from(name))
            .and_then(|value| value.to_str())
            .filter(|value| !value.is_empty())
    }
}

/// `$XDG_RUNTIME_DIR`, which is private to the user and gone at logout. Without it, as in many
/// containers and over some SSH setups, the user's cache directory holds the same private files.
fn default_cache(vars: &BTreeMap<OsString, OsString>, home: Option<PathBuf>) -> CacheLocation {
    if cfg!(any(target_os = "macos", target_os = "windows")) {
        return CacheLocation::Keychain;
    }
    let absolute = |name: &str| {
        vars.get(&OsString::from(name))
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    absolute("XDG_RUNTIME_DIR")
        .map(|runtime| runtime.join("mcp-docs"))
        .or_else(|| {
            let cache = absolute("XDG_CACHE_HOME").or_else(|| Some(home?.join(".cache")))?;
            Some(cache.join("mcp-docs").join("credentials"))
        })
        .map_or(CacheLocation::Off, CacheLocation::Directory)
}

#[cfg(all(test, not(any(target_os = "macos", target_os = "windows"))))]
mod tests {
    use super::*;

    #[test]
    fn the_cache_prefers_the_runtime_directory() {
        let vars = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(v)))
                .collect::<BTreeMap<_, _>>()
        };
        let home = Some(PathBuf::from("/home/test"));
        let directory = |path: &str| CacheLocation::Directory(PathBuf::from(path));
        assert_eq!(
            default_cache(&vars(&[("XDG_RUNTIME_DIR", "/run/user/1")]), home.clone()),
            directory("/run/user/1/mcp-docs")
        );
        assert_eq!(
            default_cache(&vars(&[("XDG_RUNTIME_DIR", "relative")]), home.clone()),
            directory("/home/test/.cache/mcp-docs/credentials")
        );
        assert_eq!(
            default_cache(&vars(&[("XDG_CACHE_HOME", "/cache")]), home),
            directory("/cache/mcp-docs/credentials")
        );
        assert_eq!(default_cache(&vars(&[]), None), CacheLocation::Off);
    }
}
