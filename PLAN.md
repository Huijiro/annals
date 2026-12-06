# PLAN: build annals v1

Temporary, per AGENTS.md. It moves into annals itself once the binary can hold it (see [Plan Kind to replace PLAN.md files](https://github.com/Huijiro/annals/issues/40)), and is deleted when v1 ships.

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
- [ ] 12. Release: built (cargo-dist for GitHub Releases, docs, `store upgrade`); nothing is released until the owner works through the checklist below

## Step 12: release checklist (owner)

The release is **GitHub Releases only** (2026-12-06). Homebrew, npm, crates.io and the AUR wait for [#41](https://github.com/Huijiro/annals/issues/41). Everything is inert until a version tag is pushed: `release.yml` triggers only on tags like `v0.1.0`, `pr-run-mode = "skip"` keeps it off pull requests, and it needs no secrets beyond the automatic `GITHUB_TOKEN`.

1. **Pre-release gates** (from Follow-ups). Decide for each whether it blocks 0.1.0 or is named as untested in the release notes.
   - Deferred by the owner on 2026-12-06, and named as untested in the release notes: R2 on a real account ([#42](https://github.com/Huijiro/annals/issues/42)) and running the binaries on real macOS and Windows machines ([#43](https://github.com/Huijiro/annals/issues/43)).
   - Done 2026-12-06: `setup` hooks verified with real husky, lefthook and pre-commit (see Follow-ups).
   - Done 2026-12-06: the docs were read and followed as a stranger would, and fixed. The pass, gopass, Bitwarden, Doppler and Infisical recipes stay marked untested.
2. **Merge** `v1-build` into `main`, push, and wait for CI (Linux checks) to be green. Done 2026-12-06.
3. **Rehearse.** The musl builds use cargo-zigbuild through swapped runners (see the decisions log) and had not run in `release.yml` before. The rc.1 run on 2026-12-06 built all five targets; its last job was stopped by the Actions spending limit. In a throwaway branch, set the workspace `version` to `0.1.0-rc.1` (and the `version` of the `annals-core` and `annals-git` path dependencies in the root `Cargo.toml`), tag `v0.1.0-rc.1` and push the tag: dist builds all five targets and makes a GitHub *pre*release. Download an archive and run the shell installer once. Then delete the pre-release, the tag and the branch.
4. **Tag the release** from `main`: `git tag v0.1.0 && git push origin v0.1.0`. The workflow builds the five targets and creates the GitHub release with the archives, checksums and both installer scripts.
5. **Edit the release notes** to say what is untested (R2, AWS, Tigris, secret-manager recipes) and that sharing a Store with older clients means not using `move` or `import` (see `docs/guide/moving-and-importing.md`).
6. **After shipping:** delete this file, as its first lines say, once v1 is out. Move what is still open into issues.

Not part of 0.1.0: package managers ([#41](https://github.com/Huijiro/annals/issues/41)) and `self-update` (spec §15).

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
- 2026-12-06: Renamed mcp-docs to **annals** (crates `annals`, `annals-core`, `annals-git`; binary `annals`; `.annals/`, `.annals.toml`, `~/.config/annals`, `annals://`). All three crate names and `annals` on npm, the AUR and Homebrew were free that day. `docs/research/` keeps the old name as a historical record. GitHub links moved to `Huijiro/annals` when the repository was renamed.
- 2026-12-06: Step 12. Release tooling is cargo-dist 0.34.0 (`dist-workspace.toml`, `.github/workflows/release.yml`, `.github/build-setup.yml` for NASM on Windows, kept outside `workflows/` so GitHub does not run it as a workflow). Installers: shell and PowerShell. Only `annals` is dist-able (`annals-core` and `annals-git` have `dist = false`).
- 2026-12-06: dist builds a musl target with plain `cargo build` when the runner has the target's CPU, which would need a musl C compiler for aws-lc-rs and SQLite. `[dist.github-custom-runners]` swaps the Linux runners (x86_64 musl on `ubuntu-22.04-arm`, aarch64 musl on `ubuntu-22.04`), so both are cross builds, which dist runs with cargo-zigbuild (installed with pip, which brings zig), as the old five-target CI did. `dist build` was run for the host target only; the musl path built in `release.yml` at the rc.1 tag.
- 2026-12-06: `store upgrade` reports a Store's layout version (`UpgradeStatus::Current` or `NewerLayout`, which exits non-zero) and has a `match` on the version where migrations go. It adds `Engine::upgrade_store`, and `existing_store` takes the repo path and Store name instead of a `SweepRequest`.
- 2026-12-06: Cursor's documentation URLs now redirect to a different product's site, so the README's Cursor snippet (`.cursor/mcp.json`) is from its earlier docs and unchecked. Claude Code's (`code.claude.com/docs/en/mcp`) and Codex's (`developers.openai.com/codex/mcp`) were read.
- 2026-12-06: After renaming the repository to `Huijiro/annals`, the owner chose GitHub Releases as the only release channel for now. npm and Homebrew are dropped from `dist-workspace.toml`; crates.io and the AUR wait too. All four are [#41](https://github.com/Huijiro/annals/issues/41), which says how to turn them back on. The Project id of this repository stays `github.com/huijiro/mcp-docs`, pinned in `.annals.toml`, so its memory keeps its history.
- 2026-12-06: CI runs only the Linux checks (fmt, clippy, tests), on pushes to `main` and pull requests, skipping docs-only changes. The five-target build ran on every push to `v1-build` and used up the repository's Actions minutes in a day (about 2,000 billed, 1,560 of them macOS at 10x). Builds for every target now happen only in `release.yml` on version tags; an rc tag checks them before a release. Batch pushes rather than pushing after every step.

## Follow-ups

- R2 is untested on a real account beyond the probes of #22: [#42](https://github.com/Huijiro/annals/issues/42). Tigris and AWS are untested too.
- The macOS and Windows code is only compiled by CI ([#43](https://github.com/Huijiro/annals/issues/43)). CI does not run the MinIO tests, and there is no Garage test (the negative probe path uses a fake).
- `store add` creates the Store marker before probing, so an unsupported provider is left with a `annals.json`.
- `ScanIndex` (tests only now) matches substrings while SQLite FTS5 matches whole tokens; align `ScanIndex` with SqliteIndex semantics: a status filter excludes non-ADRs, only Journal Entry hits carry `branch`, `limit: 0` is `InvalidQuery`, and text with no words matches nothing.
- Erasure leaves titles, Slugs, tags and reasons in the Change Log, and reaches no bucket versioning, backups or exports. Said in `docs/guide/history-and-erasure.md`.
- A vanished Store is detected only within one running process; persist "Stores seen" for ADR 0004's startup warning.
- `setup` registers the MCP server for Claude Code only; Codex and Cursor have their own config files (the README shows both). Which skill folders tools other than Claude Code read is still unverified, and Cursor's current MCP docs could not be read (see the decisions log), so its README snippet is unchecked.
- 2026-12-06: `setup` hook installs were run against the real tools, each in a temporary repository with a bare local remote, a folder Store and a Document with a `repo:` link: husky 9.1.7 and 8.0.3, lefthook 2.3.1 (`commands`, and `jobs` with `parallel`, in `.lefthook.yaml`) and pre-commit 4.7.0, plus plain `.git/hooks`, a repository `core.hooksPath` and a shared global one. All worked unchanged: the post-commit Journal Entry, the pre-push warning (exit 0) and block mode, git's input reaching the tool's own hooks, `setup --check` up to date and a second `setup` changing nothing. Not run: Windows, husky in a linked worktree (its `.husky/_` is untracked), Python-less pre-commit installs. Limits are in `docs/guide/hooks.md`.
- `move` without `--remove-source` leaves a copy that later erasures in the new Store do not reach; remap the Project to the old Store and run `move --to <new> --remove-source` to finish. Moved Projects are still swept in the old Store.
- Older binaries halt at `moved`, at Create entries with aliases and at imported envelopes. Said in `docs/guide/moving-and-importing.md`; repeat it in the release notes (step 12).
- `import` does not follow renames when finding a file's author, and does not rewrite `<a href>` HTML links or wiki links.

## Open questions

- None right now.
