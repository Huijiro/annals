//! Cached keys can be revoked or expire early. A request refused for its credentials evicts them
//! and is tried once more with new ones (spec §8).

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::{self, BoxStream};
use futures::{StreamExt, TryFutureExt};
use object_store::path::Path;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore,
    ObjectStoreExt, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result,
};

use crate::credentials::StoreCredentials;

const DELETES_AT_ONCE: usize = 8;
/// Refusals that S3-compatible services answer with other statuses than 401 and 403.
const REFUSALS: [&str; 4] = [
    "ExpiredToken",
    "InvalidAccessKeyId",
    "InvalidToken",
    "TokenRefreshRequired",
];

fn refused(error: &object_store::Error) -> bool {
    match error {
        object_store::Error::PermissionDenied { .. }
        | object_store::Error::Unauthenticated { .. } => true,
        object_store::Error::Generic { source, .. } => {
            let said = source.to_string();
            REFUSALS.iter().any(|code| said.contains(code))
        }
        _ => false,
    }
}

#[derive(Debug, Clone)]
pub(super) struct Reauthenticating {
    inner: Arc<dyn ObjectStore>,
    credentials: Arc<StoreCredentials>,
}

impl Reauthenticating {
    pub fn new(inner: Arc<dyn ObjectStore>, credentials: Arc<StoreCredentials>) -> Self {
        Self { inner, credentials }
    }

    async fn retrying<T, F>(&self, request: impl Fn() -> F) -> Result<T>
    where
        F: Future<Output = Result<T>>,
    {
        let seen = self.credentials.rejections();
        match request().await {
            Err(error) if refused(&error) => {
                self.credentials.reject(seen).await;
                request().await
            }
            answer => answer,
        }
    }
}

impl fmt::Display for Reauthenticating {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.fmt(f)
    }
}

#[async_trait]
impl ObjectStore for Reauthenticating {
    async fn put_opts(
        &self,
        location: &Path,
        payload: PutPayload,
        opts: PutOptions,
    ) -> Result<PutResult> {
        // A refused write wrote nothing, so a create-only write keeps its meaning when repeated.
        self.retrying(|| self.inner.put_opts(location, payload.clone(), opts.clone()))
            .await
    }

    async fn put_multipart_opts(
        &self,
        location: &Path,
        opts: PutMultipartOptions,
    ) -> Result<Box<dyn MultipartUpload>> {
        self.retrying(|| self.inner.put_multipart_opts(location, opts.clone()))
            .await
    }

    async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult> {
        self.retrying(|| self.inner.get_opts(location, options.clone()))
            .await
    }

