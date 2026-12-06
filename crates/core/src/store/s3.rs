//! `s3://bucket/prefix` Stores: the shared layout of [`ObjectBackend`] in an S3-compatible
//! bucket.
//!
//! Only create-only writes (`If-None-Match: *`) are relied on. `If-Match` is never sent,
//! because R2 was seen ignoring a stale one (ADR 0006, GitHub issue #22).

use std::sync::Arc;
use std::time::Duration;

use object_store::aws::AmazonS3Builder;
use object_store::path::Path as Key;
use object_store::prefix::PrefixStore;
use object_store::{ClientOptions, ObjectStore, RetryConfig};
use serde::{Deserialize, Serialize};

use super::reauth::Reauthenticating;
use super::types::{Result, StoreError};
use super::{ObjectBackend, Store as _};
use crate::credentials::{Scope, StoreCredentials};

const DEFAULT_REGION: &str = "us-east-1";
// Shorter than `object_store`'s three minutes, since someone is usually waiting.
const MAX_RETRIES: usize = 4;
const RETRY_TIMEOUT: Duration = Duration::from_secs(20);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How the bucket appears in request URLs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Addressing {
    /// `https://endpoint/bucket/key`
    #[default]
    Path,
    /// `https://bucket.endpoint/key`
    Virtual,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct S3Settings {
    /// None for AWS itself.
    pub endpoint: Option<String>,
    pub region: Option<String>,
    pub addressing: Addressing,
}

/// The bucket and key prefix an `s3://` URL names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Location {
    pub bucket: String,
    /// Without slashes at either end; empty for the root of the bucket.
    pub prefix: String,
}

impl S3Location {
    pub fn parse(url: &str) -> Result<Self> {
        let invalid = |reason: &str| StoreError::InvalidUrl {
            url: url.to_owned(),
            reason: reason.to_owned(),
        };
        let rest = url
            .strip_prefix("s3://")
            .ok_or_else(|| invalid("expected s3://bucket/prefix"))?;
        let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
        let named = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
        if !bucket.starts_with(named)
            || !bucket
                .chars()
                .all(|c| named(c) || matches!(c, '.' | '-' | '_'))
        {
            return Err(invalid(
                "a bucket name holds lowercase letters, digits, '.', '-' and '_'",
            ));
        }
        let prefix = prefix.strip_suffix('/').unwrap_or(prefix);
        let plain = prefix.is_empty()
            || prefix.split('/').all(|segment| {
                !matches!(segment, "" | "." | "..")
                    && segment
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            });
        if !plain {
            return Err(invalid(
                "the prefix is '/'-separated segments of letters, digits, '.', '-' and '_'",
            ));
        }
        Ok(Self {
            bucket: bucket.to_owned(),
            prefix: prefix.to_owned(),
        })
    }

    /// What temporary credentials for this Store are limited to.
    pub fn scope(&self) -> Scope {
        Scope {
            bucket: self.bucket.clone(),
            prefix: self.prefix.clone(),
        }
    }
}

/// The endpoint requests go to. With virtual-hosted addressing `object_store` expects the bucket
/// to be part of it already.
fn request_endpoint(
    endpoint: &str,
    bucket: &str,
    addressing: Addressing,
) -> std::result::Result<String, String> {
    let (scheme, host) = endpoint
        .split_once("://")
        .filter(|(scheme, _)| matches!(*scheme, "http" | "https"))
        .ok_or("the endpoint is an http:// or https:// URL")?;
    let host = host.trim_end_matches('/');
    if host.is_empty() || host.contains(['@', '?', '#', ' ']) {
        return Err("the endpoint is a host, with no user, query or fragment".to_owned());
    }
    let prefixed = addressing == Addressing::Virtual && !host.starts_with(&format!("{bucket}."));
    Ok(if prefixed {
        format!("{scheme}://{bucket}.{host}")
    } else {
        format!("{scheme}://{host}")
    })
}

