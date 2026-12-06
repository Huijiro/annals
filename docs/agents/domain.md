# Domain documentation

This repository uses a single context:

```text
CONTEXT.md
docs/adr/
```

Before planning or changing code, read the root `CONTEXT.md` and the relevant ADRs under `docs/adr/`. If either is missing, continue without warning; the `domain-modeling` skill creates them when a term or decision is ready to record.

Use the canonical terms from `CONTEXT.md` in issue titles, plans, tests and code. If a term you need is missing or ambiguous, use `domain-modeling` instead of inventing a synonym.

Raise conflicts with existing ADRs explicitly. Never silently replace a recorded decision.
