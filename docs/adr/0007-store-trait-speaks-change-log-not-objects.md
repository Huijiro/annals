# The Store trait speaks in Change Log terms, not objects

`mcp-docs-core` programs against a `Store` trait whose operations are domain-level: `append(project, seq, entry, revisions)` returning `Appended` or `SeqTaken`, `entries_since`, `revision`, Checkpoints, the Current View, `sweep`, and `probe`, which returns capabilities. It does not program against object-level `put`, `get` and `list`. The S3 and folder Store Backends implement the trait on top of `object_store` as a two-step append (ADR 0006). A future git-repo Store Backend can make an append a single commit and push, where a non-fast-forward rejection means `SeqTaken`. A future hosted Store can make it one request and check the commit rule on the server. The core always checks the commit rule too, and it adapts to reported capabilities rather than to which Store Backend it is talking to.

## Considered Options

- **An object-level trait, or `object_store`'s `ObjectStore` directly**: simplest for S3, but a git Store Backend would need two commits and two pushes per change, and a hosted Store would be reduced to a blob API.

## Consequences

- The S3, folder and git Store Backends share one on-disk layout (ADR 0006), so moving between them is a copy. The hosted Store's layout is its own.
- Store URL schemes are reserved for later: `git+ssh://`, `git+https://` and `git+file://` for a git repo, and `mcp-docs+https://` for the hosted Store.
