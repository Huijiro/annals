<img src="assets/icon.svg" width="64" height="64" alt="">

# annals

Working memory for coding agents (docs, ADRs and journals) that belongs to a repository but lives outside its git history. It is kept in an S3-compatible bucket or a local folder, and served to agents by a local MCP server and to people by a CLI.

Created in [T3 Code](https://t3.codes).

## Why

Agent notes committed into a repository go stale and clutter the agent's own search, and committing them as you go is a chore: a journal always needs one more commit. annals ties memory to a repository (its Project id, and links to its files that are checked for staleness) without storing it in the repository. Capitalised terms (Project, Store, Document, Revision, Index) are defined in the [vocabulary](CONTEXT.md).

- **Docs, ADRs and Journals**, each with a history of Revisions. Accepted ADRs are frozen; Journals only grow.
- **Repo References.** A link such as `[auth flow](repo:src/auth.ts)` is pinned to the file's content when written, so an agent is told when the file has changed since.
- **Search** across all of it, from a local full-text Index that is rebuilt from the Store at any time.
- **No server to run.** `annals serve` talks MCP over stdio, and the Store is a folder or a bucket you already have.

## Install

Releases are published as prebuilt binaries on [GitHub Releases](https://github.com/Huijiro/annals/releases). None exist until the first release.

| How | Command |
|---|---|
| Shell installer (Linux, macOS) | `curl --proto '=https' --tlsv1.2 -LsSf https://github.com/Huijiro/annals/releases/latest/download/annals-installer.sh \| sh` |
| PowerShell installer (Windows) | `powershell -ExecutionPolicy Bypass -c "irm https://github.com/Huijiro/annals/releases/latest/download/annals-installer.ps1 \| iex"` |
| By hand | Download the archive for your platform from the release, check it against its `.sha256`, and put `annals` on your `PATH` |
| From source | `cargo install --git https://github.com/Huijiro/annals annals --locked` |

Package managers (Homebrew, npm, crates.io, the AUR) come later: [#41](https://github.com/Huijiro/annals/issues/41).

The binaries are static on Linux (x86_64 and aarch64, musl), and also built for macOS (x86_64 and aarch64) and Windows (x86_64). Check an install with `annals --version`.

## Quick start

In a repository:

```sh
annals setup
```

`setup` is safe to run again. It:

1. writes `.annals.toml`, the Project Config, which holds only the Project id and is meant to be committed. The id is the repository's name from its git remote, else its folder's name (`--project ID` sets another);
2. installs the agent skill in `.agents/skills/annals/`, also in `.claude/skills/annals/` when the repository already uses Claude Code (a `.claude/` folder, `CLAUDE.md` or `.mcp.json`) or you register the server in step 3, and as a rule in `.cursor/rules/` when that folder exists. It adds one managed line to `AGENTS.md`, or to `CLAUDE.md` when that is the only one of the two;
3. offers to register the MCP server for Claude Code in `.mcp.json`;
4. offers to install a warn-only pre-push git hook (more in [hooks](docs/guide/hooks.md)).

It prints what it changed and a commit message, and never commits. In a terminal it asks before steps 3 and 4. Without a terminal nothing optional is done unless you pass `--yes`; `--check` only reports what is out of date.

Then use it:

```sh
annals journal "Switched the importer to streaming; the old path is still behind a flag"
annals new adr --title "Use SQLite for the index" --body-file decision.md
annals search sqlite
annals brief
```

In a terminal these print Markdown; piped, or with `--json`, they print JSON. A new ADR starts as `proposed`; `annals adr status adr/use-sqlite-for-the-index accepted` freezes it.

Agents do the same through the MCP tools, and the skill teaches them when.

### The default Store is inside the repository

With no configuration, a Project's memory is a folder Store at `.annals/` in the repository's main worktree (shared by all its worktrees). It ignores itself with a `.gitignore` containing `*`, so it is never committed and your own `.gitignore` is untouched.

**`git clean -fdx` deletes it**, history included. For anything you want to keep, use a Store outside the repository, such as a folder or a bucket, and `annals move` your existing Project into it:

```sh
annals store add notes --preset folder --path ~/annals-store   # no --default yet
annals move --to notes
```

See [Stores and credentials](docs/guide/stores-and-credentials.md) for buckets and credentials.

## Register the MCP server

`annals setup` does this for Claude Code. For any client, the server is the command `annals serve` over stdio (add `--read-only` to leave out every tool that writes). If your client cannot find `annals` on its `PATH`, give the full path to the binary.

**Claude Code** ([docs](https://code.claude.com/docs/en/mcp)):

```sh
claude mcp add --scope project annals -- annals serve
```

This writes `.mcp.json`:

```json
{
  "mcpServers": {
    "annals": { "type": "stdio", "command": "annals", "args": ["serve"], "env": {} }
  }
}
```

**Codex** ([docs](https://developers.openai.com/codex/mcp)). In `~/.codex/config.toml`, or in `.codex/config.toml` for a trusted project:

```toml
[mcp_servers.annals]
command = "annals"
args = ["serve"]
```

The CLI form is `codex mcp add annals -- annals serve`.

**Cursor.** In `.cursor/mcp.json` for a project, or `~/.cursor/mcp.json` for all projects:

```json
{
  "mcpServers": {
    "annals": { "command": "annals", "args": ["serve"] }
  }
}
```

Cursor's documentation pages redirected to another product's site when this was written, so this format is from earlier versions of its docs and is **not checked against the current ones**. Check your Cursor's MCP settings if it does not load.

`setup` registers the server only for Claude Code. Other tools also need to be told about the skill; which skill folders they read is not verified.

## More

- [Stores and credentials](docs/guide/stores-and-credentials.md): buckets, providers, and where the keys come from
- [CLI reference](docs/guide/cli.md)
- [Git hooks](docs/guide/hooks.md)
- [History, Removal and Erasure](docs/guide/history-and-erasure.md): what can be undone, and what deleting really deletes
- [Moving and importing](docs/guide/moving-and-importing.md)
- [Specification](docs/spec/v1.md), [vocabulary](CONTEXT.md) and [decisions](docs/adr/)

## License

MIT or Apache-2.0, at your option. See [LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE).
