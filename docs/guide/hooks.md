# Git hooks

annals can run from two git hooks. Both are installed by `annals setup`, which follows the way the repository already manages its hooks. Both are written so that **git is never held up**: a hook has about 3 seconds, and whatever goes wrong, it says so in one line and exits successfully. The only exception is the pre-push hook in `block` mode, when it has a real finding.

Output is at most 10 lines on stderr, worded so that an agent running `git push` can act on it.

| Hook | Default | What it does |
|---|---|---|
| `pre-push` | Offered by `setup`; `--yes` installs it | Reports Documents whose Repo References (links such as `repo:src/auth.ts`) point at files changed in the pushed commits and no longer match their Pin (the file's content when the Document was written). Fix with `annals repin SLUG` or by revising the Document. Warning only unless set to `block`. |
| `post-commit` | Opt-in: `setup --hooks post-commit` | Appends a Journal Entry for each commit (short hash, subject, change summary) to the current branch's Journal. A detached HEAD gets none. |

Both use only what is already on this machine. The pre-push hook reads the local Index and git, never the Store, so it needs no credentials and no network. The post-commit hook writes to the Store, using cached credentials only (environment variables still count); with none cached, it says so and skips the Entry. Neither runs the daily sweep.

If the machine has no Index for the Project yet, pre-push says so in one line instead of checking; `annals brief` builds it.

## Blocking a push

```sh
git config annals.prePush block      # this clone
```

or, for every repository, in the User Config (`~/.config/annals/config.toml`):

```toml
[hooks]
pre_push = "block"
```

The git setting wins over the User Config; `warn` is the default. The Project Config (`.annals.toml`) never holds this, because it names the Project and nothing else. A blocked push is skipped with `git push --no-verify`.

## How hooks are installed

`setup` looks at the repository and uses the first of:

1. **husky**: adds the hook to `.husky/`. It tells you to install the package dependencies if husky is not active in this clone yet.
2. **lefthook**: edits `lefthook.yml` (or `.yaml`, `.lefthook.yml`). Run `lefthook install` afterwards if its shims are not installed.
3. **pre-commit**: edits `.pre-commit-config.yaml`. Run `pre-commit install --hook-type pre-push` (or `post-commit`) afterwards if needed.
4. **`core.hooksPath`**: writes the hook in that directory. A shared directory outside the repository (set in a global git config) is never written to.
5. **`.git/hooks`**: otherwise, a hook there, shared by all the worktrees of the clone.

lefthook and pre-commit configs are edited as text between `# >>> annals <hook> >>>` and `# <<< annals <hook> <<<` markers and parsed again before being written; a shell hook gets a marked block at the top that passes git's input on. Re-running `setup` updates the block and does not duplicate it. If a file cannot be edited safely, `setup` says what to add by hand: make it run `annals hook <name>` with git's arguments and input.

Checked against the real tools on 2026-12-06 (husky 9.1.7 and 8.0.3, lefthook 2.3.1, pre-commit 4.7.0): each runs the installed hook, passes git's input on, and leaves its own hooks working. What to know:

- **lefthook** runs the other commands of a hook even when annals blocks a push, unless the hook sets `piped: true`.
- **pre-commit** hides what a passing hook says unless it is `verbose`, so the entry `setup` writes is. A hook it has not installed shims for does nothing, hence the `pre-commit install --hook-type …` follow-up.
- **husky 8**: a hook file `setup` creates does not source `husky.sh`, so `HUSKY=0` does not turn it off. husky 9 skips it as it should. Existing husky 8 files keep their `husky.sh` line above the block.

`setup` never commits. Hooks in `.git/hooks` are not committed anyway; changes to `.husky/`, `lefthook.yml` or `.pre-commit-config.yaml` are, and `setup` prints a suggested commit message for them.

## Skipping and removing

Skip a hook once with `git push --no-verify` or `git commit --no-verify`. To remove one, delete the marked block (or the file `setup` created); `annals setup --no-hooks` only leaves hooks alone and removes nothing.
