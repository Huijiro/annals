# Repo References are body links, pinned by content hash

Authors write Repo References as `repo:` links in the body. The server computes their Pins when a Revision is written and stores them in the Revision Envelope, never in frontmatter. Staleness compares the pinned git blob hash (or tree hash, for directories) with the file as it is on disk now; the commit is only context. A rebase, amend or squash therefore never makes a reference stale, an unreachable commit is `unverifiable` rather than an error, and the agent is warned about exactly what it would read.

## Considered Options

- **Compare against commits**: history rewrites would make references stale or broken.
- **A frontmatter `refs:` list maintained by hand**: a second source of truth that drifts from the prose.
- **Staleness by line range or symbol**: lines shift constantly, so it raises false alarms. v1 kept `#L10-40` and `#symbol` for navigation only.

## Update: parts of a file, known by what they say

Judging whole files raised false alarms of its own: a Document about one function went stale with every edit to its file. A Pin now also records the part that a reference names. For `#L10-40` that is a hash of those lines, which are looked for anywhere in the file, so shifting them does not count. For the anchor of a heading in a Markdown file it is a hash of that section. Such a reference is stale only when its part has changed. A symbol name is still for navigation only, since finding one takes a parser for each language, and the reference is judged by the whole file.

An older annals does not know this field and halts at an entry that has it (ADR 0009).
