//! Where a Store's credentials come from (spec §8). Every source ends in the same shape, the AWS
//! `credential_process` JSON. Nothing here writes a secret to a config file or a log: the only
//! place one is kept is the shared credential cache.

mod cache;
mod config;
mod helpers;
mod host;
mod keychain;
mod keys;
mod process;
mod provider;

pub use config::{CredentialsConfig, EnvCredentials, FieldLabels, Helper, SecretSource};
pub use helpers::{Account, Scope, fetch, wrangler_accounts};
pub use host::{CLOUDFLARE_API, CacheLocation, Host};
pub use keys::Keys;
pub use provider::StoreCredentials;

/// Why credentials could not be had, and what to do about it. It never holds a secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cannot get credentials from {from}: {problem}. {next}")]
pub struct CredentialError {
    /// What was asked, such as "the wrangler helper".
    pub from: String,
    pub problem: String,
    /// The next step to take. A helper never runs a login itself.
    pub next: String,
}

impl CredentialError {
    fn new(from: impl Into<String>, problem: impl Into<String>, next: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            problem: problem.into(),
            next: next.into(),
        }
    }
}
