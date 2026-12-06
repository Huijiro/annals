//! The `r2-token` and `wrangler` helpers, which both speak to the Cloudflare API. The behaviour
//! relied on here was checked against a real account (GitHub issue #22).

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Scope, capture};
use crate::credentials::CredentialError;
use crate::credentials::host::Host;
use crate::credentials::keys::Keys;
use crate::credentials::process::{self, TIMEOUT};

const DEFAULT_TTL: u32 = 3600;
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const MESSAGE_SHOWN: usize = 200;

/// Wrangler reads `.env` from where it runs, which would silently change whose token it prints.
const NO_ENV_FILE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Account {
    pub id: String,
    pub name: String,
}

#[derive(Deserialize)]
struct Envelope<T> {
    success: bool,
    #[serde(default = "Vec::new")]
    errors: Vec<ApiError>,
    result: Option<T>,
}

#[derive(Deserialize)]
struct ApiError {
    code: i64,
    message: String,
}

#[derive(Deserialize)]
struct Verified {
    id: String,
    status: String,
    expires_on: Option<Timestamp>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Minted {
    access_key_id: String,
    secret_access_key: String,
    session_token: String,
}

enum Answer<T> {
    Given(T),
    Refused(String),
}

struct Api<'a> {
    client: reqwest::Client,
    base: &'a str,
    from: &'a str,
    bearer: &'a str,
}

impl<'a> Api<'a> {
    fn new(host: &'a Host, from: &'a str, bearer: &'a str) -> Result<Self, CredentialError> {
        let client = reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            .build()
            .map_err(|error| {
                CredentialError::new(from, error.to_string(), "Check this machine's TLS setup")
            })?;
        if bearer.is_empty() || !bearer.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(CredentialError::new(
                from,
                "the token holds spaces or unprintable characters",
                "Check where the token comes from",
            ));
        }
        Ok(Self {
            client,
            base: &host.cloudflare_api,
            from,
            bearer,
        })
    }

    async fn call<T: DeserializeOwned>(
        &self,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Answer<T>, CredentialError> {
        let url = format!("{}{path}", self.base);
        let request = match body {
            Some(body) => self
                .client
                .post(url)
                .header("Content-Type", "application/json")
                .body(body.to_string()),
            None => self.client.get(url),
        };
        let unreachable = |error: reqwest::Error| {
            CredentialError::new(
                self.from,
                format!("the Cloudflare API could not be reached: {error}"),
                "Check your network and retry",
            )
        };
        let response = request
            .bearer_auth(self.bearer)
            .send()
            .await
            .map_err(unreachable)?;
        let status = response.status();
        let bytes = response.bytes().await.map_err(unreachable)?;
        // The body can hold new keys, so a parse failure does not quote it.
        let envelope: Envelope<T> = serde_json::from_slice(&bytes).map_err(|_| {
            CredentialError::new(
                self.from,
                format!("the Cloudflare API gave an unreadable answer (HTTP {status})"),
                "Retry later",
            )
        })?;
        match envelope.result {
            Some(result) if envelope.success && status.is_success() => Ok(Answer::Given(result)),
            _ => {
                let said: Vec<String> = envelope
                    .errors
                    .iter()
                    .map(|error| {
                        let message: String = error.message.chars().take(MESSAGE_SHOWN).collect();
                        format!("{} {message}", error.code)
                    })
                    .collect();
                Ok(Answer::Refused(format!(
                    "HTTP {status}: {}",
                    said.join("; ")
                )))
            }
        }
    }
}

/// A user-owned token verifies at the user endpoint, which answers "Invalid API Token" for it on
/// the account endpoint; account-owned tokens are expected to be the other way round.
async fn verify(api: &Api<'_>, account_id: &str) -> Result<Verified, CredentialError> {
    let next = "Check that the token is active and was copied whole, and that account_id is right";
    let verified = match api.call::<Verified>("/user/tokens/verify", None).await? {
        Answer::Given(verified) => verified,
        Answer::Refused(as_user) => {
            let path = format!("/accounts/{account_id}/tokens/verify");
            match api.call::<Verified>(&path, None).await? {
                Answer::Given(verified) => verified,
                Answer::Refused(as_account) => {
                    return Err(CredentialError::new(
                        api.from,
                        format!(
                            "Cloudflare does not accept the token, as a user token ({as_user}) \
                             or as an account token ({as_account})"
                        ),
                        next,
                    ));
                }
            }
        }
    };
    if verified.status != "active" {
        return Err(CredentialError::new(
            api.from,
            format!("the token is {}", verified.status),
            next,
        ));
    }
    Ok(verified)
}

