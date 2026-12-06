# The Store is the source of truth; versioning and the Index are ours

mcp-docs must run on any S3-compatible service or a plain folder, with no database. So we don't rely on native S3 object versioning, which some providers lack. Every write is an immutable Revision plus an entry in an append-only Change Log, and search runs on an Index that each client builds locally from the Change Log and can rebuild at any time. Nothing exists only in the Index.

## Considered Options

- **A shared index object in the bucket**: no extra infrastructure, but every write contends on one object, which needs conditional writes that vary by provider.
- **An external database (for example Neon Postgres)**: best queries and a path to semantic search, but it needs infrastructure and breaks drop-in use. It can still be added later as an optional Index adapter.
- **Native S3 versioning**: not portable across providers.
