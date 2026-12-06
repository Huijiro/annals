# annals-core

The library behind [annals](https://github.com/Huijiro/mcp-docs): the Store trait and its backends (S3-compatible buckets and local folders), the Change Log, Documents and Revisions, the search Index, credentials, and the operations that the `annals` CLI and MCP server both call.

It is published so that the `annals` binary can be built from crates.io. Its API is not meant for other programs and may change in any release.

Dual-licensed under MIT or Apache-2.0.
