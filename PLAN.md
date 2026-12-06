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
- [ ] 8. S3 backend and credentials
- [ ] 9. Setup, skill and hooks (try on an Oz worktree)
- [ ] 10. Removal, Erasure and sweep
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

## Follow-ups

- `ScanIndex` (tests only now) matches substrings while SQLite FTS5 matches whole tokens; align `ScanIndex` with SqliteIndex semantics: a status filter excludes non-ADRs, only Journal Entry hits carry `branch`, `limit: 0` is `InvalidQuery`, and text with no words matches nothing.
- The Brief's outdated-skill note belongs to step 9. A vanished Store is detected only within one running process; persist "Stores seen" for ADR 0004's startup warning.

## Open questions

- None right now.
