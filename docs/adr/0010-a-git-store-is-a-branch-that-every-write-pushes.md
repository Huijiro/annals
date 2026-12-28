# A git Store is a branch that every write pushes

A Store can be a branch of a git repository: `git+https://`, `git+ssh://` or `git+file://`, with the branch as the URL's fragment (`annals` unless given). It keeps the layout of ADR 0006, so moving between Stores stays a copy. annals runs the user's own `git`, so there are no credentials to configure, and whoever may read or push to the repository may read or write the memory.

One append is one commit holding the Revisions, the Change Log entry and the Current View, pushed with a lease on the commit it was built on. A rejected push means that another writer came first, so the change is planned again on the new tip, and `SeqTaken` is found by reading rather than guessed from the rejection. A write is only reported once it is pushed. There is no queue of unpushed work, because a queue would have to be merged, and the Change Log has one order.

Work that writes many entries at once, `import` and `move`, is a single commit and a single push: all of it arrives or none does. The Change Log still gets one entry per Document, since that is what gives each its own history.

Each machine keeps a bare copy under its cache directory. Like the Index, it can be deleted at any time.

**Erasure rewrites the branch.** Deleting a file in a new commit would leave it in the history, so an Erasure replaces the branch by one commit without a parent, holding the files as they are now. The git history before it is lost, but the Change Log, which is the history that counts, is among those files. Machines that fetch the new branch purge the old objects from their copies. annals refuses to do this to a branch that holds anything it did not write.

The `github` preset is this Store and nothing more. `annals store add --preset github` finds or creates the repository through the `gh` command, refuses a public one unless told otherwise, and saves an ordinary `git+https://` URL.

## Considered Options

- **Pushing in the background, or on a timer**: faster writes, but the remote would be behind without anyone knowing, and two machines could number the same entry.
- **Never rewriting the branch**: Erasure would then not erase (ADR 0008).
- **The GitHub API instead of git**: only works with one host, and needs a token of its own.

## Consequences

- A write takes a few network round trips, so it is slower than one to a folder or a bucket.
- Nothing can be written offline, and an unreachable remote is an error rather than an old answer.
- Erasure does not reach other clones, forks, open pull requests, or commits that the host keeps by their hash. The guide says so.
- Branch protection that forbids force pushes blocks Erasure, though not other writes.
