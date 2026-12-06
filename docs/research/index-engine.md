# Local Index engine for Rust

Research for [Local Index engine for the chosen runtime](https://github.com/Huijiro/mcp-docs/issues/9). Checked 2026-12-05.

## Recommendation

Use **`rusqlite` 0.43.0 with the `bundled` feature (SQLite 3.54.1) and FTS5**.

- FTS5 is already on in the bundled build. No extra feature or flag is needed.
- It added about 2.1 MiB to a test binary, the smallest of the candidates, with 18 crates in the dependency tree.
- Frontmatter filters are ordinary SQL, and the filters and the Index cursor can change in the same transaction as the full-text rows.
- Several processes can share one Index file, as long as the rules in [Several processes sharing one Index](#several-processes-sharing-one-index) are followed.
- The cost: it is a synchronous API (run it on `spawn_blocking` or a dedicated thread), and the build needs a C compiler for each target.

**tantivy** is the runner-up. It was clearly faster and has a better search toolkit, but it allows only one writer process at a time, has no joins or multi-statement transactions, and cost about 2.7 times the binary size increase. At tens of thousands of Documents, FTS5 is fast enough that this speed does not pay for the extra design work.

## Versions checked

| Crate | Version | Underlying engine |
|---|---|---|
| [`rusqlite`](https://crates.io/crates/rusqlite/0.43.0) / [`libsqlite3-sys`](https://crates.io/crates/libsqlite3-sys/0.40.0) | 0.43.0 / 0.40.0 (2026-11) | SQLite 3.54.1 |
| [`sqlx`](https://crates.io/crates/sqlx/0.9.1) / `sqlx-sqlite` | 0.9.1 (2026-11-18) | SQLite 3.54.1 through `libsqlite3-sys` 0.40.0 |
| [`tantivy`](https://crates.io/crates/tantivy/0.27.0) | 0.27.0 (2026-10-17) | Rust |
| [`libsql`](https://crates.io/crates/libsql/0.10.0) | 0.10.0 (2026-10-13) | libSQL 0.2.3, a fork of SQLite 3.47.0 |
| [`turso`](https://crates.io/crates/turso) (formerly Limbo) | 0.8.4 stable, 0.9.0-pre.8 | Rust rewrite of SQLite |

The old [`limbo`](https://crates.io/crates/limbo/0.0.22) crate stopped at 0.0.22; the project is now Turso.

## Comparison

| | rusqlite + FTS5 | sqlx + FTS5 | tantivy | libsql | turso |
|---|---|---|---|---|---|
| Full-text ranking | BM25 | BM25 (same FTS5) | BM25 | BM25 (FTS5) | BM25, experimental, built on tantivy |
| Structured filters | SQL | SQL | Term, range and boolean queries; no joins | SQL | SQL |
| FTS enabled by | `bundled` | `sqlite` or `sqlite-bundled` | built in | `core` (FTS5 compiled in) | `fts` default feature, plus a runtime opt-in |
| Binary size added | 2.1 MiB | 2.4 MiB | 5.7 MiB | 2.2 MiB | 20.0 MiB |
| Crates in tree (test program) | 18 | 96 | 119 | 45 | 238 |
| C code to compile | SQLite | SQLite | zstd (default features) | libSQL | `aegis`, `mimalloc` and others |
| Cross-builds (musl, Windows GNU, macOS) | all ok | all ok | all ok | all ok | Windows failed |
| Static musl | yes | yes | yes | yes | yes |
| tokio fit | sync | async facade over a thread per connection | sync | async API | async API |
| Processes sharing one Index | many readers, one writer at a time | same | many readers, one long-lived writer lock | as SQLite | second process refused by default |
| Maintenance | active | active | active | maintained; new features go to Turso | very active, pre-1.0 |
| Verdict | **use** | workable, no gain here | runner-up | no | not yet |

## Notes per candidate

### rusqlite with `bundled` and FTS5

- **FTS5 is enabled.** The `bundled` build compiles SQLite with `-DSQLITE_ENABLE_FTS5` ([`libsqlite3-sys` 0.40.0 `build.rs`](https://docs.rs/crate/libsqlite3-sys/0.40.0/source/build.rs)). A test binary reported `sqlite_compileoption_used('ENABLE_FTS5') = 1`. Extra compile flags can be passed through `LIBSQLITE3_FLAGS` ([rusqlite README](https://github.com/rusqlite/rusqlite/blob/v0.43.0/README.md)).
- **Search and ranking.** [FTS5](https://sqlite.org/fts5.html) has phrase, prefix, `NEAR` and column-filtered queries, `bm25()` with per-column weights, `highlight()` and `snippet()`, and the `unicode61`, `ascii`, `porter` and `trigram` tokenizers. `k1` and `b` are fixed at 1.2 and 0.75, and lower scores are better.
- **Filtering.** Keep Project, Kind, ADR status and tags in ordinary tables with B-tree indexes and join them to the FTS table on `rowid`. FTS5 columns can also be marked [`UNINDEXED`](https://sqlite.org/fts5.html#the_unindexed_column_option).
- **Query input.** The `MATCH` argument is a query language, and characters outside barewords must be quoted or the query is a syntax error ([FTS5 strings](https://sqlite.org/fts5.html#fts5_strings)). Text from an agent needs quoting or a clear error.
- **Size on disk.** An FTS5 table stores a copy of the text unless it is declared [external content or contentless](https://sqlite.org/fts5.html#external_content_and_contentless_tables). In the test Index (339 MB), 196 MB was stored text and 138 MB the full-text index.
- **tokio.** The API is synchronous and `Connection` is `Send` but not shareable between threads. Use `spawn_blocking`, a dedicated thread, or [`tokio-rusqlite` 0.10.0](https://crates.io/crates/tokio-rusqlite/0.10.0) or [`deadpool-sqlite` 0.15.0](https://crates.io/crates/deadpool-sqlite/0.15.0), both of which depend on `rusqlite` 0.43.
- **Maintenance.** Five releases from 0.39.0 (2026-03) to 0.43.0 (2026-11) ([crates.io](https://crates.io/crates/rusqlite/versions)); commits within days of this check ([repo](https://github.com/rusqlite/rusqlite)). Pre-1.0, so minor releases can break the API.

### sqlx with SQLite and FTS5

- Same engine and same FTS5. The `sqlite` and `sqlite-bundled` features turn on `libsqlite3-sys/bundled` ([`sqlx` 0.9.1 manifest](https://docs.rs/crate/sqlx/0.9.1/source/Cargo.toml.orig)).
- Async API, but each SQLite connection runs on its own dedicated thread behind channels ([`worker.rs`](https://docs.rs/crate/sqlx-sqlite/0.9.1/source/src/connection/worker.rs)). It is not async I/O.
- Needs care with defaults: `journal_mode` is not set unless asked, `busy_timeout` is 5 s ([`options/mod.rs`](https://docs.rs/crate/sqlx-sqlite/0.9.1/source/src/options/mod.rs)), and write transactions should be started with `begin_with("BEGIN IMMEDIATE")`.
- `libsqlite3-sys` is accepted as a range (`>=0.30.1, <0.41.0`), so the SQLite version depends on the lockfile ([crate docs](https://docs.rs/crate/sqlx-sqlite/0.9.1/source/src/lib.rs)). Pin it at 0.40.0 or later in the range.
- Its strengths (several database backends, compile-time checked queries, migrations) do little for a disposable local cache. A later Postgres Index adapter would be a separate adapter either way.
- Maintenance: 0.9.0 (2026-05) and 0.9.1 (2026-11), with active commits ([repo](https://github.com/launchbadge/sqlx)). MSRV 1.94.

### tantivy

- Full-text search library with BM25, phrase queries, a query parser, boosts, stemming for 17 Latin languages and third-party CJK tokenizers ([README](https://github.com/quickwit-oss/tantivy/blob/main/README.md)).
- Filtering works with untokenized `STRING` fields and boolean queries. Filter clauses add to the score unless wrapped in [`ConstScoreQuery`](https://docs.rs/tantivy/0.27.0/tantivy/query/struct.ConstScoreQuery.html) with score 0. There are no joins, and changing a Document means delete by term plus re-add.
- A commit can carry a string payload ([`PreparedCommit::set_payload`](https://docs.rs/tantivy/0.27.0/tantivy/indexer/struct.PreparedCommit.html)), which could hold the Change Log cursor atomically with the data.
- Synchronous API with its own indexing and merging threads; call it from `spawn_blocking`.
- Supports Linux, macOS and Windows ([README](https://github.com/quickwit-oss/tantivy/blob/main/README.md)). Not purely Rust with default features: `columnar-zstd-compression` builds `zstd-sys`.
- Maintenance: 0.25.0 (2025-08), 0.26.0 (2026-03), 0.27.0 (2026-10) ([crates.io](https://crates.io/crates/tantivy/versions)). 0.27.0 has many breaking API changes ([changelog](https://github.com/quickwit-oss/tantivy/blob/main/CHANGELOG.md)). The on-disk format is version 7 and reads back to version 4 ([`lib.rs`](https://docs.rs/crate/tantivy/0.27.0/source/src/lib.rs)).

### libsql

- A fork of SQLite with remote access and embedded replicas. With `default-features = false, features = ["core"]` it works as a local database, and FTS5 is compiled in ([`libsql-ffi` 0.10.0 `build.rs`](https://docs.rs/crate/libsql-ffi/0.10.0/source/build.rs)).
- It bundles **SQLite 3.47.0**, older than the fix for the [WAL-reset corruption bug](https://sqlite.org/wal.html#walresetbug) (fixed in 3.51.3), which affects exactly our case: several connections writing and checkpointing one WAL file. The open issue [Bundled SQLite core predates the 3.51.3 WAL-reset fix](https://github.com/tursodatabase/libsql/issues/2271) reports it, and the salt re-check present in 3.54.1's `walCheckpoint` is missing from the bundled 0.10.0 source.
- The README says libSQL is maintained but new features go to Turso ([README](https://github.com/tursodatabase/libsql/blob/main/README.md)).
- Nothing it adds is useful to a local derived cache.

### turso (formerly Limbo)

- A Rust rewrite of SQLite. It does **not** support FTS5; full-text search is a Turso-specific `CREATE INDEX … USING fts` built on tantivy, marked experimental ([manual](https://github.com/tursodatabase/turso/blob/v0.8.4/docs/manual.md#full-text-search-experimental), [COMPAT.md](https://github.com/tursodatabase/turso/blob/v0.8.4/COMPAT.md)). It also needs `experimental_index_method(true)`.
- **The latest stable release did not build** on stable Rust 1.100.1: `turso_core` 0.8.4 fails with a type error ([upstream issue](https://github.com/tursodatabase/turso/issues/12747), open). 0.9.0-pre.8 built.
- Multi-process access is listed as a limitation ([manual](https://github.com/tursodatabase/turso/blob/v0.8.4/docs/manual.md#limitations)). In a test on 0.9.0-pre.8 a second process was refused with `File is locked by another process`. It worked with `experimental_multiprocess_wal(true)`, which the manual calls not production ready.
- Pre-1.0 ([FAQ](https://github.com/tursodatabase/turso#faq)). Revisit after 1.0.

### Not shortlisted

[`seekstorm`](https://crates.io/crates/seekstorm) (5.3.0) is another Rust search library with a server. It was not evaluated.

## Build and cross-compilation

The test programs were cross-compiled from Linux with [`cargo-zigbuild`](https://github.com/rust-cross/cargo-zigbuild), using its `ghcr.io/rust-cross/cargo-zigbuild` image (digest `sha256:3abe26af…`, which carries a macOS 11.3 SDK) and Rust 1.100.1. This checks that each build succeeds; Windows and macOS binaries were not run.

| Target | rusqlite | sqlx | tantivy | libsql | turso 0.9.0-pre.8 |
|---|---|---|---|---|---|
| `x86_64-unknown-linux-musl` | ok | ok | ok | ok | ok |
| `aarch64-unknown-linux-musl` | ok | ok | ok | ok | ok |
| `x86_64-pc-windows-gnu` | ok | ok | ok | ok | **failed** |
| `x86_64-apple-darwin` | ok | ok | ok | ok | ok |
| `aarch64-apple-darwin` | ok | ok | ok | ok | ok |

- The turso Windows failure was in compiling the C allocator `mimalloc`, an optional default feature. It was not retried without it.
- The musl builds are statically linked. The x86_64 musl builds of the rusqlite and tantivy programs also ran, and the rusqlite one reported FTS5 enabled.
- None of the candidates needed per-target configuration with this toolchain. A plain `cargo build` for another target still needs a C cross-compiler for the SQLite candidates and, with default features, for tantivy's `zstd-sys`. Cross-compiling to macOS needs an Apple SDK, or build on a Mac.
- With the MSVC toolchain, the `bundled` build honours `crt-static` ([`build.rs`](https://docs.rs/crate/libsqlite3-sys/0.40.0/source/build.rs)), and the [rusqlite README](https://github.com/rusqlite/rusqlite/blob/v0.43.0/README.md) recommends `bundled` for Windows. Not tested here.

## Measurements

These are quick checks on one 12-thread Linux x86-64 machine with synthetic text, not a benchmark. Release builds used `lto = true`, `codegen-units = 1` and `strip = true`.

**Binary size**, `x86_64-unknown-linux-gnu`, a small tokio program that indexes and searches:

| Build | Bytes | Added over baseline |
|---|---|---|
| tokio only | 495,872 | |
| rusqlite `bundled` | 2,732,112 | 2.1 MiB |
| libsql `core` | 2,802,056 | 2.2 MiB |
| sqlx `sqlite-bundled` | 3,052,496 | 2.4 MiB |
| tantivy default | 6,429,264 | 5.7 MiB |
| turso 0.9.0-pre.8 default | 21,449,392 | 20.0 MiB |

**50,000 Documents** of about 500 words each. Top 20 results, warm cache, average of 20 runs:

| | rusqlite + FTS5 | tantivy |
|---|---|---|
| Full build, one commit | 8.7 s | 1.8 s |
| Index size | 339 MB (stores the text) | 63 MB (does not store the text) |
| One term | 1.2 ms | 0.06 ms |
| One term, four filters | 0.3 ms | 0.08 ms |
| Two common terms | 9.0 ms | 0.63 ms |
| Two common terms, four filters | 4.0 ms | 0.20 ms |

The sizes are not like for like, because only the FTS5 table kept the text. sqlx built the same 50,000 rows (without tags) in 9.6 s. Both engines are comfortably fast enough for this scale.

## Several processes sharing one Index

Each open agent session may start its own `mcp-docs serve`, so assume several processes on one Index.

### SQLite (recommended)

In [WAL mode](https://sqlite.org/wal.html), readers and the writer do not block each other, but there is **only one writer at a time**. Rules for mcp-docs:

1. **Open in WAL mode and set a busy timeout.** `rusqlite` sets 5 s by default ([`inner_connection.rs`](https://docs.rs/crate/rusqlite/0.43.0/source/src/inner_connection.rs)).
2. **Retry the open.** The busy timeout does not cover every case. In a test, 6 processes creating the same new database at once, repeated 100 times, gave `database is locked` in 11 of 600 opens. Retrying the whole open step for up to 5 s gave 0 of 600. See also [WAL and `SQLITE_BUSY`](https://sqlite.org/wal.html#sometimes_queries_return_sqlite_busy_in_wal_mode) and the note in [sqlx's options](https://docs.rs/crate/sqlx-sqlite/0.9.1/source/src/options/mod.rs).
3. **Start every sync with `BEGIN IMMEDIATE`.** A deferred transaction that reads and then writes can fail with `SQLITE_BUSY` [on upgrade](https://sqlite.org/lang_transaction.html), and the [busy handler may be skipped](https://sqlite.org/c3ref/busy_handler.html). Test with 6 processes, 200 read-then-write transactions each: `IMMEDIATE` committed 1200 of 1200; `DEFERRED` failed 1091 of 1200.
4. **Make sync idempotent.** Fetch Change Log entries from the Store outside the transaction. Inside it, re-read the cursor, skip entries another process already applied, apply the rest and move the cursor, then commit.
5. **Plan for long writes.** The full rebuild above (8.7 s) is longer than the 5 s timeout. Other processes can keep reading the old snapshot, but their syncs will get `SQLITE_BUSY`. Treat that as "someone else is syncing" and say the results may be behind, or rebuild in batches.
6. **Rebuild inside the database.** Do not delete or replace the file while other processes have it open; SQLite lists that as a [way to corrupt a database](https://sqlite.org/howtocorrupt.html#_unlinking_or_renaming_a_database_file_while_in_use). Drop and recreate tables in a transaction instead.
7. **Keep transactions short.** A reader that never ends stops checkpoints, and the WAL file [keeps growing](https://sqlite.org/wal.html#avoiding_excessively_large_wal_files).
8. **Local disk only.** WAL [does not work over a network filesystem](https://sqlite.org/wal.html).
9. **Stay on SQLite 3.51.3 or later** because of the [WAL-reset bug](https://sqlite.org/wal.html#walresetbug). `rusqlite` 0.43.0 bundles 3.54.1. A system SQLite could be older, which is another reason to use `bundled`.

### tantivy

- Only one `IndexWriter` may exist per directory, across processes, held through a lock file ([`directory_lock.rs`](https://docs.rs/crate/tantivy/0.27.0/source/src/directory/directory_lock.rs)). It does not wait: a second process got `LockBusy` at once. mcp-docs would need its own retry, leader election, or create-and-drop of a writer around each sync.
- With `MmapDirectory` the lock is an OS file lock ([`mmap_directory/mod.rs`](https://docs.rs/crate/tantivy/0.27.0/source/src/directory/mmap_directory/mod.rs)). After `kill -9` of the holder, a new writer acquired it even though the lock file remained. The source comment about removing a leftover file by hand does not apply here.
- Readers in other processes pick up commits. The reader polls `meta.json` every 500 ms ([`file_watcher.rs`](https://docs.rs/crate/tantivy/0.27.0/source/src/directory/mmap_directory/file_watcher.rs)), and a test reader saw another process's commits.

## Unverified

- Native builds on macOS and Windows, including the MSVC target. Nothing was run on either system.
- Running the Windows, macOS and aarch64 binaries.
- Locking and multi-process behaviour on macOS and Windows. All process tests ran on Linux.
- Search quality on real Markdown, tokenizer choice, and incremental update cost.
- Cold-cache and startup latency.

## Method

Facts about APIs and build flags come from the published crate sources and the linked SQLite pages. Sizes, timings and process behaviour come from throwaway programs, one per candidate, built with rustc 1.100.1. The programs are not committed.
