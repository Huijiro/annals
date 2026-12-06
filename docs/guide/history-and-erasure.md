# History, Removal and Erasure

Terms in capitals are defined in the [vocabulary](../../CONTEXT.md).

Every change to a Project is one numbered entry in its **Change Log**, which only grows. Each edit makes a new immutable **Revision**; nothing is overwritten. `annals history SLUG` lists a Document's changes with who made them, when, on which branch and the Revision id (`--json` adds the repo and the commit), and `annals read SLUG --revision R` or `--as-of SEQ` shows an earlier state. The Change Log is never compacted.

There are two ways to make a Document go away. They are very different.

## Removal: reversible

`annals remove SLUG --reason "…"` adds a `remove` entry. The Document disappears from search, the Brief and the Current View (and its Slug is freed), but all its Revisions stay and `--include-removed` still finds it. `annals restore SLUG` undoes it, unless something else has taken the Slug since: give a new one with `--slug`.

Allowed for Docs, `proposed` ADRs and whole Journals. An ADR that has been accepted, rejected or deprecated cannot be removed. Journal Entries cannot be removed one by one.

## Erasure: permanent, and incomplete by design

`annals erase SLUG --revision R --reason "…"` (R is a Revision id from `annals history SLUG`; for a Journal, the id of one Entry) is for the case where a Revision must really stop existing: a credential pasted into a Journal Entry, say. It:

- deletes that Revision's content from the Store;
- writes an `erased` entry in the Change Log, with who did it, when, and the reason;
- rewrites the Current View, and makes every Index purge the text the next time it syncs.

It can only be done by a person, from the CLI. There is no MCP tool for it, so an agent cannot erase anything. In a terminal it asks first; without a terminal it needs `--yes`. It cannot be undone. Reading an erased Revision gives an empty body and a note that it was erased, by whom and why, not an error.

You cannot erase the current Revision of a Doc or of a `proposed` ADR, because a new Revision could still replace it: revise it first, then erase the old one. You can erase Journal Entries (the latest too) and the current Revision of an accepted, rejected or deprecated ADR, since nothing can replace those. Such an ADR then reads as erased and cannot be re-pinned.

### What Erasure does not reach

Do not rely on Erasure alone for a secret that has leaked.

- **The Change Log keeps titles, Slugs, tags and reasons.** Only a Revision's body is destroyed. Do not put what you are erasing in the title, a tag or the `--reason`.
- **Bucket versioning.** If the bucket keeps old versions of objects, the erased object is still there in a previous version. annals does not delete versions: turn versioning off or purge the versions at the provider.
- **Backups, snapshots and replicas** of the bucket or the folder.
- **Exports and Current Views already copied elsewhere**, including `annals export` trees and git commits of them.
- **Other machines' search Indexes** until they next sync. (They purge the text then; a machine that never syncs again keeps its copy in its cache folder.)
- **Anything the secret was used for.** Rotate a leaked credential; erasing a note about it does not revoke it.

An erasure that fails after its entry is committed is finished by running the same `erase` command again, which adds no entry. A sweep also deletes an erased object that is somehow still there once it is 24 hours old.

## Sweep: housekeeping, not Erasure

`annals store sweep` deletes what no Change Log entry needs: Revisions written but never committed (once over 24 hours old), leftover staging files, and all but the latest three Checkpoints. It does not remove history. It runs by itself at most once a day per Store.
