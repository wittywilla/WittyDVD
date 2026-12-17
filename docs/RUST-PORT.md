# Go to Rust port

WittyDVD 0.10 is Rust on module API 7. The Go engine (root `*.go`) and the player package (`wittydvdplayer/`) are
the crate `crates/witty-dvd`; the module (`api/`, `commands/`, `diagnose/`, `cli/`, `cmd/`) is the crate
`crates/wittydvd`. Each part's name-by-name and test-by-test mapping is in `docs/port-notes/`.

## Budgets

Low-end hardware is a first concern, so the engine's memory is counted by a test, not guessed.

| What | Limit | Measured | Test |
|---|---|---|---|
| Peak memory opening and ranking the stress disc (99 titles, 2941 program chains, commands that loop) | 48 MiB | 31 MiB | `crates/witty-dvd/tests/memory_budget.rs`: `stress_disc_memory_is_bounded` |
| Bytes allocated in all for the same | 160 MiB (Go: 192) | 104 MiB | the same |
| Time for the same | 120 s (a guard against quadratic work only) | 0.14 s release, 1.5 s debug | `rank_tests::stress_disc_is_bounded` |

The counting allocator is the `cap` crate (dev-dependency only), so the test needs no `unsafe` of its own. The
test is a binary of its own (`[[test]] memory_budget`), so no other test's allocations are counted.

## Decisions

| Decision | Why |
|---|---|
| Scrambled discs: the engine checks at open (sampled packs of the menus and the feature) and on every menu scan; the host checks every pack of every range a disc transcode reads (`wms-guard`'s guarded reader stops at the first scrambled pack with the fixed refusal and bounds-checks extents). In Go the module checked each title stream itself. | One guard where the bytes are read covers every module and app; nothing is decrypted anywhere. |
| The DVD session enforces the disc's locks unless `Prefs.ignore_locks` (seeking and pausing are reported for the player). | 0.9's server did it in its session layer; one place covers every app and the in-process player. |
| One crate for the engine and the player session (`witty-dvd`, `witty_dvd::player`); no helper program. | WittyMediaPlayer links it in-process (Decision 4 of the discs plan); the module mounts the same session through WittyDisc's `witty-disc-routes`. |
| The engine reads discs only through `witty_disc_fs::DiscFs`. | The same engine runs on a local path (player, CLI) and on the host's item files (module). |
