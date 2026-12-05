# Prior art: agent memory and docs-as-memory tools

Research for [Prior art for agent memory and docs-as-memory tools (#3)](https://github.com/Huijiro/mcp-docs/issues/3). Surveyed 2026-12-05.

## Method and limits

- Sources are each project's own repo (README, docs, source) read at the commit linked, its official docs site, and its issue tracker.
- "Pain points" are individual reports found by searching each tracker. They show failure modes, not how common they are. Many are closed and fixed; the state is noted.
- Nothing was installed or run. Behaviour is as documented or as read in source.
- The object-storage search was a limited GitHub repository and tracker search. I found no established tool with this exact shape (immutable Revisions plus a Change Log in a bucket, with a rebuildable SQLite Index on each client). That is not proof none exists.

## At a glance

| Tool | Storage | Versioning | Retrieval | Tie to a repo |
|---|---|---|---|---|
| Reference MCP memory server | One local JSONL file | None | Substring search, name lookup, full dump | None |
| basic-memory | Local Markdown + SQLite/Postgres; Tigris S3 in its cloud | Checksums for concurrency; cloud snapshots | MCP tools, full-text and optional vector search | Named project; plugin setting |
| adr-tools | Markdown in the repo | Git | Files, CLI | Lives in it |
| log4brains | Markdown in the repo | Git | Web UI, static site | Lives in it |
| git notes (git-appraise, git-ai) | Git refs | Notes ref history | By commit | Keyed on commit SHA |
| Letta (MemFS) | Git repo per agent | Git | Files, always-loaded core | Per agent, not per repo |
| mem0 | Vector store + SQLite history; hosted | History table; add-only extraction | Semantic + keyword + entity | Git remote, branch, HEAD in plugins |
| OpenViking | Local or S3 content + vector index | Not surveyed | Filesystem-like verbs, semantic find | URI namespaces |
| Remotely Save | Markdown synced to S3 and others | None surveyed | None (sync only) | None |
| drift | Markdown + `drift.lock` in the repo | Git | CLI check, reverse lookup | Content signatures per file or symbol |
| Beads | Dolt database, synced through git refs | Dolt | CLI, primed context | `.beads/` in the repo |
| Claude Code auto memory | Markdown in the home directory | None documented | Index loaded at start, then files | Derived from the git repo |
| Cline Memory Bank | Markdown in the repo | Git | Read all files each task | Lives in it |

## Reference MCP memory server

[`modelcontextprotocol/servers`, `src/memory`](https://github.com/modelcontextprotocol/servers/tree/e849e7cd19/src/memory)

- **Storage:** a knowledge graph (entities, relations, string observations) in one JSONL file, by default beside the server code; the README tells users to set `MEMORY_FILE_PATH` because an npm reinstall can delete the default ([README](https://github.com/modelcontextprotocol/servers/blob/e849e7cd19/src/memory/README.md#L291-L299)).
- **Versioning:** none. Each write rewrites the whole graph through a temp file and rename, under a lock file ([README](https://github.com/modelcontextprotocol/servers/blob/e849e7cd19/src/memory/README.md#L299-L310)).
- **Retrieval:** nine tools: create and delete for entities, relations and observations, plus `read_graph`, `search_nodes` and `open_nodes` ([source](https://github.com/modelcontextprotocol/servers/blob/e849e7cd19/src/memory/index.ts)). Search is a case-insensitive substring match over name, type and observations ([source](https://github.com/modelcontextprotocol/servers/blob/e849e7cd19/src/memory/index.ts#L1667-L1698)).
- **Repo tie:** none in the data model. Separating projects means pointing at different files.
- **Pain points:**
  - [MCP `memory` server NO persistent memory.json location! (#220, closed)](https://github.com/modelcontextprotocol/servers/issues/220)
  - [two server processes sharing MEMORY_FILE_PATH silently discard each other's writes (#4797, closed)](https://github.com/modelcontextprotocol/servers/issues/4797)
  - [create/add tools are marked non-destructive but drop data they didn't touch (#5058, closed)](https://github.com/modelcontextprotocol/servers/issues/5058)
  - [Large memory.json: Memory Indexing (#2415, closed)](https://github.com/modelcontextprotocol/servers/issues/2415), reporting 80k+ token queries
  - [write side has no size caps, and every mutation rewrites the whole graph file (#5525, closed)](https://github.com/modelcontextprotocol/servers/issues/5525)

## basic-memory

[`basicmachines-co/basic-memory`](https://github.com/basicmachines-co/basic-memory/tree/3a7b15366e). The closest prior art for the Markdown-plus-Index shape.

- **Storage:** Markdown files with frontmatter are the source of truth, with a local SQLite index (Postgres also supported). The hosted service uses Neon Postgres and Tigris S3, with rclone-based sync to disk ([README](https://github.com/basicmachines-co/basic-memory/blob/3a7b15366e/README.md)).
- **Versioning:** `write`, `edit` and `delete` accept `expected_checksum` to act only on the revision that was read ([source](https://github.com/basicmachines-co/basic-memory/blob/3a7b15366e/src/basic_memory/mcp/tools/write.py#L65-L80)). `locked: true` in frontmatter blocks agent changes ([docs](https://github.com/basicmachines-co/basic-memory/blob/3a7b15366e/docs/LOCKED_NOTES.md)). Snapshots and point-in-time restore are listed as cloud features ([README](https://github.com/basicmachines-co/basic-memory/blob/3a7b15366e/README.md)). Internally there is an ordered per-project journal of accepted changes, and search rows are disposable projections ([domain model](https://github.com/basicmachines-co/basic-memory/blob/3a7b15366e/docs/DOMAIN_MODEL.md#L132-L165)).
- **Retrieval:** `bm_write`, `bm_read`, `bm_edit`, `bm_move`, `bm_delete`, `bm_search`, `bm_list`, `bm_find`, `bm_context` (graph walk over wiki links), project and schema tools; all carry MCP behaviour hints ([README](https://github.com/basicmachines-co/basic-memory/blob/3a7b15366e/README.md#L551-L590)). Search is FTS5 with a `unicode61` tokenizer that keeps `/` inside tokens, prefix indexes ([schema](https://github.com/basicmachines-co/basic-memory/blob/3a7b15366e/src/basic_memory/models/search.py#L134-L170)), and optional vector or hybrid modes ([docs](https://github.com/basicmachines-co/basic-memory/blob/3a7b15366e/docs/semantic-search.md)).
- **Repo tie:** a project is a named folder, resolved from an environment constraint, then the explicit argument, then a configured default ([source](https://github.com/basicmachines-co/basic-memory/blob/3a7b15366e/src/basic_memory/project_resolver.py#L51-L85)). The Claude Code plugin can pin `primaryProject` in a repo's `.claude/settings.json` ([plugin README](https://github.com/basicmachines-co/basic-memory/blob/3a7b15366e/plugins/claude-code/README.md)). I saw no pinning of notes to code.
- **Pain points:**
  - Files and index drifting apart: [BM loses track of note after editing it with vim (#248, closed)](https://github.com/basicmachines-co/basic-memory/issues/248), [`write_note(overwrite=True)` creates a second note when the file has been moved (#1479, closed)](https://github.com/basicmachines-co/basic-memory/issues/1479)
  - The indexer writing into user files: [sync can prepend a second frontmatter block (#1171, closed)](https://github.com/basicmachines-co/basic-memory/issues/1171), [empty project path makes sync adopt the process cwd, mutating unrelated files (#949, closed)](https://github.com/basicmachines-co/basic-memory/issues/949)
  - Metadata lost on rebuild: [`reindex --full` overwrites `created_at` (#1772, closed)](https://github.com/basicmachines-co/basic-memory/issues/1772)
  - Undo: [Git-based undo/recovery system (#124, open)](https://github.com/basicmachines-co/basic-memory/issues/124), [use `git diff` to prevent knowledge corruption/deletion (#59, open)](https://github.com/basicmachines-co/basic-memory/issues/59)
  - Project setup: [per-project variables in mcp.json (#220, closed)](https://github.com/basicmachines-co/basic-memory/issues/220)
  - Token cost: [progressive note loading: compact index with on-demand full content (#686, closed)](https://github.com/basicmachines-co/basic-memory/issues/686)

## ADR tooling

### adr-tools

[`npryce/adr-tools`](https://github.com/npryce/adr-tools/tree/b3279baf9b)

- **Storage:** numbered Markdown files in `doc/adr`, or the directory named in `.adr-dir`, found by walking up from the cwd ([source](https://github.com/npryce/adr-tools/blob/b3279baf9b/src/_adr_dir)).
- **Versioning:** git. Status is plain text under a `## Status` heading ([template](https://github.com/npryce/adr-tools/blob/b3279baf9b/src/template.md)). `adr new -s N` edits both files, adding "Superceded by" and "Supercedes" links and removing a line that reads exactly `Accepted` ([source](https://github.com/npryce/adr-tools/blob/b3279baf9b/src/adr-new#L115-L120), [removal](https://github.com/npryce/adr-tools/blob/b3279baf9b/src/_adr_remove_status)).
- **Retrieval:** shell commands and files. No agent interface.
- **Repo tie:** lives in the repo.
- **Pain points:** the next number is `max + 1` ([source](https://github.com/npryce/adr-tools/blob/b3279baf9b/src/adr-new#L94-L101)), so [parallel branches collide (#102, open)](https://github.com/npryce/adr-tools/issues/102). Others: [create new ADRs as "Proposed" by default (#61, open)](https://github.com/npryce/adr-tools/issues/61), [central store to aggregate ADRs from multiple projects (#95, open)](https://github.com/npryce/adr-tools/issues/95), [still maintained? (#94, open)](https://github.com/npryce/adr-tools/issues/94).

### log4brains

[`thomvaill/log4brains`](https://github.com/thomvaill/log4brains/tree/17e32021a8)

- **Storage:** Markdown (MADR by default) in the repo, with global and per-package folders. Date-and-slug filenames replace numbers to avoid merge conflicts ([README](https://github.com/thomvaill/log4brains/blob/17e32021a8/README.md)).
- **Versioning:** git. Author and dates are guessed from `git log`, so CI needs full history ([source](https://github.com/thomvaill/log4brains/blob/17e32021a8/packages/core/src/adr/infrastructure/repositories/AdrRepository.ts#L111-L140), [README](https://github.com/thomvaill/log4brains/blob/17e32021a8/README.md)). Status is parsed from body text: missing means accepted, unrecognised becomes draft. Supersede updates both records ([source](https://github.com/thomvaill/log4brains/blob/17e32021a8/packages/core/src/adr/domain/Adr.ts)).
- **Retrieval:** local preview and a searchable static site for humans.
- **Repo tie:** lives in the repo.
- **Pain points:** [HTML comments break parsing of Status, Decider, Date and Tags (#62, open)](https://github.com/thomvaill/log4brains/issues/62), [create a new ADR from the web UI (#9, open)](https://github.com/thomvaill/log4brains/issues/9), [is this project dead? (#113, closed)](https://github.com/thomvaill/log4brains/issues/113); the last push was in December 2024.

## git notes based approaches

- **Storage and versioning:** notes attach to objects without changing them, default to `refs/notes/commits`, and each change is a commit on that ref. Merge conflicts default to manual resolution; `cat_sort_uniq` suits line-based records. Copying notes across amend or rebase needs `notes.rewriteRef`, which has no default, and `git notes prune` drops notes for unreachable objects ([git-notes docs](https://git-scm.com/docs/git-notes)).
- **[git-appraise](https://github.com/google/git-appraise/tree/be4751005f)** stores code reviews as one JSON object per line under `refs/notes/devtools/*`, merged with `cat_sort_uniq`, with its own `push` and `pull` commands ([README](https://github.com/google/git-appraise/blob/be4751005f/README.md)). Last push 2023.
- **[git-ai](https://github.com/git-ai-project/git-ai/tree/a08484dd40)** records AI line attribution in notes and runs machinery to move them through rebase, squash, cherry-pick and stash; server-side squash or rebase merges need its CI actions or paid product. Session prompts are kept outside git, to keep repos lean ([README](https://github.com/git-ai-project/git-ai/blob/a08484dd40/README.md)). It also specifies an external HTTP backend for notes keyed by commit SHA ([spec](https://github.com/git-ai-project/git-ai/blob/a08484dd40/docs/notes-backend-spec.md)).
- **Retrieval:** by annotated commit (`git log --show-notes=ai`). No topic search.
- **Pain points (git-ai):** [authorship sometimes lost through rebases (#1079, closed)](https://github.com/git-ai-project/git-ai/issues/1079), [data loss in the merged note after squash rebase (#1214, closed)](https://github.com/git-ai-project/git-ai/issues/1214), [messed up git log since adding git-ai (#1873, closed)](https://github.com/git-ai-project/git-ai/issues/1873).

## Agent memory products

### Letta (MemFS)

The old Letta server is retired; current code is [`letta-ai/letta-code`](https://github.com/letta-ai/letta-code/tree/f724265d5b) ([notice](https://github.com/letta-ai/letta/blob/8816d3a851/README.md)).

- **Storage:** MemFS, a git repository per agent holding Markdown with `name` and `description` frontmatter; hosted for cloud agents, on disk for local ones ([MemFS docs](https://docs.letta.com/concepts/memfs)).
- **Versioning:** every memory edit is a git commit. Background "dreaming" subagents use git worktrees to edit concurrently ([MemFS docs](https://docs.letta.com/concepts/memfs), [memory docs](https://docs.letta.com/configuration/memory)).
- **Retrieval:** root files go into the system prompt every turn; subdirectories with a `MEMORY.md` index stay out until read. Agents use ordinary file tools. No search index by default; a mod adds keyword and optional semantic search ([MemFS docs](https://docs.letta.com/concepts/memfs)).
- **Repo tie:** memory belongs to the agent. `/init` inspects the current project, but the store is not keyed on it ([memory docs](https://docs.letta.com/configuration/memory)).
- **Pain points:** [memory isolated per agent; new sessions get a blank slate (#2666, open)](https://github.com/letta-ai/letta-code/issues/2666), [clone-swap of large shared-memory repos races a deadline (#5091, open)](https://github.com/letta-ai/letta-code/issues/5091), [Git Credential Manager pops up during memory sync push (#4249, closed)](https://github.com/letta-ai/letta-code/issues/4249).

### mem0

[`mem0ai/mem0`](https://github.com/mem0ai/mem0/tree/cae3d8cda8)

- **Storage:** extracted facts in a vector store; the open-source library keeps a SQLite history table ([source](https://github.com/mem0ai/mem0/blob/cae3d8cda8/mem0/memory/storage.py#L68-L80)). The MCP server is hosted and needs an account ([docs](https://github.com/mem0ai/mem0/blob/cae3d8cda8/docs/platform/mem0-mcp.mdx)).
- **Versioning:** history rows hold old text, new text and event. The current algorithm is single-pass add-only extraction ([README](https://github.com/mem0ai/mem0/blob/cae3d8cda8/README.md#L56-L62)).
- **Retrieval:** semantic, BM25 and entity matching fused ([README](https://github.com/mem0ai/mem0/blob/cae3d8cda8/README.md#L56-L62)). MCP tools include `add_memory`, `search_memories`, `get_memories`, `get_memory`, `update_memory`, `delete_memory` and bulk deletes ([docs](https://github.com/mem0ai/mem0/blob/cae3d8cda8/docs/platform/mem0-mcp.mdx#L62-L80)).
- **Repo tie:** the base scopes are user, agent, app and run. The coding-agent plugin core derives repo identity from the normalised `origin` remote, falling back to `local:<path>`, and records branch and HEAD ([source](https://github.com/mem0ai/mem0/blob/cae3d8cda8/integrations/agent-plugin-core/python/memory_core.py#L356-L380)).
- **Pain points:** [one user's audit of 10,134 entries found 97.8% junk (#4573, closed)](https://github.com/mem0ai/mem0/issues/4573), [add-only extraction may surface stale or contradictory facts (#4956, open)](https://github.com/mem0ai/mem0/issues/4956), [silent memory loss when batch embedding partially fails (#5245, open)](https://github.com/mem0ai/mem0/issues/5245), [Cursor plugin resolves project from the plugin cache folder, so all workspaces share one id (#7614, open)](https://github.com/mem0ai/mem0/issues/7614).

## Markdown in S3 or object storage

### basic-memory Cloud

Covered above. Its `push` and `pull` have no sync baseline, so any differing file is a conflict to resolve by hand ([cloud CLI docs](https://github.com/basicmachines-co/basic-memory/blob/3a7b15366e/docs/cloud-cli.md#L380-L390)). Reported pain: [files uploaded by rclone were invisible to the S3 mount for lack of folder marker objects (#460, closed)](https://github.com/basicmachines-co/basic-memory/issues/460).

### OpenViking

[`volcengine/OpenViking`](https://github.com/volcengine/OpenViking/tree/1ba89eaff7) (AGPL-3.0)

- **Storage:** content (local disk or S3-compatible) is separate from a vector index; directories get generated `.abstract.md` and `.overview.md` summaries ([storage docs](https://github.com/volcengine/OpenViking/blob/1ba89eaff7/docs/en/concepts/05-storage.md)).
- **Versioning:** not surveyed.
- **Retrieval:** a virtual filesystem under `viking://` with `ls`, `read`, `grep` and semantic `find`; summaries are read before full content ([README](https://github.com/volcengine/OpenViking/blob/1ba89eaff7/README.md)).
- **Repo tie:** URIs are namespaced by resource, account and user ([storage docs](https://github.com/volcengine/OpenViking/blob/1ba89eaff7/docs/en/concepts/05-storage.md)). I saw no commit pinning there.
- **Pain points:** [deleted resources still found by search (#3073, closed)](https://github.com/volcengine/OpenViking/issues/3073), [reading a missing file returns empty bytes (#7049, closed)](https://github.com/volcengine/OpenViking/issues/7049), [lock-token creation fails on Alibaba Cloud OSS (#4204, closed)](https://github.com/volcengine/OpenViking/issues/4204), [no S3 retries, so transient errors fail the whole run (#8827, closed)](https://github.com/volcengine/OpenViking/issues/8827), [grep did N+1 list-and-read calls (#1631, closed)](https://github.com/volcengine/OpenViking/issues/1631).

### Remotely Save

[`remotely-save/remotely-save`](https://github.com/remotely-save/remotely-save/tree/34db181af0) syncs an Obsidian vault of Markdown to S3-compatible and other backends. It is sync, not an indexed store. The free tier resolves conflicts by keeping the newer or larger file, and the README opens by telling users to back up first ([README](https://github.com/remotely-save/remotely-save/blob/34db181af0/README.md)).

## Other close prior art

### drift: docs anchored to code

[`fiberplane/drift`](https://github.com/fiberplane/drift/tree/fc90540acb). The closest prior art for Repo References.

- **Storage:** Markdown anywhere in the repo, with bindings in a committed `drift.lock` ([README](https://github.com/fiberplane/drift/blob/fc90540acb/README.md)).
- **Versioning:** git.
- **Retrieval:** `drift check` (stale or ok, with who changed the target), `drift status`, and `drift refs` for "which docs reference this file".
- **Repo tie:** each anchor targets a file or `file#Symbol` and stores a content signature (hash of a normalised syntax tree, raw content for unsupported languages), so formatting changes are ignored and no history is needed. Anchors may carry an `origin` repo and are skipped elsewhere ([decisions 4, 5, 10](https://github.com/fiberplane/drift/blob/fc90540acb/docs/DECISIONS.md)). Anchors moved from frontmatter to the lockfile for reverse lookup and cheaper scoped checks (decision 3).
- **Pain points:** [commit-SHA provenance breaks when commits are amended or rebased (#10, closed)](https://github.com/fiberplane/drift/issues/10), [uncommitted changes could not be linked (#9, closed)](https://github.com/fiberplane/drift/issues/9), [an installed doc reported another repo's files as missing (#8, closed)](https://github.com/fiberplane/drift/issues/8).

### Beads

[`gastownhall/beads`](https://github.com/gastownhall/beads/tree/c9d5848a9f): an issue tracker used as agent memory.

- **Storage and versioning:** a Dolt (versioned SQL) database under `.beads/`, synced through `refs/dolt/data` on the git remote; a JSONL file is only an export. Embedded mode is single-writer ([README](https://github.com/gastownhall/beads/blob/c9d5848a9f/README.md#L160-L172)).
- **Retrieval:** CLI; `bd remember` stores durable facts and `bd prime` injects them with workflow context. Hash-based ids avoid merge collisions ([README](https://github.com/gastownhall/beads/blob/c9d5848a9f/README.md)).
- **Repo tie:** initialised inside the repo, with an optional stealth or separate-directory mode.
- **Pain points:** [merge conflicts, locked database and lost issues with worktrees (#376, closed)](https://github.com/gastownhall/beads/issues/376), [init leaves files that must be committed by hand before checks pass (#1989, closed)](https://github.com/gastownhall/beads/issues/1989), [committed config can route a client to another project's database (#2372, closed)](https://github.com/gastownhall/beads/issues/2372), [moving to Dolt made beads unusable for one user (#2573, closed)](https://github.com/gastownhall/beads/issues/2573), [too much time spent maintaining the tool (#2938, closed)](https://github.com/gastownhall/beads/issues/2938).
- **Design worth reading:** the open [Memory Beads proposal (#5877)](https://github.com/gastownhall/beads/issues/5877), not shipped as a whole, has immutable versions, pinned versus "latest" references, refusal of writes based on an old version, and deletion that keeps history, separate from erasure.

### Claude Code auto memory

- Plain Markdown in `~/.claude/projects/<project>/memory/`, with the project derived from the git repository so all worktrees share it. A `MEMORY.md` index (first 200 lines or 25KB) loads at session start and topic files are read on demand ([docs](https://code.claude.com/docs/en/memory)).
- Documented limit: machine-local, not shared across machines or cloud environments. No version history is documented. Tracker not surveyed.

### Cline Memory Bank

- A documentation convention: fixed Markdown files in `memory-bank/` inside the project, maintained when the user says "update memory bank". The suggested instructions require reading all of them at the start of every task ([docs](https://docs.cline.bot/best-practices/memory-bank)).
- This is the in-repo pattern mcp-docs is reacting to: updates are manual and the files sit in the agent's search path. Tracker not surveyed.

## Lessons for mcp-docs

These are recommendations drawn from the survey, not decisions.

### Document model

- **Give every Document an opaque id that needs no coordination**, independent of title, slug and path. Treat an ADR number, if shown at all, as a label. (adr-tools #102; log4brains date slugs; Beads hash ids; basic-memory #1479.)
- **Make ADR status and supersede links typed frontmatter fields with a closed set of values.** Reject unknown values instead of coercing them, and never parse status from body text. New ADRs start as `proposed`. (log4brains #62; adr-tools source and #61.)
- **Record supersede in one place and derive the reverse link in the Index.** If both Documents must change, define what a half-finished supersede looks like, since two objects in a bucket are two writes.
- **Require the base Revision on every revise, and name the current one when refusing.** (basic-memory `expected_checksum`; Beads proposal.)
- **Make removal a recorded Revision that keeps history**, with true erasure as a separate, rare operation. (basic-memory #124, #59; Beads proposal.)
- **Make concurrent Journal appends unable to overwrite each other**, for example one object per Journal Entry. A rewrite-the-whole-file design loses writes across processes. (Memory server #4797, #5525.)
- **Put author, time, repo, branch and HEAD in the Revision itself.** Do not reconstruct them from file stats or git logs. (basic-memory #1772; log4brains metadata.)
- **Store only what an agent or person deliberately writes**; no automatic fact extraction in v1, and give contradicted knowledge a supersede path. (mem0 #4573, #4956.)

### Repo References

- **Let the blob hash decide staleness and treat the commit as context.** Rebase, amend and squash must not make a Reference stale or broken, and an unreachable commit must not be an error. (drift #10; git notes rewrite rules; git-ai #1079, #1214.)
- **Allow pinning uncommitted content**: hash what is on disk and mark the Reference as dirty relative to HEAD. This matters for journals written mid-task. (drift #9.)
- **Report distinct states**: fresh, changed, missing, and not checkable here (other repo, no checkout). Never report "not checkable" as stale. (drift #8 and `origin`.)
- **Index References in reverse**, so an agent about to edit a file can ask which Documents mention it. (drift `refs`.)
- **Leave room for a line range or symbol target** without requiring it in v1; whole-file hashes will flag unrelated edits. (drift decision 5.)
- **Make re-pinning an explicit act that creates a Revision.** Reading must never refresh a pin.
- **Resolve the Project from the repo path of the request, not the server's cwd**, give all worktrees the same Project, and fail loudly when nothing resolves instead of falling into a shared default. (mem0 #7614; basic-memory #949, #220; Claude Code auto memory.)
- **Keep the committed config to Project identity.** No credentials, endpoints or ports that could route one clone into another's data, and nothing that needs a follow-up commit after setup. (Beads #2372, #1989.)
- **Do not store memory in git notes or git refs.** Rewrites, syncing and server-side merges then become the tool's job. (git-notes docs; git-ai.)

### MCP tool surface

- **Prefer a few Document and Kind verbs**: search, read, create, revise, append Journal Entry, supersede ADR, history. Kind rules then live in the tool schema, and a Journal has no revise path. (Contrast the memory server's graph primitives.)
- **Search returns compact rows** (id, title, Kind, status, staleness, snippet) with pagination; full bodies come from read. Offer no "read everything" tool. (basic-memory #686; memory server #2415; Cline's read-all rule.)
- **If there is a session-start brief, give it a hard size budget** and point to Documents instead of inlining them. (Claude Code 200 lines or 25KB; Letta's root files and `MEMORY.md` signposts.)
- **Create fails if the Document exists; edits can be targeted** (replace a section, or find and replace with an expected match count) so agents need not resend whole bodies. (basic-memory `bm_write`, `bm_edit`.)
- **Annotate tools honestly** (read-only, destructive, idempotent), and make any read-only mode write nothing at all. (Memory server #5058; basic-memory read-only caveat.)
- **Never fail silently.** An unreachable or misconfigured Store, a missing object or a dropped write is an error, never an empty result. (OpenViking #7049; mem0 #5245.)
- **Echo the resolved Project in responses**, so a wrong resolution is visible at once. (mem0 #7614.)
- **Expose Revision history and old-Revision reads to agents**, which covers the undo that file-based tools get asked for. (basic-memory #124.)

### Index/search

- **The Index is a disposable projection**: it never writes to the Store, and a rebuild reproduces it exactly. (basic-memory domain model; its #1171 and #1772 show the cost of leaks.)
- **Sync by position in the Change Log and apply entries idempotently**, with a catch-up before queries, instead of scanning or watching files. (basic-memory's ordered change journal; its #248.)
- **Use FTS5 from the start**, not substring matching, and test the tokenizer on paths, identifiers and scripts without word breaks. (Memory server search; basic-memory FTS5 schema.)
- **Hide superseded and removed content by default**, with an explicit flag to include it, and test that removals reach the Index. (mem0 #4956; OpenViking #3073.)
- **Never answer a search by listing or reading the bucket**, and keep sync incremental so cost does not grow with total history. (OpenViking #1631; Letta #5091.)
- **Assume several server processes share one Index and one Store** on a single machine: use SQLite WAL with a busy timeout, and no daemon. (Memory server #4797; Beads #376, #2938.)
- **Retry transient S3 errors with a bound, and avoid provider-specific behaviour** such as directory markers or unverified conditional writes. (OpenViking #8827, #4204; basic-memory #460.)
- **Keep semantic search as a later, optional adapter.** Several tools ship usable keyword-only or file-based retrieval first. (basic-memory text mode; Letta MemFS.)
