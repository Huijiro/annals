//! One Store's credentials: held in memory, shared between processes through the cache, and
//! handed to `object_store` as its credential provider.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use jiff::Timestamp;
use object_store::CredentialProvider;
use object_store::aws::AwsCredential;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use super::CredentialError;
use super::cache::{self, Held};
use super::config::CredentialsConfig;
use super::helpers::{Scope, fetch};
use super::host::Host;
use super::keys::Keys;
use crate::store::StoreId;

#[derive(Debug)]
pub struct StoreCredentials {
    config: CredentialsConfig,
    scope: Scope,
    host: Arc<Host>,
    /// Of everything the keys were fetched for.
    fingerprint: String,
    rejections: AtomicU64,
    /// Locked while fetching, so that concurrent requests fetch once.
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    /// The cache key. Until a Store has been opened once, it may not be known.
    store: Option<StoreId>,
    held: Option<Held>,
    /// Keys the Store refused, in case they could not be removed from the cache.
    rejected: Option<Keys>,
    cache_problem: Option<String>,
}

impl StoreCredentials {
    /// `destination` identifies where the keys are sent, such as the endpoint and URL.
    pub fn new(
        config: CredentialsConfig,
        scope: Scope,
        destination: &str,
        store: Option<StoreId>,
        host: Arc<Host>,
    ) -> Self {
        let settings = format!("{destination}\n{config:?}");
        let fingerprint = Sha256::digest(settings.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Self {
            config,
            scope,
            host,
            fingerprint,
            rejections: AtomicU64::new(0),
            state: Mutex::new(State {
                store,
                ..State::default()
            }),
        }
    }

    /// Environment variables are read where they are: caching them would only put long-lived
    /// secrets in one more place.
    fn shared(&self) -> bool {
        !matches!(self.config, CredentialsConfig::Env(_))
    }

    /// Keys that are still good, from memory, the shared cache or their source.
    pub async fn keys(&self) -> Result<Keys, CredentialError> {
        let mut state = self.state.lock().await;
        let now = Timestamp::now();
        if let Some(held) = state.held.as_ref().filter(|held| held.usable(now)) {
            return Ok(held.keys.clone());
        }
        if let Some(store) = state.store.filter(|_| self.shared()) {
            match cache::load(&self.host.cache, store, &self.fingerprint, now).await {
                Ok(Some(held)) if state.rejected.as_ref() != Some(&held.keys) => {
                    let keys = held.keys.clone();
                    state.held = Some(held);
                    return Ok(keys);
                }
                Ok(_) => {}
                // The cache only saves work, so the source is asked instead.
                Err(problem) => state.cache_problem = Some(problem),
            }
        }
        self.renew(&mut state).await
    }

    /// Fetches from the source, ignoring what is held or cached.
    pub async fn refresh(&self) -> Result<Keys, CredentialError> {
        self.renew(&mut *self.state.lock().await).await
    }

    async fn renew(&self, state: &mut State) -> Result<Keys, CredentialError> {
        state.held = None;
        // Reading environment variables asks nobody anything.
        if self.host.cached_only && self.shared() {
            return Err(self.not_cached(state));
        }
        let fetched_at = Timestamp::now();
        let keys = fetch(&self.host, &self.config, Some(&self.scope)).await?;
        let held = Held {
            keys: keys.clone(),
            fetched_at,
        };
        self.keep(state, &held).await;
        state.held = Some(held);
        Ok(keys)
    }

    fn not_cached(&self, state: &State) -> CredentialError {
        let (problem, next) = match (state.store, &state.cache_problem) {
            (None, _) => (
                "the User Config records no store_id for this Store, so cached keys cannot be \
                 found"
                    .to_owned(),
                "Add the Store with `mcp-docs store add`, which records it",
            ),
            (Some(_), Some(problem)) => (problem.clone(), "Run `mcp-docs brief` and retry"),
            (Some(_), None) => (
                "it holds no usable keys for this Store".to_owned(),
                "Run `mcp-docs brief` to fetch them",
            ),
        };
        CredentialError::new("the shared credential cache", problem, next)
    }

    async fn keep(&self, state: &mut State, held: &Held) {
        if let Some(store) = state.store.filter(|_| self.shared())
            && let Err(problem) =
                cache::save(&self.host.cache, store, &self.fingerprint, held).await
        {
            state.cache_problem = Some(problem);
        }
    }

    /// Called once the Store has been opened, which tells its Store ID for certain.
    pub async fn bind(&self, store: StoreId) {
        let mut state = self.state.lock().await;
        if state.store == Some(store) {
            return;
        }
        state.store = Some(store);
        if let Some(held) = state.held.clone() {
            self.keep(&mut state, &held).await;
        }
    }

    /// How often keys have been rejected. Read before a request, and given to
    /// [`reject`](Self::reject) if it fails.
    pub fn rejections(&self) -> u64 {
        self.rejections.load(Ordering::SeqCst)
    }

    /// Evicts the keys a request was refused with, unless that happened since the request read
    /// `seen`, in which case newer keys are already on the way.
    pub async fn reject(&self, seen: u64) {
        let mut state = self.state.lock().await;
        if self.rejections() != seen {
            return;
        }
        self.rejections.fetch_add(1, Ordering::SeqCst);
        let Some(held) = state.held.take() else {
            return;
        };
        if let Some(store) = state.store.filter(|_| self.shared())
            && let Err(problem) = cache::evict(&self.host.cache, store, &held.keys).await
        {
            state.cache_problem = Some(problem);
        }
        state.rejected = Some(held.keys);
    }

    /// Why the shared cache is not working, if it is not.
    pub async fn cache_problem(&self) -> Option<String> {
        self.state.lock().await.cache_problem.clone()
    }
}

#[async_trait]
impl CredentialProvider for StoreCredentials {
    type Credential = AwsCredential;

    async fn get_credential(&self) -> object_store::Result<Arc<AwsCredential>> {
        let keys = self
            .keys()
            .await
            .map_err(|error| object_store::Error::Generic {
                store: "credentials",
                source: Box::new(error),
            })?;
        Ok(Arc::new(AwsCredential {
            key_id: keys.access_key_id,
            secret_key: keys.secret_access_key,
            token: keys.session_token,
        }))
    }
}
