# CLI reference

`annals <command> --help` is the full reference for flags; this page says what each command is for. Terms in capitals are defined in the [vocabulary](../../CONTEXT.md). It was checked against the `--help` of the built binary for 0.2.0.

## Output

In a terminal, commands print rendered Markdown (through `$PAGER` when long). When stdout is a pipe, or with `--json`, they print the same JSON the MCP tools return. Warnings go to stderr. A failure exits non-zero with a message that says what to do next.

Options on every command:

- `--repo PATH`: a directory inside the repository concerned, instead of the current one.
- `--json`: print JSON even in a terminal.

Documents are named by `kind/slug` (`doc/architecture`, `adr/use-postgres`, `journal/main`) or by id.

## Setting up

| Command | What it does |
|---|---|
| `annals setup` | Writes the Project Config, installs the agent skill, adds the instruction line to `AGENTS.md` or `CLAUDE.md`, and offers to register the MCP server and install hooks. Safe to re-run; never commits. `--check` writes nothing and fails if anything is out of date. `--yes` registers the server and installs the pre-push hook without asking. `--no-mcp`, `--no-hooks`, `--hooks pre-push\|post-commit` and `--project ID` do what they say. `--require-store` makes every checkout [insist on a shared Store](stores-and-credentials.md#requiring-a-shared-store). |
| `annals serve [--read-only]` | The MCP server, over stdio. With `--read-only` it offers no write tools and never writes to a Store. |

## Reading

| Command | What it does |
|---|---|
| `annals brief` | A short summary of the Project's memory, as an agent gets at session start. |
| `annals search [QUERY…]` | Documents and Journal Entries containing all the words, in any form (`query` finds `queries`), and identifiers by their parts (`customer id` finds `customerId`). If nothing has them all, those that have some, with a warning. With no words, the newest first. Filters: `--kind doc\|adr\|journal`, `--status`, `--tag`, `--branch`, `--since`, `--until`, `--references-path PATH`, `--stale-only`, `--include-superseded`, `--include-removed`; paging: `--limit`, `--cursor`. |
| `annals read SLUG` | One Document, with its references and their Staleness. `--revision R` for an earlier Revision (for a Journal, one of its Entries), `--as-of SEQ` for the Document as it was after a Change Log entry, `--include-removed`. |
| `annals history SLUG` | The changes to a Document, newest first (`--limit`, `--cursor`). |
| `annals log` | The latest entries of the Change Log (`--limit`, `--cursor`). |
| `annals export DIR` | Writes the Project's Documents to a directory as plain Markdown. `DIR` must be empty or absent unless `--force`; `--as-of SEQ` exports the Project as it was. |

## Writing

These open `$EDITOR` unless given the text another way.

| Command | What it does |
|---|---|
| `annals new doc\|adr` | Creates a Document. `--title`, `--slug`, `--tag` (repeatable), `--supersedes SLUG` (ADRs: the older ADR this one replaces), `--body-file FILE` (`-` for stdin; stdin is also read when it is not a terminal). Without `--title`, the first line of the text must be `# Title`. |
| `annals edit SLUG` | Revises a Document's body in `$EDITOR`. If someone else changed it meanwhile, your text is saved to a temporary file whose path is printed, so nothing you typed is lost. |
| `annals journal [TEXT…]` | Appends a Journal Entry to the current branch's Journal, or to `--journal TOPIC`. Text from the arguments, stdin, or `$EDITOR`. `--tag`; `--corrects ENTRY` points at the Entry this one corrects. |
| `annals adr status SLUG STATUS` | Moves an ADR to `accepted`, `rejected` or `deprecated`. An accepted ADR's body is frozen. Supersede an ADR with `new adr --supersedes`. |
| `annals repin SLUG` | Records that a Document still holds for the files it references, as a new Revision with an unchanged body. Not for Journal Entries. |
| `annals remove SLUG --reason TEXT` | Hides a Doc, a proposed ADR or a whole Journal, reversibly. |
| `annals restore SLUG` | Brings a removed Document back, by id or by the `kind/slug` it had. `--slug NEW` when its Slug has been taken since. |
| `annals erase SLUG --revision R` | **Destroys** one Revision's or Journal Entry's content, for good. `R` is the Revision id `annals history` lists. Asks first in a terminal; elsewhere it needs `--yes`. `--reason TEXT`. See [history and erasure](history-and-erasure.md). It exists only in the CLI, never as an MCP tool. |

## Stores

| Command | What it does |
|---|---|
| `annals store add [NAME]` | Sets up a Store, checks it and adds it to the User Config. Without `--project` or `--default` no Project uses it until `annals move --to NAME`. See [Stores and credentials](stores-and-credentials.md). |
| `annals store list` | The Stores and Project mappings in the User Config. |
| `annals store check [NAME]` | Fetches credentials and probes one Store, or all of them. |
| `annals store sweep [--store NAME] [--dry-run]` | Deletes what no Change Log needs, from every Project of a Store: Revisions that were never committed and are over 24 hours old, leftover staging files, and all but the latest three Checkpoints. It also runs by itself, at most once a day per Store. |
| `annals store upgrade [--store NAME]` | Reports a Store's layout version. Only layout 1 exists, so this changes nothing yet; a Store with a newer layout says to upgrade annals, and exits non-zero. Layouts change only through this command. |
| `annals move --to STORE [--remove-source]` | Moves the Project to another Store. See [moving and importing](moving-and-importing.md). |
| `annals import PATH… [--kind doc\|adr\|journal] [--remove] [--dry-run]` | Imports Markdown files as Documents. See [moving and importing](moving-and-importing.md). |
| `annals index status` | Where this machine's search Index is and how far it has come. |
| `annals index rebuild` | Empties the Index and builds it again from the Store. Deleting the Index is always safe. |

## Hidden commands

Not listed in `--help`, because they are for other programs:

- `annals hook pre-push|post-commit`: what the installed git hooks run. See [hooks](hooks.md).
- `annals credentials aws-profile|r2-token|wrangler|1password|keychain …`: prints `credential_process` JSON. See [Stores and credentials](stores-and-credentials.md).