/// The objects under a Store's prefix. A request refused for its credentials evicts them and is
/// tried once more.
pub fn s3_objects(
    location: &S3Location,
    settings: &S3Settings,
    credentials: Arc<StoreCredentials>,
) -> Result<Arc<dyn ObjectStore>> {
    let options = ClientOptions::new()
        .with_connect_timeout(CONNECT_TIMEOUT)
        .with_timeout(REQUEST_TIMEOUT);
    let retry = RetryConfig {
        max_retries: MAX_RETRIES,
        retry_timeout: RETRY_TIMEOUT,
        ..RetryConfig::default()
    };
    let mut builder = AmazonS3Builder::new()
        .with_client_options(options)
        .with_retry(retry)
        .with_bucket_name(&location.bucket)
        .with_region(settings.region.as_deref().unwrap_or(DEFAULT_REGION))
        .with_virtual_hosted_style_request(settings.addressing == Addressing::Virtual)
        .with_credentials(credentials.clone());
    if let Some(endpoint) = &settings.endpoint {
        let endpoint = request_endpoint(endpoint, &location.bucket, settings.addressing).map_err(
            |reason| StoreError::InvalidUrl {
                url: endpoint.clone(),
                reason,
            },
        )?;
        // Plain HTTP only when the User Config spells it out, as for a MinIO on this machine.
        builder = builder
            .with_allow_http(endpoint.starts_with("http://"))
            .with_endpoint(endpoint);
    }
    let bucket = builder.build()?;
    let prefix = Key::parse(&location.prefix).map_err(|error| StoreError::InvalidKey {
        key: location.prefix.clone(),
        reason: error.to_string(),
    })?;
    Ok(Arc::new(Reauthenticating::new(
        Arc::new(PrefixStore::new(bucket, prefix)),
        credentials,
    )))
}

/// Opens the Store in a bucket. With `create` unset nothing is written, and a missing Store is
/// `None`.
pub async fn open_s3(
    location: &S3Location,
    settings: &S3Settings,
    credentials: Arc<StoreCredentials>,
    create: bool,
) -> Result<Option<ObjectBackend>> {
    let objects = s3_objects(location, settings, credentials.clone())?;
    let provider = format!(
        "the bucket {:?} at {}",
        location.bucket,
        settings.endpoint.as_deref().unwrap_or("AWS S3")
    );
    let backend = if create {
        Some(ObjectBackend::open(objects, provider).await?)
    } else {
        ObjectBackend::open_existing(objects, provider).await?
    };
    if let Some(backend) = &backend {
        credentials.bind(backend.id()).await;
    }
    Ok(backend)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_name_a_bucket_and_a_prefix() {
        let parsed = |url: &str| {
            S3Location::parse(url)
                .ok()
                .map(|found| (found.bucket, found.prefix))
        };
        let some = |bucket: &str, prefix: &str| Some((bucket.to_owned(), prefix.to_owned()));
        assert_eq!(parsed("s3://my-bucket"), some("my-bucket", ""));
        assert_eq!(parsed("s3://my-bucket/"), some("my-bucket", ""));
        assert_eq!(parsed("s3://b.c/mcp-docs"), some("b.c", "mcp-docs"));
        assert_eq!(parsed("s3://b/a/B_2/"), some("b", "a/B_2"));
        for bad in [
            "s3://",
            "s3:///prefix",
            "s3://Bucket",
            "s3://user:pass@bucket",
            "s3://-bucket",
            "s3://b//a",
            "s3://b/a//",
            "s3://b/../a",
            "s3://b/a?x=1",
            "s3://b/a b",
            "file:///x",
        ] {
            assert_eq!(parsed(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn virtual_addressing_puts_the_bucket_in_the_host() {
        let to = |endpoint, addressing| request_endpoint(endpoint, "bkt", addressing).ok();
        let some = |url: &str| Some(url.to_owned());
        assert_eq!(
            to("https://t3.storage.dev/", Addressing::Virtual),
            some("https://bkt.t3.storage.dev")
        );
        assert_eq!(
            to("https://bkt.t3.storage.dev", Addressing::Virtual),
            some("https://bkt.t3.storage.dev")
        );
        assert_eq!(
            to("http://localhost:9000", Addressing::Path),
            some("http://localhost:9000")
        );
        for bad in ["localhost:9000", "ftp://x", "https://", "https://user@host"] {
            assert_eq!(to(bad, Addressing::Path), None, "{bad}");
        }
    }
}
