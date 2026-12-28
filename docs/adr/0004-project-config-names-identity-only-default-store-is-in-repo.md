# The Project Config names identity only, and the default Store lives in the repo

The committed Project Config holds only the Project id. Which Store a Project uses, endpoints and credentials all live in the never-committed User Config. Committed Store addresses could send one clone's writes into another person's data, and changing them would need a follow-up commit, which is the chore annals exists to remove.

With no configuration at all, the Store is an In-repo Store at `.annals/` in the main worktree, found with `git rev-parse --git-common-dir`. Every worktree therefore shares one Store, and with it one Journal per branch. The folder ignores itself with a `.gitignore` containing `*`.

## Consequences

- `git clean -fdx` deletes the In-repo Store. This is documented, and annals warns when a Store this machine has used before has disappeared. It notes the Store ID per Project and Store URL under `~/.cache/annals/seen/`. The URL is part of the key because two clones share a Project but not an In-repo Store.
- A Project can opt out of the In-repo Store (ADR 0011).
- Resolving the Project never fails for an In-repo Store: the order is Project Config, then normalised remote, then directory name. A shared Store fails loudly when nothing resolves.

## Considered Options

- **`.git/annals/`**: safe from `git clean` and shared by worktrees automatically, but hidden. Visibility was preferred.
- **A folder in the user data directory**: shared across repos on one machine, but not the drop-into-a-project-folder experience asked for.
