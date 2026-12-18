# Port notes: wire, diagnose, cli, commands (branch port-tools)

Files: `crates/witty-dvd/src/{wire,wire_tests,diagnose,diagnose/tests}.rs` (as `witty_dvd::wire`, `witty_dvd::diagnose`),
`crates/wittydvd/src/{check,cli,cli/tests}.rs`, `api.json` (`checkDisc`), `witty.json` (`extends.checks`).
New dependency: `png` in the module crate (already in the engine).

## wire
The helper process and its stdin protocol are gone. What stays are the shapes (DVD-060..062): serde types and
`encode_*`/`decode_*` for a disc (`WireDisc`), a program chain, a step with registers (`NavAnswer`), extents, runs,
ranking, read stats, menu (4-byte header length, JSON header, raw pixels) and sub-pictures (fixed 20-byte records,
raw bytes). JSON replaces gob; `+Inf` (a still that waits) travels as the text `"inf"`; a sub-picture stream a chain lacks is `null`.
Limits are Go's (`MAX_*`); sizes and counts are believed only as far as the bytes that arrived. A menu is also refused
when its buttons lie: a number outside 1..=63, a number twice, a way to a button that can't exist, a default or forced
button it doesn't have, or a place outside any picture.

| Go | Rust |
|---|---|
| `EncodeDisc`/`DecodeDisc`, `EncodePGC`/`DecodePGC` | `encode_disc`/`decode_disc` (`WireDisc`), `encode_pgc`/`decode_pgc` |
| `Encode(NavAnswer)`/`DecodeNav` | `encode_nav`/`decode_nav` (`NavAnswer`, `WireStep`, `WireRegisters`) |
| `EncodeMenu`/`DecodeMenu` | `encode_menu`/`decode_menu` |
| `EncodeSubs`/`DecodeSubs` | `encode_subs`/`decode_subs` |
| `DecodeRanking`, `DecodeReadStats`, `DecodeExtents`, `DecodeRuns` | `decode_ranking`, `decode_read_stats`, `decode_extents`, `decode_runs` |
| `OpenParams`, `NavOptions`, `MenuCall`, `RangeCall`, `CellCall`, `RunsCall`, `SPUCall`, `NavCall`, `Method*`, `Code*`, `Helper` | dropped: the helper's call protocol; the module's HTTP routes and `player::open` replaced it |

| Go test | Rust test (`wire_tests.rs`) |
|---|---|
| `TestDiscRoundTrip` | `disc_round_trip` (and `a_synthetic_discs_answers_travel`) |
| `TestStepRoundTrip` | `step_round_trip` |
| `TestMenuRoundTrip` | `menu_round_trip` |
| `TestMenuLies` | `menu_lies` (the same eight cases, the unsendable picture, and the lying buttons) |
| `TestSubsRoundTripAndLies` | `subs_round_trip_and_lies` |
| `TestDecodeLimits` | `decode_limits` (plus `extents_runs_and_statistics_round_trip`) |
| `TestHelperNeedsADisc` | `an_engine_call_needs_a_disc` (`player::open` on a folder with no disc, `Opened::open` on nothing); the module's routes: 404 for items that aren't DVDs (`analysis_and_choice`, `an_encrypted_disc_is_refused_and_an_unreadable_one_says_so`) |
| `TestAnalyzeCall` | the module's analysis answer: `a_real_disc_is_a_page_a_ranking_and_a_guide`; the ranking over the wire: `a_synthetic_discs_answers_travel` |
| `TestEngineHasNoNetworkCode` | `engine_has_no_network_code` (scans `crates/witty-dvd/src/**/*.rs` and `Cargo.toml`) |
| `FuzzDecode` | dropped as a fuzz target; the garbage and deep-nesting cases are in `decode_limits` |
| `integration_test.go` `TestIntegrationFile` | dropped: `integration.json` is gone (the host reads `witty.json`/`screens.json`; `witty check --strict` and `commands` replace it) |

