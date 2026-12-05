# Rust crate fitness: `object_store` and `rmcp`

Research for [issue #12, "Rust crate fitness: object_store and rmcp"](https://github.com/Huijiro/mcp-docs/issues/12). Checked 2026-12-05. Builds on the [S3-compatible provider capability matrix][s3-report].

**Versions checked**

| Crate | Version | Released | MSRV | Source read |
|---|---|---|---|---|
| `object_store` | 0.14.2 (latest on crates.io [os-crates]) | 2026-09-15 | 1.85 | tag `v0.14.2` (`279572e`); `main` at `7c1dec3` for unreleased fixes |
| `rmcp` / `rmcp-macros` | 3.12.1 (latest on crates.io [rmcp-crates]) | 2026-12-02 | 1.88 | tag `rmcp-v3.12.1`; `main` at `3725772` for unreleased fixes |

**Method.** Claims come from source, docs and GitHub issues. Claims marked **(probe)** were also run locally with the versions above (Linux, rustc 1.100.1): `LocalFileSystem` on a temp directory, the S3 backend against a mock server that returns fixed status codes, and an `rmcp` stdio server driven with raw JSON-RPC. **Nothing was run against a real S3 provider.** "Unverified" means the sources checked do not settle the question.

## Verdicts

| Crate | Verdict | Main reasons for the caveats |
|---|---|---|
| `object_store` | **Adopt with caveats** | `AlreadyExists` is not proof that the object exists; listing order is not guaranteed; `LocalFileSystem` has no compare-and-swap and no metadata; no capability detection |
| `rmcp` | **Adopt with caveats** | Fast-moving API (three major versions in 2026); no resource macros; a few open handler bugs; wrong default server name |

## `object_store` 0.14.2

### `PutMode` on the S3 backend

`Create` sends `If-None-Match: *`. `Update` sends `If-Match: <etag>` and requires an ETag [os-put]. `S3ConditionalPut` has only two variants in 0.14.2: `ETagMatch` (the default; config value `etag`) and `Disabled` [os-precond]. The DynamoDB commit option is gone (removed before 0.13.0) [os-dynamo]. `S3CopyIfNotExists` is a separate setting for copies, which the planned Store does not need.

What `put_opts` returns, by server response **(probe)** [os-put] [os-retry]:

| Server answers | `Create` | `Update` |
|---|---|---|
| 200 | `Ok` | `Ok` |
| 412 | `AlreadyExists` | `Precondition` |
| 304 | `AlreadyExists` | `NotModified` |
| 404 | `NotFound` | `Precondition` |
| 409 | `AlreadyExists`, **no retry** | retried (11 requests), then `AlreadyExists` |
| 400 | `Generic` | `Generic` |
| 501 | `Generic`, after 11 requests | `Generic`, after 11 requests |
| header silently ignored (200) | `Ok`, **overwrites** | `Ok`, **overwrites** |
| client set to `Disabled` | `NotImplemented`, no request sent | `NotImplemented`, no request sent |

Consequences:

- **`Create` can report `AlreadyExists` when nothing was written.** AWS returns 409 when a concurrent delete interferes with a conditional write, and 0.14.2 maps it to `AlreadyExists` without retrying. Fixed on `main` by a retry ([PR #852, "Retry 409 Conflict for PutMode::Create conditional puts in the S3 backend"][os-852]), **not released**. Even with that fix, a 409 that outlasts the retries still maps to `AlreadyExists`.
- **Our own write can come back as a conflict.** 5xx, 408 and 429 responses are retried for every method, including conditional PUTs [os-retry]. If the first attempt committed before the error, the replay gets 412. (Inferred from source.)
- **A timeout on a conditional PUT is not retried** (the request is not marked idempotent) and surfaces as `Generic` [os-retry]. The outcome is unknown.
- Retries default to 10 within 3 minutes; tune `RetryConfig` for an interactive server [os-retry].
- Conditional writes exist only on single `put_opts`. Multipart has no `PutMode` ([issue #396, "Support conditional multipart uploads"][os-396]). This matches the matrix's advice to use single PUTs.

### Configuration per provider

Every provider with conditional writes uses the default `S3ConditionalPut::ETagMatch`; none needs a special variant. What differs is addressing [os-builder]. Defaults: region `us-east-1`, path-style requests, HTTPS only. `AmazonS3Builder::from_env()` reads `AWS_*` variables.

| Provider | Endpoint | Region | Other settings | Conditional put | Confidence |
|---|---|---|---|---|---|
| AWS S3 | none | bucket's region | none | `ETagMatch` | source [os-builder] |
| Cloudflare R2 | `https://<account>.r2.cloudflarestorage.com` | `auto` | `with_url` of that host sets endpoint and region, including jurisdictions [os-r2url] | `ETagMatch` | source |
| MinIO | server URL | server's region | path-style; `with_allow_http(true)` for plain HTTP | `ETagMatch` | source; not run |
| Tigris | `https://t3.storage.dev` [tg-cli] | `auto` [tg-cli] | use virtual-hosted style (`with_virtual_hosted_style_request(true)`, bucket in the endpoint host): buckets created after 2025-02-19 drop path style [tg-vhost] | `ETagMatch` | the announcement names the older `fly.storage.tigris.dev` host; applying it to `t3.storage.dev` is **unverified** |
| Ceph RGW (v20.2.1+) | gateway URL | zonegroup name (**unverified**) | path-style | `ETagMatch` | not run |
| Garage | server URL | `garage` or as configured [garage-cli] | path-style; `allow_http` if needed | **`Disabled`** | see below |
| Neon | project URL | project's region | path-style only [s3-report] | probe first | **unverified** |
| B2, Wasabi, Hetzner | provider URL | provider's region | none known | probe first | **unverified** |

For providers without the bulk `DeleteObjects` API there is `with_disable_bulk_delete(true)` [os-builder] ([issue #731, "S3: delete() now requires DeleteObjects (bulk delete) support"][os-731]).

**Credentials gap:** the builder supports static keys, web identity, ECS task, EKS pod identity and instance metadata. No handling of `~/.aws` shared config, profiles or SSO was found in the builder or credential source [os-builder]. If users expect `AWS_PROFILE` to work, we must supply a credential provider.

### `LocalFileSystem`

| Property | Behaviour |
|---|---|
| `Create` | Writes a staging file `<name>#N`, then `hard_link`s it to the destination; an existing destination gives `AlreadyExists` [os-local-put] [os-local-link]. Readers never see a partial file. 64 concurrent creates of one key gave exactly 1 winner **(probe)** |
| `Overwrite` | Staging file plus `rename`: atomic replace [os-local-put] |
| `Update` (compare-and-swap) | **Not supported**: `NotImplemented` **(probe)** [os-local-put]. [Issue #423, "PutMode::Update support for LocalFileSystem?"][os-423] is closed; a maintainer called it unlikely |
| Attributes, including user metadata | **Not supported**: any non-empty `attributes` gives `NotImplemented` **(probe)** |
| Durability | `fsync` is **off by default**; enable `with_fsync(true)` [os-local-fsync]. Even then, [issue #888, "LocalFileSystem with fsync can return before a new directory's entry is durable"][os-888] is open |
| Crash leftovers | `<name>#N` files can remain; `list` hides them, so cleanup must walk the filesystem. Keys ending `#<digits>` are rejected [os-local-doc]. See also [issue #889, "a failed multipart complete leaks the staging file"][os-889] |
| Filesystem dependence | Needs working hard links. Without them (for example exFAT, some network or FUSE mounts) `Create` should fail with `Generic` (from source, not tested). NFS atomicity is **unverified** |
| Windows | [Issue #714, "rapidly trying to create the same file results in Access is denied errors"][os-714] is open |
| Other | Symlinks are followed, even outside the root; case-insensitive filesystems can merge names [os-local-doc] |

Create-only works locally, so a create-only Change Log behaves the same on a folder and on S3. Anything that relies on `If-Match` or object metadata does not.

### Listing

- The trait states that order is **not guaranteed** for `list` or `list_with_offset`; the offset is exclusive [os-list].
- S3 pushes the offset down as `start-after` and yields pages in server order. For S3 Express it lists everything and filters in the client [os-s3-list]. Otherwise it does not re-filter, so a provider that ignored `start-after` would return earlier keys (inferred; Neon does not list the parameter [s3-report]).
- `LocalFileSystem` walks the whole tree, applying the offset as a filter, and returns directory order. Listing keys `log/00000031`–`00000039` came back **in descending order** **(probe)** [os-local-list].
- No API reports whether a backend lists in order ([issue #675, "Expose underlying object store capabilities"][os-675]).

So: tail the Change Log with GET of `seq + 1`, and wherever listing is used, sort and re-filter ourselves.

### Detecting a provider without conditional writes

Error variants alone are **not enough**:

| Situation | What we see |
|---|---|
| Our config disables conditional put, or `Update` on `LocalFileSystem` | `Error::NotImplemented` (generated client-side; says nothing about the server) |
| Server rejects the header (501, 400) | `Error::Generic`. The status is not exposed on a public type (the `RetryError` type is crate-private [os-retry]) |
| Server ignores the header (Garage, inferred in [s3-report]) | `Ok`. **No error at all** |

A probe at Store configuration time is required. For the create-only Change Log:

1. `Create` a random probe key. `Ok` continues. On error, try a plain `Overwrite` PUT: if that works, treat conditional create as unsupported; if it also fails, report a configuration or access problem.
2. `Create` the same key again. `AlreadyExists` means supported. `Ok` means the header is ignored: unsupported.
3. Optionally race several creates on a second key and require exactly one `Ok`. A passing race does not prove atomicity (for example across Tigris regions).
4. Delete the probe keys.

On an unsupported provider, switch to the single-writer layout, write with `PutMode::Overwrite`, and build the client with `S3ConditionalPut::Disabled` so any stray conditional write fails loudly.

Commit rule for `Create` in 0.14.2:

| Result | Action |
|---|---|
| `Ok` | committed |
| `AlreadyExists` or `Generic` | GET the key. Not found: retry the same sequence number. Found with our write id: committed. Found with another id: lost the race |

The write id **must be inside the entry body**. The matrix suggested `x-amz-meta-*`, but `LocalFileSystem` rejects metadata.

### Known issues with R2, MinIO and Garage

- **R2:** the backend explicitly maps R2's 412 on `If-None-Match` to `AlreadyExists` [os-put]. R2's 1 write/s per key limit [s3-report] shows up as 429, which is retried. Searches of the issue tracker found no open R2 conditional-write bug (not exhaustive).
- **MinIO:** no open conditional-write bug found in the same searches. The community server is archived [s3-report].
- **Garage:** silently ignored conditional headers make `Create` overwrite (inferred in [s3-report], not run). [Issue #457, "Double url-encoding of special characters in key names"][os-457] was reported against Garage; the cause was `Path::from` re-encoding, and `Path::parse` is the fix.
- **Test coverage:** CI at `v0.14.2` runs S3 integration tests on LocalStack, with MinIO only for presigned-URL signature tests. R2, Garage, Tigris and Ceph are not exercised [os-ci].

### Maintenance and other caveats

- Apache Arrow project. Releases 0.14.0 (2026-06), 0.14.1 (07), 0.14.2 (09); the README aims for one about every 2 months, and the planned October 0.14.3 had not shipped [os-readme] [os-crates].
- Pre-1.0: minor versions break the API.
- Unreleased on `main`: [#852][os-852] (409 retry on `Create`), [PR #933, "do not retry 501 Not Implemented"][os-933], list status-code mapping, and an MSRV raise to 1.95 [os-main].
- The `aws` feature pulls in `reqwest`, rustls and `aws-lc-rs` (a native build step) [os-cargo].
- `chrono` is an unconditional dependency and has an "unmaintained" advisory, RUSTSEC-2026-0543 [rustsec], so `cargo audit` or `cargo deny` will report it.

## `rmcp` 3.12.1

### Version and spec revision

- The official SDK. It implements MCP **2026-07-28**, which the spec site lists as current [mcp-versioning], and stays compatible with 2025-11-25 and earlier [rmcp-readme] [rmcp-model].
- **(probe)** Over stdio: `initialize` with `2025-06-18` and `2025-11-25` is accepted as requested; `initialize` naming `2026-07-28` negotiates down to `2025-11-25` (the new revision has no handshake); `server/discover` plus per-request `_meta` works and advertises `2024-11-05` through `2026-07-28`. Both client generations are served by the same binary with no extra code.
- The project reports 100% server conformance (30/30) for both 2025-11-25 and 2026-07-28, run in CI (self-reported) [rmcp-roadmap].

### stdio server transport

**Ready.** Feature `transport-io`; `server.serve(stdio()).await?.waiting().await?` [rmcp-io]. **(probe)** Handshake, `tools/list`, `tools/call` and clean exit on stdin EOF all worked.

- `stdio_pipes()` is a non-blocking variant on Linux [rmcp-io].
- Lines are capped at 16 MiB by default [rmcp-asyncrw].
- A pending stdin read cannot be cancelled, so shutdown may wait for EOF [rmcp-io].
- Logs must go to stderr; stdout carries the protocol [rmcp-example].
- Each request runs on its own task [rmcp-service], so **concurrent tool calls reach the Store concurrently**; we must serialise Change Log appends ourselves.
- Fixed on `main` but **not in 3.12.1**: [PR #1558, "finish a stdio frame whose send future is dropped"][rmcp-1558] (a cancelled progress notification could leave a truncated line at shutdown), and stricter handling of null `tools/call` fields and pre-init cancellations [rmcp-main].

### Tools, resources and prompts

| Primitive | Support | How |
|---|---|---|
| Tools | Full | `#[tool]`, `#[tool_router]`, `#[tool_handler]` [rmcp-readme-tools] |
| Prompts | Full | `#[prompt]`, `#[prompt_router]`, `#[prompt_handler]`; can be stacked with tools on one handler [rmcp-macros] |
| Resources | Full, **no macros** | implement `list_resources`, `read_resource`, `list_resource_templates` on `ServerHandler` and enable the capability [rmcp-readme-resources] |

Only tools were exercised in the probe. Change notifications differ by revision: `resources/subscribe` for legacy sessions, `subscriptions/listen` for 2026-07-28 [rmcp-3-notes].

### Macros and ergonomics

Good: a tool is a method with a `serde` + `schemars` parameter struct; the JSON Schema 2020-12 input schema is generated, field doc comments become descriptions, and a missing argument returns an `isError` tool result **(probe)**.

Watch for:

- **Server identity.** The `#[tool_router(server_handler)]` shortcut reports `serverInfo` as `rmcp` `3.12.1` **(probe)**: the default is read from rmcp's own build environment [rmcp-identity]. Set both `name` and `version` on `#[tool_handler]`.
- The macro-generated `get_info` enables only tools and prompts [rmcp-toolhandler]. With resources, write `get_info` ourselves.
- With manual implementations in 3.x, `call_tool`, `get_prompt` and `read_resource` return multi-round-trip response enums [rmcp-3-notes].
- Open bugs: [#1347, "A known method whose params do not deserialize is answered with -32601 Method not found"][rmcp-1347] **(probe: `tools/call` without `name`)**; [#1482, "tools/list and prompts/list accept a cursor the server never issued"][rmcp-1482]; [#1528, "tool_router and prompt_router reference cfg-disabled methods"][rmcp-1528].
- [#1561, "service: debug logs include full request and response payloads"][rmcp-1561]: `RUST_LOG=debug` would write Document contents to logs. Filter `rmcp` below debug by default.

### Cadence and maintenance health

- Very active: 183 commits from 2026-09-05 to 2026-12-03; 45 open issues and 45 open PRs on 2026-12-05 [rmcp-repo]. One maintainer authored 43 of those commits; the next most prolific human author had 8.
- Fast: 1.0.0 (2026-03-03), 2.0.0 (06-29), 3.0.0 (07-28), then 21 releases in the 3.x line up to 3.12.1 (12-02) [rmcp-crates]. SemVer is documented, with `cargo-semver-checks` in the release process [rmcp-versioning]. Majors have a migration guide [rmcp-migrate].
- Published security advisories concern the HTTP transports and OAuth; none was found for server stdio [rmcp-advisories].
- Default features include `chrono` (same advisory). Use `default-features = false` [rmcp-crate-readme]; it still arrives through `object_store`.

Suggested dependency line (compiled in the probe):

```toml
rmcp = { version = "3.12.1", default-features = false, features = ["base64", "macros", "server", "transport-io"] }
object_store = { version = "0.14.2", features = ["aws"] }  # default feature "fs" gives LocalFileSystem
```

## Gaps we have to fill

1. A conditional-write **probe** at Store configuration, with the result recorded and a single-writer mode.
2. A **commit wrapper** around `Create` that re-reads on `AlreadyExists` and `Generic`, using a write id in the entry body.
3. **Sorting and offset filtering** of listings; dense sequence keys read by GET.
4. **Local folder care:** `with_fsync(true)`, cleanup of `#N` leftovers, a clear error for filesystems without hard links.
5. **Provider presets** in our config (endpoint, region, addressing style, conditional put), and `~/.aws` profile support if wanted.
6. A defined **name-to-key encoding** (`Path::parse` versus `Path::from`, case-insensitive filesystems, `#<digits>` suffix, symlinks).
7. **Write serialisation** for concurrent MCP requests in one process.
8. Resource handlers, server identity, list cursor validation if we care, and stderr-only logging with `rmcp` debug output off.
9. **Our own provider tests** (at least a folder, a MinIO or other S3 container, Garage for the negative path, and R2 before claiming support), since upstream does not cover them.
10. Re-check on upgrade: `object_store` 0.14.3 or 0.15 for #852 and #933; the next `rmcp` release for #1558.

## Not verified

- Behaviour against any real provider, including Garage's ignored header.
- `LocalFileSystem` on macOS, Windows, NFS or FUSE.
- `rmcp` resources and prompts at runtime, and interoperability with specific MCP clients.
- Tigris addressing rules on `t3.storage.dev`; Ceph region value; B2, Wasabi, Hetzner and Neon settings.

## Sources

All accessed 2026-12-05.

- s3-report: https://github.com/Huijiro/mcp-docs/blob/research/s3-provider-capabilities/docs/research/s3-provider-capabilities.md

### `object_store`
- os-crates: https://crates.io/crates/object_store/versions
- os-put: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/src/aws/mod.rs#L253
- os-precond: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/src/aws/precondition.rs#L120
- os-dynamo: https://github.com/apache/arrow-rs-object-store/pull/407
- os-retry: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/src/client/retry.rs#L157
- os-builder: https://docs.rs/object_store/0.14.2/object_store/aws/struct.AmazonS3Builder.html
- os-r2url: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/src/aws/builder.rs#L846
- os-local-doc: https://docs.rs/object_store/0.14.2/object_store/local/struct.LocalFileSystem.html
- os-local-put: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/src/local.rs#L393
- os-local-link: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/src/local.rs#L999
- os-local-fsync: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/src/local.rs#L322
- os-local-list: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/src/local.rs#L817
- os-list: https://docs.rs/object_store/0.14.2/object_store/trait.ObjectStore.html#method.list_with_offset
- os-s3-list: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/src/aws/mod.rs#L383
- os-ci: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/.github/workflows/ci.yml#L201-L265
- os-readme: https://github.com/apache/arrow-rs-object-store/blob/main/README.md#release-schedule
- os-main: https://github.com/apache/arrow-rs-object-store/compare/v0.14.2...7c1dec3
- os-cargo: https://docs.rs/crate/object_store/0.14.2/source/Cargo.toml
- rustsec: https://rustsec.org/advisories/RUSTSEC-2026-0543.html
- tg-cli: https://www.tigrisdata.com/docs/sdks/s3/aws-cli/
- tg-vhost: https://www.tigrisdata.com/blog/virtual-hosted-urls/
- garage-cli: https://garagehq.deuxfleurs.fr/documentation/connect/cli/

### `rmcp`
- rmcp-crates: https://crates.io/crates/rmcp/versions
- mcp-versioning: https://modelcontextprotocol.io/docs/2026-07-28/learn/versioning
- rmcp-readme: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/README.md
- rmcp-readme-tools: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/README.md#tools
- rmcp-readme-resources: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/README.md#resources
- rmcp-crate-readme: https://docs.rs/crate/rmcp/3.12.1
- rmcp-model: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/crates/rmcp/src/model.rs#L176
- rmcp-roadmap: https://github.com/modelcontextprotocol/rust-sdk/blob/main/ROADMAP.md
- rmcp-io: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/crates/rmcp/src/transport/io.rs#L20
- rmcp-asyncrw: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/crates/rmcp/src/transport/async_rw.rs#L61
- rmcp-example: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/examples/servers/src/calculator_stdio.rs
- rmcp-service: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/crates/rmcp/src/service.rs#L1705
- rmcp-macros: https://docs.rs/rmcp-macros/3.12.1/rmcp_macros/
- rmcp-identity: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/crates/rmcp/src/model.rs#L1722
- rmcp-toolhandler: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/crates/rmcp-macros/src/tool_handler.rs#L135-L160
- rmcp-3-notes: https://github.com/modelcontextprotocol/rust-sdk/releases/tag/rmcp-v3.0.0
- rmcp-migrate: https://github.com/modelcontextprotocol/rust-sdk/discussions/969
- rmcp-versioning: https://github.com/modelcontextprotocol/rust-sdk/blob/main/VERSIONING.md
- rmcp-main: https://github.com/modelcontextprotocol/rust-sdk/compare/rmcp-v3.12.1...3725772
- rmcp-repo: https://github.com/modelcontextprotocol/rust-sdk
- rmcp-advisories: https://github.com/modelcontextprotocol/rust-sdk/security/advisories

[s3-report]: https://github.com/Huijiro/mcp-docs/blob/research/s3-provider-capabilities/docs/research/s3-provider-capabilities.md
[os-crates]: https://crates.io/crates/object_store/versions
[os-put]: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/src/aws/mod.rs#L253
[os-precond]: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/src/aws/precondition.rs#L120
[os-dynamo]: https://github.com/apache/arrow-rs-object-store/pull/407
[os-retry]: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/src/client/retry.rs#L157
[os-builder]: https://docs.rs/object_store/0.14.2/object_store/aws/struct.AmazonS3Builder.html
[os-r2url]: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/src/aws/builder.rs#L846
[os-local-doc]: https://docs.rs/object_store/0.14.2/object_store/local/struct.LocalFileSystem.html
[os-local-put]: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/src/local.rs#L393
[os-local-link]: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/src/local.rs#L999
[os-local-fsync]: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/src/local.rs#L322
[os-local-list]: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/src/local.rs#L817
[os-list]: https://docs.rs/object_store/0.14.2/object_store/trait.ObjectStore.html#method.list_with_offset
[os-s3-list]: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/src/aws/mod.rs#L383
[os-ci]: https://github.com/apache/arrow-rs-object-store/blob/v0.14.2/.github/workflows/ci.yml#L201-L265
[os-readme]: https://github.com/apache/arrow-rs-object-store/blob/main/README.md#release-schedule
[os-main]: https://github.com/apache/arrow-rs-object-store/compare/v0.14.2...7c1dec3
[os-cargo]: https://docs.rs/crate/object_store/0.14.2/source/Cargo.toml
[os-396]: https://github.com/apache/arrow-rs-object-store/issues/396
[os-423]: https://github.com/apache/arrow-rs-object-store/issues/423
[os-457]: https://github.com/apache/arrow-rs-object-store/issues/457
[os-675]: https://github.com/apache/arrow-rs-object-store/issues/675
[os-714]: https://github.com/apache/arrow-rs-object-store/issues/714
[os-731]: https://github.com/apache/arrow-rs-object-store/issues/731
[os-852]: https://github.com/apache/arrow-rs-object-store/pull/852
[os-888]: https://github.com/apache/arrow-rs-object-store/issues/888
[os-889]: https://github.com/apache/arrow-rs-object-store/issues/889
[os-933]: https://github.com/apache/arrow-rs-object-store/pull/933
[rustsec]: https://rustsec.org/advisories/RUSTSEC-2026-0543.html
[tg-cli]: https://www.tigrisdata.com/docs/sdks/s3/aws-cli/
[tg-vhost]: https://www.tigrisdata.com/blog/virtual-hosted-urls/
[garage-cli]: https://garagehq.deuxfleurs.fr/documentation/connect/cli/
[rmcp-crates]: https://crates.io/crates/rmcp/versions
[mcp-versioning]: https://modelcontextprotocol.io/docs/2026-07-28/learn/versioning
[rmcp-readme]: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/README.md
[rmcp-readme-tools]: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/README.md#tools
[rmcp-readme-resources]: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/README.md#resources
[rmcp-crate-readme]: https://docs.rs/crate/rmcp/3.12.1
[rmcp-model]: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/crates/rmcp/src/model.rs#L176
[rmcp-roadmap]: https://github.com/modelcontextprotocol/rust-sdk/blob/main/ROADMAP.md
[rmcp-io]: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/crates/rmcp/src/transport/io.rs#L20
[rmcp-asyncrw]: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/crates/rmcp/src/transport/async_rw.rs#L61
[rmcp-example]: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/examples/servers/src/calculator_stdio.rs
[rmcp-service]: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/crates/rmcp/src/service.rs#L1705
[rmcp-macros]: https://docs.rs/rmcp-macros/3.12.1/rmcp_macros/
[rmcp-identity]: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/crates/rmcp/src/model.rs#L1722
[rmcp-toolhandler]: https://github.com/modelcontextprotocol/rust-sdk/blob/rmcp-v3.12.1/crates/rmcp-macros/src/tool_handler.rs#L135-L160
[rmcp-3-notes]: https://github.com/modelcontextprotocol/rust-sdk/releases/tag/rmcp-v3.0.0
[rmcp-migrate]: https://github.com/modelcontextprotocol/rust-sdk/discussions/969
[rmcp-versioning]: https://github.com/modelcontextprotocol/rust-sdk/blob/main/VERSIONING.md
[rmcp-main]: https://github.com/modelcontextprotocol/rust-sdk/compare/rmcp-v3.12.1...3725772
[rmcp-repo]: https://github.com/modelcontextprotocol/rust-sdk
[rmcp-advisories]: https://github.com/modelcontextprotocol/rust-sdk/security/advisories
[rmcp-1347]: https://github.com/modelcontextprotocol/rust-sdk/issues/1347
[rmcp-1482]: https://github.com/modelcontextprotocol/rust-sdk/issues/1482
[rmcp-1528]: https://github.com/modelcontextprotocol/rust-sdk/issues/1528
[rmcp-1558]: https://github.com/modelcontextprotocol/rust-sdk/pull/1558
[rmcp-1561]: https://github.com/modelcontextprotocol/rust-sdk/issues/1561