async fn mint(
    api: &Api<'_>,
    account_id: &str,
    parent: &str,
    scope: &Scope,
    ttl_seconds: Option<u32>,
    next: &str,
) -> Result<Keys, CredentialError> {
    let ttl = ttl_seconds.unwrap_or(DEFAULT_TTL);
    let mut body = json!({
        "bucket": scope.bucket,
        "parentAccessKeyId": parent,
        "permission": "object-read-write",
        "ttlSeconds": ttl,
    });
    if !scope.prefix.is_empty() {
        // The slash keeps `docs` from also covering `docs-private`.
        body["prefixes"] = json!([format!("{}/", scope.prefix)]);
    }
    // The answer carries no expiry, so it is counted from before the request.
    let requested = Timestamp::now();
    let path = format!("/accounts/{account_id}/r2/temp-access-credentials");
    match api.call::<Minted>(&path, Some(&body)).await? {
        Answer::Given(minted) => Keys::checked(
            minted.access_key_id,
            minted.secret_access_key,
            Some(minted.session_token),
            requested
                .checked_add(SignedDuration::from_secs(i64::from(ttl)))
                .ok(),
            requested,
        )
        .map_err(|problem| CredentialError::new(api.from, problem, "Retry later")),
        Answer::Refused(refusal) => Err(CredentialError::new(
            api.from,
            format!("Cloudflare refused to create temporary credentials ({refusal})"),
            next,
        )),
    }
}

/// The keys R2 derives from an API token, or temporary ones limited to `scope`.
pub(super) async fn r2_token(
    host: &Host,
    from: &str,
    account_id: &str,
    token: &str,
    scope: Option<&Scope>,
    ttl_seconds: Option<u32>,
) -> Result<Keys, CredentialError> {
    let api = Api::new(host, from, token)?;
    let verified = verify(&api, account_id).await?;
    match scope {
        Some(scope) => {
            let next = "Give the token Object Read & Write on this bucket";
            mint(&api, account_id, &verified.id, scope, ttl_seconds, next).await
        }
        None => Keys::checked(
            verified.id,
            hex_sha256(token),
            None,
            verified.expires_on,
            Timestamp::now(),
        )
        .map_err(|problem| CredentialError::new(from, problem, "Create a new token")),
    }
}

/// Temporary keys minted with the Wrangler login, as children of a parent R2 token known only by
/// its id.
pub(super) async fn wrangler(
    host: &Host,
    from: &str,
    account_id: &str,
    parent_access_key_id: &str,
    profile: Option<&str>,
    scope: &Scope,
    ttl_seconds: Option<u32>,
) -> Result<Keys, CredentialError> {
    #[derive(Deserialize)]
    struct Printed {
        #[serde(rename = "type")]
        kind: String,
        token: Option<String>,
    }

    let mut argv = vec![
        "wrangler",
        "auth",
        "token",
        "--json",
        "--env-file",
        NO_ENV_FILE,
    ];
    if let Some(profile) = profile {
        argv.extend(["--profile", profile]);
    }
    // Wrangler also says "Not logged in" when it cannot reach the network to renew a login.
    let login = "Run `wrangler login`; if you are logged in, check your network and retry";
    let output = capture(host, from, &argv, &[], TIMEOUT, |_| login.to_owned()).await?;
    let printed: Printed = serde_json::from_slice(&output.stdout)
        .map_err(|_| CredentialError::new(from, "wrangler did not print a token as JSON", login))?;
    let token = printed
        .token
        .filter(|_| matches!(printed.kind.as_str(), "oauth" | "api_token"))
        .ok_or_else(|| {
            CredentialError::new(
                from,
                format!("wrangler is set up with {:?}, not a token", printed.kind),
                "Unset CLOUDFLARE_API_KEY and run `wrangler login`",
            )
        })?;
    let api = Api::new(host, from, &token)?;
    let next = "Check that parent_access_key_id is the id of an R2 API token of this account \
                with access to the bucket, and that your Wrangler login can use the account";
    mint(
        &api,
        account_id,
        parent_access_key_id,
        scope,
        ttl_seconds,
        next,
    )
    .await
}

/// The accounts of the Wrangler login, or `None` if there is no usable Wrangler or login. It is
/// only used to make suggestions.
pub async fn wrangler_accounts(host: &Host) -> Option<Vec<Account>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct WhoAmI {
        logged_in: bool,
        #[serde(default)]
        accounts: Vec<Account>,
    }

    let argv = ["wrangler", "whoami", "--json", "--env-file", NO_ENV_FILE];
    let output = process::run(host, &argv, &[], TIMEOUT).await.ok()?;
    let who: WhoAmI = serde_json::from_slice(&output.stdout).ok()?;
    (output.status.success() && who.logged_in).then_some(who.accounts)
}

/// R2's secret access key for an API token: the lowercase hex of its SHA-256.
fn hex_sha256(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