## diagnose
Pure logic is `witty_dvd::diagnose` (`check(job, rest, Arc<dyn DiscFs>, &DiscOptions) -> CheckOutcome`): the disc is read through
`DiscFs`, so images, folders and the host's files are one path (Go's `discSource` is gone). `Job`, `Collector`, `Finding`, `Severity` and `Rest` are WittyDisc's `witty-disc-check` (`step`, `progress`, `add`, `stopped`; `Rest::rest` is asked after each read); `Reporting` is a `Job` that keeps the findings and calls back with progress. The disc's label is `CheckOutcome::label`. A crash in
the engine is a finding (`engine`, `catch_unwind`), as is a crash on one button. `DiscOptions.crawl_budget` is Go's fixed 10 minutes, now settable for tests.
Differences: `check` doesn't return the label of a folder unless the file system has none; "damage scan" notes remain only in the texts.

| Go | Rust |
|---|---|
| `check`, `Job`, `Finding`, `Sev*`, `DiscOptions`, `Result` | `check`, `Job`/`Collector`, `Finding`, `Severity`, `DiscOptions`, `CheckOutcome` |
| `dvdIndexFiles`, `dvdEncryption`/`samplePacks`/`packHoldsStream`, `dvdStructure`, `dvdTables`, `dvdRanking`, `dvdCrawl`/`reportCrawl`, `dvdWhere` | `index_files`, `encryption`/`sample_packs`/`pack_holds_stream`, `structure`, `tables`, `ranking_report`, `crawl`/`report_crawl`, `where_words` |
| `Handler` ("diagnose", "where") | `check.rs`: `POST /discs/{item}/check` (`checkDisc`, administrators, body `{crawl, run}`; a `run` gets `cx.progress`, the crawl takes the part of the bar from 0.25 to 1) and the host's `disc` check (`extends.checks`, `runCheck`): the library's DVDs (at most 20), ok when none has a problem. The "where" answer is `CheckOutcome::where_fn`; the damage scan that asked for it is the host's |

| Row | Rust test |
|---|---|
| DVD-030 scrambled packs sampled | `diagnose::tests::sampled_packs_tell_whether_the_video_is_scrambled` |
| DVD-069 can't be opened | `a_disc_whose_main_index_cannot_be_reached_says_so` |
| DVD-070 index files, structure, tables | `index_files_and_structure_are_reported` |
| DVD-071 ranking | `the_ranking_is_reported_with_its_reasons` |
| DVD-072 crawl, from/to, dead ends, out of time, crashes | `the_crawl_reports_screens_dead_ends_and_stays_on_its_part_of_the_bar`, `a_crawl_that_runs_out_of_time_says_so`, `engine_crashes_are_counted_and_end_the_crawl` |
| DVD-073 where | `a_place_in_a_file_is_worded` |
| module side | `a_disc_is_checked_by_an_administrator`, `the_hosts_disc_check_says_which_discs_have_problems`, `the_manifest_declares_the_check` |

## cli
`cli::run_with(cmd, args, out, err) -> u8`. Texts as Go's. `dump` takes the same arguments as `pgc` (Go's `dump.go` is the
`pgc` command's code). Differences: `disc ls` lists files only (the disc file systems here don't list folders); `crawl`
takes an optional screen limit; a button's `Select.Opaque()` is `RGBA::opaque`; PNGs use the `png` crate; the version is the crate's.

| Row | Rust test (`cli/tests.rs`) |
|---|---|
| DVD-051 info | `info_lists_titles_and_menus` |
| DVD-052 rank | `rank_says_which_title_is_the_film_and_why` |
| DVD-053 walk | `walk_follows_first_play_and_presses_buttons` |
| DVD-054 crawl | `crawl_reports_screens_and_dead_ends` |
| DVD-055 render | `render_writes_the_menu_as_png`, `a_bitmap_is_drawn_on_its_frame_as_png` |
| DVD-056 pgc | `pgc_and_dump_name_a_chain_by_kind_and_number` |
| DVD-057 disc cat/ls | `disc_lists_and_reads_the_files_of_an_image` |
| DVD-058 dump | `pgc_and_dump_name_a_chain_by_kind_and_number` |
| DVD-059 version | `version_in_three_spellings` |

## commands
`commands/commands.go` is covered by the module: three commands (`chooseFilm`, `clearChoice`, `rankDisc`) in `screens.json`, each calling an operation of `api.json` (`commands`). The Blu-ray "compare" command is Blu-ray's and is not ported.

## Parity rows
DVD-060 `an_engine_call_needs_a_disc` + module routes; DVD-061 `disc_round_trip`, `step_round_trip`, `menu_round_trip`, `subs_round_trip_and_lies`, `decode_limits`; DVD-062 `menu_lies`; DVD-067 `engine_has_no_network_code`.