    fn delete_stream(
        &self,
        locations: BoxStream<'static, Result<Path>>,
    ) -> BoxStream<'static, Result<Path>> {
        let this = self.clone();
        locations
            .map(move |location| {
                let this = this.clone();
                async move {
                    let location = location?;
                    this.retrying(|| this.inner.delete(&location))
                        .map_ok(|()| location.clone())
                        .await
                }
            })
            .buffered(DELETES_AT_ONCE)
            .boxed()
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        let this = self.clone();
        let prefix = prefix.cloned();
        // Only a refusal of the first page is retried; later pages cannot be replayed.
        let start = async move {
            let seen = this.credentials.rejections();
            let mut listing = this.inner.list(prefix.as_ref());
            match listing.next().await {
                Some(Err(error)) if refused(&error) => {
                    this.credentials.reject(seen).await;
                    this.inner.list(prefix.as_ref())
                }
                Some(first) => stream::iter([first]).chain(listing).boxed(),
                // An ended listing must not be polled again.
                None => stream::empty().boxed(),
            }
        };
        stream::once(start).flatten().boxed()
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
        self.retrying(|| self.inner.list_with_delimiter(prefix))
            .await
    }

    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> Result<()> {
        self.retrying(|| self.inner.copy_opts(from, to, options.clone()))
            .await
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use futures::TryStreamExt;
    use object_store::CredentialProvider;
    use object_store::aws::AwsCredential;
    use object_store::memory::InMemory;

    use super::*;
    use crate::credentials::{CacheLocation, CredentialsConfig, Host, Scope};
    use crate::store::StoreId;

    /// Accepts only keys whose id is `accepted`, as a bucket would.
    #[derive(Debug)]
    struct Guarded {
        inner: InMemory,
        credentials: Arc<StoreCredentials>,
        accepted: &'static str,
        requests: AtomicUsize,
    }

    impl Guarded {
        async fn check(&self) -> Result<()> {
            self.requests.fetch_add(1, Ordering::SeqCst);
            let keys: Arc<AwsCredential> = self.credentials.get_credential().await?;
            if keys.key_id == self.accepted {
                Ok(())
            } else {
                Err(object_store::Error::PermissionDenied {
                    path: String::new(),
                    source: "InvalidAccessKeyId".into(),
                })
            }
        }
    }

    impl fmt::Display for Guarded {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("Guarded")
        }
    }

    #[async_trait]
    impl ObjectStore for Guarded {
        async fn put_opts(
            &self,
            location: &Path,
            payload: PutPayload,
            opts: PutOptions,
        ) -> Result<PutResult> {
            self.check().await?;
            self.inner.put_opts(location, payload, opts).await
        }

        async fn put_multipart_opts(
            &self,
            location: &Path,
            opts: PutMultipartOptions,
        ) -> Result<Box<dyn MultipartUpload>> {
            self.inner.put_multipart_opts(location, opts).await
        }

        async fn get_opts(&self, location: &Path, options: GetOptions) -> Result<GetResult> {
            self.check().await?;
            self.inner.get_opts(location, options).await
        }

        fn delete_stream(
            &self,
            locations: BoxStream<'static, Result<Path>>,
        ) -> BoxStream<'static, Result<Path>> {
            self.inner.delete_stream(locations)
        }

        /// Like an S3 listing, this panics if it is polled after its end.
        fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
            stream::unfold(self.inner.list(prefix), |mut listing| async move {
                listing.next().await.map(|found| (found, listing))
            })
            .boxed()
        }

        async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> {
            self.inner.list_with_delimiter(prefix).await
        }

        async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> Result<()> {
            self.inner.copy_opts(from, to, options).await
        }
    }

    /// A credential command that gives `…KEY1`, then `…KEY2`, and so on.
    fn counting(home: &std::path::Path) -> Arc<StoreCredentials> {
        let script = "n=$(($(cat count 2>/dev/null || echo 0) + 1)); echo $n > count; \
            printf '{\"Version\":1,\"AccessKeyId\":\"THISISAVERYOBVIOUSTESTKEY%s\",\
            \"SecretAccessKey\":\"THISISAVERYLONGANDVERYOBVIOUSTESTSECRET\"}' $n";
        let host = Host {
            vars: BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())]),
            home: home.to_owned(),
            cloudflare_api: String::new(),
            cache: CacheLocation::Directory(home.join("cache")),
            cached_only: false,
        };
        let command = ["sh", "-c", script].map(str::to_owned).to_vec();
        let scope = Scope {
            bucket: "b".to_owned(),
            prefix: String::new(),
        };
        Arc::new(StoreCredentials::new(
            CredentialsConfig::Command(command),
            scope,
            "test",
            Some(StoreId(uuid::Uuid::new_v4())),
            Arc::new(host),
        ))
    }

    fn guarded(home: &std::path::Path, accepted: &'static str) -> (Arc<Guarded>, Reauthenticating) {
        let credentials = counting(home);
        let inner = Arc::new(Guarded {
            inner: InMemory::new(),
            credentials: credentials.clone(),
            accepted,
            requests: AtomicUsize::new(0),
        });
        (inner.clone(), Reauthenticating::new(inner, credentials))
    }

    #[tokio::test]
    async fn refused_keys_are_evicted_and_the_request_tried_once_more() {
        let home = tempfile::tempdir().unwrap();
        let (inner, store) = guarded(home.path(), "THISISAVERYOBVIOUSTESTKEY2");
        store.put(&Path::from("a"), "x".into()).await.unwrap();
        assert_eq!(inner.requests.load(Ordering::SeqCst), 2);
        // The new keys are kept, in memory and in the cache.
        store.get(&Path::from("a")).await.unwrap();
        assert_eq!(inner.requests.load(Ordering::SeqCst), 3);
        let cached = std::fs::read_dir(home.path().join("cache"))
            .unwrap()
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect::<String>();
        assert!(cached.contains("THISISAVERYOBVIOUSTESTKEY2"), "{cached}");
        let listed: Vec<ObjectMeta> = store.list(None).try_collect().await.unwrap();
        assert_eq!(listed.len(), 1);
        let none: Vec<ObjectMeta> = store
            .list(Some(&Path::from("nothing")))
            .try_collect()
            .await
            .unwrap();
        assert!(none.is_empty());
    }

    #[tokio::test]
    async fn a_second_refusal_is_reported() {
        let home = tempfile::tempdir().unwrap();
        let (inner, store) = guarded(home.path(), "NEVERISSUED");
        let error = store.get(&Path::from("a")).await.unwrap_err();
        assert!(
            matches!(error, object_store::Error::PermissionDenied { .. }),
            "{error}"
        );
        assert_eq!(inner.requests.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn expired_tokens_count_as_refusals() {
        let generic = |said: &'static str| object_store::Error::Generic {
            store: "S3",
            source: said.into(),
        };
        assert!(refused(&generic(
            "400 Bad Request: <Code>ExpiredToken</Code>"
        )));
        assert!(!refused(&generic("500 Internal Server Error")));
    }
}
