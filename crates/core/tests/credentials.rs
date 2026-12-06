//! The credential sources, run against fake tools on a private `PATH` and a fake Cloudflare API
//! on loopback. Nothing here touches a real account, keychain or network.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

use jiff::Timestamp;
use mcp_docs_core::credentials::{
    CacheLocation, CredentialError, CredentialsConfig, Host, Keys, Scope, StoreCredentials, fetch,
    wrangler_accounts,
};
use mcp_docs_core::store::StoreId;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const KEY_ID: &str = "THISISAVERYLONGANDVERYOBVIOUSTESTACCESSKEY";
const SECRET: &str = "THISISAVERYLONGANDVERYOBVIOUSTESTSECRETKEY";
const SESSION: &str = "THISISAVERYLONGANDVERYOBVIOUSTESTSESSIONTOKEN";
const TOKEN: &str = "THISISAVERYLONGANDVERYOBVIOUSTESTAPITOKEN";

struct World {
    dir: TempDir,
    host: Host,
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("bin")).unwrap();
        std::fs::create_dir(dir.path().join("home")).unwrap();
        let path = format!("{}:/usr/bin:/bin", dir.path().join("bin").display());
        let host = Host {
            vars: BTreeMap::from([("PATH".into(), path.into())]),
            home: dir.path().join("home"),
            // Nothing listens here; tests that use the API start their own.
            cloudflare_api: "http://127.0.0.1:9".to_owned(),
            cache: CacheLocation::Directory(dir.path().join("runtime")),
            cached_only: false,
        };
        Self { dir, host }
    }

    fn set(&mut self, name: &str, value: &str) {
        self.host.vars.insert(name.into(), value.into());
    }

    /// Puts a fake program on PATH. It records its arguments before running `body`. The script
    /// is written by another process, so that no test thread holds it open when it is run.
    fn fake(&self, name: &str, body: &str) {
        let path = self.dir.path().join("bin").join(name);
        let log = self.log(name);
        let script = format!("#!/bin/sh\necho \"$*\" >> '{}'\n{body}\n", log.display());
        let mut writer = Command::new("sh")
            .args(["-c", "cat > \"$0\" && chmod 755 \"$0\""])
            .arg(path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        writer
            .stdin
            .take()
            .unwrap()
            .write_all(script.as_bytes())
            .unwrap();
        assert!(writer.wait().unwrap().success());
    }

    fn log(&self, name: &str) -> PathBuf {
        self.dir.path().join(format!("{name}.log"))
    }

    fn calls(&self, name: &str) -> Vec<String> {
        std::fs::read_to_string(self.log(name))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    async fn fetch(&self, table: &str, scope: Option<&Scope>) -> Result<Keys, CredentialError> {
        fetch(&self.host, &config(table), scope).await
    }
}

fn config(table: &str) -> CredentialsConfig {
    #[derive(Deserialize)]
    struct Holder {
        credentials: CredentialsConfig,
    }
    toml::from_str::<Holder>(&format!("credentials = {table}"))
        .unwrap()
        .credentials
}

fn process_json() -> String {
    format!(
        r#"{{"Version":1,"AccessKeyId":"{KEY_ID}","SecretAccessKey":"{SECRET}","SessionToken":"{SESSION}","Expiration":"2999-01-01T00:00:00Z"}}"#
    )
}

fn prints(text: &str) -> String {
    format!("cat <<'END'\n{text}\nEND")
}

fn scope(prefix: &str) -> Scope {
    Scope {
        bucket: "bkt".to_owned(),
        prefix: prefix.to_owned(),
    }
}

fn assert_no_secret(error: &CredentialError) {
    let said = format!("{error} {error:?}");
    assert!(!said.contains("OBVIOUSTEST"), "{said}");
}

#[tokio::test]
async fn environment_variables_are_read_by_name() {
    let mut world = World::new();
    let table = r#"{ env = { access_key_id = "MY_ID", secret_access_key = "MY_SECRET", session_token = "MY_SESSION" } }"#;
    let error = world.fetch(table, None).await.unwrap_err();
    assert!(error.to_string().contains("MY_ID is not set"), "{error}");
    world.set("MY_ID", KEY_ID);
    world.set("MY_SECRET", SECRET);
    let keys = world.fetch(table, None).await.unwrap();
    assert_eq!(keys.access_key_id, KEY_ID);
    assert_eq!(keys.session_token, None, "an unset session token is none");
}

#[tokio::test]
async fn a_credential_command_must_print_process_json() {
    let world = World::new();
    world.fake("give", &prints(&process_json()));
    let keys = world
        .fetch(r#"{ command = ["give", "one", "two words"] }"#, None)
        .await
        .unwrap();
    assert_eq!(keys.secret_access_key, SECRET);
    assert_eq!(keys.session_token.as_deref(), Some(SESSION));
    assert_eq!(world.calls("give"), ["one two words"]);

    world.fake("garbage", &prints(SECRET));
    let error = world
        .fetch(r#"{ command = ["garbage"] }"#, None)
        .await
        .unwrap_err();
    assert!(error.problem.contains("not credential_process JSON"));
    assert_no_secret(&error);

    // Output of a failed command is not trusted, whatever it holds.
    world.fake(
        "failing",
        &format!("{}\necho 'vault is locked' >&2\nexit 2", prints(SECRET)),
    );
    let error = world
        .fetch(r#"{ command = ["failing"] }"#, None)
        .await
        .unwrap_err();
    assert!(error.problem.contains("vault is locked"), "{error}");
    assert_no_secret(&error);

    let error = world
        .fetch(r#"{ command = ["THISPROGRAMDOESNOTEXIST"] }"#, None)
        .await
        .unwrap_err();
    assert!(error.next.contains("Install"), "{error}");
}

#[tokio::test]
async fn aws_profile_exports_credentials_and_never_logs_in() {
    let world = World::new();
    world.fake("aws", &prints(&process_json()));
    let keys = world.fetch(r#"{ profile = "work" }"#, None).await.unwrap();
    assert_eq!(keys.access_key_id, KEY_ID);
    assert_eq!(
        world.calls("aws"),
        ["configure export-credentials --profile work --format process"]
    );

    world.fake("aws", "echo 'Error loading SSO Token' >&2; exit 255");
    let error = world
        .fetch(r#"{ profile = "work" }"#, None)
        .await
        .unwrap_err();
    assert!(error.problem.contains("Error loading SSO Token"), "{error}");
    assert!(
        error.next.contains("aws sso login --profile work"),
        "{error}"
    );
    assert!(
        world
            .calls("aws")
            .iter()
            .all(|call| !call.starts_with("sso"))
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn keychain_entries_hold_the_whole_process_json() {
    let mut world = World::new();
    world.fake("secret-tool", &prints(&process_json()));
    let table = r#"{ helper = "keychain", name = "my-r2" }"#;
    let keys = world.fetch(table, None).await.unwrap();
    assert_eq!(keys.access_key_id, KEY_ID);
    assert_eq!(
        world.calls("secret-tool"),
        ["lookup service mcp-docs account my-r2"]
    );

    world.fake("secret-tool", "exit 1");
    let error = world.fetch(table, None).await.unwrap_err();
    assert!(error.next.contains("secret-tool store"), "{error}");

    // The keychain is also a source for a helper's own secret.
    world.fake("secret-tool", &prints(TOKEN));
    world.host.cloudflare_api = Api::serve(|_| verified("active")).url;
    let table = r#"{ helper = "r2-token", account_id = "acct", token = { keychain = "cf" } }"#;
    let keys = world.fetch(table, None).await.unwrap();
    assert_eq!(keys.access_key_id, "tokenid");
}

#[tokio::test]
async fn onepassword_reads_fields_by_label() {
    let mut world = World::new();
    let item = json!({ "id": "i", "fields": [
        { "label": "notes" },
        { "label": "Access Key ID", "value": KEY_ID },
        { "label": "secret access key", "value": SECRET },
        { "label": "Session Token", "value": "" },
        { "label": "user", "value": "THISISAVERYOBVIOUSTESTUSERKEY" },
    ]});
    world.fake(
        "op",
        &format!(
            "echo \"token=$OP_SERVICE_ACCOUNT_TOKEN\" >&2\n{}",
            prints(&item.to_string())
        ),
    );
    let keys = world
        .fetch(
            r#"{ helper = "1password", item = "it", vault = "va" }"#,
            None,
        )
        .await
        .unwrap();
    assert_eq!(keys.access_key_id, KEY_ID);
    assert_eq!(keys.session_token, None);
    assert_eq!(
        world.calls("op"),
        ["item get it --format json --reveal --vault va"]
    );
    let renamed = r#"{ helper = "1password", item = "it", fields = { access_key_id = "USER" } }"#;
    let keys = world.fetch(renamed, None).await.unwrap();
    assert_eq!(keys.access_key_id, "THISISAVERYOBVIOUSTESTUSERKEY");

    let missing = r#"{ helper = "1password", item = "it", fields = { secret_access_key = "no" } }"#;
    let error = world.fetch(missing, None).await.unwrap_err();
    assert!(
        error.problem.contains("no field labelled \"no\""),
        "{error}"
    );
    assert_no_secret(&error);

    // A service account token reaches `op` through its environment, never its arguments.
    world.set("MY_OP_TOKEN", "THISISAVERYOBVIOUSTESTSERVICEACCOUNT");
    world.fake(
        "op",
        "test \"$OP_SERVICE_ACCOUNT_TOKEN\" = THISISAVERYOBVIOUSTESTSERVICEACCOUNT || exit 9\n\
         echo 'No accounts configured for use with 1Password CLI' >&2; exit 1",
    );
    let with_token = r#"{ helper = "1password", item = "it", token = { env = "MY_OP_TOKEN" } }"#;
    let error = world.fetch(with_token, None).await.unwrap_err();
    assert!(error.problem.contains("No accounts configured"), "{error}");
    assert!(error.next.contains("OP_SERVICE_ACCOUNT_TOKEN"), "{error}");
    assert!(
        world
            .calls("op")
            .iter()
            .all(|call| !call.contains("SERVICE"))
    );
}

#[derive(Debug, Clone)]
struct Request {
    line: String,
    authorization: String,
    body: Value,
}

struct Api {
    url: String,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl Api {
    /// A loopback HTTP server answering each request with a status and a JSON body.
    fn serve(answer: impl Fn(&Request) -> (u16, Value) + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut reader = BufReader::new(stream.unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let (mut authorization, mut length) = (String::new(), 0);
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    let Some((name, value)) = header.trim().split_once(": ") else {
                        break;
                    };
                    match name.to_ascii_lowercase().as_str() {
                        "authorization" => authorization = value.to_owned(),
                        "content-length" => length = value.parse().unwrap(),
                        _ => {}
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let request = Request {
                    line: line.trim().to_owned(),
                    authorization,
                    body: serde_json::from_slice(&body).unwrap_or(Value::Null),
                };
                let (status, reply) = answer(&request);
                seen.lock().unwrap().push(request);
                let reply = reply.to_string();
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
            }
        });
        Self { url, requests }
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

fn verified(status: &str) -> (u16, Value) {
    (
        200,
        json!({ "success": true, "errors": [], "result": {
            "id": "tokenid", "status": status, "expires_on": "2999-01-01T00:00:00Z"
        }}),
    )
}

fn refused(status: u16, code: u32, message: &str) -> (u16, Value) {
    (
        status,
        json!({ "success": false, "errors": [{ "code": code, "message": message }], "result": null }),
    )
}

fn minted() -> (u16, Value) {
    (
        200,
        json!({ "success": true, "errors": [], "result": {
            "accessKeyId": KEY_ID, "secretAccessKey": SECRET, "sessionToken": SESSION
        }}),
    )
}

fn cloudflare(request: &Request) -> (u16, Value) {
    if request.line.contains("temp-access-credentials") {
        minted()
    } else {
        verified("active")
    }
}

fn about_an_hour_away(keys: &Keys) {
    let left = keys
        .expiration
        .unwrap()
        .duration_since(Timestamp::now())
        .as_secs();
    assert!((3500..=3600).contains(&left), "{left}");
}

#[tokio::test]
async fn r2_token_derives_keys_from_the_token() {
    let mut world = World::new();
    world.set("CF", TOKEN);
    let api = Api::serve(cloudflare);
    world.host.cloudflare_api = api.url.clone();
    let long_lived = r#"{ helper = "r2-token", account_id = "acct", token = { env = "CF" }, temporary = false }"#;
    let keys = world.fetch(long_lived, Some(&scope("p"))).await.unwrap();
    let hex: String = Sha256::digest(TOKEN.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(keys.access_key_id, "tokenid");
    assert_eq!(keys.secret_access_key, hex);
    assert_eq!(keys.session_token, None);
    assert_eq!(
        keys.expiration,
        Some("2999-01-01T00:00:00Z".parse().unwrap())
    );
    let requests = api.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].line, "GET /user/tokens/verify HTTP/1.1");
    assert_eq!(requests[0].authorization, format!("Bearer {TOKEN}"));
}

#[tokio::test]
async fn r2_token_mints_keys_limited_to_the_prefix() {
    let mut world = World::new();
    world.set("CF", TOKEN);
    let api = Api::serve(cloudflare);
    world.host.cloudflare_api = api.url.clone();
    let table = r#"{ helper = "r2-token", account_id = "acct", token = { env = "CF" } }"#;
    let keys = world
        .fetch(table, Some(&scope("team/mcp-docs")))
        .await
        .unwrap();
    assert_eq!(keys.session_token.as_deref(), Some(SESSION));
    about_an_hour_away(&keys);
    let minting = api.requests().pop().unwrap();
    assert_eq!(
        minting.line,
        "POST /accounts/acct/r2/temp-access-credentials HTTP/1.1"
    );
    assert_eq!(
        minting.body,
        json!({ "bucket": "bkt", "parentAccessKeyId": "tokenid", "permission": "object-read-write",
                "ttlSeconds": 3600, "prefixes": ["team/mcp-docs/"] })
    );

    // A Store at the root of its bucket has no prefix to limit to.
    world.fetch(table, Some(&scope(""))).await.unwrap();
    assert!(api.requests().pop().unwrap().body.get("prefixes").is_none());
}

#[tokio::test]
async fn account_tokens_verify_at_the_account_endpoint() {
    let mut world = World::new();
    world.set("CF", TOKEN);
    let table = r#"{ helper = "r2-token", account_id = "acct", token = { env = "CF" } }"#;
    let api = Api::serve(|request| {
        if request.line.contains("/user/") {
            refused(401, 1000, "Invalid API Token")
        } else {
            verified("active")
        }
    });
    world.host.cloudflare_api = api.url.clone();
    world.fetch(table, None).await.unwrap();
    let lines: Vec<String> = api.requests().into_iter().map(|r| r.line).collect();
    assert_eq!(
        lines,
        [
            "GET /user/tokens/verify HTTP/1.1",
            "GET /accounts/acct/tokens/verify HTTP/1.1"
        ]
    );

    world.host.cloudflare_api = Api::serve(|_| refused(401, 1000, "Invalid API Token")).url;
    let error = world.fetch(table, None).await.unwrap_err();
    assert!(error.problem.contains("1000 Invalid API Token"), "{error}");
    assert_no_secret(&error);

    world.host.cloudflare_api = Api::serve(|_| verified("disabled")).url;
    let error = world.fetch(table, None).await.unwrap_err();
    assert!(error.problem.contains("disabled"), "{error}");

    world.host.cloudflare_api = "http://127.0.0.1:9".to_owned();
    let error = world.fetch(table, None).await.unwrap_err();
    assert!(error.problem.contains("could not be reached"), "{error}");
    assert_no_secret(&error);
}

const WRANGLER: &str =
    r#"{ helper = "wrangler", account_id = "acct", parent_access_key_id = "parent" }"#;

#[tokio::test]
async fn wrangler_mints_with_its_login_and_a_parent_id() {
    let mut world = World::new();
    let printed = json!({ "type": "oauth", "token": TOKEN }).to_string();
    world.fake("wrangler", &prints(&printed));
    let api = Api::serve(cloudflare);
    world.host.cloudflare_api = api.url.clone();
    let keys = world
        .fetch(WRANGLER, Some(&scope("mcp-docs")))
        .await
        .unwrap();
    assert_eq!(keys.access_key_id, KEY_ID);
    about_an_hour_away(&keys);
    // `--env-file` stops a `.env` file from choosing another token.
    assert_eq!(
        world.calls("wrangler"),
        ["auth token --json --env-file /dev/null"]
    );
    let requests = api.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].authorization, format!("Bearer {TOKEN}"));
    assert_eq!(requests[0].body["parentAccessKeyId"], "parent");
    assert_eq!(requests[0].body["prefixes"], json!(["mcp-docs/"]));

    world.host.cloudflare_api = Api::serve(|_| refused(401, 10002, "Unauthorized")).url;
    let error = world.fetch(WRANGLER, Some(&scope(""))).await.unwrap_err();
    assert!(error.problem.contains("10002 Unauthorized"), "{error}");
    assert!(error.next.contains("parent_access_key_id"), "{error}");
    assert_no_secret(&error);
}

#[tokio::test]
async fn wrangler_failures_say_what_to_do() {
    let world = World::new();
    world.fake(
        "wrangler",
        "echo 'Not logged in. Please run `wrangler login` to authenticate.' >&2; exit 1",
    );
    let error = world.fetch(WRANGLER, Some(&scope(""))).await.unwrap_err();
    assert!(error.next.contains("wrangler login"), "{error}");

    let global_key = json!({ "type": "api_key", "key": TOKEN, "email": "x" }).to_string();
    world.fake("wrangler", &prints(&global_key));
    let error = world.fetch(WRANGLER, Some(&scope(""))).await.unwrap_err();
    assert!(error.problem.contains("api_key"), "{error}");
    assert_no_secret(&error);

    world.fake("wrangler", &prints(&format!("banner\n{TOKEN}")));
    let error = world.fetch(WRANGLER, Some(&scope(""))).await.unwrap_err();
    assert_no_secret(&error);

    assert!(
        world
            .calls("wrangler")
            .iter()
            .all(|call| !call.starts_with("login"))
    );
}

#[tokio::test]
async fn wrangler_accounts_are_listed_only_when_logged_in() {
    let world = World::new();
    assert_eq!(wrangler_accounts(&world.host).await, None);
    let who = json!({ "loggedIn": true, "accounts": [{ "id": "a1", "name": "One" }] });
    world.fake("wrangler", &prints(&who.to_string()));
    let accounts = wrangler_accounts(&world.host).await.unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].id, "a1");
    world.fake("wrangler", "echo '{\"loggedIn\":false}'; exit 1");
    assert_eq!(wrangler_accounts(&world.host).await, None);
}

/// A git hook must neither wait for a source nor let it prompt.
#[tokio::test]
async fn cached_only_credentials_never_ask_a_source() {
    let world = World::new();
    world.fake("give", &prints(&process_json()));
    let table = r#"{ command = ["give"] }"#;
    let mut hook = World {
        host: world.host.clone(),
        dir: world.dir,
    };
    hook.host.cached_only = true;

    let empty = process(&hook, table, "d", store_id());
    let error = empty.keys().await.unwrap_err();
    assert!(error.problem.contains("holds no usable keys"), "{error}");
    assert!(empty.refresh().await.is_err());
    let unknown = StoreCredentials::new(
        config(table),
        scope(""),
        "d",
        None,
        Arc::new(hook.host.clone()),
    );
    let error = unknown.keys().await.unwrap_err();
    assert!(error.problem.contains("no store_id"), "{error}");
    assert!(hook.calls("give").is_empty(), "{:?}", hook.calls("give"));

    let mut asking = hook.host.clone();
    asking.cached_only = false;
    StoreCredentials::new(
        config(table),
        scope(""),
        "d",
        Some(store_id()),
        Arc::new(asking),
    )
    .keys()
    .await
    .unwrap();
    let cached = process(&hook, table, "d", store_id()).keys().await.unwrap();
    assert_eq!(cached.secret_access_key, SECRET);
    assert_eq!(hook.calls("give").len(), 1);

    // Environment variables ask nobody anything.
    hook.set("MY_ID", KEY_ID);
    hook.set("MY_SECRET", SECRET);
    let env = r#"{ env = { access_key_id = "MY_ID", secret_access_key = "MY_SECRET" } }"#;
    let keys = process(&hook, env, "d", store_id()).keys().await.unwrap();
    assert_eq!(keys.access_key_id, KEY_ID);
}

/// Each call stands for a new process opening the same Store.
fn process(world: &World, table: &str, destination: &str, store: StoreId) -> StoreCredentials {
    StoreCredentials::new(
        config(table),
        scope(""),
        destination,
        Some(store),
        Arc::new(world.host.clone()),
    )
}

fn store_id() -> StoreId {
    serde_json::from_str("\"00000000-0000-4000-8000-000000000001\"").unwrap()
}

#[tokio::test]
async fn processes_share_cached_keys_until_the_settings_change_or_they_are_rejected() {
    let world = World::new();
    world.fake("give", &prints(&process_json()));
    let table = r#"{ command = ["give"] }"#;
    let first = process(&world, table, "here", store_id());
    first.keys().await.unwrap();
    first.keys().await.unwrap();
    process(&world, table, "here", store_id())
        .keys()
        .await
        .unwrap();
    assert_eq!(world.calls("give").len(), 1);

    process(&world, table, "another endpoint", store_id())
        .keys()
        .await
        .unwrap();
    assert_eq!(world.calls("give").len(), 2);

    let rejected = process(&world, table, "another endpoint", store_id());
    rejected.keys().await.unwrap();
    let seen = rejected.rejections();
    rejected.reject(seen).await;
    // A second request that failed with the same keys does not evict their replacement.
    rejected.reject(seen).await;
    rejected.keys().await.unwrap();
    rejected.keys().await.unwrap();
    assert_eq!(world.calls("give").len(), 3);
    assert_eq!(rejected.cache_problem().await, None);
}

#[tokio::test]
async fn keys_near_expiry_are_fetched_again() {
    let world = World::new();
    let soon = Timestamp::now()
        .checked_add(jiff::SignedDuration::from_mins(4))
        .unwrap();
    let json = process_json().replace("2999-01-01T00:00:00Z", &soon.to_string());
    world.fake("give", &prints(&json));
    let credentials = process(&world, r#"{ command = ["give"] }"#, "d", store_id());
    credentials.keys().await.unwrap();
    credentials.keys().await.unwrap();
    assert_eq!(world.calls("give").len(), 2);
}

#[tokio::test]
async fn a_store_id_learned_late_still_fills_the_cache_and_env_keys_never_do() {
    let mut world = World::new();
    world.fake("give", &prints(&process_json()));
    let table = r#"{ command = ["give"] }"#;
    let unbound = StoreCredentials::new(
        config(table),
        scope(""),
        "d",
        None,
        Arc::new(world.host.clone()),
    );
    unbound.keys().await.unwrap();
    assert!(!world.dir.path().join("runtime").exists());
    unbound.bind(store_id()).await;
    process(&world, table, "d", store_id())
        .keys()
        .await
        .unwrap();
    assert_eq!(world.calls("give").len(), 1);

    std::fs::remove_dir_all(world.dir.path().join("runtime")).unwrap();
    world.set("AWS_ACCESS_KEY_ID", KEY_ID);
    world.set("AWS_SECRET_ACCESS_KEY", SECRET);
    let table = r#"{ env = { access_key_id = "AWS_ACCESS_KEY_ID", secret_access_key = "AWS_SECRET_ACCESS_KEY" } }"#;
    process(&world, table, "d", store_id())
        .keys()
        .await
        .unwrap();
    assert!(!world.dir.path().join("runtime").exists());
}
