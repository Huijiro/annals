# Moving and importing

Terms in capitals (Project, Store, Change Log, Checkpoint, Index, Slug) are defined in the [vocabulary](../../CONTEXT.md).

## Moving a Project to another Store

```sh
annals store add shared --preset aws --bucket … --region …   # without --project or --default: just add it
annals move --to shared
annals move --to shared --remove-source                       # also delete the old copy
```

`move` copies the Project's Revisions, Change Log entries (under the **same sequence numbers**) and Checkpoints into the target Store, then checks every Revision and Checkpoint byte for byte by reading it back. Only then does it hand over, with a final `moved` entry in the old Store's Change Log that names the new Store. Last, it reuses the local Index under the new Store ID and updates the User Config, so that the Project maps to the new Store.

- It refuses if the target already holds the Project, unless that is a half-finished move of this same Project: the target's log must be an exact prefix of the source's, compared entry by entry. Nothing is ever overwritten.
- **Safe to interrupt and to re-run.** The order is copy and verify, handover, `--remove-source`, Index, User Config, and each step is skipped when already done, so the same command finishes whatever was interrupted. A re-run after the handover only verifies and never writes to the target, so an erasure made in the new Store since is not undone.
- **Erased Revisions are never copied.**
- **`--remove-source`** deletes the old Store's Revisions (orphans too), Checkpoints, Current View and staging files for the Project. It keeps the Store marker and the whole Change Log, `moved` included, so that a machine still pointed at the old Store can read the history and is told where the Project went. Bodies and search there answer with that message.
- Without `--remove-source` the old copy stays, and **later erasures in the new Store do not reach it**. Map the Project back to the old Store in the User Config (for the In-repo Store, which has no name, delete the Project's entry under `[projects]` and `default_store`) and run `annals move --to <new> --remove-source` to finish.
- A Project cannot move back into a Store it has left, because that Store's log now ends with `moved`.
- Moved Projects are still swept in the old Store.

Other machines that have not updated their User Config stop at the `moved` entry with a message to update it. They can still read as of that entry; writes are refused.

### Older annals versions and shared Stores

A binary that meets a Change Log entry it does not understand stops syncing at that entry and says to upgrade annals; it never skips it ([ADR 0009](../adr/0009-unknown-entries-halt-sync-newer-layouts-are-read-only.md)). These kinds of entry are new and halt **older** binaries:

- `moved` entries, from `annals move`;
- Create entries with **aliases** (from `import` of numbered ADRs);
- Revision envelopes marked **imported** (from `import`);
- Pins of part of a file, from references such as `repo:src/a.rs#L10-40` (not in 0.1.0).

If a Store is shared with machines running older annals, do not use `move`, `import` or such references on it until they have upgraded. Entries that use none of these are unchanged and older binaries read them fine.

## Importing a repository's Markdown

`annals import` turns Markdown files that already live in a repository into Documents, so they can leave the working tree.

```sh
annals import docs/adr --dry-run     # show the mapping first
annals import docs/adr CONTEXT.md
annals import docs/adr --remove      # then delete the originals, for you to commit
```

- `--dry-run` shows what would be imported and how, and does not create a missing Store.
- The originals are left alone unless you pass `--remove`; it deletes them only after everything is committed, only if they still hold what was imported, and tracked ones are `git rm`'d. It never commits.
- `--kind doc|adr|journal` imports everything as that Kind. Without it, files under `docs/adr`, `doc/adr` or `docs/decisions` (at any depth) become ADRs when they are numbered or have a status or the Nygard or MADR sections (`README`, `index` and templates are Docs), and other files become Docs. With `--kind journal`, each file becomes a Journal Entry in a Journal named after it.

**ADRs.** Nygard and MADR records are read. The Status comes from frontmatter, a `Status:` line before the first section, or a `## Status` section: `accepted`, `approved` and `decided` are accepted; `proposed`, `draft` and `pending` proposed; plus `rejected`, `deprecated` and `obsolete`. A record with no usable status is imported as **proposed**, with a note, because accepting it would freeze its body. One that says it is superseded becomes accepted if another ADR of the batch records that, else deprecated.

**Supersede links** (`Supersedes`/`Superseded by`, and adr-tools' `Supercedes`) are read as links, `ADR-0005`, `#5` or file names, and recorded only on the newer ADR, which is written after the older one. An ADR records one; any others, cycles and references to ADRs that are not there become notes. So does a supersede in part ("Partially superseded by", "Supersedes parts of"): both ADRs still hold, so neither is recorded as superseded.

**Slugs.** The number is dropped: `0003-use-rust.md` becomes `adr/use-rust` with the alias `0003-use-rust`. A taken Slug gets the number, then a counter; other files get their folder names first.

**Links.** Relative links to imported files become `annals://<project>/<kind>/<slug>` links. Other relative links to files and directories of the repository become `repo:` links, pinned like any Repo Reference. External, anchor-only and broken links stay as they are, and so do images.

**Provenance.** Each Revision's envelope is marked `imported`, with the source path, the last commit that touched the file (none if git never committed it) and the file's git blob hash. Author and time come from that commit; an ADR's own date wins. Frontmatter is used only for what the Document says (title, tags, slug, a status that is one of ours, a day); anything else stays in the body as a `~~~yaml` block, so nothing is lost.

**Re-running.** Import is incremental, not transactional: documents are committed one by one in dependency order. If it fails, the error says how many were committed, nothing is removed, and running it again continues: a file whose path and hash a Document already holds is skipped, as is one that has changed since (revise that Document instead).

**Secrets.** A file that holds what looks like a secret is skipped, with the line and the rule. See [secrets](history-and-erasure.md#secrets-are-refused).

**In a git Store** an import is one commit and one push, whatever the number of files. If it fails, none of it was written.

**Not handled.** The author of a file is not followed across renames, and `<a href>` HTML links and wiki links are not rewritten.

See [older annals versions](#older-annals-versions-and-shared-stores) before importing into a shared Store.
