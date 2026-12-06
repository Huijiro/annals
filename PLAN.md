# PLAN: build mcp-docs v1

Temporary, per AGENTS.md. It moves into mcp-docs itself once the binary can hold it (see [Plan Kind to replace PLAN.md files](https://github.com/Huijiro/mcp-docs/issues/40)), and is deleted when v1 ships.

**Goal:** implement [`docs/spec/v1.md`](docs/spec/v1.md). **Branch:** `v1-build`.

## Milestones (spec §16)

- [x] 1. Skeleton and CI: workspace, all five targets build, `mcp-docs --version`
- [x] 2. `mcp-docs-git`
- [x] 3. Store trait and folder backend
- [ ] 4. Change Log and Document model
- [ ] 5. Index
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

## Open questions

- None right now.
