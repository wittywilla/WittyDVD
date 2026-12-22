# The module side of the port (crate `wittydvd`)

WittyDVD on module API 7: the `witty` crate, `witty.json`, `api.json`, `settings.json`, `screens.json`. The disc
engine (`crates/witty-dvd`) is wired in: `engine_glue.rs` reads an item's disc through the host
(`reader::open_item`), asks the engine for its ranking (`Opened::analyze`) and guide (`player::guide`), and turns
them into the page, the analysis and the sections' rows. The routes are generic over `host::Server` and
`engine_glue::Engine`, so they are tested with stand-ins as well as on the engine's synthetic discs
(`witty_dvd::testkit`, feature `testkit` as a dev-dependency).

## Routes

| Route (under `/api/modules/wittydvd`) | operationId | Auth | Go origin | Rust test |
|---|---|---|---|---|
| `GET /discs/{item}` | getDisc | user | `api.handlePage` (DVD-001) | `page_with_its_names`, `an_encrypted_disc_is_refused_and_an_unreadable_one_says_so` |
| `GET /discs/{item}/analysis` | getAnalysis | user | `api.handleAnalysis` (DVD-002) | `analysis_and_choice` |
| `POST /discs/{item}/analysis` | rankDisc | admin, body 4 KB | `api.handleRank` (DVD-003) | `analysis_and_choice`, `bodies_are_limited` |
| `PUT /discs/{item}/choice` | chooseFilm | admin, body 4 KB | `api.handleChoose` (DVD-004) | `analysis_and_choice` |
| `DELETE /discs/{item}/choice` | clearChoice | admin | `api.handleChoose` (DVD-005) | `analysis_and_choice` |
| `PUT /discs/{item}/labels` | putLabels | admin, body 256 KB | `api.handleLabels` (DVD-006) | `page_with_its_names`, `labels_clean` |
| `GET /discs/{item}/guide` | getGuide | user | new (the session contract has none); `player::guide` | `the_guide_and_a_chosen_title_open_the_disc` |
| `POST /discs/{item}/play` `{id}` | playChoice | user | new; `player::choose` | `the_guide_and_a_chosen_title_open_the_disc` |
| `GET /discs/{item}/thumb/{ttn}/{n}` | discChapterPicture | user | server `api_disc.go` `handleDiscThumb` (DVD-009) | `witty-disc-routes` tests; the stills are `engine_glue::still_body` (`chapter_names_and_the_host_requests`) |
| `GET /discs/{item}/scene/{ttn}/{n}/{v}` | discScenePicture | user | new in 0.10 (the Scenes shelf's pictures, `pictures.rs`) | `the_scenes_pictures_are_asked_of_the_host_once`, `scene_cards_carry_their_pictures_once_made` |
| the nine sources `wittydvd.refusal ... copy` (`uiSource`) | none | the host's, as the person | `api.Items` (DVD-008..016) | `sources_answer_for_dvds_the_person_may_see` |
| `POST /discs/{item}/sessions`, `GET/DELETE /sessions/{sid}`, `POST /sessions/{sid}/action`, `GET /sessions/{sid}/art/...`, `/sound/{id}`, `/subs`, `/subpic/{key}`, `/bdj`, `/bdj/frame` | from the contract | user | server `api_dvd.go`, `api_disc.go` (BIM-197..215, RT1-160..) | WittyDisc's `witty-disc-routes` tests |

The Go `GET /libbluray` is Blu-ray's and is not ported. Who may call a route is the host's to enforce
(`x-witty-auth`); each handler checks again (`routes::admin`).

Disc sessions, their limits (16 open, 4 per account, the one left alone longest makes way, idle sessions swept
out, no timer while nothing is open) and the session routes are `witty-disc-routes`' (WittyDisc rev 512a0e9),
mounted in `routes::router` through `engine_glue::disc_routes`. BIM-211, `TestOpeningADiscOnlyEvictsYourOwnFirst`
and `TestSweepOnlyWhileDiscsAreOpen` are covered there by `witty-disc-routes: tests::opening_a_disc_only_evicts_your_own_first`,
`sweep_only_while_discs_are_open`, `the_fifth_disc_of_an_account_closes_its_oldest` and
`protected_discs_are_refused_plainly`. This crate has no sessions code and no session tests.

## Go test to Rust test

| Go | Rust |
|---|---|
| `api.TestLabelsClean` | `labels_clean` |
| `api.TestPageWithItsNames` | `page_with_its_names` |
| `api.TestAnalysisAndChoice` | `analysis_and_choice` |
| `api.TestSources` | `sources` (feature, scenes with pictures, why with choose/rank for administrators only, refusal, paging), `sources_answer_for_dvds_the_person_may_see` |
| `api.TestCommands` | `commands` (three commands, each calling an operation of `api.json`) |
| `api.TestDual` | `data_goes_with_the_module_only_when_not_kept` (the helper/service split is gone; what is left is that uninstall removes the module's data only when the administrator doesn't keep it) |
| `disckey.TestKeyFollowsTheDisc` | `key_follows_the_disc` |
| `disckey.TestCacheIsBounded` | `cache_is_bounded` |
| `sdui_test.go` `TestSDUIMatchesTheManifest` | `the_screens_match_the_manifest`, `the_manifest_matches_the_program` |
| `sdui_test.go` `TestSDUIFileIsCurrent` | none needed: `screens.json` is the file itself; `witty check --strict` checks it |
| `dvdsession.TestOpeningADiscOnlyEvictsYourOwnFirst`, `TestSweepOnlyWhileDiscsAreOpen` | WittyDisc `witty-disc-routes` (above) |
| new | `a_real_disc_is_a_page_a_ranking_and_a_guide`, `episodes_versions_and_decoys_of_real_discs`, `an_encrypted_disc_gets_a_plain_refusal`, `chapter_names_and_the_host_requests`, `the_reader_reads_by_range`, `an_items_files_are_a_disc`, `settings_are_read_in_range`, `bodies_are_limited` |

## Decisions

- **Store.** Names (`labels/<item>`) and the chosen film (`choice/<item>`, `{ttn, by}`) are in the host's store,
  as the module (`host_as_module`), since they are for everyone. In 0.9 the choice was a column of the server's
  item and the names a SQLite file; nothing is carried over (alpha). An item that is removed
  (`library.item.removed`) takes its entries; an uninstall with `removeData` takes all of them.
- **Choosing a film** is checked against the engine's candidates when the engine answers; while it can't, the
  choice is kept and the engine's own answer is the answer. The page's film follows the choice
  (`DiscInfo::with_main` lays the page out again from the `PageKit` the analysis kept, so a choice costs nothing).
- **Disc key.** A host item has no modified time and no path, so `disckey::of_item` (the 0.9 `internal/disckey`) uses the item, a `changed` stamp and each file's number, name and size.
- **Reader** (`reader.rs`): `Reader<F: Fetch>` implements `witty_disc_fs::Image`; `HostFile` fetches a range
  with `readItemFile` and a `Range` header (a host that ignores Range is accepted only for small files);
  `open_with`/`open_item` give a `DiscFs` through `from_listed`. The engine is synchronous, so it runs in
  `spawn_blocking` and each read takes `Handle::block_on` for one request (at most 1 MiB); the main runtime is
  single-threaded and keeps driving the request. (`witty_disc_routes::host_disc` does the same for the sessions.)
- **Settings** (`settings.json`): `dvdRegion` 0..8, `dvdParental` 0..8, `discCountry`, `menuLanguage` (`en`),
  `audioLanguage`, `subtitleLanguage`, `lowPower`. All server scope: 0.9 kept them as the server's settings
  (not per profile). Quality, max height, audio codec and aspect are the transcoder's; start mode, insert
  animation, drive sounds and forced subtitles are the apps' own viewing preferences.
- **Process:** on demand, idle stop 2m, 48 MB, 0.5 CPU. Permissions: `media.read`, `transcode`, `store`,
  `library.read`, `data` (required by `data.format`).
- **Single-threaded runtime** as WittyStats. `witty` is pinned to `cb738b9`, the revision `witty-disc-routes`
  builds on, so there is one `Cx` type.
- `item_removed` and `uninstall` are module handlers; there are no jobs.
- **Analysis cache** (`engine_glue::ANALYSES`, 32 entries, FIFO): `(DiscInfo, Guide)` by `engine_glue::key(item)`
  (item, files, `added`, format version). "Rank again" forgets the entry. The page, the analysis, the guide and
  every section share one reading of the disc, so one page of an app reads the disc once.
- **Page** (`engine_glue::analyze`, port of `discPageDVD`): the film is the engine's pick or an administrator's
  choice; the others are the candidates that are not duplicates, stubs or parts, minus other cuts and the parts
  of a chained feature, longer than 10 s, one per (title set, title in set), longest first; the menus are those
  of the film's title set that have an entry chain with cells or pre-commands, then the title menu.
- **Streamer** (`HostStream`): `transcode` with the session's `Media` as it is (zero extents keep offset -1),
  `audio`, `aspect`, `angle`, `deinterlace`, `lowPower`, `start`, output `hls`/`stream`. `still`: `still: true`,
  `maxHeight` 360, output `jpeg` to `data:thumbs/<item>/<token>-<ms>.jpg`; the file is read from the data folder
  (`witty::data()`) and kept there: a second ask reads the file. Needs the `data` capability (asked for).
- **Chapter names** (`ChapterNames`): the labels per disc are kept in memory (256 discs) and forgotten when
  `PUT labels` changes them.
- **Guide and play routes**: a viewer's choice (episode, angle, cut, parental cut, play all) is made by the app
  in two steps: `POST /discs/{item}/play {id}` answers `{start, angle, parental, feature}` from
  `player::choose`; the app then opens the session (`POST /discs/{item}/sessions`) with that `start` and `angle`.
- **Locks**: `ignore_locks` is the open request's; the module has nothing to do for it.

## The per-item page in API 7

A title's page is a built-in SDUI page. The module's sections are `inserts` into the built-in `detail` page
(`"page": "detail", "before": "credits"`) in `screens.json`, as `sdui.json` had them, each a List or Shelf
whose `source` is `wittydvd.<name>` with `item: "$item"`. The host answers each by calling the module's
`uiSource` (`POST /v1/ui/sources/{source}`), registered with `Module::source(name, handler)`; the request's
`params.item` is the item; the handler answers `SourceAnswer { items, next, total }` for DVDs the person may
see and nothing otherwise. The commands (`wittydvd:choose`, `wittydvd:clearChoice`, `wittydvd:rank`) have no `call`: the
server strips `wittydvd:` and calls `uiCommand`, registered with `Module::command(name, handler)`
(`commands.rs`). Each answers 200 with an SDUI Answer, `{"refresh": true}` when done and `errors.ttn` for a
title the form got wrong; a Problem is only for a failure (403, an unreadable disc). `GET /discs/{item}` is the JSON page for
anything that wants the disc's titles at once (apps and the player). The WittyPhotos port uses the same pieces
(`sources.rs`, `screens.json`) but its own `pages`; the schema's text says inserts are for built-in pages and
names `home`, but 0.9 inserted into `detail` and the 0.10 schema does not restrict the page id. To be
confirmed with the SDUI session (it passes `witty check --strict`).

## PORT-TODO list

- `PORT-TODO(cli)` in `cli.rs`: `info`, `rank`, `walk`, `crawl`, `render`, `pgc`, `disc`, `dump`. Only `version`,
  `--version`, `-v` work (left alone as asked; `diagnose/` and `wire/` untouched).
- The parental level a choice asks for (`play` answers `parental`) has no field in `witty-disc-routes`'
  `OpenRequest`, which has `start` and `angle`: an app that needs it sets it after opening. To settle with the
  routes crate.
- BIM-214 (scenes as channel clips) is the server's channels, not the module's.

## SDK gaps and notes

- **Two `witty` revisions.** `witty-disc-routes` is built on `witty` `cb738b9`; `sdk/host-tv` (`4c17fc0`) has the
  typed `TranscodeRequest` with `media`/`still`/`output`. A `[patch]` of one git URL to another revision of
  itself is refused by cargo, and two revisions are two `Cx` types (the routes find their `Cx` by type id and
  would answer 500). So the module pins `cb738b9` and sends host-tv's request as JSON through
  `HostClient(Caller)::call(&TRANSCODE, ..).json(..)` (`engine_glue::transcode_body`, tested for its fields).
  When `witty-disc-routes` moves to host-tv the module moves with it and can use `TranscodeRequest`.
- `declares.logTopics` is a list of ids only: the labels and descriptions of `nav` (Navigation) and `menus`
  (Menus and buttons) are in `docs/description.md` instead.
- `api.json` has no field for a route's time limit (2 min page, 5 min analysis) or body limit; the body limits
  are enforced in the handlers (`read_json`, 413 `WM3003`), the time limits are only in the descriptions.
- `witty check` rejects `oneOf`/`anyOf`, nullable types, `$ref` parameters, non-`$ref` response schemas and an
  `enum` without a `type` in `api.json`, so `api.json` folds the contract's unions into open objects and hoists
  inline response schemas (`...Answer`). The contract file stays the exact definition.


## Parity rows

| Row | Covered by (Rust test) |
|---|---|
| DVD-001 page, all sections | `page_with_its_names`, `an_encrypted_disc_is_refused_and_an_unreadable_one_says_so`, `a_real_disc_is_a_page_a_ranking_and_a_guide` |
| DVD-002 analysis | `analysis_and_choice`, `a_real_disc_is_a_page_a_ranking_and_a_guide` |
| DVD-003 rank again | `analysis_and_choice`, `bodies_are_limited` |
| DVD-004 / DVD-005 choose, forget the choice | `analysis_and_choice` |
| DVD-006 names | `labels_clean`, `page_with_its_names`, `chapter_names_and_the_host_requests` |
| DVD-007 libbluray | not ported: Blu-ray's |
| DVD-008 feature | `sources`, `a_real_disc_is_a_page_a_ranking_and_a_guide` |
| DVD-009 scenes | `sources`; pictures once made at `/api/v2/modules/wittydvd/discs/7/scene/2/2/<version>` (`scene_cards_carry_their_pictures_once_made`) |
| DVD-010 episodes | `episodes_versions_and_decoys_of_real_discs` |
| DVD-011 other versions | `episodes_versions_and_decoys_of_real_discs`, `the_guide_and_a_chosen_title_open_the_disc` |
| DVD-012 bonus | `sources`, `episodes_versions_and_decoys_of_real_discs` (decoys left out) |
| DVD-013 menus | `sources` |
| DVD-014 why | `sources`, `episodes_versions_and_decoys_of_real_discs` |
| DVD-015 diagnosis | `a_real_disc_is_a_page_a_ranking_and_a_guide` (the check row for administrators) |
| DVD-016 refusal | `an_encrypted_disc_gets_a_plain_refusal` |
| DVD-063 log topics | `the_manifest_matches_the_program` (`witty.json`), `docs/description.md` |
| DVD-064 data and removal | `data_goes_with_the_module_only_when_not_kept` |
| DVD-065 commands | `commands` |
| DVD-066 sections equal the file | `the_screens_match_the_manifest`; `witty check --strict` |
| BIM-197 structure | the engine: `witty-dvd` tests (`docs/port-notes/disc.md`); the item's files as a disc: `an_items_files_are_a_disc`, `the_reader_reads_by_range` |
| BIM-198, BIM-199 film, versions | `witty-dvd` `rank` tests (`rank.md`); `a_real_disc_is_a_page_a_ranking_and_a_guide`, `episodes_versions_and_decoys_of_real_discs`, `the_guide_and_a_chosen_title_open_the_disc` |
| BIM-200 analysis remembered | `key_follows_the_disc`, `cache_is_bounded` |
| BIM-201 older rule | dropped on purpose (no older module versions) |
| BIM-202..207, 213, 215 play, menus, keys, tracks, subtitles, locks, chained film, karaoke | `witty-dvd` player tests (`player.md`) and `witty-disc-routes` tests |
| BIM-208, BIM-209 region, parental, languages | `settings_are_read_in_range` (settings to `Prefs`) |
| BIM-210 picture quality and shape | the host's transcode; the request: `chapter_names_and_the_host_requests` |
| BIM-211 limits | `witty-disc-routes`: `opening_a_disc_only_evicts_your_own_first`, `sweep_only_while_discs_are_open`, `the_fifth_disc_of_an_account_closes_its_oldest` |
| BIM-212 scrambled refused | `an_encrypted_disc_gets_a_plain_refusal`; `witty-disc-routes` `protected_discs_are_refused_plainly` |
| BIM-214 channel clips | the server's, not the module's |

## WittyDisc c43dd6b, SDK sdk/host-tv 4c17fc0

- The module and witty-disc-routes share one `witty` (WittyModule `rev = "4c17fc0"`, spelled the same so Cargo
  sees one crate). Transcode goes through the typed `HostClient::transcode(&TranscodeRequest)`; `engine_glue::typed`
  turns the body into the SDK's type, so a field the host doesn't have fails here.
- `ItemFile.path` (the file's path within the item's folder or image) names the disc's files; `name` only when empty.
- A parental version opens with `OpenRequest.parental` (0 to 8), which witty-disc-routes holds to the module's
  limit (`parental_level`). `POST /discs/{item}/play` answers the level to pass.

## WittyDisc 47aae25, then 861938d; SDK sdk/witty-0.10 bc41817

- `witty` is now `rev = "bc41817"`, spelled the same as `witty-disc-routes` spells it. Cargo.lock has one WittyModule rev.
- DSC-026: the rows that play go to `/play/disc/wittydvd/{item}` and carry `playRoute`. The film's row adds `t` when the
  source is asked with one. Test: `tests::play_goes_to_the_disc_player`.
- WittyDisc 861938d adds the per-disc dialogs (`/dialogs/disc-settings/{item}`, `/dialogs/disc-names/{item}`), mounted with
  the routes and listed in `api.json`: GET for users, PUT for administrators. Their bodies have named schemas
  (`DiscDialog`, `DiscSettings`, `DiscNames`) because `witty check` wants `$ref`s. Every play address adds the
  disc's own `fx=` (`sources::play_extra`, test `tests::play_addresses_take_the_discs_own_animation_setting`).
  Each row keeps its own `mode`, so the disc's start mode is used only by the server's play cards.
- Chapter names live in two stores for now: WittyDVD's own Labels (`putLabels`, used by the page and the chapter
  pictures) and WittyDisc's `disc-names` dialog. I've asked rust-discs to pick one; the shared one is my pick.
  `manifest_fragment` (the views' apps) is not merged yet, as asked.

## WittyDisc 02d01de, then ba78de7 (per-disc dialogs)

- Names: `Config.labels = StoredLabels::shared()`. `store::labels` reads `disc.<item>.names`. The labels route,
  `set_labels`, `ChapterNames` and `names_of` are gone. Removing an item or the module forgets `disc.` keys too.
- Views: `witty.json` carries `manifest_fragment("views", &KINDS)`; `build.rs` writes `views/` (gitignored). Test:
  `tests::the_disc_dialogs_are_in_the_manifest_and_on_disk`. A dialog can't be opened until the host serves views
  (RS5c/f), so DSC-024/025 are `partial`.
- ba78de7: the views routes in `api.json` are the contract's own, with its named schemas (`DiscSettings`,
  `DiscSettingsDialog`, `DiscNames`, `DiscNamesDialog` and the parts they use). My stand-in `DiscDialog` is gone.

