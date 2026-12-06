# ADRs have no numbers, and supersede is recorded on one side

ADRs in a Store are named by Slug and ordered by date, not numbered like ADR-0007. Sequential numbers need a counter shared by every machine, and prior art shows such counters collide. Supersede is recorded only on the newer ADR (`supersedes: <id>`), and the older ADR's superseded state is derived in the Index. That makes supersede a single write, which can never be left half-finished across two objects in a bucket.

## Considered Options

- **A number assigned at acceptance, using a counter protected by a compare-and-swap write**: workable, but it adds a contended object, and Stores without conditional writes would need the single-writer fallback just for numbering.
- **Date-derived numbers (log4brains style)**: no coordination needed, but they add nothing the Slug and creation date don't already give.
