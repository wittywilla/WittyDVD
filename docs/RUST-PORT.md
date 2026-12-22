# Go to Rust port

WittyDVD 0.10 is Rust on module API 7. The Go engine (root `*.go`) and the player package (`wittydvdplayer/`) are
the crate `crates/witty-dvd`; the module (`api/`, `commands/`, `diagnose/`, `cli/`, `cmd/`) is the crate
`crates/wittydvd`. Each part's name-by-name and test-by-test mapping is in `docs/port-notes/`.

## Budgets

The module runs well on low-end hardware without giving up anything it does. Idle is about zero: the host
starts it on demand and it holds nothing between requests. The busy figures below are alarms, counted by a
test rather than guessed: a feature that needs more raises its limit, with the reason, and is never cut to fit.
Binary size is not a limit. Release builds are made for speed (`opt-level = 3`, LTO, one codegen unit).

| What | Limit | Measured | Test |
|---|---|---|---|
| Peak memory opening and ranking the stress disc (99 titles, 2941 program chains, commands that loop) | 48 MiB | 31 MiB | `crates/witty-dvd/tests/memory_budget.rs`: `stress_disc_memory_is_bounded` |
| Bytes allocated in all for the same | 160 MiB (Go: 192) | 104 MiB | the same |
| Time for the same | 120 s (a guard against quadratic work only) | 0.14 s release, 1.5 s debug | `rank_tests::stress_disc_is_bounded` |
| Index file reads to open a disc | 4 (each IFO and BUP once) | 4; stress disc 30: open 76-107 ms, of it VTS parse 35-49 ms and cross-check 23-25 ms; open time grows with the chains, not faster (release, a busy PC) | `speed_tests::open_and_rank_cost`, `open_phases` |
| Rankings per player open (stress disc) | 1 | 1 (was 2: the protection check ranked again with `Disc::main_title`, cloning the disc): 330 ms, was about 480 ms (the second ranking cost 149 ms; release) | `speed_tests::session_open_cost` |
| Seeking a title, 8 seeks in a film of 5000 VOBUs (uneven bit rate) | 22 reads, 22 sectors (pinned) | was 50 reads, 1550 sectors, landing up to 12 s early; now one NAV pack a step, landing at most 1.1 s early; 4-13 us a seek, was 113-238 us (release) | `speed_tests::seek_cost` |
| Seeking in cells that are one VOBU each, 3 seeks | 3 sectors (pinned) | was 352 reads, 11005 sectors (3-80 ms); now 1 sector each (4-7 us) | `speed_tests::seek_cost_one_vobu_cells` |
| Host calls (`readScanFile`) to claim or refuse an image | pinned per kind | plain DVD images 3-5 (unchanged); raw `.bin` with a DVD 8 (was 13); raw `.bin` of data 8 (was 13); noise `.iso` 9 (was 11); data `.iso` 3 (was 11); cue sheets 6 (unchanged). Bytes for a raw `.bin` 262144 (was 549968) | `wittydvd` `speed_tests::scan_reads_per_image` |
| Host calls (`readItemFile`) to open and rank an image item | 3 + 5 simple, 13 + 5 stress (pinned) | unchanged | `wittydvd` `speed_tests::open_reads_per_item` |

The counting allocator is the `cap` crate (dev-dependency only), so the test needs no `unsafe` of its own. The
test is a binary of its own (`[[test]] memory_budget`), so no other test's allocations are counted.

## Limits, and why each is there

Every limit left guards against a damaged or hostile disc, or keeps one request's memory small. None is there because
0.9 had it.

- **Index files** (`ifo.rs`): at most 16 MiB an index file, 1024 commands a chain, 8192 chains a table, 255 cells a
  chain (the format's own), 99 title sets (the format's own), 2048 chapter entries and time-map entries, 32768 cell
  addresses, 2^20 VOBU rows, 32768 chains and 400000 cells a disc, 99:59:59 a time. A forged table can claim anything;
  these are above any pressed disc and stop a table from making the engine allocate without end.
- **Running a disc's program** (`vm.rs`, `nav.rs`, `reach.rs`, `heuristics.rs`, `analyze_open.rs`, `paths.rs`,
  `interleave.rs`): 10000 commands a run, 1000 navigator hops, the analysis's fuel (1000000 commands and hops) and work
  (20000000), reach work 4000000, 200 follow steps, 256 button hops a press and 8192 in all, 512 button cells, 4096
  cells and 512 chains a title, 200000 interleave hops. Discs loop on purpose (games, decoys); these end a loop that
  never ends, with plenty above what a real menu or film uses.
- **Reading** (`open.rs`): 2 retries and a bad run of 32 sectors before padding, 32768 sectors a read. A scratched
  disc must not hang a request.
- **The disc check** (`diagnose.rs`): 300 screens, 400 cells to settle, 3 crashes and 10 minutes a crawl; the report's
  lists of files and cells show 40 to 50 lines with a count of the rest. A menu can make screens without end, and a
  forged disc can list hundreds of thousands of cells.
- **A session's pictures** (`player/pictures.rs`, `subtitles.rs`): 3000 subtitle pictures kept, 600 s of subtitles a
  call, 4096 px a side, 96 cells' subtitles cached. They keep a viewer's memory small; a longer film just reads on.
- **The module** (`wittydvd`): 4 KiB request bodies, 200-character names, 64 files a claim, 1 MiB a ranged read, 32
  analyses kept, 200 items a page of the library. A request can't make the module hold much.

## Decisions