## WittyDisc 030abff, witty dcf5cd0, Rust 1.96

- `scan.rs`: the `describe` hook sets a DVD's play route (DSC-026). Test: `tests::describing_a_dvd_sets_its_play_route`.
  `extends.scan` = `{libraryKinds: [movies, shows], process: main, describe: true}`, plus `library.write`.
- `disc.playback`: `engine_glue::disc_config()` is shared by the routes and `playback()`, and `build.rs` writes
  `disc.playback.json` (gitignored). `provides` waits for a `witty test` host with a DVD. Test:
  `tests::disc_playback_contract_is_written`.

## WittyDisc a34508a, witty f187cea

- `disc.playback` 1.1 is declared (`provides`, `features.provide`). Its contract's examples now ask for a missing item,
  so `witty test` passes. Test: `tests::disc_playback_is_offered_with_its_contract`.
- DSC-026 on the SDK's made-up host (`witty-host`, a dev-dependency):
  `tests::the_host_takes_the_route_of_a_described_disc_and_keeps_another_modules`. A described item gets the route;
  over another module's route the host answers 403 WM4009 and `describe` leaves it be.
- `extends.scan.libraryKinds` match WittyBluray's: movies, shows, anime, videos, discs.

## dvdStart (SET-105, RT4-204)

- `settings.json` has `dvdStart`: `menu` (the default; the disc's own start) or `title` (straight into the main film).
  It goes into every DVD's play route as `mode=title`, and a disc's own "Disc settings" choice comes first.
- On `settings.changed`, when `dvdStart` is among the keys, every DVD's route is set again; other keys change nothing.
- Tests: `tests::dvd_start_goes_into_the_play_route`, `tests::a_new_dvd_start_sets_every_dvds_route_again`.

## Disc check: damage scan, line, seam check (SYS-168, SYS-169, SYS-289)

- `POST /discs/{item}/check` takes `damage: true` ("read everything"): after the check, WittyDisc's shared
  `witty_disc_check::scan_damage` reads every sector once, reporting unreadable sectors, empty stretches and, through
  WittyDVD's `Vob` hook (`witty_dvd::diagnose::vob`), sectors of a `*.VOB` that don't start a pack. Tests kept:
  `witty-dvd diagnose::vob::tests::{damage_scan_of_an_image, clean_image_is_clean}`, plus new
  `packs_are_checked_on_scrambled_video_too`, `only_video_files_are_wanted`,
  `a_hook_checks_sectors_by_their_place_in_the_file`; `wittydvd tests::a_check_can_read_everything_to_look_for_damage`.
  Moved to `witty-disc-check` (deleted here, the crate has the same inputs): `damage_scan_finds_a_short_image`
  (crate: `damage_scan_finds_a_short_image`), `unreadable_sectors_are_counted_one_by_one` (same name),
  `damage_scan_of_bluray_streams` (same name), `image_regions_survive_overlaps` (same name).
- One check at a time, 8 may wait, the next gets 429 (`check::LINE`, a `witty_disc_check::Line`; any other refusal,
  a closed line, is 503 WD0503). Tests: `tests::checks_wait_in_a_short_line`, `tests::a_closed_line_says_the_checks_have_stopped`.
  The line is also the check's `Rest`: `Line::set_busy` makes a running check rest after each read. Its tests are
  the crate's (`a_free_host_means_no_rest`, `a_busy_host_makes_reads_rest_as_long_as_they_took`,
  `a_rest_is_never_longer_than_the_cap`, `a_rest_ends_when_the_host_stops_being_busy`).
- The seam check (`witty_dvd::testkit::seamcheck`) measures lost and repeated frames and sound drop-outs at cell
  joins. Its FFmpeg tests skip when FFmpeg isn't installed. Tests: `testkit::seamcheck::tests::*`,
  `testkit::seamcheck::stream_tests::*`.
