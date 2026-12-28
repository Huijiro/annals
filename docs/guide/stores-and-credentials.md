# Stores and credentials

A **Store** is where a Project's memory lives (terms in capitals are defined in the [vocabulary](../../CONTEXT.md)): a local folder, a branch of a git repository or an S3-compatible bucket. Which Store a Project uses is a per-user choice, kept in the **User Config**; the repository itself only names the Project (`.annals.toml`, which holds the Project id, and whether [a shared Store is required](#requiring-a-shared-store)).

Credentials are never written in any config file. The User Config says where to get them.

## Choosing a Store

| Store | Use it for |
|---|---|
| In-repo (the default) | Trying annals out. A folder at `.annals/` in the main worktree; `git clean -fdx` deletes it. annals warns you when that has happened, but cannot bring it back. |
| A folder outside the repo | One machine, or a folder that something else syncs or backs up. |
| A private git repository, on GitHub or elsewhere | Memory that survives the checkout, is reachable from several machines and people, and can be read in the browser. No credentials to set up beyond git's own. |
| A bucket | Memory that survives the checkout and is reachable from several machines. |

Several people can share a git Store: whoever can push to the repository can write. Several people sharing one bucket is out of scope for v1.

Providers that work need **create-only writes** (conditional `PUT` with `If-None-Match`). `annals store add` probes for it and refuses a Store that fails. Supported: AWS S3, Cloudflare R2, MinIO, Tigris, Ceph RGW 20.2.1 or later, and local folders. Not supported in v1: Garage, and anything whose probe fails. Only local folders and MinIO have been tested here; see [Verified and not](#verified-and-not).

## Adding a Store

```sh
annals store add            # in a terminal: asks for everything not given as a flag
annals store list           # the Stores and Project mappings in the User Config
annals store check [NAME]   # fetch credentials and probe one Store, or all of them
```

`store add` picks a **preset** (which fills in endpoint, region and addressing), a credential source, runs the credential check and the probe, and only then writes the User Config. Comments and layout of an existing config are kept. `--project ID` maps a Project to the Store, `--default` makes it the Store for every Project not mapped elsewhere, and `--force` replaces a Store of the same name.

| Preset | Endpoint | Region | Addressing |
|---|---|---|---|
| `r2` | `https://<account>.r2.cloudflarestorage.com` (`--endpoint` for jurisdictions such as `eu`) | `auto` | path |
| `aws` | AWS's own; `--region` is required | as given | virtual, or path when the bucket name has a dot |
| `minio` | `--endpoint` is required (`http://localhost:9000` is suggested) | `us-east-1` | path |
| `tigris` | `https://t3.storage.dev` unless given | `auto` | virtual |
| `folder` | none: `--path DIR` | | |
| `git` | none: `--remote URL`, `--branch NAME` | | |
| `github` | none: `--remote OWNER/NAME`, `--branch NAME` | | |

Examples, without a terminal:

```sh
# A folder
annals store add notes --preset folder --path ~/annals-store

# A private GitHub repository, created if it is not there
annals store add memory --preset github --remote me/project-memory --create-repo

# Any other git repository
annals store add memory --preset git --remote git@git.example.com:me/project-memory.git

# Environment variables for the keys, which you name (here a MinIO)
annals store add local --preset minio --endpoint http://localhost:9000 --bucket my-bucket \
  --credentials env --access-key-id-env MY_KEY_ID --secret-access-key-env MY_SECRET

# Cloudflare R2, with the Wrangler login (see below)
annals store add personal --preset r2 --bucket my-bucket --prefix annals \
  --account-id <ACCOUNT_ID> --credentials wrangler --parent-access-key-id <R2_TOKEN_ID>

# AWS, with a profile
annals store add team --preset aws --bucket my-bucket --region eu-west-1 \
  --credentials aws-profile --profile work
```

Adding a Store with `--project` or `--default` does **not** copy a Project's existing memory into it, and from then on the Project reads the new, empty Store, so its old memory looks gone and `annals move --to NAME` refuses ("already in the Store"). To keep existing memory, add the Store **without** `--project` and `--default`, then run [`annals move --to NAME`](moving-and-importing.md), which also maps the Project to it. Use `--project` or `--default` for a Project with nothing worth keeping.

## Git and GitHub

A git Store is a branch, `annals` unless you name another, that annals has to itself. It can live in a repository of its own, which is the better choice, or as an extra branch of an existing one. Anyone who can read the repository can read the memory, so it should be private.

- **Every write is on the remote before it is reported.** A Journal Entry, its Change Log entry and its readable copy are one commit. An import or a move is also one commit, however many Documents it holds. There is no sync step to forget. If the remote cannot be reached, the write fails.
- **To read it in the browser**, open `projects/<project>/current/` on the branch. Those files are copies: edit through annals, never there.
- **Access is git's.** annals runs your `git` with your SSH keys and credential helpers, and never asks for a password. For `https://github.com` it falls back to the login of the `gh` command.
- **Two machines writing at once** is fine: whoever comes second is put after the first.
- **Your copy** is in `~/.cache/annals/git/`. Deleting it is safe.

The `github` preset needs the [GitHub CLI](https://cli.github.com), logged in. It checks that you can push, creates a private repository with `--create-repo` (in a terminal it asks), and refuses a public one without `--allow-public`. It then saves an ordinary git Store, so `gh` is not needed later if your git can log in without it.

Erasing rewrites the branch. See [Erasure in a git Store](history-and-erasure.md#erasure-in-a-git-store).

## Requiring a shared Store

Without any configuration, annals quietly starts an In-repo Store. In a repository whose memory is shared, that means a new machine writes where nobody else looks. To rule it out:

```sh
annals setup --require-store
```

This adds `store = "required"` to `.annals.toml`. From then on a machine without a Store for the Project gets an error that says to run `annals store add`. The file still does not say which Store, so write that down where newcomers will look.

## The User Config

`~/.config/annals/config.toml` (`$XDG_CONFIG_HOME/annals/config.toml` when set). It is never committed.

```toml
default_store = "personal"

[stores.personal]
url = "s3://my-bucket/annals"
store_id = "<uuid>"            # written by `store add`; optional
endpoint = "https://<account>.r2.cloudflarestorage.com"
region = "auto"
addressing = "path"            # or "virtual"
credentials = { helper = "wrangler", account_id = "<ACCOUNT_ID>", parent_access_key_id = "<R2_TOKEN_ID>" }

[stores.memory]
url = "git+https://github.com/me/project-memory.git"   # add #branch for one other than annals

[stores.scratch]
url = "file:///home/me/annals-store"

[projects]
annals = "personal"            # Project id -> Store name

[hooks]
pre_push = "block"             # optional; see hooks.md
```

Prefer `store add` to editing this file: it creates the Store and checks it, and `store check` of a Store that was only written here fails until something has been written to it.

A Project uses, in order: its entry in `[projects]`, then `default_store`, then the In-repo Store, unless a [shared Store is required](#requiring-a-shared-store). A Store shared by several Projects fails loudly if a repository has no Project id, rather than guessing one.

## Credential sources

`credentials` is one of:

```toml
# Environment variables, by name. Both names are required, and `session_token` is optional.
# `store add --credentials env` without `--access-key-id-env` and `--secret-access-key-env` uses
# AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY.
credentials = { env = { access_key_id = "MY_KEY_ID", secret_access_key = "MY_SECRET", session_token = "MY_TOKEN" } }

# An AWS profile; short for the `aws-profile` helper
credentials = { profile = "work" }

# Any command that prints AWS credential_process JSON (see below)
credentials = { command = ["pass", "show", "annals/s3"] }

# A built-in helper
credentials = { helper = "r2-token", account_id = "…", token = { env = "CLOUDFLARE_API_TOKEN" } }
```

A secret pasted where a name belongs is refused, and its text is not repeated in the error. Environment variables must exist in the environment of the program that runs annals: an MCP client may start `annals serve` with fewer variables than your shell has, so prefer a helper or command for agent use.

**Credential command.** The program and its arguments are a list, never a shell string. It must print one JSON object on stdout:

```json
{ "Version": 1, "AccessKeyId": "…", "SecretAccessKey": "…", "SessionToken": "…", "Expiration": "2030-01-01T01:00:00Z" }
```

`SessionToken` and `Expiration` are optional. `Version` must be 1.

**Rules for commands and helpers.** They run with empty stdin, no controlling terminal (so nothing can prompt), the home directory as working directory, and a **10-second timeout** (60 for the 1Password desktop app). Output is validated. They never log in for you: if a tool needs an unlock or a login, the failure says what to do, and you do it first. That also means the tool must be unlocked *before* annals runs, because there is nothing to type into.

**Cache.** Credentials from commands and helpers are cached per Store ID until 5 minutes before they expire (at most 12 hours when they do not expire), and evicted when a Store rejects them. On Linux the cache is a mode-0600 file in `$XDG_RUNTIME_DIR`; on macOS and Windows it is an OS keychain entry `annals-cache:<store-id>`. Environment credentials are never cached. Git hooks use only the cache.

### Secret sources

A helper that needs a secret of its own (a Cloudflare token, a 1Password service-account token) takes it from one of:

```toml
token = { env = "CLOUDFLARE_API_TOKEN" }          # an environment variable's name
token = { keychain = "cloudflare" }               # the account name of an `annals` entry in the OS keychain
token = { command = ["pass", "show", "cloudflare/token"] }   # a command printing it on one line
```

### The helpers

| Helper | Runs / calls | Config |
|---|---|---|
| `aws-profile` | `aws configure export-credentials --profile X --format process` (needs the AWS CLI) | `{ helper = "aws-profile", profile = "work" }` |
| `r2-token` | Cloudflare's API with an R2 API token | `account_id`, `token` (secret source), `temporary` (default `true`), `ttl_seconds` |
| `wrangler` | The Wrangler OAuth login, plus the **id** of a parent R2 token | `account_id`, `parent_access_key_id`, `profile`, `ttl_seconds` |
| `1password` | `op item get --format json --reveal` | `item`, `vault`, `account`, `token` (secret source), `fields` |
| `keychain` | The OS keychain: macOS Keychain, Linux Secret Service (through `secret-tool`), Windows Credential Manager | `name` |

Details worth knowing:

- **`r2-token`** verifies the token, then by default mints temporary credentials limited to the Store's bucket and prefix. With `temporary = false` it uses the token's own long-lived keys (access key id = token id, secret = SHA-256 of the token). `ttl_seconds` is between 900 and 604800.
- **`wrangler`** needs `wrangler login` done beforehand and a parent R2 token with the permissions the Store needs. Only ids are written to the config; the credentials it mints are temporary and limited to the Store's prefix.
- **`1password`** reads fields by label (case-insensitive): `access key id`, `secret access key`, `session token`, `expiration`. Change them with `fields = { access_key_id = "username", … }`.
- **`keychain`** holds the whole `credential_process` JSON in one entry, named by `name`.
- **`aws-profile`** shells out because the library that reads Stores does not read AWS profiles by itself.

Each helper is also a hidden command, `annals credentials <helper> …`, which prints `credential_process` JSON. Other AWS tools can use it as their `credential_process`:

```ini
# ~/.aws/config
[profile annals]
credential_process = annals credentials wrangler --account-id <ACCOUNT_ID> --parent-access-key-id <R2_TOKEN_ID> --bucket my-bucket --prefix annals
```

## Recipes for other secret managers

> **None of these has been run.** They follow each tool's documented commands, and the only fixed point is the contract above: print `credential_process` JSON on one line, with no prompting, in ten seconds. Treat each as a starting point and run `annals store check NAME` before relying on it. Corrections are welcome.

Store the whole JSON object as the secret's value, on one line:

```json
{"Version":1,"AccessKeyId":"…","SecretAccessKey":"…"}
```

then point a credential command at the tool. Unlock or sign in first, in the same environment annals runs in, because annals cannot ask.

```toml
# pass
credentials = { command = ["pass", "show", "annals/s3"] }

# gopass: -o prints the secret only
credentials = { command = ["gopass", "show", "-o", "annals/s3"] }

# Bitwarden: keep the JSON in the item's notes. `bw` needs an unlocked vault,
# so BW_SESSION must be set where annals runs (for example from `bw unlock --raw`).
credentials = { command = ["bw", "get", "notes", "annals-s3"] }

# Doppler: a secret named ANNALS_S3 in the project and config the directory is set up for
credentials = { command = ["doppler", "secrets", "get", "ANNALS_S3", "--plain"] }

# Infisical: after `infisical login`
credentials = { command = ["infisical", "secrets", "get", "ANNALS_S3", "--plain"] }
```

These tools can also hold a helper's own secret instead, for example the R2 API token:

```toml
credentials = { helper = "r2-token", account_id = "…", token = { command = ["pass", "show", "cloudflare/r2-token"] } }
```

Only a program name or an absolute path is run (never a relative path), and a directory named `node_modules` on `PATH` is skipped.

## Verified and not

Tested against a folder Store, git repositories on the same machine, a stand-in for `gh`, and a local MinIO (`scripts/test-minio.sh`). Not yet tested against real accounts: GitHub, Cloudflare R2 (including prefix-scoped temporary credentials, `wrangler` refreshing an expired login, and account-owned tokens), AWS S3 and Tigris, nor the secret-manager recipes above. The macOS and Windows keychain code is only compiled in CI. Do not rely on R2 until this changes.

When a Store has a layout newer than your annals knows, it is read-only and says to upgrade annals; `annals store upgrade` reports a Store's layout version.
