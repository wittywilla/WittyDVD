# WittyDVD: the Rust crates and module

WittyDVD is Rust on module API 7. The engine is the crate `crates/witty-dvd`: index files with their backups, the navigation virtual machine, menus and buttons, sub-pictures, the title ranking, the disc check, and the player session (`witty_dvd::player`). The module is the crate `crates/wittydvd`: its routes, a DVD's page, an administrator's names and choice of film, its settings, the disc session's routes, and the command-line tool.

## Budgets

The module runs well on low-end hardware without giving up anything it does. Idle is about zero: the host
starts it on demand and it holds nothing between requests. The busy figures below are alarms, counted by a
test rather than guessed: a feature that needs more raises its limit, with the reason, and is never cut to fit.
Binary size is not a limit. Release builds are made for speed (`opt-level = 3`, LTO, one codegen unit).

| What | Limit | Measured | Test |
|---|---|---|---|
| Peak memory opening and ranking the stress disc (99 titles, 2941 program chains, commands that loop) | 48 MiB | 31 MiB | `crates/witty-dvd/tests/memory_budget.rs`: `stress_disc_memory_is_bounded` |
| Bytes allocated in all for the same | 160 MiB | 104 MiB | the same |
| Time for the same | 120 s (a guard against quadratic work only) | 0.14 s release, 1.5 s debug | `rank_tests::stress_disc_is_bounded` |
| Index file reads to open a disc | 4 (each IFO and BUP once) | 4; stress disc 30: open 76-107 ms, of it VTS parse 35-49 ms and cross-check 23-25 ms; open time grows with the chains, not faster (release, a busy PC) | `speed_tests::open_and_rank_cost`, `open_phases` |
| Rankings per player open (stress disc) | 1 | 1 (was 2: the protection check ranked again with `Disc::main_title`, cloning the disc): 330 ms, was about 480 ms (the second ranking cost 149 ms; release) | `speed_tests::session_open_cost` |
| Seeking a title, 8 seeks in a film of 5000 VOBUs (uneven bit rate) | 22 reads, 22 sectors (pinned) | was 50 reads, 1550 sectors, landing up to 12 s early; now one NAV pack a step, landing at most 1.1 s early; 4-13 us a seek, was 113-238 us (release) | `speed_tests::seek_cost` |
| Seeking in cells that are one VOBU each, 3 seeks | 3 sectors (pinned) | was 352 reads, 11005 sectors (3-80 ms); now 1 sector each (4-7 us) | `speed_tests::seek_cost_one_vobu_cells` |
| Host calls (`readScanFile`) to claim or refuse an image | pinned per kind | plain DVD images 3-5 (unchanged); raw `.bin` with a DVD 8 (was 13); raw `.bin` of data 8 (was 13); noise `.iso` 9 (was 11); data `.iso` 3 (was 11); cue sheets 6 (unchanged). Bytes for a raw `.bin` 262144 (was 549968) | `wittydvd` `speed_tests::scan_reads_per_image` |
| Host calls (`readItemFile`) to open and rank an image item | 3 + 5 simple, 13 + 5 stress (pinned) | unchanged | `wittydvd` `speed_tests::open_reads_per_item` |

The counting allocator is the `cap` crate (dev-dependency only), so the test needs no `unsafe` of its own. The
test is a binary of its own (`[[test]] memory_budget`), so no other test's allocations are counted.


## Gaps left for others

- **Raw and compressed images don't play yet** (`.bin` of 2352-byte sectors, `.chd`, and sheets to such files). The route
  that serves their sectors to the host is written and switched off (`crates/wittydvd/src/image_route.rs`): it waits for
  the SDK's `transcode` to take `media.route`. Its head says how to switch it on.
- **`api.json` has no per-route time or body limit**; body limits are enforced in the handlers.


## Windows handoff

Nothing here is Windows-specific: no `unsafe`, no platform APIs, files read through `witty-disc-fs`. What to check on
the Windows PC (`ssh windows-pc`, repositories in `D:\WittyDev\Github`):

1. Clone `wittywilla/WittyDVD`, branch `testing`, into `D:\WittyDev\Github\WittyDVD`; Rust 1.100.1 (MSVC); the `witty` tool:
   `cargo install --locked --git https://github.com/wittywilla/WittyMediaSDK --branch testing witty-cli`.
2. Set `CARGO_TARGET_DIR` to a folder on D:, and `TMP` to a folder on an NTFS volume: the synthetic discs are
   sparse files, and NTFS only keeps them small when the file is marked sparse, so a test run may write a few GB.
   Watch the space the first time.
3. Run `cargo test --all-features`, `witty check --strict` and `witty test`. CI runs the same on `windows-latest`.
4. Things to look at by hand: a disc image path with a drive letter and backslashes (`wittydvd info D:\discs\x.iso`);
   a `VIDEO_TS` folder on a network drive (the engine reads it like any folder; the host's `files.read` decides if it
   may); `wittydvd render` writing into a folder with spaces.
5. The real-disc tests (`real_disc`, `real_disc_subtitles`) need `WMS_TEST_ISO` pointing at the tester's own image;
   never commit or publish it.