| Decision | Why |
|---|---|
| Titles of the same length are compared side by side (`clone`, `cloneOriginal`, `menuAmongClones`, flag `clone`): of three or more, the one that plays only cells most of them share is the film, the others are copies with parts swapped out (−25), decoys only with a second sign (scrambled or backward steps, overlap, out-of-range, unlisted, hollow, repeated or zero-length cells, spam), otherwise another cut that stays in the guide; the menu's Play button or first play leading to one of them adds 15; with no original and no menu, the ranking warns that only the menu can tell. When every other title is a decoy or another cut, the pick's summary names the best of them as the runner-up (the confidence still counts real contenders only). The module's Why shows, under the film, the reason in full and "Next best: Title N" when the pick isn't high or the runner-up is under 15 points behind (`Rank.reason`, `runnerUp`, `margin`; a plain list row of `wittydvd.why`). No Go-parity case changed its pick. | Beyond Go: twelve titles that all last as long as the film and play forwards, each the film with a cell swapped, tied in Go and went to the lowest number. A vote over cells, one voice per distinct cell sequence, tells the original from its copies and stays bounded (twice the group's cells from the comparison budget). A clean copy is not hidden, because the same pattern is a real disc's per-language variants (`credit_variants_stay_visible`). The full reason is shown where the first sentence isn't enough, with the same shared list row on every platform. New test-kit discs: `clone_decoys`, `scrambled_decoys`, `overlapping_decoys`, `lookalike_titles`, `credit_variants`. |
| `dvdStart` (menu or title) is WittyDVD's setting and goes into each DVD's play route as `mode=title`; a disc's own "Disc settings" choice comes first, and a new `dvdStart` sets every DVD's route again (`settings.changed`). | 0.9 kept it as a server setting; the route is how the host and every app start a disc, so the setting has to reach it. |
| `insertFx` (on by default) is WittyDVD's setting for the insert animation: off, it goes into each DVD's play route and every section's play address as `fx=off`; a disc's own choice comes first, and a change sets every route again, as `dvdStart` does. | 0.9's Discs setup step saved a server-wide `insertFx`; in 0.10 only the per-disc choice was left, so the server-wide one had gone missing. |
| The Discs setup step (WEB-623) is WittyDVD's `extends.setup` step `discs`, a dialog view (`views/disc-setup`) that saves `dvdStart` and `insertFx` through two admin routes (`discSetupDialog`, `discSetupSave`) and closes; the host counts the step done or put off. It is "DVDs", not "DVDs and Blu-rays": WittyBluray has settings of its own. Its own files are kept in git; it takes the disc dialogs' `style.css`, `dialog.js` and `witty.js` from the WittyDisc pin at build time, so all three dialogs look alike. | A view, because no screen component edits a module's settings; the module's routes, because a view's `witty.settings` is only the person's own. |
| Disc images (LIB-022): the scan sends WittyDVD every `.iso`, `.img`, `.bin`, `.nrg`, `.chd` and sheet (`.cue`, `.ccd`, `.toc`, `.mds`) in a library of films, shows, anime, videos or discs (`extends.scan.identify`, `extensions`), and WittyDVD claims one as `dvd-iso` only when a DVD (`VIDEO_TS/VIDEO_TS.IFO`) is inside: in a plain image of 2048-byte sectors, or in a CD-style image's data track, which WittyDisc's `witty-disc-image` unwraps (`Disc::user_data`). Every file is read by range through `witty-disc-image`'s `RangeFs`: in the scan over the Host API's `readScanFile`, which also serves the files beside a sheet (`identify.rs`, `reader::ScanFiles`); in the player over the item's own files (`images::Files`). A Blu-ray, audio or data image isn't claimed. | A claim by name alone would make Blu-ray, audio and data images into broken DVDs. The scan and the player open an image the same way (`images::open_dvd`), so whatever the scan claims plays. A `.mdf` is read through its `.mds`, not alone. `tests::a_dvd_image_is_claimed_and_nothing_else_is`, `a_dvd_in_a_raw_sector_image_is_claimed_and_plays`, `a_dvd_behind_a_cue_sheet_is_claimed_and_plays`, `the_scan_claims_dvd_images_it_reads_on_the_host` (the module runs as the made-up host's process; a cue's data file is placed beside it). |
| Disc checks wait in WittyDisc's shared `witty_disc_check::Line`: one at a time, up to 8 waiting (Go's numbers); the ninth is told to try again (429). Go's "rest while someone watches" is `Line::set_busy`: the line is the `Rest` the check and the damage scan are given, and a busy host makes them wait as long as each read took, at most 5 seconds. It is called from the host's activity (witty 1592897): `getActivity` as the module starts, then each `activity.changed`; busy is one or more play sessions. A host that can't answer at start leaves checks at full speed until the next change. | One line for every disc module, tested once. A check runs only when an administrator asks, and one at a time keeps a small computer's disk free enough. |
| The damage scan is WittyDisc's shared `witty_disc_check::scan_damage`. It reads a local image as one file, as Go did, and otherwise reads file by file through the host. Read that way, an incomplete image shows as files that run past the end. WittyDVD brings only its `Vob` hook: each sector of a `*.VOB` file must start with the pack start code. | `DiscFs` has no whole-image read; the per-file path still finds unreadable sectors, empty stretches and broken framing. The scan, its findings and its tests are the same for every kind of disc; only what a sector of video looks like is the disc's own. |
| The seam check is a test tool in `witty-dvd`'s testkit. It encodes the engine's own cell plan with FFmpeg and measures it. Go's cases about its own HLS session (restarts, seeks, copy mode) are not ported. | In Rust the host's transcoder makes the stream, so those cases belong to the host's tests. |
| A seek (`Session::locate`) finds the VOBU from the VOBU address map: it bisects the map's VOBU starts inside the cell, interpolating on the start times (PCI `vobu_s_ptm`) of the NAV packs it reads, one sector a step, halving when the guesses keep falling on one side. A map that doesn't start at the cell, or names a sector that isn't a NAV pack, leaves the seek to the search by reading (32-sector chunks), as before. | Every map row is a VOBU start, so reading one sector a step is enough, and the search can go down to the VOBU itself instead of stopping at a 64-sector window: 70 times fewer sectors on a real-sized film, and a landing within the second asked for. On a drive each read is a seek. |
| The protection check samples the title the opened disc's ranking (`Opened::analyze`, kept) puts first. | It ranked the disc a second time with no options (`Disc::main_title`, which clones the disc), a third of a player's open on the stress disc; the opened ranking is the one the player plays from. Rankings themselves are unchanged. |
| `images::open_dvd` reads through `images::Blocks`: every small read as an aligned 64 KiB block, the latest 16 (1 MiB) of any file kept. A plain image whose file system reads whole but holds no DVD isn't looked at again as a CD-style image; a `.bin` that starts with a raw sector's sync pattern skips the look for a plain file system. | Each `readScanFile` is a round trip and a library has thousands of images: the second look re-read what the first had, and a plain image's data track is its own sectors. An `.iso`/`.img` isn't checked for sync, since its file systems don't need its first block. |
| The testkit can cut cells into VOBUs with start times (`FxVts::vobu_sectors`, disc `many_vobus`), and `speed_tests` (engine and module) count reads and sectors and pin them. | A seek can only be measured on a disc whose VOBUs are a real disc's; pinned counts can't grow unnoticed. |
| `build.rs` watches the files it writes. | A fresh checkout that keeps an old target folder (`git clean`, a CI cache) would otherwise lack `views/` and `disc.playback.json`. |
| WittyDVD offers `disc.playback` 1.2 (WittyTV's disc channels and clip previews; WittyTV asks for ^1.2.0): `playback()` answers `titles`, `stream` (with `from`, `to` and `preview`) and `media`, scenes carry their end and picture, `witty.json` declares it, and the build writes its contract. A stream's `max_height` goes to the host's transcode request as `maxHeight`; its `length` waits for the request to take one, so until then a cut ends when the host stops the idle stream. | 0.9 had it, and it shares the routes' config, so its rules (protection, parental limits) are the player's. |
| DVD items get their play route from the scan's `describe` hook: for `dvd-iso` and `dvd-folder`, it calls `setPlayRoute` with `/play/disc/wittydvd/{item}` and answers an empty description. The host still identifies the files. A refusal means another module owns the link; it is not an error. | The server's own cards, rows and item pages then open the disc player (DSC-026). Agreed with rust-discs; core counts `describe` as identifying (RS5b): a describer may set a route when none is set or it set the current one. The libraries scanned (`movies`, `shows`, `anime`, `videos`, `discs`) match WittyBluray's. |
| Names of titles and chapters come from WittyDisc's shared store (`StoredLabels::shared()`, written by its "Name titles and scenes" dialog). WittyDVD's own labels route and store are gone, with no migration; agreed with rust-discs. The dialogs' web apps are written into `views/` by `crates/wittydvd/build.rs`, and `views/` is not kept in git. | One place for names, shared by every disc module. "No backwards compatibility" means there is nothing to migrate. A build script puts the files on disk before every `witty check` and `witty pack`, locally and in CI. |
| A play address takes only `fx` from the disc's own settings (WittyDisc's per-disc dialog). Each row keeps its own `mode`: the film, a chapter or a menu. | A row says what it plays. The disc's start mode belongs to Play on a card, which the server builds. |
| Every row that plays goes to the module's disc player, `/play/disc/wittydvd/{item}?mode=…`, and carries it as `playRoute` (DSC-026). The film's row adds `&t=<seconds>` when the source is asked with a resume point `t`. The host's `Item` has no resume point, so the module can't find one itself. | The host turns a play on a card into going to `playRoute`. That way every app opens the same disc player instead of its own file player. |
| Scrambled discs: the engine checks at open (sampled packs of the menus and the feature) and on every menu scan; the host checks every pack of every range a disc transcode reads (`wms-guard`'s guarded reader stops at the first scrambled pack with the fixed refusal and bounds-checks extents). In Go the module checked each title stream itself. | One guard where the bytes are read covers every module and app; nothing is decrypted anywhere. |
| The DVD session enforces the disc's locks unless `Prefs.ignore_locks` (seeking and pausing are reported for the player). | 0.9's server did it in its session layer; one place covers every app and the in-process player. |
| One crate for the engine and the player session (`witty-dvd`, `witty_dvd::player`); no helper program. | WittyMediaPlayer links it in-process (Decision 4 of the discs plan); the module mounts the same session through WittyDisc's `witty-disc-routes`. |
| The engine reads discs only through `witty_disc_fs::DiscFs`. | The same engine runs on a local path (player, CLI) and on the host's item files (module). |
| A disc page's commands are `wittydvd:choose`, `wittydvd:clearChoice` and `wittydvd:rank`, with no `call`: the server strips `wittydvd:` and calls `uiCommand`, which `commands.rs` answers with an SDUI Answer, `{"refresh": true}` when done and `errors.ttn` for a title the form got wrong. A Problem is only a failure (403, no item, an unreadable disc, WM4001 for a command it doesn't have). The routes (`chooseFilm`, `clearChoice`, `rankDisc`) stay for the web dialogs and apps that call them. | witty 3c0665c: a module's command is `<module>:<op>`, which tells it from the server's own, and an app gets the same Answer from every command. |
| The engine is checked against a real libdvdread and libdvdnav (`crates/libdvd-check`, tests only): the title table, every title set's chapter table, program chains, programs and cells, and libdvdnav's titles, chapters, angles, chapter times and where playing a chapter starts, on the test kit's discs as folders and as UDF/ISO images. The libraries are loaded at run time by path; nothing links them and the module never loads them. Without them a test says so and passes, unless `WITTY_LIBDVD_REQUIRED` is set (the build PC sets it). | The owner: use real open-source projects where they exist, not stand-ins. It mirrors WittyBluray's libbluray check. The two libraries are the reference DVD readers. |
| Where the cross-check runs: on a native Linux machine with the distribution's libdvdread 7.1.1 and libdvdnav 7.0.0 (Fedora; before, Ubuntu's 6.1.3 and 6.1.1 under WSL), with no libdvdcss installed, nearby or loaded. Version 7 regrouped `ifo_handle_t` into a union for audio and recording discs, but its first fifteen pointers, the only ones read, kept their places, and its bitfields moved from `unsigned int` to `unsigned char` in the same packed bytes; both versions pass with every difference below unchanged. | The cross-check pins differences, not a library version. Whichever release a distribution ships has to hold the same findings. |
| What the cross-check found, and how it is held: libdvdread needs a VMG's VTS_ATRT (the test kit's discs now carry one); libdvdnav 6.1.1 crashes starting a disc with neither a first-play chain nor a disc menu (each disc there starts its first title, as pressed discs do); libdvdnav's title length counts only the first cell of the last chapter (`dvdnav_describe_title_chapters`), so where it differs it must be short by exactly that; libdvdnav obeys a title's guard where the engine enters a title asked for by number; the engine stops on the 99-decoy disc's junk titles, so those have no start to compare. Each disc reads in a child process, so a crash names the disc and step. | Each is a real difference between the libraries and the engine, written down where it is checked, so a new one fails the test. |
| The host's library-wide `disc` check reads every DVD in the library, page by page (200 items a call), one disc at a time. | It had stopped at 20 DVDs to keep the check short; the owner's rule is that no feature is cut to fit a budget. One disc at a time keeps memory to one disc's. |
| Rust first, not Go: no 0.9 data, caches, settings or helper shapes are read or kept. Removed: `witty_dvd::wire` (the 0.9 helper's message shapes and their tests, about 1,600 lines; nothing used them), `go_hex`, `go_duration` (now `limit_words`: "2 min 30 s"), the Go `%q` and `fmt.Sprint` printers of the command-line tool (Rust's `{:?}` and `{}`), and the Go text for a missing file. The no-network test moved to `engine_tests.rs`. | The owner: 0.10 is a new chapter, built the most efficient Rust way, with no backwards compatibility. |
| Display caps removed: a guide lists every other title, episode, version, note and repair (they were cut at 24, 64, 16, 8 and 12), and the disc check lists every title and every ranked candidate (cut at 40 and 8) and every distinct menu dead end (cut at 50). | They cut what a viewer or administrator sees, not what a hostile disc can do: a disc has at most 99 titles, and the index limits bound the rest. |
| That crate alone allows `unsafe` (denied there, allowed in its `src/lib.rs`); the workspace still forbids it. libdvdread's tables are read by their offsets in the packed layout its headers declare for GCC and Clang, so on an MSVC build only libdvdnav's functions would be compared. The check runs on Linux (Ubuntu's libdvdread 6.1.3 and libdvdnav 6.1.1); vcpkg's libdvdread is never used, since it brings in a libdvdcss whatever its features. A Windows check, if ever wanted, builds libdvdread from source in CI with libdvdcss off and names it in `WITTY_LIBDVDREAD`. | Calling C needs `unsafe`; keeping it in one test crate keeps the engine and module free of it. An unpacked build lays the structs out otherwise. |
| Nothing is bundled: the Rust engine reads and plays DVDs by itself, and libdvdread and libdvdnav serve only the test cross-check. CI's `clean-install` workflow unpacks each platform's package as a server installs it and, on a bare Debian container and fresh macOS and Windows runners, has the installed program play a test image's film (`wittydvd play`: a disc session starts the engine's pick and its stream is read). | The owner: users never install anything separately. With no library used at run time there is nothing to ship, and the job shows it. |
| No libdvdcss in any form: the check refuses to run where one sits beside libdvdread or where the system loader looks (libdvdread would open it by itself), fails when one is loaded in its process after libdvdread or libdvdnav is (a build that depends on it; vcpkg's ports are never used, as they bring one in even as `[core]`), and libdvdread itself reports "Encrypted DVD support unavailable", and its discs are the test kit's own, unscrambled. The clean-install job fails when a file named like a decryption library or key file (`dvdcss`, `aacs`, `bdplus`, `keydb`) is in a package. | The project's policy (README, NOTICE, QUIRKS): nothing here decrypts anything. |
| Sub-pictures (subtitles, menu overlays, button highlights) are drawn at the size they are seen, in square pixels with the display aspect (`crates/witty-dvd/src/scale.rs`): the 2-bit bitmap goes through xBR 2x (the `xbr` crate; twice above 2.5x, as for 4K), only in tiles that draw something, then a tent resample on premultiplied alpha (`fast_image_resize`) to the output size; fully clear pixels stay all zero. The size is the whole video's size on the viewer's screen: `DvdSession::art_at` / `sub_pic_at` take it (WittyMediaPlayer), a subtitle key takes it as `<key>@<width>x<height>` over the routes; none is the video's display size (720x480 is 640x480 at 4:3, 853x480 at 16:9; 720x576 is 768 or 1024 by 576). A subtitle event's area is its picture's bounds plus 2 clear video pixels, still on the video's grid, so players place it as before. A unit's bytes are kept, not its pictures, and pictures are drawn on request, once a size (512 kept; a menu keeps 4 sizes). | Go encoded the bitmaps at their stored size: stretched by the player they were blocky, jagged and the wrong shape (non-square pixels). xBR rounds diagonal and curved stair-steps before the resample anti-aliases them; xBR weights by alpha and the resample is premultiplied, so edges keep their own colour with no dark halo, and a tent filter has no ringing to leave rims. Real crates over hand-rolled filters; both run at opt-level 3, in tests too, and the timing test holds a full-width 1080p subtitle to 40 ms optimised. The route API (WittyDisc's) has no size for menu art yet, so over the routes menus draw at the display size until it does. |
| The Scenes shelf's chapter pictures are made by WittyDVD in the background (`pictures.rs`): the first view of the shelf starts one job (one at a time, one disc open), which finds each chapter of the film with the player's own `Start::Title` and asks the host for one frame (`transcode` `still`, `maxHeight` 180, the disc's aspect) 10% or 5 s into the chapter, whichever is less, kept inside it; each goes into the data folder (`scenes/<item>/`) with an index tied to the disc's key. A card carries `images.backdrop` (`GET /discs/{item}/scene/{ttn}/{n}/{v}`) only once its picture is made; the address carries the picture's version (FNV-1a of the disc key, title, chapter and where it starts), so a replaced disc gets new addresses at once, an old version is a 404, and a picture is served `immutable` for a year; the first refusal stops the job and is not asked again while the module runs. The seek bar's `thumb` route is unchanged. | The old cards each linked a picture made when an app loaded it: a page of 30 chapters asked the host for 30 stills at once, from the chapter's first frame (often black), at backdrop size, and a host that could not make stills left 30 broken pictures. Now a view never waits or asks, idle stays at zero, and the cards are the shared Shelf's cards on every app. |

## Where each part went

| Go | Rust | Notes |
|---|---|---|
| `ifo.go`, `tables.go`, `vm.go`, `consistency.go` | `witty-dvd`: `ifo`, `tables`, `vm`, `consistency` | [core](port-notes/core.md) |
| `navpack.go`, `spu.go` | `witty-dvd`: `navpack`, `spu` | [leaf](port-notes/leaf.md) |
| `nav.go` | `witty-dvd`: `nav` | [nav](port-notes/nav.md) |
| `open.go`, `interleave.go`, `runs.go`, `subtitles.go`, `menu.go`, `paths.go`, the test generators | `witty-dvd`: `open`, `interleave`, `runs`, `subtitles`, `menu`, `paths`, `testkit` (feature `testkit`) | [disc](port-notes/disc.md) |
| `heuristics.go`, `reach.go`, `episodes.go`, `analyze_open.go` | `witty-dvd`: `heuristics`, `reach`, `episodes`, `analyze_open` | [rank](port-notes/rank.md) |
| `wittydvdplayer/` (and the server's `internal/dvdsession`) | `witty-dvd`: `player` (WittyDisc's `Session`), mounted by the module through `witty-disc-routes` | [player](port-notes/player.md) |
| `api/`, `commands/`, `sdui.go`, `module.json`, `integration.json`, `sdui.json` (and the server's `internal/disckey`, `api_dvd.go`, `api_disc.go`, `api_discrank.go`) | `wittydvd`: routes, page sections, store, settings; `witty.json`, `api.json`, `settings.json`, `screens.json` | [module](port-notes/module.md) |
| `wire/`, `diagnose/`, `cli/`, `cmd/` | `witty-dvd`: `diagnose` (`wire` is gone: nothing crosses a process boundary); `wittydvd`: the disc check and the command-line tool | [tools](port-notes/tools.md) |

## Go tests and their Rust tests

Every Go test, fuzz target and benchmark, and the Rust test with the same inputs. Fuzz targets run their seeds as
ordinary tests (Rust has no fuzzing engine here); benchmarks are one `#[ignore]` test.

| Go test | Rust test |
|---|---|
| `api/api_test.go`: `TestPageWithItsNames` | `crates/wittydvd/src/tests.rs`: `page_with_its_names` |
| `api/api_test.go`: `TestAnalysisAndChoice` | `crates/wittydvd/src/tests.rs`: `analysis_and_choice` |
| `api/api_test.go`: `TestSources` | `crates/wittydvd/src/tests.rs`: `sources` |
| `api/api_test.go`: `TestCommands` | `crates/wittydvd/src/tests.rs`: `commands` |
| `api/api_test.go`: `TestDual` | `crates/wittydvd/src/tests.rs`: `data_goes_with_the_module_only_when_not_kept` |
| `api/api_test.go`: `TestLabelsClean` | `crates/wittydvd/src/tests.rs`: `labels_clean` |
| `bench_test.go`: `TestStressDiscIsBounded` | `crates/witty-dvd/src/rank_tests.rs`: `stress_disc_is_bounded` |
| `bench_test.go`: `TestDryRunsAreBounded` | `crates/witty-dvd/src/rank_tests.rs`: `dry_runs_are_bounded` |
| `bench_test.go`: `BenchmarkOpenStressDisc` | `crates/witty-dvd/src/rank_tests.rs`: `bench_analyze` (`#[ignore]`) |
| `bench_test.go`: `BenchmarkAnalyzeStressDisc` | `crates/witty-dvd/src/rank_tests.rs`: `bench_analyze` (`#[ignore]`) |
| `bench_test.go`: `BenchmarkAnalyzeMovie` | `crates/witty-dvd/src/rank_tests.rs`: `bench_analyze` (`#[ignore]`) |
| `bench_test.go`: `BenchmarkAnalyzeDecoy99` | `crates/witty-dvd/src/rank_tests.rs`: `bench_analyze` (`#[ignore]`) |
| `dvd_test.go`: `TestDecode` | `crates/witty-dvd/src/vm.rs`: `decode` |
| `dvd_test.go`: `TestRun` | `crates/witty-dvd/src/vm.rs`: `run` |
| `dvd_test.go`: `TestSPUDecode` | `crates/witty-dvd/src/spu.rs`: `spu_decode` |
| `dvd_test.go`: `TestPCIButtonLayout` | `crates/witty-dvd/src/navpack.rs`: `pci_button_layout` |
| `dvd_test.go`: `TestRealDisc` | `crates/witty-dvd/src/open.rs`: `real_disc` |
| `dvd_test.go`: `BenchmarkRun` | `crates/witty-dvd/src/vm.rs`: `run` |
| `export_synth_test.go`: `TestExportSyntheticDiscs` | `crates/witty-dvd/src/rank_tests.rs`: `export_synthetic_discs` |
| `fuzz_entry_test.go`: `FuzzParseVMG` | `crates/witty-dvd/src/ifo.rs`: `parse_vmg` |
| `fuzz_entry_test.go`: `FuzzParseVTS` | `crates/witty-dvd/src/ifo.rs`: `parse_vts` |
| `fuzz_entry_test.go`: `FuzzOpenDisc` | `crates/witty-dvd/src/open.rs`: `fuzz_open_disc` |
| `fuzz_entry_test.go`: `FuzzNavPack` | `crates/witty-dvd/src/navpack.rs`: `fuzz_nav_pack` |
| `fuzz_entry_test.go`: `FuzzVOB` | `crates/witty-dvd/src/open.rs`: `fuzz_nav_pack_and_vob_seeds` (seeds) |
| `fuzz_entry_test.go`: `FuzzSPU` | `crates/witty-dvd/src/spu.rs`: `fuzz_spu` |
| `fuzz_entry_test.go`: `FuzzVM` | `crates/witty-dvd/src/rank_tests.rs`: `fuzz_vm_reach_and_falls_through` (seeds) |
| `fuzz_entry_test.go`: `TestScratchedIndexFiles` | `crates/witty-dvd/src/open.rs`: `scratched_index_files` |
| `fuzz_test.go`: `FuzzParsers` | `crates/witty-dvd/src/navpack.rs`: `fuzz_parsers` |
| `fuzz_test.go`: `FuzzNav` | `crates/witty-dvd/src/nav_tests.rs`: `fuzz_nav` |
| `heuristics_test.go`: `TestDecoyWarning` | `crates/witty-dvd/src/rank_tests.rs`: `decoy_warning` |
| `heuristics_test.go`: `TestMenuPlayButton` | `crates/witty-dvd/src/rank_tests.rs`: `menu_play_button` |
| `heuristics_test.go`: `TestCorruptIFOGoodBUP` | `crates/witty-dvd/src/rank_tests.rs`: `corrupt_ifo_good_bup` |
| `heuristics_test.go`: `TestLoopingChainAndBadChapters` | `crates/witty-dvd/src/rank_tests.rs`: `looping_chain_and_bad_chapters` |
| `heuristics_test.go`: `TestFlagJSON` | `crates/witty-dvd/src/rank_tests.rs`: `flag_json` |
| `heuristics_test.go`: `TestRankEmpty` | `crates/witty-dvd/src/rank_tests.rs`: `rank_empty` |
| `heuristics_test.go`: `FuzzRankTitles` | `crates/witty-dvd/src/heuristics.rs`: `rank_titles` |
| `ifo_test.go`: `TestParseParentalAndSizes` | `crates/witty-dvd/src/ifo.rs`: `parse_parental_and_sizes` |
| `ifo_test.go`: `TestOpenFallsBackToBUP` | `crates/witty-dvd/src/open.rs`: `open_falls_back_to_bup` |
| `ifo_test.go`: `TestMainTitleSkipsDecoys` | `crates/witty-dvd/src/rank_tests.rs`: `main_title_skips_decoys` |
| `ifo_test.go`: `TestTimeFieldIsBounded` | `crates/witty-dvd/src/ifo.rs`: `time_field_is_bounded` |
| `integration_test.go`: `TestIntegrationFile` | dropped: `integration.json` is gone; `witty check --strict` and `crates/wittydvd/src/tests.rs`: `commands` cover it |
| `nav_test.go`: `TestRandomPGC` | `crates/witty-dvd/src/nav_tests.rs`: `random_pgc` |
| `nav_test.go`: `TestRandomPGCStill` | `crates/witty-dvd/src/nav_tests.rs`: `random_pgc_still` |
| `nav_test.go`: `TestParentalBlock` | `crates/witty-dvd/src/nav_tests.rs`: `parental_block` |
| `nav_test.go`: `TestMenuLanguageFallback` | `crates/witty-dvd/src/nav_tests.rs`: `menu_language_fallback` |
| `nav_test.go`: `TestJunkCells` | `crates/witty-dvd/src/nav_tests.rs`: `junk_cells` |
| `nav_test.go`: `TestChapterTableNamesMissingPGC` | `crates/witty-dvd/src/nav_tests.rs`: `chapter_table_names_missing_pgc` |
| `nav_test.go`: `TestNavTimer` | `crates/witty-dvd/src/nav_tests.rs`: `nav_timer` |
| `nav_test.go`: `TestCallSSResumeCell` | `crates/witty-dvd/src/nav_tests.rs`: `call_ss_resume_cell` |
| `nav_test.go`: `TestLinkNextPGAtLastProgram` | `crates/witty-dvd/src/nav_tests.rs`: `link_next_pg_at_last_program` |
| `nav_test.go`: `TestRegionRegister` | `crates/witty-dvd/src/nav_tests.rs`: `region_register` |
| `navpack_test.go`: `TestNavPackFields` | `crates/witty-dvd/src/navpack.rs`: `nav_pack_fields` |
| `navpack_test.go`: `TestHighlightTiming` | `crates/witty-dvd/src/menu.rs`: `highlight_timing` |
| `navpack_test.go`: `TestButtonGroups` | `crates/witty-dvd/src/menu.rs`: `button_groups` |
| `nonetwork_test.go`: `TestEngineHasNoNetworkCode` | `crates/witty-dvd/src/engine_tests.rs`: `engine_has_no_network_code` |
| `retail_test.go`: `TestShortAnimationsAreNotDecoys` | `crates/witty-dvd/src/rank_tests.rs`: `short_animations_are_not_decoys` |
| `retail_test.go`: `TestFeaturettesBesideAFilmAreNotEpisodes` | `crates/witty-dvd/src/rank_tests.rs`: `featurettes_beside_a_film_are_not_episodes` |
| `robust_test.go`: `TestTableByTableFallback` | `crates/witty-dvd/src/open.rs`: `table_by_table_fallback` |
| `robust_test.go`: `TestChapterTableRebuilt` | `crates/witty-dvd/src/open.rs`: `chapter_table_rebuilt` |
| `robust_test.go`: `TestCellsMendedFromAddressTable` | `crates/witty-dvd/src/open.rs`: `cells_mended_from_address_table` |
| `robust_test.go`: `TestCellTimesEstimated` | `crates/witty-dvd/src/open.rs`: `cell_times_estimated` |
| `robust_test.go`: `TestVOBSizeFromAddressTable` | `crates/witty-dvd/src/open.rs`: `vob_size_from_address_table` |
| `robust_test.go`: `TestTruncatedIndexFiles` | `crates/witty-dvd/src/open.rs`: `truncated_index_files` |
| `robust_test.go`: `TestSameFromFolderAndImages` | `crates/witty-dvd/src/open.rs`: `same_from_folder_and_images` |
| `robust_test.go`: `TestImageOverFourGigabytes` | `crates/witty-dvd/src/open.rs`: `image_over_four_gigabytes` |
| `robust_test.go`: `TestBadSectorsArePadded` | `crates/witty-dvd/src/open.rs`: `bad_sectors_are_padded` |
| `robust_test.go`: `TestDeadZoneIsBounded` | `crates/witty-dvd/src/open.rs`: `dead_zone_is_bounded` |
| `robust_test.go`: `TestUnreadableMenuSaysNothing` | `crates/witty-dvd/src/open.rs`: `unreadable_menu_still_opens` |
| `runs_test.go`: `TestTitleRunsJoinCellsOfOneRecording` | `crates/witty-dvd/src/runs.rs`: `title_runs_join_cells_of_one_recording` |
| `runs_test.go`: `TestTitleRunsKeepRealJoinsApart` | `crates/witty-dvd/src/runs.rs`: `title_runs_keep_real_joins_apart` |
| `runs_test.go`: `TestTitleRunsLengthComesFromTimestamps` | `crates/witty-dvd/src/runs.rs`: `title_runs_length_comes_from_timestamps` |
| `runs_test.go`: `TestScanLead` | `crates/witty-dvd/src/runs.rs`: `scan_lead` |
| `scenarios_test.go`: `TestScenarios` | `crates/witty-dvd/src/rank_tests.rs`: `scenarios_all` |
| `scenarios_test.go`: `TestRankingInvariants` | `crates/witty-dvd/src/rank_tests.rs`: `ranking_invariants` |
| `sdui_test.go`: `TestSDUIFileIsCurrent` | `crates/wittydvd/src/tests.rs`: `the_screens_match_the_manifest` |
| `sdui_test.go`: `TestSDUIMatchesTheManifest` | `crates/wittydvd/src/tests.rs`: `the_manifest_matches_the_program` |
| `spu_test.go`: `TestSPUFrames` | `crates/witty-dvd/src/spu.rs`: `spu_frames` |
| `spu_test.go`: `TestSPUColCon` | `crates/witty-dvd/src/spu.rs`: `spu_col_con` |
| `spu_test.go`: `TestSPUBadSequences` | `crates/witty-dvd/src/spu.rs`: `spu_bad_sequences` |
| `vm_test.go`: `TestVMArithmetic` | `crates/witty-dvd/src/vm.rs`: `vm_arithmetic` |
| `vm_test.go`: `TestVMSwap` | `crates/witty-dvd/src/vm.rs`: `vm_swap` |
| `vm_test.go`: `TestVMCombinedCommands` | `crates/witty-dvd/src/vm.rs`: `vm_combined_commands` |
| `vm_test.go`: `TestVMSystemCommands` | `crates/witty-dvd/src/vm.rs`: `vm_system_commands` |
| `vm_test.go`: `TestVMSpecialCommands` | `crates/witty-dvd/src/vm.rs`: `vm_special_commands` |
| `vm_test.go`: `TestVMReservedBits` | `crates/witty-dvd/src/vm.rs`: `vm_reserved_bits` |
| `vm_test.go`: `TestVideoModeRegister` | `crates/witty-dvd/src/vm.rs`: `video_mode_register` |
| `wire/wire_test.go`: `TestHelperNeedsADisc` | `crates/witty-dvd/src/engine_tests.rs`: `an_engine_call_needs_a_disc` |
| `wire/wire_test.go`: `TestAnalyzeCall` | `crates/wittydvd/src/tests.rs`: `a_real_disc_is_a_page_a_ranking_and_a_guide` |
| `wire/wire_test.go`: `FuzzDecode` | `crates/witty-dvd/src/vm.rs`: `decode` |
| `wittydvdplayer/session_test.go`: `TestUOPLocks` | `crates/witty-dvd/src/player/session.rs`: `uop_locks` |
| `wittydvdplayer/session_test.go`: `TestManifest` | `crates/witty-dvd/src/player/tests.rs`: `manifest` |
| `wittydvdplayer/synth_test.go`: `TestMain` | `crates/wittydvd/src/sections.rs`: `main` |
| `wittydvdplayer/synth_test.go`: `TestGuideAndFeatureOfEverySyntheticDisc` | `crates/witty-dvd/src/player/tests.rs`: `guide_and_feature_of_every_synthetic_disc` |
| `wittydvdplayer/synth_test.go`: `TestChainedFeaturePlaysAsOneFilm` | `crates/witty-dvd/src/player/tests.rs`: `chained_feature_plays_as_one_film` |
| `wittydvdplayer/synth_test.go`: `TestLinkedFeaturePlaysWhole` | `crates/witty-dvd/src/player/tests.rs`: `linked_feature_plays_whole` |
| `wittydvdplayer/synth_test.go`: `TestEpisodesOfAPlayAllTitle` | `crates/witty-dvd/src/player/tests.rs`: `episodes_of_a_play_all_title` |
| `wittydvdplayer/synth_test.go`: `TestCutIsAVersion` | `crates/witty-dvd/src/player/tests.rs`: `cut_is_a_version` |
| `wittydvdplayer/synth_test.go`: `TestHostAnswersGuideAndChoose` | `crates/witty-dvd/src/player/tests.rs`: `host_answers_guide_and_choose` |


New in Rust, with no Go test before them, among others: `player::tests::disc_locks_are_obeyed_unless_turned_off`,
`subpicture_variant_follows_the_screen`, `angle_switching_during_playback`, `remote_keys_move_and_press`,
`overlays_and_highlight_pictures`, `scrambled_disc_is_refused`; the disc check's
`diagnose::tests::*` (it had no Go test); the command-line tool's `cli::tests::*`; and
`tests/memory_budget.rs`.

## What differs from Go, and why

- **No helper programs.** The module is one program the host starts and stops (`run: on-demand`); WittyMediaPlayer
  links the engine. The helper protocol and its message shapes (`wire`) are gone with it.
- **Random numbers.** Tests whose expectations rested on Go's exact `math/rand` draws check the property instead.
- **Names.** Two decoy warnings named copy-protection products; they now describe the pattern instead.
- **Formats.** Go's nil slices were `null` in JSON; Rust writes `[]`. Whole floats write as `3.0`, the same number.
- **Drive sounds and forced subtitles** are the apps' viewing preferences (WittyDisc's plan, Decision 8), not this
  module's settings. `dvdStart` and `insertFx` are the module's (above): they are how every DVD starts.
- **Fallback to an older ranking rule (BIM-201)** is gone: there are no older WittyDVD versions to fall back from.
- The rest of the small differences are listed in each part's notes.

## Checking a disc

- An administrator's **Check this disc** is the module's own route, `POST /discs/{item}/check`.
- The host's library check (`extends.checks` `disc`) checks every DVD in the library, page by page, without pressing
  buttons. `runCheck` has no body, so it can't name one disc.
- `wittydvd:diagnose` (`extends.diagnose`) checks a folder or an image an administrator picks by its path, in a library
  or not. WittyDisc's `check_path` opens it, and the engine's check runs on it. Its two options come
  with WittyDisc's dialogs (`views/disc-settings/diagnose-options.json`): look for damage (on), press every menu button (off).

## Gaps left for others

- **The log topics write nothing.** `nav` and `menus` are declared, but the pinned SDK doesn't tell a module which topics
  an administrator turned on, and the server keeps every line a module writes at one level. Writing each step always
  would fill the log.
- **`api.json` has no per-route time or body limit**; body limits are enforced in the handlers.

## Windows handoff

Nothing here is Windows-specific: no `unsafe`, no platform APIs, files read through `witty-disc-fs`. What to check on
the Windows PC (`ssh windows-pc`, repositories in `D:\WittyDev\Github`):

1. Clone `wittywilla/WittyDVD`, branch `rust-0.10`, into `D:\WittyDev\Github\WittyDVD`; Rust 1.96 (MSVC); the `witty` tool:
   `cargo install --locked --git https://github.com/wittywilla/WittyModule --branch sdk/witty-0.10 witty-cli`.
2. Set `CARGO_TARGET_DIR` to a folder on D:, and `TMP` to a folder on an NTFS volume: the synthetic discs are
   sparse files, and NTFS only keeps them small when the file is marked sparse, so a test run may write a few GB.
   Watch the space the first time.
3. Run `cargo test --all-features`, `witty check --strict` and `witty test`. CI runs the same on `windows-latest`.
4. Things to look at by hand: a disc image path with a drive letter and backslashes (`wittydvd info D:\discs\x.iso`);
   a `VIDEO_TS` folder on a network drive (the engine reads it like any folder; the host's `files.read` decides if it
   may); `wittydvd render` writing into a folder with spaces.
5. The real-disc tests (`real_disc`, `real_disc_subtitles`) need `WMS_TEST_ISO` pointing at the tester's own image;
   never commit or publish it.
