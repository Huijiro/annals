# Checkpoints never hold Document bodies, and Erasure is for humans only

History is immutable, so a secret pasted into a Document can only be removed by Erasure. `mcp-docs erase` (CLI only, never an MCP tool) deletes the Revision object, writes an `erased` entry to the Change Log without the content, rewrites the Current View, and makes every client purge the text from its Index when it syncs. Erasure only works if no other object in the Store holds a copy of the body. Checkpoints therefore contain state only (ids, Slugs, current Revisions, statuses, Pins), never Document bodies, even though including bodies would make cold starts faster.

## Consequences

- A cold start loads a Checkpoint and then fetches the latest Revision for each Document it needs, rather than getting everything in one object.
- Erasure cannot reach copies outside mcp-docs, such as bucket versioning or backups, and the docs say so.
