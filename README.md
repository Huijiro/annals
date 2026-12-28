<img src="assets/icon.svg" width="64" height="64" alt="">

# annals

Memory for coding agents. Docs, ADRs and journals that belong to a repository but stay out of its git history. annals keeps them in a private git repository, an S3-compatible bucket or a local folder. Agents reach them through a local MCP server, and people through a CLI.

Created in [T3 Code](https://t3.codes).

## Why

Commit agent notes into a repository and they go stale, and they clutter the agent's own search. Committing them as you go is a chore too, since a journal always needs one more commit.

annals ties memory to a repository in two ways, by the repository's Project id and by links to its files, which annals checks for staleness. None of it lives in the repository itself. The [vocabulary](CONTEXT.md) defines the capitalised terms (Project, Store, Document, Revision, Index).

- **Docs, ADRs and Journals.** Each keeps a history of Revisions. An ADR can't change once accepted, and a Journal only grows.
- **Repo References.** A link such as `[auth flow](repo:src/auth.ts)` pins the file's content when you write it, so an agent learns when the file has changed since. `#L10-40`, or a heading in a Markdown file, narrows it to that part.
- **Search** across all of it. A local full-text Index answers queries, and you can rebuild it from the Store at any time.
- **No server to run.** `annals serve` talks MCP over stdio, and the Store is a folder, a git repository or a bucket you already have.

## Install

Prebuilt binaries are on [GitHub Releases](https://github.com/Huijiro/annals/releases).

| How | Command |
|---|---|
| Shell installer (Linux, macOS) | `curl --proto '=https' --tlsv1.2 -LsSf https://github.com/Huijiro/annals/releases/latest/download/annals-installer.sh \| sh` |
| PowerShell installer (Windows) | `powershell -ExecutionPolicy Bypass -c "irm https://github.com/Huijiro/annals/releases/latest/download/annals-installer.ps1 \| iex"` |
| By hand | Download the archive for your platform from the release, check it against its `.sha256`, and put `annals` on your `PATH` |
| From source | `cargo install --git https://github.com/Huijiro/annals annals --locked` |

Homebrew, npm, crates.io and AUR packages come later, in [#41](https://github.com/Huijiro/annals/issues/41).

Linux binaries are static (x86_64 and aarch64, musl). macOS gets x86_64 and aarch64 builds, Windows gets x86_64. Run `annals --version` to check the install.

## Quick start

In a repository:

```sh
annals setup
```

You can run `setup` again safely. It does four things.

1. Writes `.annals.toml`, the Project Config. It holds the Project id, and you commit it. The id comes from the repository's git remote, or the folder name if there is no remote. `--project ID` sets a different one. `--require-store` also makes other machines fail until they have a shared Store configured, instead of starting one of their own.
2. Installs the agent skill in `.agents/skills/annals/`. It also installs it in `.claude/skills/annals/` if the repository already uses Claude Code (a `.claude/` folder, `CLAUDE.md` or `.mcp.json`) or you register the server in step 3, and as a rule in `.cursor/rules/` if that folder exists. It adds one managed line to `AGENTS.md`, or to `CLAUDE.md` when that's the only one of the two.
3. Offers to register the MCP server for Claude Code in `.mcp.json`, and for Cursor and Codex if the repository has a `.cursor/` or `.codex/` folder.
4. Offers to install a warn-only pre-push git hook. See [hooks](docs/guide/hooks.md).

It prints what it changed and a commit message, and never commits. In a terminal it asks before steps 3 and 4. Without a terminal it skips both unless you pass `--yes`. `--check` only reports what is out of date.

Then use it:

```sh
annals journal "Switched the importer to streaming; the old path is still behind a flag"
annals new adr --title "Use SQLite for the index" --body-file decision.md
annals search sqlite
annals brief
```

In a terminal these print Markdown. Piped, or with `--json`, they print JSON. A new ADR starts as `proposed`, and `annals adr status adr/use-sqlite-for-the-index accepted` freezes it.

Agents do the same through the MCP tools, and the skill tells them when.

### The default Store is inside the repository

With no configuration, a Project's memory goes in a folder Store at `.annals/` in the repository's main worktree, and every worktree of the repository shares it. The folder has its own `.gitignore` containing `*`, so git never picks it up and your `.gitignore` stays as it is.

**`git clean -fdx` deletes it**, history included. For anything you want to keep, put the Store outside the repository, and `annals move` your Project there. A private GitHub repository works well, and every write is pushed to it before annals reports it:

```sh
annals store add memory --preset github --remote me/project-memory --create-repo   # no --default yet
annals move --to memory
```

[Stores and credentials](docs/guide/stores-and-credentials.md) covers other git hosts, folders, buckets and credentials.

## Register the MCP server

`annals setup` does this for Claude Code, Cursor and Codex. For any other client, the server is the command `annals serve` over stdio. Add `--read-only` to drop every tool that writes. If your client can't find `annals` on its `PATH`, give it the full path to the binary.

### Claude Code

See the [Claude Code MCP docs](https://code.claude.com/docs/en/mcp).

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

### Codex

See the [Codex MCP docs](https://developers.openai.com/codex/mcp). `setup` adds this to `.codex/config.toml`, which Codex reads in a project you have told it to trust. For every project, put it in `~/.codex/config.toml`:

```toml
[mcp_servers.annals]
command = "annals"
args = ["serve"]
```

Or from the CLI, `codex mcp add annals -- annals serve`.

### Cursor

`setup` adds this to `.cursor/mcp.json`. For every project, put it in `~/.cursor/mcp.json`:

```json
{
  "mcpServers": {
    "annals": { "command": "annals", "args": ["serve"] }
  }
}
```

I haven't checked this against Cursor's current docs, because their documentation pages redirect to another product's site. The format comes from configurations in use. If it doesn't load, look at Cursor's MCP settings.

The agent also needs to find the skill. Codex reads `.agents/skills/`. For Cursor, `setup` writes a rule in `.cursor/rules/` if that folder exists.

## More

- [Stores and credentials](docs/guide/stores-and-credentials.md): buckets, providers, and where the keys come from
- [CLI reference](docs/guide/cli.md)
- [Git hooks](docs/guide/hooks.md)
- [History, Removal and Erasure](docs/guide/history-and-erasure.md): what you can undo, and what deleting actually deletes
- [Moving and importing](docs/guide/moving-and-importing.md)
- [Specification](docs/spec/v1.md), [vocabulary](CONTEXT.md) and [decisions](docs/adr/)

## License

MIT or Apache-2.0, at your option. See [LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE).
