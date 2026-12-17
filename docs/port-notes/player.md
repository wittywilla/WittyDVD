# Port notes: the player session (wittydvdplayer, branch port-player)

Files: `crates/witty-dvd/src/player/{mod,session,guide,media,pictures,tests}.rs`, as `witty_dvd::player`.
New dependency: `png` 0.18 (pure Rust PNG encoder; the only new crate). In `rank_tests.rs` the body of
`export_synthetic_discs` became `export_discs(out, only)` so the player tests can write a few scenario discs.

## Public API
- `open(fs: Box<dyn DiscFs>, drive, Prefs) -> Result<Box<dyn Session>, BoxError>`; `opener() -> Opener`;
  `open_session(...) -> Result<DvdSession, BoxError>` (the concrete session, with `guide()`, `choose()`, `opened()`).
- `guide(&Opened) -> Guide` (works without a session: the module's guide route), `choose(&Guide, id) ->
  Result<Chosen, RefusalError>` (`Chosen { start: Start, angle, parental, feature }`: what the module opens a
  session with and starts at). `DvdSession::choose(id)` plays it in a live session as Go's `Choose` did.
- `check_protection(&Opened, drive)`, `uop_locks(u32)`, `KARAOKE_OFF`, `STILL_MAX_SEC`.
- Refusals are `RefusalError` (`CODE_PROTECTED`/`MSG_DVD_PROTECTED`, `CODE_UNREADABLE`/`MSG_DRIVE_UNREADABLE`).

## Go name to Rust name to test
| Go | Rust | test |
|---|---|---|
| `Open`, `Check`, `checkDVDProtection` | `open`, `open_session`, `check_protection` | `scrambled_disc_is_refused`, `manifest` |
| `dvdSession`, `Info` | `DvdSession`, `Session::info` | `guide_and_feature_of_every_synthetic_disc` |
| `Start`, `PlayTitle`, `playFrom` | `Session::start(&Start)` (`Disc`, `Menu`, `Title`, `From`, `Item`) | `chained_feature_plays_as_one_film`, `episodes_of_a_play_all_title`, `remote_keys_move_and_press` |
| `Do` (all actions) | `Session::do_action` | `remote_keys_move_and_press`, `angle_switching_during_playback`, `subtitles_change_colour_and_move` |
| `press`, `keyPress`, `tick`, `syncPosition`, `ended` | same, snake case | `remote_keys_move_and_press`, `chained_feature_plays_as_one_film` |
| `present`, `linearTitle`, `buildMenu`, `buildTitle`, `stepExtents`, `titleAudio`, `pickDefaultStreams` | same names | the synthetic disc tests |
| `Locate`, `locateIn`, `navAt`, `runAt` | `Session::locate`, `locate_in`, `nav_at`, `run_at` | `angle_switching_during_playback` (start offsets) |
| `Art`, `encodePNG` | `Session::art`, `pictures::encode_frame` (PNG crate) | `overlays_and_highlight_pictures` |
| `uopLocks` | `uop_locks` | `uop_locks_name_what_is_forbidden` |
| `Guide`, `Choice`, `buildGuide`, `Choose` | `Guide`, `Choice`, `guide`, `choose`, `DvdSession::choose` | `host_answers_guide_and_choose` |
| `featurePlan`, `plan`, `inSegments`, `sameStreams` | `FeaturePlan`, `feature_plan`, `in_segments`, `same_streams` | the chained and linked tests |
| `newMedia` | `Placer::media` (`DiscFs::place`) | `image_extents_name_the_image`, `zero_extents_stay_zero_extents` |
| server `Subtitles`, `renderSub`, `SubPNG` | `Session::subtitles`, `SubCache`, `Session::sub_pic` | `subtitles_change_colour_and_move`, `real_disc_subtitles` |

## Go test to Rust test
| Go | Rust |
|---|---|
| `TestUOPLocks` | `uop_locks_name_what_is_forbidden` |
| `TestManifest` | `manifest` (changed: there is no helper manifest; the module owns its manifest. It checks that the opener opens a `dvd` session that is `Send`) |
| `TestGuideAndFeatureOfEverySyntheticDisc` | `guide_and_feature_of_every_synthetic_disc` (discs written by `export_discs`) |
| `TestChainedFeaturePlaysAsOneFilm` | `chained_feature_plays_as_one_film` (folder and image) |
| `TestLinkedFeaturePlaysWhole`, `TestEpisodesOfAPlayAllTitle`, `TestCutIsAVersion` | same names in snake case |
| `TestHostAnswersGuideAndChoose` | `host_answers_guide_and_choose` (the same answers through `guide`, `choose` and the session; the host protocol is gone) |
| `TestRealDiscSubtitles` (0.9 server) | `real_disc_subtitles` (skips without `WMS_TEST_ISO`, never real media in the repo) |
New: `scrambled_disc_is_refused`, `angle_switching_during_playback` (DVD-023), `remote_keys_move_and_press` (DVD-047, with pointer taps and menus by kind), `overlays_and_highlight_pictures` (DVD-050), `subtitles_change_colour_and_move` (BIM-206, window by time, forced stream), `image_extents_name_the_image`, `zero_extents_stay_zero_extents`.

`TestMain` (removing the exported discs) is dropped: each test owns a `TempDir`. `cmd/wittydvd-player` and `module.json`
are gone: the player links the crate in-process (Decision 4), and the manifest is the module's.

## Contract v1 to v2
| v1 | v2 here |
|---|---|
| `Start()` | `start(&Start::Disc)` |
| `PlayTitle(ttn, ch)` | `start(&Start::Title{ttn, chapter})` (chapter 0 = 1); `Do("title")` still works |
| server `PlayFrom`, episodes with `StartSec` | `Start::From{ttn, chapter, sec}` |
| server `OpenMenu(kind, vts)` | `Start::Menu{menu, vts}` |
| (none) | `Start::Item` (a Blu-ray idea): plays title `ttn` from its start |
| `Current()` | `current()` (a stop with no reason before the first start) |
| `Art(key, kind, n, _)` | `art(art, kind, n, f)`: `overlay`, `highlight`; `effect` and animated frames give `None` |
| `Subtitles` (always empty in the Go player) | filled, from the 0.9 server: the sub-pictures of a window (at most 600 s), pictures through `sub_pic` |
| `Info.Titles` | `Info.titles`, plus `has_menus` |
| `Prefs` | languages, `wide` (menu scans and subtitle streams), `angle`, `dvd_region`, `dvd_parental`, `country` go to the navigator's registers; `low_power` is not used (the host transcodes) |
| `Media` of `session.NewMedia` with file extents | `new_media` with `Placer`: extents are `DiscFs::place` ranges (the file the bytes are in, absolute offsets; zero extents keep offset -1) |
| `Host`, `Handle`, `NewHost` | none: `guide`/`choose` are plain functions, the opener is `opener()` |
| `Info.Main` | `Info.main` |

## From the 0.9 server's session that the Go player lacked
- The viewer's remembered angle (`Prefs.angle`) is the navigator's start angle and wins again after a direct `Start::Title`.
- Region, parental level and country from `Prefs` reach the navigator's registers.
- Menu scans use `Prefs.wide` (the Go player forced wide).
- Subtitle stream numbers: wide video on a wide screen uses `wide`, wide video on a 4:3 screen `letterbox`, else `narrow`.
- A window of sub-pictures by time, with pictures that change colour or move (one event per state), clipped to the cell.
- `pointer` actions on a 1920 by 1080 frame (neither Go copy had them): the tap is scaled to the menu's frame and presses the button under it; a miss does nothing.

## Differences from Go
- `forced_stream`: Go sent `SPRM2 & 31`, which is 30 when subtitles are off (nothing). Now: the stream showing, else the one the viewer last
  chose, else the one in the viewer's subtitle language, else -1.
- Title streams are not scanned for scrambled packs as the 0.9 server did per stream; the disc is sampled once at `open` (as the Go player), and
  menus say `protected` when their scan finds a scrambled pack.
- A read that fails inside `Opened::menu` on a drive says "unreadable" as in Go.
- `TitleView.id` of a subtitle track is `0x20 + physical stream`.
- Errors inside a presentation become a `stop` presentation with `plain_reason` and `protected` set from `is_protected`.
- A range of a file that its place does not cover is an error ("part of ... isn't recorded on the disc") when media is built.

## Gaps in the session contract
1. No `Prefs` field for "obey the disc's locks" (the viewer turning them off): the session reports `locks` in the `TitleView` and does not enforce them; the player decides.
2. `Prefs.low_power` has no use in a DVD session (the transcoder owns it).
3. No guide or choose calls: the module needs routes of its own, built from `guide(&Opened)` and `choose`, and must pass the choice's angle and parental level in `Prefs.angle` / `Prefs.dvd_parental` when it opens the session, then `start(&chosen.start)`.
4. `Media` has no field for "the angle's own cells" or the title's language tracks outside the stream; `Track.id` is the substream id in the stream.
5. `Action` has no `ok`/`select` key values in the schema (the session accepts `enter`, `ok`, `select`, and `root`).
6. `art` frames (`f`) and `effect` pictures are for Blu-ray; DVDs give none.

## What the module must still do
- Mount `opener()` in the routes' config; build the guide route (`guide(&Opened::from_fs(...))`, JSON as `Guide`) and a choose route that resolves with `choose` and opens with the returned `Start`, angle and parental.
- Keep its own manifest (the Go `module.json` is gone) and decide `minServer`.
- Pass `Prefs` (languages, wide, angle, region, parental, country) from its settings.
- Hand `Media.extents` to the host transcoder as they are: zero extents have offset -1.
- Subtitles: serve `subs` windows of at most ten minutes and `subpic` keys (they may end in `.png`).

## The disc's locks (WittyDisc rev 05bfb5a)

The session enforces them (rust-discs' decision): unless `Prefs.ignore_locks`, an action a title's locks forbid
changes nothing and the presentation's `reason` says which lock (`locked_by`): next/prev and chapter steps ->
`skip`, a title jump to a chapter -> `chapter`, `audio`, `subtitle`, `angle`. Seeking and pausing are the player's
own and are reported in `TitleView.locks` for it to obey. Test: `player::tests::disc_locks_are_obeyed_unless_turned_off` (BIM-207).
