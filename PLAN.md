# PLAN: build mcp-docs v1

Temporary, per AGENTS.md. It moves into mcp-docs itself once the binary can hold it (see [Plan Kind to replace PLAN.md files](https://github.com/Huijiro/mcp-docs/issues/40)), and is deleted when v1 ships.

**Goal:** implement [`docs/spec/v1.md`](docs/spec/v1.md). **Branch:** `v1-build`.

## Milestones (spec §16)

- [x] 1. Skeleton and CI: workspace, all five targets build, `mcp-docs --version`
- [x] 2. `mcp-docs-git`
- [x] 3. Store trait and folder backend
- [x] 4. Change Log and Document model
- [x] 5. Index
- [ ] 6. Operations layer and MCP server (dogfood on this repo from here)
- [ ] 7. CLI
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

## Follow-ups

- The Journal Current View rewrites the whole Journal on each append (one read per entry). Switch to one file per Journal Entry.
- A halted Change Log (unknown entry) makes reads fail too. The MCP layer should serve reads as of the halt.
- When step 6 merges: wire `SqliteIndex::open(path, project)` (async, needs the ProjectId) into the Engine in place of `ScanIndex`. Align `ScanIndex` with SqliteIndex semantics: a status filter excludes non-ADRs, only Journal Entry hits carry `branch`, `limit: 0` is `InvalidQuery`, and text with no words matches nothing.
- `index rebuild` (step 7) must handle a file that isn't a database: `open` fails with `Corrupt`, so remove or rename the file first.

## Open questions

- None right now.
