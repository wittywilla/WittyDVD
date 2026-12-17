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
