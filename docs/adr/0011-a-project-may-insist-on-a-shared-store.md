# A Project may insist on a shared Store

The Project Config takes one more key, `store = "required"`. With it, a checkout on a machine whose User Config names no Store for the Project fails with instructions, instead of falling back to the In-repo Store. Without it nothing changes.

ADR 0004 made the fallback silent so that trying annals takes no setup. For a repository whose memory is shared, that same fallback loses work: a new machine or a cloud agent writes to a `.annals/` folder that nobody else sees and that is deleted along with the checkout. Only the repository knows that its memory is shared, so the repository has to say so.

The key says *that* a Store is needed, never *which*. An address in a committed file is still ruled out, for the reasons in ADR 0004.

## Consequences

- An annals older than this refuses the key as unknown, which also stops it from falling back.
- `annals move` ignores the key when it looks for where the memory is now, so that memory already in an In-repo Store can still be brought along.
