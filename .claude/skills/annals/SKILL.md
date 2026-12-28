---
name: annals
description: Project memory kept outside git in annals (docs, ADRs, journals). Use at the start of every session, before editing a file, after each meaningful step of work, when making a decision that is hard to reverse, and when a Document is reported stale.
---
<!-- annals skill v2, sha256:1e4f9f53a8817bc5004195bf035f7490c10cb6ea693042f3da39a20155bb077e -->

# annals: this project's memory

annals holds what is worth remembering about this repository but does not belong in its
git history. Nothing here needs a commit. Do not create `docs/*.md`, journal or plan files
in the repository for memory: write them to annals.

Use the MCP tools (`brief`, `search`, `read`, ...). Without them, the `annals` command does
the same: `annals brief`, `search`, `read <kind/slug>`, `journal "<text>"`, `new doc|adr`,
`edit`, `adr status`, `repin`. If neither works, say so instead of writing memory to files.

## The three Kinds

| Kind | For | Rules |
|---|---|---|
| `doc` | How something works, conventions, runbooks, plans | Edit it as the code changes |
| `adr` | One architecture decision | `proposed` → `accepted` or `rejected`; `accepted` → `deprecated`. An accepted body is frozen |
| `journal` | What happened, in order | Append-only. One per branch by default |

A Document is named `kind/slug` (`adr/use-postgres`) or by its id.

## 1. Start of a session

Call `brief`. It lists recent Journal Entries for your branch, the latest from other
Journals, accepted ADRs and stale Documents. `read` whatever bears on the task. Treat accepted ADRs as constraints: if the task
conflicts with one, say so before you go on.

## 2. Before editing a file

Call `search` with `references_path` set to its path from the repository root, such as
`{"references_path": "src/auth.ts"}`. A directory can be referenced too, so also try the
folder when it matters. Read what comes back before you change the file.

To find anything else, `search` with `query`, and narrow with `kinds`, `statuses`, `tags`,
`branch`, `since` or `until`. A few telling words work best. A `partial_match` warning means
that nothing had them all. No results means nothing was found.

## 3. While you work: Journal Entries

Call `append_journal` after each meaningful step, and before you end the session: a bug's
cause found, a design chosen, a change finished, something that failed and why, what is left.

- The first line is the title. Write it so it makes sense on its own in a `brief`.
- Record what the diff cannot show: why, what you ruled out, what is next.
- It goes to the current branch's Journal. Name a `journal` (a topic) for work that spans
  branches, or when HEAD is detached.
- Entries are never edited or removed. Correct one by appending another with `corrects`.

## 4. Decisions: ADRs

Write an ADR when a decision is all three: hard to reverse, surprising without its context,
and the result of a real trade-off. Otherwise a Journal Entry is enough.

`create` with `kind: "adr"`, a title that states the decision, and a body with Context,
Decision and Consequences. It starts `proposed`. Move it with `set_adr_status` only when the
user has decided. To change an accepted decision, `create` a new ADR with
`supersedes: "adr/<old>"`; never rewrite the old one.

## 5. Docs and changing a Document

Before `create`, `search` for an existing Document and revise it instead of adding a twin.

Every change to an existing Document needs `base_revision`:

1. `read` it and keep `current_revision`.
2. `revise` with `base_revision` set to it. Prefer `edits` to resending the whole `body`:
   - `{"op": "replace", "find": "...", "replace": "...", "expected_count": 1}`
   - `{"op": "replace_section", "heading": "## Setup", "content": "..."}`
3. On a conflict, someone else wrote first. `read` again, apply your change to what is there
   now, and retry with the new revision. Never overwrite blindly.

`set_adr_status`, `repin` and `remove` need `base_revision` too. `remove` hides a Document
that is wrong or obsolete and gives a reason; `restore` undoes it.

## 6. Repo References and Staleness

Link the files a Document is about, from the repository root:

```markdown
[session handling](repo:src/auth/session.ts) and [the migrations](repo:db/migrations/)
```

Link the part you mean where you can: `repo:src/auth.ts#L10-40`, or a heading's anchor in a
Markdown file. Edits elsewhere in the file then do not make the Document stale.

annals pins what was there when you wrote the Document, and later says if it moved on:

| State | Meaning |
|---|---|
| `fresh` | Unchanged |
| `changed` | The content differs |
| `moved` | Renamed |
| `missing` | Gone |
| `unverifiable` | Cannot be checked here. Not stale |

When a Document is stale, or your change made it so, do not trust it until you have compared
it with the code:

- **It is now wrong:** `revise` it. Fix the links to moved or deleted files.
- **It still holds:** `repin` it. Never repin without reading it against the code.
- **An accepted ADR** cannot be revised. `repin` it if the decision still stands; supersede
  or deprecate it if not.
- **Journal Entries are never stale.** They record a moment. Leave them alone.

Before finishing a task, check the files you changed with `references_path` and settle what
you made stale. `search` with `stale_only: true` lists everything that is stale.

## Good habits

- Write for the next agent, which knows nothing about this session.
- Never put secrets, tokens or personal data in a Document: history keeps them. Say where they
  are kept instead. annals refuses text that looks like a secret.
- Every result names the Project and Store. Check them if something looks off.
- Read the `warnings` array. A tool error says what to do next; an empty result never hides
  an error.
