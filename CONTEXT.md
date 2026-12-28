# annals

Working memory for coding agents (docs, ADRs, journals) that belongs to a repository but lives outside its git history, so it neither goes stale in the tree nor needs follow-up commits.

## Language

### Storage

**Store**:
The place a project's memory lives. A Store on its own is always complete, and it keeps one Store ID for life, fixed when it is created. With no configuration, a Project's Store is the In-repo Store.
_Avoid_: backend (say Store Backend), bucket (when meaning the abstraction), database

**Credential Helper**:
A built-in way for a Store to get its credentials from a tool the user already has (AWS profile, Cloudflare API token, 1Password, OS keychain), producing the same output as a credential command.
_Avoid_: provider, plugin, auth method

**Store Backend**:
The mechanism a Store is kept in: an S3-compatible bucket, a local folder or a branch of a git repository, and later the hosted Store.
_Avoid_: driver, provider (that is the S3 vendor), adapter

**In-repo Store**:
A folder Store at `.annals/` in a repository's main worktree, shared by all its worktrees and never committed. It holds exactly one Project.
_Avoid_: local store, project folder

**Revision**:
One immutable, never-overwritten version of a Document.
_Avoid_: version, snapshot, object

**Revision Envelope**:
The facts recorded automatically with each Revision: author, time, repo, branch, HEAD, and the base Revision it was made from. Never typed by hand and never part of the frontmatter.
_Avoid_: metadata, frontmatter (when meaning these facts)

**Change Log**:
A Project's totally ordered, append-only record of every committed change, one numbered entry per commit. An entry is the commit: a Revision exists only once an entry names it.
_Avoid_: journal (that is a Kind), event stream, manifest

**Checkpoint**:
A summary of a Project's state as of one Change Log entry, derived entirely from the log, so a client can catch up without replaying from the start.
_Avoid_: snapshot, backup

**Current View**:
A human-readable copy of each Document's latest Revision, kept in a Store for browsing. Derived and never read back as truth.
_Avoid_: mirror, export, working copy

**Index**:
A searchable view of a Store, derived from it and rebuildable at any time. It lives on each client machine and is never a source of truth.
_Avoid_: database, catalog, cache (as the primary name)

### Content

**Project**:
The unit of memory scoped to one repository, named by a readable Project id from the Project Config, falling back to the normalised git remote. All clones and worktrees of a repository are one Project.
_Avoid_: repo (when meaning the memory namespace), workspace, space

**Project Config**:
The committed file in a repository that names its Project id. It may also say that the Project needs a shared Store, but never which one: no address, endpoint or credentials.
_Avoid_: repo config, settings

**User Config**:
The per-user, never-committed file that names Stores, maps Projects to Stores, and says where each Store's credentials come from.
_Avoid_: global config, settings

**Document**:
A Markdown body with frontmatter, belonging to one Project and having one Kind. Its history is a sequence of Revisions.
_Avoid_: note, file, page, entry (when meaning any document)

**Slug**:
A Document's human-readable handle, unique within its Project and Kind, such as `adr/use-postgres`. A renamed Document keeps its old Slugs as aliases.
_Avoid_: name, path, filename

**Kind**:
The category of a Document, which determines its lifecycle rules. Built-in Kinds: Doc, ADR, Journal.
_Avoid_: type, category

**Doc**:
A living Document that is expected to be edited over time.
_Avoid_: page, note

**ADR**:
A Document recording one architecture decision. Its status is proposed, accepted, rejected or deprecated. Once accepted, its body is frozen.
_Avoid_: decision record, RFC, ADR number

**Supersede**:
The act of a newer ADR naming an older one it replaces. The older ADR is then considered superseded; that is never stored on the older ADR itself.
_Avoid_: replace, override

**Journal**:
An append-only, time-ordered Document of Journal Entries, scoped to a branch by default or to a named topic.
_Avoid_: log, diary, changelog

**Journal Entry**:
One appended item in a Journal. It is never edited or removed; a correction is a new Journal Entry pointing at the one it corrects.
_Avoid_: log line, note

**Repo Reference**:
A link in a Document's body to a file or directory in its own Project's repository, such as `repo:src/auth.ts`.
_Avoid_: link, file ref, citation

**Pin**:
What a Repo Reference was checked against when its Revision was written: the content hash of the path, and of the lines or section the reference names, with HEAD and a dirty flag as context. Pins belong to the Revision Envelope.
_Avoid_: snapshot, anchor

**Staleness**:
How a Repo Reference's Pin compares with the repository as it is now: fresh, changed, moved, missing or unverifiable. Reading never changes a Pin.
_Avoid_: drift, outdatedness

**Re-pin**:
Explicitly recording new Pins for a Document's Repo References as a new Revision with an unchanged body. Allowed on accepted ADRs; never on Journal Entries.
_Avoid_: refresh, update refs

**Removal**:
Hiding a Document from search, the Brief and the Current View through a Change Log entry, keeping its history. A Restore undoes it.
_Avoid_: delete, archive

**Erasure**:
Destroying one Revision's content, done by a human from the CLI, leaving only a record in the Change Log that the erasure happened. Unlike Removal, it cannot be undone.
_Avoid_: delete, purge, redact

### Use

**Brief**:
A small, size-limited summary of a Project's memory for the start of an agent session. It lists Documents rather than including their text.
_Avoid_: summary, digest, context dump
