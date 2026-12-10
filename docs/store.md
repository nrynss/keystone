# Store manager

`keystone::store::StoreManager` keeps one `.rl` file per student under a data directory and an
LRU cache of open databases, so a server can answer requests for many students.

```rust
let m = StoreManager::new("data", 64, StoreConfig::default())?;
m.with_connection("ann", |conn| { conn.query("...")?; Ok(()) })?;   // one request
let store = m.store("ann")?;          // Arc<Store>; Store::connect() gives a Connection
m.shutdown()?;                        // checkpoint everything, refuse new opens
```

## Student ids

`<data_dir>/<id>.rl`. An id is 1 to 64 characters of `a-z`, `0-9`, `-`, `_`, starting with a
letter or digit. No dots, separators, spaces, NULs or uppercase, so there is no path traversal,
no hidden file, and no collision on a case-insensitive filesystem. Anything else is
`Error::BadStudentId`, and nothing touches the disk. The HTTP transport maps its own student
identity onto this format (`mcp::http::store_id`: the identity itself when it already is a safe
id, else a slug plus a 64-bit SHA-256 suffix; `docs/mcp.md`, "Identity to store id").

## Open and create

A missing student is created with `schema::open` and the manager's `StoreConfig`; an existing
file is opened and the schema re-applied and version-checked (`Error::SchemaVersion` on a
mismatch). An existing store keeps its own timezone and embedding contract.

`StoreManager::store_in_zone(id, Some(tz))` is `store` with the manager's config but the IANA zone
`tz` for a store it creates (checked first: `Error::BadTimezone`, nothing created). The HTTP
transport uses it so a new student's store gets the zone from their URL. `schema::check_timezone`
is the same check creation makes (jiff and Relate, exact case), run on a `:memory:` database.

Creation is all or nothing: if `schema::open` fails on a path that did not exist before (a zone
Relate refuses, say), the manager removes the file it began (and anything named after it) while
it still holds the slot lock, so no half-made store is left for a later open to complete.

Read-only callers (such as the dashboard) use `StoreManager::existing_store` instead of `store`:
it returns `Ok(None)` without creating a file or evicting cached stores when no regular `.rl`
file exists (directories and symlinks are ignored, matching `StoreManager::students()`). Relate's
`Database::open` has no open-without-create flag, so a file deleted in the microsecond between the
lock-held `symlink_metadata` check and `Database::open` would still create a fresh empty store.

## Concurrency

- A `Store` is shared by `Arc` and holds the `Database` (`Send + Sync`). Each thread calls
  `Store::connect()` for its own `Connection`; connections are never shared.
- One global mutex guards only the id-to-slot map and the LRU order, and is never held while a
  store is opened, queried or closed. Each slot has its own mutex, held only while that store is
  opened or closed. Same student on several threads: opened once, shared. Different students:
  fully parallel.
- Eviction drops the cache's reference only for a store nobody else holds, after
  `checkpoint_if_pending()`; closing happens when the `Database` drops, which releases the file
  lock. A store a request is still using is skipped, so the cache can run over capacity
  temporarily (soft cap). Otherwise a second `Database` on the same file would fail on the
  writer's whole-file lock.
- `shutdown()` (also run on drop) checkpoints every cached store and empties the cache.

Relate has no explicit close call: a `Database` closes when its last owner drops, and
`checkpoint_if_pending` is the close-shaped checkpoint that writes nothing if nothing is pending.

## Measured cost

Release build, one machine: creating a new store (open plus schema) about 3 ms, opening an
existing store about 2 ms, a cache hit about 190 ns, `Store::connect()` well under a microsecond
(`open_and_access_cost` in `tests/it/store.rs`). A debug build is about 40 times slower on the open.

## Details added after review

- `Store::connect()` returns a `StoreConn` guard that derefs to `Connection` and holds the
  `Arc<Store>` (the connection drops first). A live connection therefore pins its store: it can't
  be evicted, so the file lock is never released under a running connection. The raw connect is
  private.
- Ids that are Windows device names (`con`, `prn`, `aux`, `nul`, `com1`-`com9`, `lpt1`-`lpt9`) are
  refused, since `con.rl` still names a device there.
- Eviction only picks idle stores (it `try_lock`s each candidate), and an empty slot is removed
  from the map only if it is still empty and unshared when checked under the global lock. A failed
  open leaves no slot. A checkpoint error on eviction is logged with `tracing::warn!` (student id
  and error) and eviction goes on; the WAL replays on the next open.

## Known costs (for T5.1)

- Eviction (checkpoint plus close) runs on the thread whose request caused it, so that request
  pays the checkpoint latency.
- Every cache miss that is over capacity sorts the slots by last use, O(n log n) in the number of
  cached slots under the global lock. Fine for a few hundred; revisit for thousands.
