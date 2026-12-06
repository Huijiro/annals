# PLAN: build mcp-docs v1

Temporary, per AGENTS.md. It moves into mcp-docs itself once the binary can hold it (see [Plan Kind to replace PLAN.md files](https://github.com/Huijiro/mcp-docs/issues/40)), and is deleted when v1 ships.

**Goal:** implement [`docs/spec/v1.md`](docs/spec/v1.md). **Branch:** `v1-build`.

## Milestones (spec §16)

- [x] 1. Skeleton and CI: workspace, all five targets build, `mcp-docs --version`
- [x] 2. `mcp-docs-git`
- [x] 3. Store trait and folder backend
- [x] 4. Change Log and Document model
- [x] 5. Index
- [x] 6. Operations layer and MCP server (dogfood on this repo from here)
- [x] 7. CLI
- [x] 8. S3 backend and credentials
- [x] 9. Setup, skill and hooks (try on an Oz worktree)
- [x] 10. Removal, Erasure and sweep
- [ ] 11. `move` and `import`
- [ ] 12. Release

## Decisions log

- 2026-12-06: system Rust 1.100 (no rustup locally), so cross-target builds are verified in CI only. Linux musl targets use cargo-zigbuild.
- 2026-12-06: CI builds all five targets with `aws-lc-rs` (NASM on Windows) and bundled SQLite, so we keep `aws-lc-rs`; no `ring` fallback needed.
- 2026-12-06: `mcp-docs-git`'s `hash_tree` writes blob objects for untracked files into the repo's object database (via a temporary index). It's harmless, and `git gc` prunes them.

- 2026-12-06: The Change Log starts at seq 1. Staging-file cleanup happens in `sweep` (it must run at startup). Keeping only the latest three Checkpoints is deferred to step 10.
- 2026-12-06: Step 4 added `yaml_serde` (frontmatter), `pulldown-cmark` (finding `repo:` links) and `jiff` (timestamps). A write without a checkout records no Pins.
- 2026-12-06: `crates/core/src/index/mod.rs` fixes the `Index` trait and search types so that steps 5 and 6 can run in parallel.
- 2026-12-06: `IndexFactory` is async, because opening SQLite retries. `serve` uses `SqliteIndex` at `~/.cache/mcp-docs/index/<store>/<project>.db`. rmcp roots are requested only when the client offers them (5 s timeout).
- 2026-12-06: CLI. `index rebuild` empties the Index inside the database, and only a file that is no database is renamed aside. `adr status` has no `--superseded-by`: supersede is recorded only on the newer ADR (ADR 0003), so it is `new adr --supersedes`.
- 2026-12-06: Journal Entries are never reported stale (found dogfooding: a Journal can't be re-pinned, so its warning could never be cleared). Spec §4 updated.
- 2026-12-06: Step 8, spec §17: `object_store` 0.14.2 does **not** read AWS profiles (neither its builder nor its credential source looks at `~/.aws` or `AWS_PROFILE`). The `aws-profile` helper runs `aws configure export-credentials` instead of adding `aws-config`; `credentials = { profile = "x" }` is short for it.
- 2026-12-06: A Store's User Config keys are `url`, `store_id`, `endpoint`, `region`, `addressing` (`path`, the default, or `virtual`) and `credentials`: `{ env = { access_key_id, secret_access_key, session_token } }` (variable names), `{ profile }`, `{ command = [..] }` or `{ helper, .. }`.
- 2026-12-06: `r2-token` mints temporary credentials by default (`temporary = false` gives the token's long-lived keys). The Store's marker is `<prefix>/mcp-docs.json`, inside the minted prefix.
- 2026-12-06: The credential cache is keyed by Store ID, which `store add` records as `store_id`, and an entry is also bound to the Store's settings. Environment credentials are never cached. Linux without `$XDG_RUNTIME_DIR` uses `~/.cache/mcp-docs/credentials/` (0700, files 0600).
- 2026-12-06: Step 8 added `reqwest` (Cloudflare API; already built for `object_store`), `libc` (`setsid`, `killpg`), `keyring` 3.6.3 (macOS and Windows only) and `toml_edit` (editing the User Config without losing comments).
- 2026-12-06: `minio/minio` images can no longer be pulled, so `scripts/test-minio.sh` runs the ignored MinIO tests against `alpine/minio:RELEASE.2025-10-15T17-29-55Z`.
- 2026-12-05: Step 10, erasing the current Revision. It is refused while a new Revision can still replace it (a Doc or a proposed ADR, removed ones included: restore first), so Erasure never silently rolls a Document back to text that may hold the same content. It is allowed where nothing can replace it: Journal Entries, the latest too, and the current Revision of an accepted, rejected or deprecated ADR. That ADR then reads as erased, loses its Pins and cannot be re-pinned.
- 2026-12-05: The Change Log operation is `erased` (`doc`, `rev`, optional `reason`), with the entry format still 1: an older binary halts at the unknown operation, and only there (ADR 0009). Checkpoints mark erased Revisions, so an older binary rejects such a Checkpoint, replays the log and halts too.
- 2026-12-05: Reading an erased Revision is an answer, not an error: an empty body plus `erased` (entry, who, when, reason), so that an erased frozen ADR still gives its `current_revision`. Running `erase` again adds no entry and deletes again, which finishes an erasure that failed after its commit. Sweep also deletes an erased object that is still there once it is 24 hours old.
- 2026-12-05: Sweep covers every Project of a Store, found by listing `projects/`. The automatic one runs when a process first opens a Store, at most daily per Store, noted by the modification time of `~/.cache/mcp-docs/sweep/<store-id>`. A Project whose log halts is not swept. Restoring by Slug now means the removed Document that had it, even when a live one has taken it.
- 2026-12-06: Step 9, spec §17: Claude Code does **not** read `.agents/skills/` on its own. Project skills load only from `.claude/skills/` ([skills docs](https://code.claude.com/docs/en/skills)), so `setup` writes there too. It reads `AGENTS.md` only when there is no `CLAUDE.md` ([memory docs](https://code.claude.com/docs/en/memory)), so with both files and no `@AGENTS.md` in `CLAUDE.md`, the instruction line goes into both.
- 2026-12-06: `setup` counts Claude Code as used when there is `.claude/`, `CLAUDE.md` or `.mcp.json`, or it is about to register the server. Without a terminal or `--yes`/`--hooks`, nothing optional is installed, and `--check` fails only for what the same flags would write, an installed hook or skill that is behind, or a `.new` skill still to merge.
- 2026-12-06: A new Project Config takes the id the repository already keeps memory under, else the repository's name. An id is "taken" when a shared Store has memory under it from another remote.
- 2026-12-06: pre-push `block` mode is `git config mcp-docs.prePush block`, or `[hooks] pre_push = "block"` in the User Config. Not the Project Config, which holds identity only (ADR 0004). The hook reads a local folder Store's marker only to find its Index.
- 2026-12-06: Hooks run with cached credentials only (`Host::cached_only`; environment variables still count, since they ask nobody) and without the sweep. Shell hooks get a marked block at the top that hands git's input on. lefthook and pre-commit configs are edited as text and re-parsed with `yaml_serde` before writing. A shared global `core.hooksPath` outside the repository is never written to.
- 2026-12-06: Step 9 added `yaml_serde` to `mcp-docs-git`, and `serde_json`'s `preserve_order` so that editing `.mcp.json` keeps the user's order.

## Follow-ups

- Before claiming R2 support (step 12), test on a real account: prefix-scoped listing and marker access, `wrangler auth token` refreshing an expired login, account-owned tokens. Tigris and AWS are untested too.
- The macOS and Windows keychain and process code is only compiled by CI. CI does not run the MinIO tests, and there is no Garage test (the negative probe path uses a fake).
- `store add` creates the Store marker before probing, so an unsupported provider is left with a `mcp-docs.json`.
- `ScanIndex` (tests only now) matches substrings while SQLite FTS5 matches whole tokens; align `ScanIndex` with SqliteIndex semantics: a status filter excludes non-ADRs, only Journal Entry hits carry `branch`, `limit: 0` is `InvalidQuery`, and text with no words matches nothing.
- Erasure leaves titles, Slugs, tags and reasons in the Change Log, and reaches no bucket versioning, backups or exports; the user docs (step 12) must say so.
- A vanished Store is detected only within one running process; persist "Stores seen" for ADR 0004's startup warning.
- `setup` registers the MCP server for Claude Code only; Codex and Cursor have their own config files. Which skill folders tools other than Claude Code read is still unverified.
- lefthook, pre-commit and husky installation is tested against their config files, not against the tools themselves.

## Open questions

- None right now.
