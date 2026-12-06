# One create-only Change Log per Project, and v1 requires create-only writes

Each Project has one Change Log of densely numbered entries, each written only if no entry with that number exists yet (`If-None-Match: *`, or a hard link on a local folder). A writer may create entry N only after replaying every entry before N and checking that its change is still valid: the base Revision is still current, the Slug is free, the ADR transition is allowed. Losing entry N to another writer means replaying it, checking again, and retrying at N+1, or rejecting the change if it no longer holds. Revision bodies are written first under unique keys; an entry naming them is the commit.

v1 therefore requires a Store that supports create-only writes, verified by a check when the Store is configured. Garage, and any provider whose check fails, is not supported in v1.

## Considered Options

- **A mutable head object guarded by `If-Match`**: needs compare-and-swap, which local folders lack, and runs into R2's limit of one write per second per key.
- **One Change Log stream per writer**: works without conditional writes, but every reader must merge streams, and two writers revising the same Document can't be detected at write time.
- **Separate Slug claim objects**: unnecessary once the totally ordered log checks every rule in one place.
