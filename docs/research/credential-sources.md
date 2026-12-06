# Credential sources that can supply S3 keys

Research for [issue #13, "Credential sources that can supply S3 keys"](https://github.com/Huijiro/mcp-docs/issues/13). Checked 2026-12-05. The target format is the `credential_process` JSON decided in [issue #6, "Project config, Store addressing and credentials"](https://github.com/Huijiro/mcp-docs/issues/6) [aws-process]:

```json
{ "Version": 1, "AccessKeyId": "…", "SecretAccessKey": "…", "SessionToken": "…", "Expiration": "RFC 3339" }
```

`Version` must be `1`. Without `Expiration`, AWS SDKs treat the keys as long-term and never refresh them. A non-zero exit means failure [aws-process].

**Method.** Claims come from official docs and source at the tags below. **(probe)** marks behaviour reproduced locally on Linux in a `bwrap` sandbox: empty `HOME`, no network, no session bus, no controlling terminal, stdin closed unless stated. **Nothing used a real account**, so no successful fetch from any hosted service was observed. macOS and Windows were not run. **Unverified** means the sources do not settle the point. **(inferred)** means reasoned from source or docs, not run.

| Tool | Version (probed or read) |
|---|---|
| Wrangler | 4.171.0 (probe) |
| AWS CLI | 2.43.3 (probe) |
| 1Password CLI `op` | 2.43.0-beta.02 (probe) |
| Bitwarden `bw` (OSS build) / `bws` | 2026.11.1 / 2.1.0 (probe) |
| `pass` / GnuPG / gopass | 1.7.4 / 2.4.9 / 1.17.5 (probe) |
| Doppler / Infisical CLI | 3.77.1 / 0.45.19 (probe) |
| `secret-tool` (libsecret) | 0.21.8 (probe) |
| macOS `security` | Security-61901.120.67 (source only) |

## Summary

| Source | S3 keys from | Logged out or locked, no terminal | Expiring keys | v1 |
|---|---|---|---|---|
| Cloudflare API token | derived: token id + SHA-256 of token | HTTP error from the API | yes, through temp credentials | **built-in** |
| Wrangler | **nothing directly**; only prints its own API or OAuth token | exit 1 (probe) | its OAuth token expires, but is not an S3 key | no helper yet |
| AWS profile / SSO | `aws configure export-credentials` | exit 253 or 255; **hangs on MFA** if stdin is open (probe) | yes | **built-in** |
| 1Password `op` | stored item | service account or nothing configured: exit 1 (probe); desktop app: prompts | only if you store them | **built-in** |
| OS keychain | stored secret | **can block on an unlock dialog** | only if you store them | **built-in** |
| Bitwarden `bw` | stored item | exit 1 with `--nointeraction` (probe, logged out); prompts without it | only if you store them | recipe |
| Bitwarden `bws` | stored secret | exit 1 (probe) | only if you store them | recipe (needs a wrapper) |
| `pass` / gopass | stored entry | exit 2 / 11 (probe); may open a pinentry dialog on a desktop | only if you store them | recipe |
| Doppler | stored secret; dynamic secrets (Enterprise) | exit 1 (probe) | dynamic secrets | recipe |
| Infisical | stored secret; dynamic secrets | **hangs in an interactive login** if stdin is open (probe) | dynamic secrets | recipe, with care |

## Rules for running any credential command

These follow from the failures below and apply to user commands and built-in helpers alike.

1. **Set stdin to null. Never inherit it.** In an MCP stdio server, stdin is the protocol stream. AWS (MFA) and Infisical (login) both hang on an open, silent pipe and fail fast on a closed one (probe).
2. **Start the child in a new session (`setsid`) so it has no controlling terminal.** A closed stdin is not enough: Python's `getpass`, used for AWS MFA, opens `/dev/tty` first [py-getpass], and git hooks often have one. The Windows equivalent is unverified.
3. **Enforce a timeout and kill the whole process group.** Neither the AWS process provider [aws-procprov] nor a keyring unlock dialog has one. Desktop prompts need long enough for a human, so make it configurable.
4. **Never pass the child's stdout through.** Capture it, then parse and validate it. Exit status alone is not enough: `bw status` exits 0 when logged out, and Infisical writes a login menu to stdout (probe).
5. **Run from a neutral directory** (the user's home) and resolve the binary to an absolute path outside the repo. Wrangler, Doppler and Infisical all change which credentials they use based on the working directory, and Wrangler reads `.env` from it (probe).
6. **On failure, show the command's stderr** (as decided in issue #6), with ANSI codes stripped and length capped. AWS warns that stderr from credential tools may be logged [aws-process].
7. **Cache until shortly before `Expiration`, and run one fetch at a time.** SDKs do not cache process credentials for you [aws-process]. Without `Expiration`, keep the keys for the process lifetime and refetch once on 401/403. A git hook is a new process each time, so an in-memory cache does not help hooks.

A GUI-launched MCP client may also give the server a shorter `PATH` and fewer environment variables than a shell (unverified, depends on the client).

## Cloudflare R2

### How an API token maps to S3 keys

From a Cloudflare API token that has R2 permissions [r2-tokens]:

- **Access Key ID** = the token's `id`
- **Secret Access Key** = the SHA-256 hash of the token value. The page does not name the encoding; lowercase hex is assumed here (**unverified**, check with a real token).
- Endpoint `https://<ACCOUNT_ID>.r2.cloudflarestorage.com`, with `eu`, `us` and `fedramp` variants for jurisdictional buckets.

The `id` of a token you only hold the value of comes from `GET /user/tokens/verify` [cf-verify-user] (user tokens) or `GET /accounts/{account_id}/tokens/verify` [cf-verify-acct] (account tokens). Both return `{ id, status, expires_on?, not_before? }`. Wrangler tells the two kinds apart by error code 1000 from the user endpoint [wr-whoami]. Cloudflare says the bucket-scoped "Object Read & Write" and "Object Read only" permissions work **only with the S3 API, not the REST API** [r2-tokens]; whether such a token can still call `verify` is **unverified**. People who created an R2 token in the dashboard were shown both S3 keys once [r2-tokens] and can just store those.

### Temporary credentials

Short-lived keys with a session token, bound to one bucket, optionally to prefixes or objects, and never exceeding the parent token. Revoking the parent kills them [r2-temp]. Two ways:

| | API [r2-temp-api] | Local signing [r2-temp] [r2-temp-ex] |
|---|---|---|
| Needs | bearer API token, account id, bucket, `parentAccessKeyId` | parent Access Key ID **and** secret, account id, bucket |
| Request | `POST /accounts/{id}/r2/temp-access-credentials` with `bucket`, `parentAccessKeyId`, `ttlSeconds` (max 604800), `permission` or `actions` | HS256 JWT: `bucket`, `scope` or `actions`, `sub` account id, `iss` parent key id, `aud` endpoint host, `iat`, `exp` |
| Result | `result.{accessKeyId, secretAccessKey, sessionToken}`, **no expiry field** | access key = parent's; secret = SHA-256 hex of the JWT; session token = `base64("jwt/" + jwt)` |
| `Expiration` | request time + `ttlSeconds` (compute it) | the JWT's `exp` |

`permission` is one of `object-read-only`, `object-read-write`, `admin-read-only`, `admin-read-write`. The docs say the `actions` list is local-signing only "for now" [r2-temp], although the API reference already lists it [r2-temp-api]. The API reference does not say which permission the bearer token needs (**unverified**).

### Wrangler

**Wrangler cannot print or derive R2 S3 keys from `wrangler login`.** No `r2` subcommand creates or prints keys [wr-r2]. The one exception is internal: `wrangler pipelines setup` can mint a bucket-scoped R2 token through a separate browser OAuth flow on `oauth.pipelines.cloudflare.com` with a 120 s timeout [wr-pipe-token]. It is not a usable interface.

What it can print is its own credential [wr-general] [wr-authtoken]:

```
$ wrangler auth token --json
{ "type": "api_token", "token": "…" }      # from CLOUDFLARE_API_TOKEN
{ "type": "oauth",     "token": "…" }      # from `wrangler login`, refreshed if expired
{ "type": "api_key",   "key": "…", "email": "…" }
```

- `api_token`: the derivation above applies.
- `oauth`: the id/hash mapping is documented only for API tokens [r2-tokens], so **there is no documented way to turn an OAuth token into S3 keys**. Wrangler's default OAuth scopes include no R2 or API-token scope [wr-scopes], so it cannot be assumed to mint an R2 token. Whether the temp-credentials API accepts a Wrangler OAuth token together with a `parentAccessKeyId` (which is not secret) is **unverified**. If it does, a Wrangler helper with real expiry becomes possible.

Authentication order: `CLOUDFLARE_API_TOKEN`, then `CLOUDFLARE_API_KEY` + `CLOUDFLARE_EMAIL`, then OAuth [wr-general]. OAuth tokens sit in plaintext TOML under the Wrangler config directory (typically `~/.config/.wrangler/config/default.toml`), or encrypted with the key in the OS keychain after `--use-keyring` [wr-general].

| Case | Result (probe) |
|---|---|
| not logged in, `auth token --json` | exit 1, stderr ``Not logged in. Please run `wrangler login` to authenticate.``, empty stdout |
| not logged in, `whoami --json` | exit 1, stdout `{"loggedIn":false}` |
| expired OAuth token, no network | exit 1, the same "Not logged in" message (misleading) |
| without `--json` | a version banner goes to **stdout** before the token |
| `.env` in the working directory (or `--cwd`) holds `CLOUDFLARE_API_TOKEN` | **that token is returned** |
| same, with `--env-file /dev/null` | `.env` ignored |
| the variable also set in the real environment | the real environment wins |

Background pitfalls:

- With no TTY, Wrangler does not start a browser login [wr-flow]; the token request has a 30 s timeout [wr-exchange].
- In keyring mode on Linux, Wrangler calls `secret-tool` with no timeout [wr-secrettool], so a locked keyring can block (inferred).
- A refresh rewrites the stored tokens. Concurrent refreshes by several processes may race (inferred from [wr-flow]; no lock was found).
- Named profiles are chosen by the working directory unless `--profile` is passed [wr-profiles].
- A repo-local `node_modules/.bin/wrangler` is repo-controlled code; do not run it for credentials.

## AWS profiles and IAM Identity Center (SSO)

```
$ aws configure export-credentials --profile NAME --format process
{ "Version": 1, "AccessKeyId": "…", "SecretAccessKey": "…", "SessionToken": "…", "Expiration": "…" }
```

`process` is the default format and is exactly the target [aws-export]. It runs the CLI's whole credential chain (static keys, SSO, assume-role, nested `credential_process`). `SessionToken` and `Expiration` appear only when present [aws-export-src]; static keys give neither (probe). This also covers the gap that `object_store` 0.14.2 does not read `~/.aws` profiles ([crate fitness research](https://github.com/Huijiro/mcp-docs/blob/research/crate-fitness/docs/research/crate-fitness.md)). AWS's table lists SSO support in the SDK for Rust as "Partial: legacy non-refreshable configuration only" [aws-sso-cfg] (not checked against `aws-config` source), which favours calling the CLI.

SSO: `aws sso login` opens a browser (or `--use-device-code`) [aws-sso-cli]. With an `sso-session` profile the access token is refreshed automatically until the portal session ends (up to 90 days); the legacy form is a fixed 8 hours [aws-sso-how] [aws-sso-cfg]. After that, only an interactive login helps.

| Case | Result (probe) |
|---|---|
| no credentials at all | exit 253, `Unable to retrieve credentials: no credentials found` |
| profile does not exist | exit 253 |
| SSO profile, never logged in | **exit 255**, `Error loading SSO Token: Token for … does not exist` |
| expired SSO session | not reproduced; expect a similar error (unverified) |
| profile with `mfa_serial`, stdin closed | prints `Enter MFA code`, exit 255 |
| profile with `mfa_serial`, stdin an open silent pipe | **hangs** until killed |

Pitfalls: treat any non-zero code as failure [aws-rc]. The MFA prompt is `getpass` [aws-mfa], so rules 1 and 2 are required. A profile whose `credential_process` calls `export-credentials` on itself is detected and rejected [aws-export-src].

## 1Password CLI

```
$ op read "op://VAULT/ITEM/FIELD"          # one value, newline unless -n
$ op item get ITEM --vault VAULT --format json --reveal
{ …, "fields": [ { "id": "…", "type": "CONCEALED", "label": "…", "value": "…", "reference": "op://…" } ] }
```

Sources: [op-read] [op-item] [op-ref]. Whether `--reveal` is needed for concealed values in JSON output is unverified; passing it is harmless.

Three ways to authenticate:

| Mode | How | Fit for background use |
|---|---|---|
| Service account | `OP_SERVICE_ACCOUNT_TOKEN` [op-sa] | **good**; no prompts |
| Connect server | `OP_CONNECT_HOST` + `OP_CONNECT_TOKEN`, which **override** the service account token [op-sa] | good |
| Desktop app integration | biometric or system prompt [op-app] | risky: authorisation is tied to a terminal session, expires after 10 minutes idle (12 hours at most), and a locked app prompts to unlock [op-appsec] |
| Manual sign-in | session expires after 30 minutes idle [op-manual] | poor; 1Password points non-interactive shells elsewhere |

| Case | Result (probe) |
|---|---|
| nothing configured, `op read` or `op item get` | exit 1, `No accounts configured for use with 1Password CLI` |
| `op whoami`, nothing configured | exit 1 |
| malformed service account token | exit 1, `format is invalid` |
| app integration on, app not running | exit 1, `cannot connect to 1Password app` |
| Connect host unreachable | exit 1 |
| app locked or awaiting approval, from a process with no TTY | **unverified**: expect a dialog and a wait |

Service accounts: `op item` needs `--vault` if the account can see more than one vault [op-sa]. Rate limits matter [op-limits]: `op read` and `op item get` cost 3 reads each, or 1 when vault and item are given as **IDs**. Daily limits are per 1Password account: 1,000 (individual and Families), 5,000 (Teams), 50,000 (Business). Hourly read limits are 1,000 per token (10,000 on Business). Git hooks that fetch on every run could reach these.

Expiry: 1Password stores static values. Temporary keys work only if the item also holds a session token and expiry that something keeps fresh. The CLI caches through a background daemon on Unix [op-cache]. 1Password's AWS shell plugin names its fields `Access Key ID` and `Secret Access Key` [op-aws]; it is a shell wrapper, not something to call from a server.

## Bitwarden

### Password Manager: `bw`

```
$ bw get item ID --nointeraction        # BW_SESSION in the environment
{ …, "login": { "username": "…", "password": "…" }, "notes": "…" }
$ bw get notes ID --nointeraction       # raw note text
```

- Needs `bw login` (or `--apikey` with `BW_CLIENTID`/`BW_CLIENTSECRET`) **and then** `bw unlock`, which needs the master password. The session key stays valid until `bw lock` or `bw logout` [bw-help].
- Without `--nointeraction`, a locked vault first tries a desktop biometric unlock and then prompts for the master password [bw-locked] [bw-password]; with an open stdin that would hang (inferred). With it: `Vault is locked.`, exit 1 [bw-locked].
- Logged out: `You are not logged in.`, exit 1; `bw status` exits **0** with `"status":"unauthenticated"` (probe). `--cleanexit` turns errors into exit 0, so never pass it [bw-base].
- Reads come from a local copy that needs `bw sync` [bw-help]. A search matching several items is an error, so use ids [bw-help]. A first run prints setup and network noise on stderr (probe).
- No expiring credentials. `BW_SESSION` unlocks the whole vault and must live in the server's environment.

### Secrets Manager: `bws`

```
$ bws secret get SECRET_ID --output json     # BWS_ACCESS_TOKEN in the environment
{ "object": "secret", "id": "…", "key": "…", "value": "…", "note": "", … }
```

- Headless by design [bws-help]. Missing or malformed token: exit 1 (probe); no prompt exists in the code [bws-main].
- The value is wrapped in an object, and there is no raw-value output format, so it needs a wrapper or a built-in extractor.
- Encrypted state files go in `~/.config/bws/state`; a revoked token can keep working until the stored session ends [bws-help] (up to an hour [bws-tokens]). Many new sessions in a short time can be rate limited [bws-help].
- Access tokens may have an expiry (default never) [bws-tokens]; secrets themselves do not expire.

## pass and gopass

```
$ pass show NAME                              # whole entry
$ gopass show -o --nosync --nofuzzysearch NAME   # first line only
$ gopass show --nosync --noparsing NAME          # whole entry
```

| Case | `pass` (probe) | gopass (probe) |
|---|---|---|
| key locked, no terminal or display | exit 2 | exit 11 |
| missing entry | exit 1 | exit 11 for `s3/nope` (docs say 10 for not found [gp-show]) |
| store not initialised | exit 1 | exit 6 |
| passphrase cached in `gpg-agent` | succeeds | succeeds |

- On a desktop with a display, `gpg-agent` may open a graphical pinentry and wait (inferred; `pass` runs `gpg --batch --use-agent` [pass-src], which does not stop pinentry). `PASSWORD_STORE_GPG_OPTS=--pinentry-mode=error` fails at once with exit 2 when locked and still works when cached (probe) [gpg-pinentry].
- gopass kills a GPG decrypt after 60 s by default (`gpg.timeout`) [gp-gpg]. Its auto-sync runs only in interactive terminal sessions [gp-sync]; `--nosync` makes that explicit. The `age` backend reads `GOPASS_AGE_PASSWORD` [gp-age]; its prompt behaviour in the background is unverified.
- No expiry support.

## Doppler

```
$ doppler secrets get NAME --plain --no-check-version --project P --config C
$ doppler secrets download --no-file --format json --no-fallback --project P --config C
```

- Auth: `DOPPLER_TOKEN`, `--token`, or a token saved by `doppler login` / `configure set`, which may live in the OS keyring [dp-config]. A **service token** is read-only, scoped to one config, and can expire [dp-st].
- No token: `Doppler Error: you must provide a token`, exit 1 (probe). Unreachable API: exit 1 (probe). A locked keyring may prompt or fail (unverified).
- **Always pass `--project` and `--config`**: saved settings are scoped by directory [dp-st] [dp-config].
- `secrets download` writes an encrypted fallback file and silently serves it when the API is unreachable (not on 401/403/404) [dp-fetch], and the file never expires [dp-fallback]. Pass `--no-fallback` so stale keys are not returned.
- Dynamic secrets (Enterprise) lease AWS IAM users with a TTL, 30 minutes by default, leased by `run` and `secrets download` [dp-dynamic]. The output field names and whether the expiry is reported are unverified. They do not apply to R2.

## Infisical

```
$ infisical secrets get NAME --plain --silent --projectId ID --env ENV     # INFISICAL_TOKEN set
$ infisical export --format=json --projectId ID --env ENV                  # [ { "key": "…", "value": "…", … } ]
```

- Auth: a user login in the system keyring, or a machine identity token from `--token`, `INFISICAL_UNIVERSAL_AUTH_ACCESS_TOKEN` or `INFISICAL_TOKEN`; a project id is required with a machine identity [inf-ref]. `infisical login --method=universal-auth --client-id … --client-secret … --plain --silent` prints a token [inf-ref], which expires [inf-ua].
- **No session and no token starts a login flow, even without a terminal** [inf-auth]. With stdin closed: a menu on stdout, exit 1. With an open silent pipe: **hang** (probe).
- Without `--projectId` or `.infisical.json` in the directory: exit 1 (probe).
- JSON export shape from source [inf-export].
- `dynamic-secrets lease create NAME --output=json --ttl=1h` returns leased credentials [inf-ref]; AWS IAM is supported [inf-aws]. Exact field names are unverified.

## OS keychains

| | macOS `security` | Linux `secret-tool` | Windows Credential Manager |
|---|---|---|---|
| Read | `security find-generic-password -s SERVICE -a ACCOUNT -w` | `secret-tool lookup ATTR VALUE …` | no built-in command prints a password: `cmdkey` never shows them [win-cmdkey]; call `CredReadW` [win-credread] |
| Output | the password and a newline; **hex-encoded if any byte is non-printable**, including newlines [mac-find] | raw value, newline only on a terminal [ls-tool] | bytes in `CredentialBlob`, **at most 2560** [win-cred] |
| Not found | exit 44 (derived from `errSecItemNotFound` [mac-codes]; same in [wr-security]) | exit 1, silent [ls-tool] | `ERROR_NOT_FOUND` [win-credread] |
| Locked | may show a dialog and wait (unverified); where UI is forbidden, `errSecInteractionNotAllowed` (exit 36, derived) | asks the Secret Service to unlock, which prompts and waits [ls-unlock] | `ERROR_NO_SUCH_LOGON_SESSION` for network logons [win-credread] |
| No service | n/a | headless without a session bus or secret service: exit 1 with a message (probe) | n/a |
| Expiry | none | none | none |

- macOS: store **compact one-line ASCII JSON**, or the output comes back as hex. Per-item access lists can prompt when a different program reads the item (unverified).
- Linux: "locked" is the hang risk, so rule 3 is required.
- Windows: a built-in helper must read in-process (the `keyring` crate, 4.2.0, is one option, not evaluated). Long session tokens may not fit in 2560 bytes.

## Recommended v1 shortlist

Four built-in helpers. Each expands to something that yields the `credential_process` JSON. Only `aws` is a plain command; the others need a small adapter inside `mcp-docs` (for example a hidden `mcp-docs credentials <helper>` subcommand). Config spelling is a sketch for [issue #14](https://github.com/Huijiro/mcp-docs/issues/14).

### 1. `aws-profile`

```toml
credentials = { helper = "aws-profile", profile = "work" }
```

Runs `aws configure export-credentials --profile work --format process`. Mapping: **pass-through**. On failure add: "run `aws sso login --profile work`". Never run the login itself.

### 2. `r2-token` (Cloudflare API token)

```toml
credentials = { helper = "r2-token", token_env = "CLOUDFLARE_API_TOKEN", account_id = "…" }
# optional: temporary = { bucket = "docs", ttl_seconds = 3600 }
```

`GET …/tokens/verify` with the token (user endpoint, then account endpoint). Require `status: "active"`.

| JSON field | Long-lived | Temporary (API) |
|---|---|---|
| `AccessKeyId` | `result.id` | `result.accessKeyId` |
| `SecretAccessKey` | hex SHA-256 of the token | `result.secretAccessKey` |
| `SessionToken` | omit | `result.sessionToken` |
| `Expiration` | `result.expires_on` if present | request time + `ttlSeconds` |

The token should also be obtainable from a nested credential source (keychain, `op read`). Local JWT signing is an alternative for temporary keys that needs no extra API call. Test with real tokens first: the hash encoding, `verify` with bucket-scoped tokens, and the permission needed to mint.

### 3. `1password`

```toml
credentials = { helper = "1password", vault = "<id>", item = "<id>" }
```

Runs `op item get <item> --vault <vault> --format json --reveal` (one read with IDs). Match `fields[].label`, case-insensitively:

| JSON field | Label (default, overridable) |
|---|---|
| `AccessKeyId` | `access key id` |
| `SecretAccessKey` | `secret access key` |
| `SessionToken` | `session token`, if present |
| `Expiration` | `expiration`, if present, RFC 3339 |

Recommend service accounts. Support the desktop app with a long, clear timeout and an error that says approval was needed.

### 4. `keychain`

```toml
credentials = { helper = "keychain", name = "my-r2" }
```

One secret per `name` under service `mcp-docs`, holding the whole `credential_process` JSON on one line. Read with `security find-generic-password -s mcp-docs -a my-r2 -w`, `secret-tool lookup service mcp-docs account my-r2`, or `CredReadW` (target `mcp-docs:my-r2`). Mapping: pass-through after validation. Apply the timeout and report "keychain locked or waiting for approval".

### Not built in for v1

- **Wrangler:** no helper until a real-account test shows whether an OAuth token can mint temporary R2 credentials. A helper limited to `type: "api_token"` adds nothing over `r2-token` reading the variable. Docs should say plainly that `wrangler login` alone cannot supply S3 keys. If a helper is added: `wrangler auth token --json --env-file <empty file>` from the home directory.
- **Everything else:** document recipes that store the `credential_process` JSON as one secret and use the generic credential command:

| Tool | `credentials.command` |
|---|---|
| pass | `["pass", "show", "mcp-docs/s3"]` (set `PASSWORD_STORE_GPG_OPTS=--pinentry-mode=error` to never prompt) |
| gopass | `["gopass", "show", "-o", "--nosync", "--nofuzzysearch", "mcp-docs/s3"]` |
| Bitwarden | `["bw", "get", "notes", "<id>", "--nointeraction"]` with `BW_SESSION` |
| Doppler | `["doppler", "secrets", "get", "S3_CREDENTIALS", "--plain", "--no-check-version", "--project", "p", "--config", "c"]` |
| Infisical | `["infisical", "secrets", "get", "S3_CREDENTIALS", "--plain", "--silent", "--projectId", "<id>", "--env", "prod"]` with `INFISICAL_TOKEN` |
| `bws` | needs a user wrapper script to extract `.value` |

These recipes are assembled from the documented flags and were not run against real accounts.

## Open questions

1. Does the R2 temp-credentials API accept a Wrangler OAuth token? Which permission does it require?
2. Is the derived secret lowercase hex, and can a bucket-scoped R2 token call `verify`?
3. What does `op` do under the desktop app integration when spawned with no TTY and the app locked?
4. How do a locked macOS Keychain and Windows Credential Manager behave for a background child?
5. Should expiring keys be cached on disk or in the keychain so git hooks do not refetch each time (1Password limits, SSO latency)?

## Sources

[aws-process]: https://docs.aws.amazon.com/sdkref/latest/guide/feature-process-credentials.html
[aws-export]: https://awscli.amazonaws.com/v2/documentation/api/latest/reference/configure/export-credentials.html
[aws-export-src]: https://github.com/aws/aws-cli/blob/791486c8fb8e8e9f4d6b166cad5d17f28a55dce4/awscli/customizations/configure/exportcreds.py
[aws-procprov]: https://github.com/aws/aws-cli/blob/791486c8fb8e8e9f4d6b166cad5d17f28a55dce4/awscli/botocore/credentials.py#L1105-L1180
[aws-mfa]: https://github.com/aws/aws-cli/blob/791486c8fb8e8e9f4d6b166cad5d17f28a55dce4/awscli/botocore/credentials.py#L930-L965
[aws-sso-how]: https://docs.aws.amazon.com/sdkref/latest/guide/understanding-sso.html
[aws-sso-cfg]: https://docs.aws.amazon.com/sdkref/latest/guide/feature-sso-credentials.html
[aws-sso-cli]: https://docs.aws.amazon.com/cli/latest/userguide/cli-configure-sso.html
[aws-rc]: https://docs.aws.amazon.com/cli/latest/userguide/cli-usage-returncodes.html
[py-getpass]: https://docs.python.org/3/library/getpass.html
[r2-tokens]: https://developers.cloudflare.com/r2/api/tokens/
[r2-temp]: https://developers.cloudflare.com/r2/api/s3/temporary-credentials/
[r2-temp-ex]: https://developers.cloudflare.com/r2/examples/authenticate-r2-temp-credentials/
[r2-temp-api]: https://developers.cloudflare.com/api/resources/r2/subresources/temporary_credentials/methods/create/
[cf-verify-user]: https://developers.cloudflare.com/api/resources/user/subresources/tokens/methods/verify/
[cf-verify-acct]: https://developers.cloudflare.com/api/resources/accounts/subresources/tokens/methods/verify/
[wr-general]: https://developers.cloudflare.com/workers/wrangler/commands/general/
[wr-r2]: https://developers.cloudflare.com/workers/wrangler/commands/r2/
[wr-profiles]: https://developers.cloudflare.com/workers/wrangler/profiles/
[wr-authtoken]: https://github.com/cloudflare/workers-sdk/blob/c7e9f2586e3f30cdcca9d575d9b18d5f7157577b/packages/wrangler/src/user/commands.ts#L280-L347
[wr-whoami]: https://github.com/cloudflare/workers-sdk/blob/c7e9f2586e3f30cdcca9d575d9b18d5f7157577b/packages/wrangler/src/user/whoami.ts#L315-L340
[wr-pipe-token]: https://github.com/cloudflare/workers-sdk/blob/c7e9f2586e3f30cdcca9d575d9b18d5f7157577b/packages/wrangler/src/pipelines/client.ts#L305-L401
[wr-scopes]: https://github.com/cloudflare/workers-sdk/blob/c7e9f2586e3f30cdcca9d575d9b18d5f7157577b/packages/workers-auth/src/core/scopes.ts#L7-L54
[wr-flow]: https://github.com/cloudflare/workers-sdk/blob/c7e9f2586e3f30cdcca9d575d9b18d5f7157577b/packages/workers-auth/src/flow.ts#L330-L515
[wr-exchange]: https://github.com/cloudflare/workers-sdk/blob/c7e9f2586e3f30cdcca9d575d9b18d5f7157577b/packages/workers-auth/src/token-exchange.ts#L43-L48
[wr-secrettool]: https://github.com/cloudflare/workers-sdk/blob/c7e9f2586e3f30cdcca9d575d9b18d5f7157577b/packages/workers-auth/src/credential-store/key-providers/linux-secret-tool.ts#L16-L25
[wr-security]: https://github.com/cloudflare/workers-sdk/blob/c7e9f2586e3f30cdcca9d575d9b18d5f7157577b/packages/workers-auth/src/credential-store/key-providers/mac-security.ts#L10-L19
[op-read]: https://www.1password.dev/cli/reference/commands/read
[op-item]: https://www.1password.dev/cli/reference/management-commands/item
[op-ref]: https://www.1password.dev/cli/secret-reference-syntax
[op-sa]: https://www.1password.dev/service-accounts/use-with-1password-cli
[op-limits]: https://www.1password.dev/service-accounts/rate-limits
[op-app]: https://www.1password.dev/cli/app-integration
[op-appsec]: https://www.1password.dev/cli/app-integration-security
[op-manual]: https://www.1password.dev/cli/sign-in-manually
[op-cache]: https://www.1password.dev/cli/reference
[op-aws]: https://www.1password.dev/cli/shell-plugins/aws
[bw-help]: https://bitwarden.com/help/cli/
[bw-base]: https://github.com/bitwarden/clients/blob/44e7e9727ca78de9ca3e9a7ecea1f187165c8ce1/apps/cli/src/base-program.ts
[bw-locked]: https://github.com/bitwarden/clients/blob/44e7e9727ca78de9ca3e9a7ecea1f187165c8ce1/apps/cli/src/base-program.ts#L126-L200
[bw-password]: https://github.com/bitwarden/clients/blob/44e7e9727ca78de9ca3e9a7ecea1f187165c8ce1/apps/cli/src/utils.ts#L231-L266
[bws-help]: https://bitwarden.com/help/secrets-manager-cli/
[bws-tokens]: https://bitwarden.com/help/access-tokens/
[bws-main]: https://github.com/bitwarden/sdk-sm/blob/0520690b9710af7a8b1e47aad776f002f369688f/crates/bws/src/main.rs
[pass-src]: https://git.zx2c4.com/password-store/tree/src/password-store.sh?h=1.7.4#n9
[gpg-pinentry]: https://www.gnupg.org/documentation/manuals/gnupg/GPG-Esoteric-Options.html
[gp-show]: https://github.com/gopasspw/gopass/blob/f03c0d2fb69a28746c8ccb2199e9403e3753adc9/docs/commands/show.md
[gp-gpg]: https://github.com/gopasspw/gopass/blob/f03c0d2fb69a28746c8ccb2199e9403e3753adc9/internal/backend/crypto/gpg/cli/gpg.go#L17-L65
[gp-sync]: https://github.com/gopasspw/gopass/blob/f03c0d2fb69a28746c8ccb2199e9403e3753adc9/internal/action/sync.go#L38-L46
[gp-age]: https://github.com/gopasspw/gopass/blob/f03c0d2fb69a28746c8ccb2199e9403e3753adc9/internal/backend/crypto/age/age.go#L75-L90
[dp-config]: https://github.com/DopplerHQ/cli/blob/236908d5f8d27da251479bfad05e6bb243339208/pkg/configuration/config.go#L140-L240
[dp-fetch]: https://github.com/DopplerHQ/cli/blob/236908d5f8d27da251479bfad05e6bb243339208/pkg/controllers/secrets.go#L415-L470
[dp-st]: https://docs.doppler.com/docs/service-tokens
[dp-fallback]: https://docs.doppler.com/docs/automatic-fallbacks
[dp-dynamic]: https://docs.doppler.com/docs/dynamic-secrets
[inf-ref]: https://infisical.com/docs/cli/reference-agents
[inf-ua]: https://infisical.com/docs/documentation/platform/identities/universal-auth
[inf-aws]: https://infisical.com/docs/documentation/platform/dynamic-secrets/aws-iam
[inf-auth]: https://github.com/Infisical/cli/blob/4df487fce0692f175a606cc51a4d4951289aa8d1/packages/util/auth.go#L63-L92
[inf-export]: https://github.com/Infisical/cli/blob/4df487fce0692f175a606cc51a4d4951289aa8d1/packages/cmd/export.go#L362-L370
[mac-find]: https://github.com/apple-oss-distributions/Security/blob/97c3a4296c1ea06b0fe1877a7e616aa84450b5b2/SecurityTool/macOS/keychain_find.c#L410-L444
[mac-codes]: https://github.com/apple-oss-distributions/Security/blob/97c3a4296c1ea06b0fe1877a7e616aa84450b5b2/base/SecBase.h#L353
[ls-tool]: https://github.com/GNOME/libsecret/blob/da839436404e1db3d49a249abee37001f098c506/tool/secret-tool.c#L212-L265
[ls-unlock]: https://github.com/GNOME/libsecret/blob/da839436404e1db3d49a249abee37001f098c506/libsecret/secret-methods.c#L1355-L1390
[win-cmdkey]: https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/cmdkey
[win-credread]: https://learn.microsoft.com/en-us/windows/win32/api/wincred/nf-wincred-credreadw
[win-cred]: https://learn.microsoft.com/en-us/windows/win32/api/wincred/ns-wincred-credentialw
