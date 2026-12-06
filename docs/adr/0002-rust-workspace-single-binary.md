# Rust, as a workspace that builds one binary

We build annals in Rust even though the author's usual stack is TypeScript on Node. The `object_store` crate already gives S3 and a local folder behind one interface, with create-only and compare-and-swap writes, which is close to our Store. A single static binary is also what git hooks need, and `rmcp` is the official MCP SDK. The workspace has `annals-git` (all git access, by running the `git` command), `annals-core`, and the `annals` binary with subcommands.
