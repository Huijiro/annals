//! Turning a [`CredentialsConfig`] into keys. The hidden `mcp-docs credentials <helper>`
//! commands and Stores both come through [`fetch`].

mod cloudflare;
mod onepassword;

use std::time::Duration;

use jiff::Timestamp;

use super::config::{CredentialsConfig, EnvCredentials, Helper, SecretSource};
use super::host::Host;
use super::keys::Keys;
use super::process::{self, Output, TIMEOUT};
use super::{CredentialError, keychain};

pub use cloudflare::{Account, wrangler_accounts};

/// What temporary credentials are limited to: a Store's bucket and key prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub bucket: String,
    /// Without slashes at either end; empty for the whole bucket.
    pub prefix: String,
}

/// Gets keys from their source, uncached. `scope` limits temporary credentials; without it the
/// `r2-token` helper gives the long-lived keys of its token, and `wrangler` cannot work.
pub async fn fetch(
    host: &Host,
    config: &CredentialsConfig,
    scope: Option<&Scope>,
) -> Result<Keys, CredentialError> {
    let from = config.describe();
    match config {
        CredentialsConfig::Env(names) => from_env(host, &from, names),
        CredentialsConfig::Command(argv) => {
            let output = capture(host, &from, &borrow(argv), &[], TIMEOUT, |_| {
                "Run the command yourself to see why it fails, and fix it".to_owned()
            })
            .await?;
            process_json(
                &from,
                &output.stdout,
                "Make the command print AWS credential_process JSON",
            )
        }
        CredentialsConfig::Helper(helper) => match helper {
            Helper::AwsProfile { profile } => aws_profile(host, &from, profile).await,
            Helper::R2Token {
                account_id,
                token,
                temporary,
                ttl_seconds,
            } => {
                let token = secret(host, &from, token).await?;
                let scope = scope.filter(|_| *temporary);
                cloudflare::r2_token(host, &from, account_id, &token, scope, *ttl_seconds).await
            }
            Helper::Wrangler {
                account_id,
                parent_access_key_id,
                profile,
                ttl_seconds,
            } => {
                let scope = scope.ok_or_else(|| {
                    CredentialError::new(
                        &from,
                        "temporary credentials need a bucket",
                        "Pass --bucket",
                    )
                })?;
                cloudflare::wrangler(
                    host,
                    &from,
                    account_id,
                    parent_access_key_id,
                    profile.as_deref(),
                    scope,
                    *ttl_seconds,
                )
                .await
            }
            Helper::OnePassword {
                item,
                vault,
                account,
                token,
                fields,
            } => {
                let token = match token {
                    Some(source) => Some(secret(host, &from, source).await?),
                    None => None,
                };
                let request = onepassword::Item {
                    item,
                    vault: vault.as_deref(),
                    account: account.as_deref(),
                    token: token.as_deref(),
                    fields,
                };
                onepassword::read(host, &from, &request).await
            }
            Helper::Keychain { name } => {
                let stored = keychain::read(host, name).await?;
                process_json(
                    &from,
                    stored.as_bytes(),
                    "Store the whole credential_process JSON as one line of ASCII",
                )
            }
        },
    }
}

fn from_env(host: &Host, from: &str, names: &EnvCredentials) -> Result<Keys, CredentialError> {
    let next = |name: &str| {
        format!(
            "Set {name} in the environment of mcp-docs. MCP clients may start servers with \
             fewer variables than your shell has"
        )
    };
    let required = |name: &str| {
        host.var(name)
            .map(str::to_owned)
            .ok_or_else(|| CredentialError::new(from, format!("{name} is not set"), next(name)))
    };
    let access_key_id = required(&names.access_key_id)?;
    let secret_access_key = required(&names.secret_access_key)?;
    let session_token = names
        .session_token
        .as_deref()
        .and_then(|name| host.var(name))
        .map(str::to_owned);
    Keys::checked(
        access_key_id,
        secret_access_key,
        session_token,
        None,
        Timestamp::now(),
    )
    .map_err(|problem| CredentialError::new(from, problem, "Check the variables' values"))
}

async fn aws_profile(host: &Host, from: &str, profile: &str) -> Result<Keys, CredentialError> {
    let next = format!(
        "If the profile signs in with SSO, run `aws sso login --profile {profile}`; otherwise \
         check it with `aws configure list --profile {profile}`"
    );
    let argv = [
        "aws",
        "configure",
        "export-credentials",
        "--profile",
        profile,
        "--format",
        "process",
    ];
    let output = capture(host, from, &argv, &[], TIMEOUT, |_| next.clone()).await?;
    process_json(from, &output.stdout, &next)
}

/// A helper's own secret.
async fn secret(host: &Host, from: &str, source: &SecretSource) -> Result<String, CredentialError> {
    match source {
        SecretSource::Env(name) => host.var(name).map(str::to_owned).ok_or_else(|| {
            CredentialError::new(
                from,
                format!("{name} is not set"),
                format!("Set {name} in the environment of mcp-docs"),
            )
        }),
        SecretSource::Keychain(account) => keychain::read(host, account).await,
        SecretSource::Command(argv) => {
            let next = "Make the secret command print the secret alone, on one line";
            let output =
                capture(host, from, &borrow(argv), &[], TIMEOUT, |_| next.to_owned()).await?;
            let text = std::str::from_utf8(&output.stdout)
                .map(|text| text.trim_end_matches(['\n', '\r']))
                .ok()
                .filter(|text| !text.is_empty() && !text.contains(char::is_whitespace));
            text.map(str::to_owned).ok_or_else(|| {
                CredentialError::new(from, "the secret command's output is not one secret", next)
            })
        }
    }
}

fn borrow(argv: &[String]) -> Vec<&str> {
    argv.iter().map(String::as_str).collect()
}

/// Runs a command that must succeed. `next` turns a failure into the step to take.
async fn capture(
    host: &Host,
    from: &str,
    argv: &[&str],
    extra: &[(&str, &str)],
    timeout: Duration,
    next: impl Fn(&Output) -> String,
) -> Result<Output, CredentialError> {
    let output = process::run(host, argv, extra, timeout)
        .await
        .map_err(|error| {
            let step = match &error {
                process::RunError::NotFound(program) => {
                    format!("Install {program:?}, or add its directory to PATH")
                }
                _ => "Run the command yourself to see why it fails".to_owned(),
            };
            CredentialError::new(from, error.to_string(), step)
        })?;
    if !output.status.success() {
        return Err(CredentialError::new(from, output.failure(), next(&output)));
    }
    Ok(output)
}

fn process_json(from: &str, bytes: &[u8], next: &str) -> Result<Keys, CredentialError> {
    Keys::from_process_json(bytes, Timestamp::now())
        .map_err(|problem| CredentialError::new(from, problem, next))
}
