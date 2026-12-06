# PLAN: build annals v1

Temporary, per AGENTS.md. It moves into annals itself once the binary can hold it (see [Plan Kind to replace PLAN.md files](https://github.com/Huijiro/mcp-docs/issues/40)), and is deleted when v1 ships.

**Goal:** implement [`docs/spec/v1.md`](docs/spec/v1.md). **Branch:** `v1-build`.

## Milestones (spec §16)

- [x] 1. Skeleton and CI: workspace, all five targets build, `annals --version`
- [x] 2. `annals-git`
- [x] 3. Store trait and folder backend
- [x] 4. Change Log and Document model
- [x] 5. Index
- [x] 6. Operations layer and MCP server (dogfood on this repo from here)
- [x] 7. CLI
- [x] 8. S3 backend and credentials
- [x] 9. Setup, skill and hooks (try on an Oz worktree)
- [x] 10. Removal, Erasure and sweep
- [x] 11. `move` and `import`
- [ ] 12. Release: built (cargo-dist, crates.io metadata, AUR files, docs, `store upgrade`); nothing is published until the owner works through the checklist below

## Step 12: release checklist (owner)

Nothing here has been done. Everything is inert until a version tag is pushed: `release.yml` triggers only on tags like `v0.1.0`, `pr-run-mode = "skip"` keeps it off pull requests, and no secret is set.

**Names, checked read-only on 2026-12-06 (all free):** crates.io `annals`, `annals-core`, `annals-git` (404); npm `annals` (404); AUR `annals`, `annals-bin`, `annals-git` (no results); Homebrew formula and cask `annals` (404); GitHub `Huijiro/homebrew-tap` (404, does not exist). Check again just before publishing: crates.io and npm names go to whoever publishes first.

1. **Pre-release gates** (from Follow-ups). Decide for each whether it blocks 0.1.0 or is named as untested in the release notes.
   - R2 on a real account: prefix-scoped listing and marker access, `wrangler auth token` refreshing an expired login, account-owned tokens. Until then, do not claim R2 support. Tigris and AWS are untested too.
   - Run the built binaries on real macOS and Windows machines (CI only compiles them): `annals --version`, `store add` with a folder, a keychain helper, `serve` under an MCP client.
   - Try `setup` hooks with real lefthook, pre-commit and husky.
   - Read `docs/guide/` once as a stranger would; the pass, gopass, Bitwarden, Doppler and Infisical recipes are marked untested.
2. **Merge** `v1/m12-release` into `v1-build`, push, and wait for CI to be green on all five targets (`ci.yml` is unchanged).
3. **Optionally rename the GitHub repository** (`Huijiro/mcp-docs` to `Huijiro/annals`) *before* anything is published, because crate metadata cannot change after publishing. GitHub redirects the old URLs, but then update the links: `repository` and `homepage` in `Cargo.toml`, `url` in `packaging/aur/PKGBUILD`, the README and docs links, and run `dist generate` and `dist plan`. Skip this and every link stays on `Huijiro/mcp-docs`.
4. **Create `Huijiro/homebrew-tap`**: a public, empty-but-initialised repository (a README is enough). dist pushes `Formula/annals.rb` to its default branch.
5. **Add secrets** to the annals repository (Settings, Secrets and variables, Actions):
   - `HOMEBREW_TAP_TOKEN`: a fine-grained personal access token limited to `Huijiro/homebrew-tap`, with Contents: read and write.
   - `NPM_TOKEN`: an npm access token that may publish (an automation token, or a granular one with read and write on packages; it must work without a one-time password). The first publish creates the `annals` package.
   - `GITHUB_TOKEN` is automatic.
6. **Rehearse (recommended).** The musl builds use cargo-zigbuild through swapped runners (see the decisions log) and have not run in `release.yml` yet. Set the workspace `version` to `0.1.0-rc.1` in a throwaway branch (and the `version` of the `annals-core` and `annals-git` path dependencies in the root `Cargo.toml`, which `0.1.0` does not match), tag `v0.1.0-rc.1` and push the tag: dist builds all five targets, makes a GitHub *pre*release, and skips npm and Homebrew publishing. Then delete the pre-release, the tag and the branch.
7. **Tag the release** from the merged commit: `git tag v0.1.0 && git push origin v0.1.0`. The workflow builds the five targets, creates the GitHub release with the installers and checksums, pushes the formula to the tap, and publishes `annals` to npm. Check each, and run the installers once: `npx -y annals --version`, `brew install Huijiro/tap/annals`, the shell installer.
8. **Edit the release notes** to say what is untested (R2, AWS, Tigris, secret-manager recipes) and that sharing a Store with older clients means not using `move` or `import` (see `docs/guide/moving-and-importing.md`).
9. **Publish the crates**, in dependency order, from the tagged commit, after `cargo login`: `cargo publish -p annals-git`, then `cargo publish -p annals-core`, then `cargo publish -p annals`, waiting for each to appear in the index (or `cargo publish --workspace`, which orders them). `cargo publish --workspace --dry-run` passes. Publishing first, to claim the names, is also fine, but a bug found by the release then costs a version.
10. **AUR `annals-bin`**: with the release live, run `packaging/aur/update.sh` (it fills in the checksums from the release's `.sha256` files and rewrites `.SRCINFO`), commit the result, then push `PKGBUILD` and `.SRCINFO` to `ssh://aur@aur.archlinux.org/annals-bin.git` (an AUR account with your SSH key; `git clone` that URL creates the package on first push). For a later release, run `update.sh X.Y.Z` again.
11. **After shipping:** delete this file, as its first lines say, once v1 is out. Move what is still open into issues.

Not part of 0.1.0: `self-update` (spec §15), publishing to winget or other package managers.

## Decisions log

- 2026-12-06: system Rust 1.100 (no rustup locally), so cross-target builds are verified in CI only. Linux musl targets use cargo-zigbuild.
- 2026-12-06: CI builds all five targets with `aws-lc-rs` (NASM on Windows) and bundled SQLite, so we keep `aws-lc-rs`; no `ring` fallback needed.
- 2026-12-06: `annals-git`'s `hash_tree` writes blob objects for untracked files into the repo's object database (via a temporary index). It's harmless, and `git gc` prunes them.

- 2026-12-06: The Change Log starts at seq 1. Staging-file cleanup happens in `sweep` (it must run at startup). Keeping only the latest three Checkpoints is deferred to step 10.
- 2026-12-06: Step 4 added `yaml_serde` (frontmatter), `pulldown-cmark` (finding `repo:` links) and `jiff` (timestamps). A write without a checkout records no Pins.
- 2026-12-06: `crates/core/src/index/mod.rs` fixes the `Index` trait and search types so that steps 5 and 6 can run in parallel.
- 2026-12-06: `IndexFactory` is async, because opening SQLite retries. `serve` uses `SqliteIndex` at `~/.cache/annals/index/<store>/<project>.db`. rmcp roots are requested only when the client offers them (5 s timeout).
- 2026-12-06: CLI. `index rebuild` empties the Index inside the database, and only a file that is no database is renamed aside. `adr status` has no `--superseded-by`: supersede is recorded only on the newer ADR (ADR 0003), so it is `new adr --supersedes`.
- 2026-12-06: Journal Entries are never reported stale (found dogfooding: a Journal can't be re-pinned, so its warning could never be cleared). Spec §4 updated.
- 2026-12-06: Step 8, spec §17: `object_store` 0.14.2 does **not** read AWS profiles (neither its builder nor its credential source looks at `~/.aws` or `AWS_PROFILE`). The `aws-profile` helper runs `aws configure export-credentials` instead of adding `aws-config`; `credentials = { profile = "x" }` is short for it.
- 2026-12-06: A Store's User Config keys are `url`, `store_id`, `endpoint`, `region`, `addressing` (`path`, the default, or `virtual`) and `credentials`: `{ env = { access_key_id, secret_access_key, session_token } }` (variable names), `{ profile }`, `{ command = [..] }` or `{ helper, .. }`.
- 2026-12-06: `r2-token` mints temporary credentials by default (`temporary = false` gives the token's long-lived keys). The Store's marker is `<prefix>/annals.json`, inside the minted prefix.
- 2026-12-06: The credential cache is keyed by Store ID, which `store add` records as `store_id`, and an entry is also bound to the Store's settings. Environment credentials are never cached. Linux without `$XDG_RUNTIME_DIR` uses `~/.cache/annals/credentials/` (0700, files 0600).
- 2026-12-06: Step 8 added `reqwest` (Cloudflare API; already built for `object_store`), `libc` (`setsid`, `killpg`), `keyring` 3.6.3 (macOS and Windows only) and `toml_edit` (editing the User Config without losing comments).
- 2026-12-06: `minio/minio` images can no longer be pulled, so `scripts/test-minio.sh` runs the ignored MinIO tests against `alpine/minio:RELEASE.2025-10-15T17-29-55Z`.
- 2026-12-05: Step 10, erasing the current Revision. It is refused while a new Revision can still replace it (a Doc or a proposed ADR, removed ones included: restore first), so Erasure never silently rolls a Document back to text that may hold the same content. It is allowed where nothing can replace it: Journal Entries, the latest too, and the current Revision of an accepted, rejected or deprecated ADR. That ADR then reads as erased, loses its Pins and cannot be re-pinned.
- 2026-12-05: The Change Log operation is `erased` (`doc`, `rev`, optional `reason`), with the entry format still 1: an older binary halts at the unknown operation, and only there (ADR 0009). Checkpoints mark erased Revisions, so an older binary rejects such a Checkpoint, replays the log and halts too.
- 2026-12-05: Reading an erased Revision is an answer, not an error: an empty body plus `erased` (entry, who, when, reason), so that an erased frozen ADR still gives its `current_revision`. Running `erase` again adds no entry and deletes again, which finishes an erasure that failed after its commit. Sweep also deletes an erased object that is still there once it is 24 hours old.
- 2026-12-05: Sweep covers every Project of a Store, found by listing `projects/`. The automatic one runs when a process first opens a Store, at most daily per Store, noted by the modification time of `~/.cache/annals/sweep/<store-id>`. A Project whose log halts is not swept. Restoring by Slug now means the removed Document that had it, even when a live one has taken it.
- 2026-12-06: Step 9, spec §17: Claude Code does **not** read `.agents/skills/` on its own. Project skills load only from `.claude/skills/` ([skills docs](https://code.claude.com/docs/en/skills)), so `setup` writes there too. It reads `AGENTS.md` only when there is no `CLAUDE.md` ([memory docs](https://code.claude.com/docs/en/memory)), so with both files and no `@AGENTS.md` in `CLAUDE.md`, the instruction line goes into both.
- 2026-12-06: `setup` counts Claude Code as used when there is `.claude/`, `CLAUDE.md` or `.mcp.json`, or it is about to register the server. Without a terminal or `--yes`/`--hooks`, nothing optional is installed, and `--check` fails only for what the same flags would write, an installed hook or skill that is behind, or a `.new` skill still to merge.
- 2026-12-06: A new Project Config takes the id the repository already keeps memory under, else the repository's name. An id is "taken" when a shared Store has memory under it from another remote.
- 2026-12-06: pre-push `block` mode is `git config annals.prePush block`, or `[hooks] pre_push = "block"` in the User Config. Not the Project Config, which holds identity only (ADR 0004). The hook reads a local folder Store's marker only to find its Index.
- 2026-12-06: Hooks run with cached credentials only (`Host::cached_only`; environment variables still count, since they ask nobody) and without the sweep. Shell hooks get a marked block at the top that hands git's input on. lefthook and pre-commit configs are edited as text and re-parsed with `yaml_serde` before writing. A shared global `core.hooksPath` outside the repository is never written to.
- 2026-12-06: Step 9 added `yaml_serde` to `annals-git`, and `serde_json`'s `preserve_order` so that editing `.mcp.json` keeps the user's order.
- 2026-12-05: Step 11, `move`. The target's log is an exact prefix of the source's (checked entry by entry, never overwritten), and `moved` takes the next number under create-only, so a concurrent writer either lands before it (the tail is copied again and the handover retried) or loses and halts. Order: copy and verify, handover, `--remove-source`, Index, User Config last; any interruption is finished by running the same command, and after the handover a re-run only verifies, so a later erasure in the new Store is never undone. Erased Revisions are never copied. Verification compares bytes, not hashes. A Project cannot move back into a Store it left.
- 2026-12-05: `--remove-source` keeps the source's Store marker and its whole Change Log (`moved` included) and deletes everything else of the Project: Revisions, orphans, Checkpoints, Current View, staging files. Stale clients read history, but bodies and search answer with the moved message. New Store trait method `remove_content`; it only deletes keys of the exact shape of those objects, so a Project id nested in another's folder is untouched.
- 2026-12-05: The Change Log gained `moved` (a halting unknown op for older binaries), `aliases` on Create and `imported` in the envelope (`path`, `commit`, `hash`; the issue's `imported: true` carries these). ENTRY_FORMAT stays 1 (ADR 0009); the first two only break older binaries at entries that use them.
- 2026-12-05: Step 11, `import`. `--kind journal` is supported too (issue #20: a file only becomes a Journal when asked). An ADR's own date overrides the commit time in the envelope (the issue says git history is "the only record available"; a stated date is a better one). ADRs with no status import as proposed with a note, because accepted would freeze them; this repo's own ADRs are such. Source frontmatter is consumed only for what the Document says (title, tags, slug, a status that is exactly one of ours, a day); anything else stays in the body as a `~~~yaml` block, so nothing is lost. The ADR's body keeps its Status and Date lines.
- 2026-12-05: Import is incremental, not transactional: documents are committed one by one in dependency order, an error reports how many were committed and removes nothing, and running it again continues (committed files are skipped by path and hash, and supersede links to them are recorded). `--dry-run` never opens a missing Store (its Store ID is empty then).
- 2026-12-06: Renamed mcp-docs to **annals** (crates `annals`, `annals-core`, `annals-git`; binary `annals`; `.annals/`, `.annals.toml`, `~/.config/annals`, `annals://`). All three crate names and `annals` on npm, the AUR and Homebrew were free that day. `docs/research/` keeps the old name as a historical record. GitHub links stay `Huijiro/mcp-docs` until the repository is renamed.
- 2026-12-06: Step 12. Release tooling is cargo-dist 0.34.0 (`dist-workspace.toml`, `.github/workflows/release.yml`, `build-setup.yml` for NASM on Windows). Installers: shell, PowerShell, npm (`annals`), Homebrew tap `Huijiro/homebrew-tap`. Only `annals` is dist-able (`annals-core` and `annals-git` have `dist = false`).
- 2026-12-06: dist builds a musl target with plain `cargo build` when the runner has the target's CPU, which would need a musl C compiler for aws-lc-rs and SQLite. `[dist.github-custom-runners]` swaps the Linux runners (x86_64 musl on `ubuntu-22.04-arm`, aarch64 musl on `ubuntu-22.04`), so both are cross builds, which dist runs with cargo-zigbuild (installed with pip, which brings zig), as `ci.yml` does. `dist build` was run for the host target only; the musl path is verified by `ci.yml` and will first run in `release.yml` at the rehearsal tag.
- 2026-12-06: `store upgrade` reports a Store's layout version (`UpgradeStatus::Current` or `NewerLayout`, which exits non-zero) and has a `match` on the version where migrations go. It adds `Engine::upgrade_store`, and `existing_store` takes the repo path and Store name instead of a `SweepRequest`.
- 2026-12-06: Cursor's documentation URLs now redirect to a different product's site, so the README's Cursor snippet (`.cursor/mcp.json`) is from its earlier docs and unchecked. Claude Code's (`code.claude.com/docs/en/mcp`) and Codex's (`developers.openai.com/codex/mcp`) were read.

## Follow-ups

- Before claiming R2 support (step 12), test on a real account: prefix-scoped listing and marker access, `wrangler auth token` refreshing an expired login, account-owned tokens. Tigris and AWS are untested too.
- The macOS and Windows keychain and process code is only compiled by CI. CI does not run the MinIO tests, and there is no Garage test (the negative probe path uses a fake).
- `store add` creates the Store marker before probing, so an unsupported provider is left with a `annals.json`.
- `ScanIndex` (tests only now) matches substrings while SQLite FTS5 matches whole tokens; align `ScanIndex` with SqliteIndex semantics: a status filter excludes non-ADRs, only Journal Entry hits carry `branch`, `limit: 0` is `InvalidQuery`, and text with no words matches nothing.
- Erasure leaves titles, Slugs, tags and reasons in the Change Log, and reaches no bucket versioning, backups or exports. Said in `docs/guide/history-and-erasure.md`.
- A vanished Store is detected only within one running process; persist "Stores seen" for ADR 0004's startup warning.
- `setup` registers the MCP server for Claude Code only; Codex and Cursor have their own config files (the README shows both). Which skill folders tools other than Claude Code read is still unverified, and Cursor's current MCP docs could not be read (see the decisions log), so its README snippet is unchecked.
- lefthook, pre-commit and husky installation is tested against their config files, not against the tools themselves.
- `move` without `--remove-source` leaves a copy that later erasures in the new Store do not reach; remap the Project to the old Store and run `move --to <new> --remove-source` to finish. Moved Projects are still swept in the old Store.
- Older binaries halt at `moved`, at Create entries with aliases and at imported envelopes. Said in `docs/guide/moving-and-importing.md`; repeat it in the release notes (step 12).
- `import` does not follow renames when finding a file's author, and does not rewrite `<a href>` HTML links or wiki links.

## Open questions

- None right now.
