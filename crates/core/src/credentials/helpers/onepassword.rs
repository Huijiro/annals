//! The `1password` helper: keys kept in the fields of a 1Password item.

use std::time::Duration;

use jiff::Timestamp;
use serde::Deserialize;

use super::capture;
use crate::credentials::CredentialError;
use crate::credentials::config::FieldLabels;
use crate::credentials::host::Host;
use crate::credentials::keys::Keys;
use crate::credentials::process::TIMEOUT;

/// The desktop app waits for a person to approve the request.
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(60);
const SERVICE_ACCOUNT_TOKEN: &str = "OP_SERVICE_ACCOUNT_TOKEN";

pub(super) struct Item<'a> {
    pub item: &'a str,
    pub vault: Option<&'a str>,
    pub account: Option<&'a str>,
    pub token: Option<&'a str>,
    pub fields: &'a FieldLabels,
}

/// A service account or a Connect server never asks a person anything.
fn timeout(host: &Host, token: Option<&str>) -> Duration {
    let unattended = token.is_some()
        || host.var(SERVICE_ACCOUNT_TOKEN).is_some()
        || host.var("OP_CONNECT_HOST").is_some();
    if unattended {
        TIMEOUT
    } else {
        APPROVAL_TIMEOUT
    }
}

pub(super) async fn read(
    host: &Host,
    from: &str,
    wanted: &Item<'_>,
) -> Result<Keys, CredentialError> {
    #[derive(Deserialize)]
    struct Found {
        fields: Vec<Field>,
    }

    #[derive(Deserialize)]
    struct Field {
        label: Option<String>,
        value: Option<String>,
    }

    let mut argv = vec![
        "op",
        "item",
        "get",
        wanted.item,
        "--format",
        "json",
        "--reveal",
    ];
    if let Some(vault) = wanted.vault {
        argv.extend(["--vault", vault]);
    }
    if let Some(account) = wanted.account {
        argv.extend(["--account", account]);
    }
    let extra: Vec<(&str, &str)> = wanted
        .token
        .map(|token| (SERVICE_ACCOUNT_TOKEN, token))
        .into_iter()
        .collect();
    let next = "Sign in to 1Password and approve the request in the app, or set \
                OP_SERVICE_ACCOUNT_TOKEN, and check the item and vault";
    let output = capture(
        host,
        from,
        &argv,
        &extra,
        timeout(host, wanted.token),
        |_| next.to_owned(),
    )
    .await?;
    let found: Found = serde_json::from_slice(&output.stdout)
        .map_err(|_| CredentialError::new(from, "op did not print the item as JSON", next))?;
    let value = |label: &str| {
        found
            .fields
            .iter()
            .find(|field| {
                field
                    .label
                    .as_deref()
                    .is_some_and(|found| found.eq_ignore_ascii_case(label))
            })
            .and_then(|field| field.value.clone())
            .filter(|value| !value.is_empty())
    };
    let labels = wanted.fields;
    let fix = "Give the item those fields, or name yours with `fields` in the User Config";
    let required = |label: &str| {
        value(label).ok_or_else(|| {
            CredentialError::new(
                from,
                format!("the item has no field labelled {label:?}"),
                fix,
            )
        })
    };
    let access_key_id = required(&labels.access_key_id)?;
    let secret_access_key = required(&labels.secret_access_key)?;
    let expiration = value(&labels.expiration)
        .map(|written| written.parse::<Timestamp>())
        .transpose()
        .map_err(|_| {
            CredentialError::new(
                from,
                format!("the field {:?} is not an RFC 3339 time", labels.expiration),
                fix,
            )
        })?;
    Keys::checked(
        access_key_id,
        secret_access_key,
        value(&labels.session_token),
        expiration,
        Timestamp::now(),
    )
    .map_err(|problem| CredentialError::new(from, problem, "Update the item's fields"))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::*;
    use crate::credentials::CacheLocation;

    #[test]
    fn only_the_desktop_app_gets_a_minute() {
        let mut host = Host {
            vars: BTreeMap::new(),
            home: PathBuf::new(),
            cloudflare_api: String::new(),
            cache: CacheLocation::Off,
            cached_only: false,
        };
        assert_eq!(timeout(&host, None), Duration::from_secs(60));
        assert_eq!(timeout(&host, Some("t")), Duration::from_secs(10));
        for name in [SERVICE_ACCOUNT_TOKEN, "OP_CONNECT_HOST"] {
            host.vars = BTreeMap::from([(name.into(), "x".into())]);
            assert_eq!(timeout(&host, None), Duration::from_secs(10));
        }
    }
}
