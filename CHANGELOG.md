# Changelog

What changed in WittyDVD, newest first. What changed before it had a repository of its own is in the
[WittyMediaServer changelog](https://github.com/wittywilla/WittyMediaServer/blob/master/CHANGELOG.md).

## Unreleased

- **A scene picture made again shows at once**, instead of the old one the browser kept.
- **Bonus material is only bonus material.** The page leaves out decoys, copies, other cuts and a few seconds of video. Other modules get each title's name, class, bonus mark, picture, sound and subtitles through `disc.playback.dvd` 1.3.0.

## 0.10.0

### What's new

- **Fixed:** the library check also looks at DVDs the server or the module's own scan found.
- **DVD and Blu-ray players can be on together.** The shared feature other modules use is now `disc.playback.dvd`.
- **Fixed:** a DVD the server named as a film or a show now plays in this player, and the sections on its page load again.
- **Choosing what is on a disc also sets the item's kind,** a film or a series.
- **Raw and compressed disc images play,** the host reading their sectors from the module.
- **Rust, on module API 7, for WittyMediaServer 0.10.** Every part is Rust now, with every feature it had: the
  engine (`witty-dvd`) and the module (`wittydvd`). The module owns what the server used to do for DVDs: the disc
  sessions (through WittyDisc's `witty-disc-routes`), the region, parental and language settings, and the analysis
  cache.
- **One engine for the server and the player.** WittyMediaPlayer links `witty-dvd` in-process; the separate player
  program is gone.
- **The disc's own locks are obeyed** by the session unless the viewer turns them off.
- **Per-disc dialogs from WittyDisc.** "Disc settings" (start with the menu or the film, the insert animation) and
  "Name titles and scenes" are in a DVD's menu, the same for every disc module. The names are kept in WittyDisc's
  shared store, and WittyDVD's own labels route (`PUT /discs/{item}/labels`) is gone. Play opens the module's disc
  player (`/play/disc/wittydvd/{item}`) in every app.
- **Menus go on without a gap.** The menu that follows a disc's intro is prepared while the intro still plays.
- **"Disc settings" is in an administrator's menu only.** Others could open it and change nothing.
- **What is on the disc.** When an administrator says in "Disc settings" that a disc is a movie or a TV series, it is said on its item too, and a library can be grouped by it.
- **A change of someone's limits counts at once.** A disc they may no longer see is closed, and its stream ended. The module asks for `users.read` for it.
- **The log topics work.** Turned on, they say every step of the navigator, each menu read and button pressed, with no path, title or name in them.
- **Fewer requests.** A disc read from one place on is read ahead by up to half a megabyte, one such piece for all its files, and a jump drops it.
- **A damaged disc can't make its report or its guide endless:** at most 50 dead ends of menus are listed, 16 versions, 64 episodes, and a few warnings and repairs, with the rest counted, as before the move to Rust.
- **Small and idle.** About 2 MB when idle, no CPU, and stopped when nobody needs it. The worst test disc is opened
  and ranked within a counted memory budget.
- **Diagnose a DVD that isn't in a library.** An administrator picks a folder or a disc image, and WittyDVD says what is
  on it, what is damaged, and whether it is copy-protected.
- Scrambled discs are still refused, and nothing is ever decrypted: the server checks every pack a stream reads.

## wittydvdplayer 0.5.0

- The player module declares module API 6 and says it is stable, so WittyMediaPlayer on WittyModule 0.6.0 uses it. Built on wittydvd 0.6.0, WittyModule 0.6.0 and WittyDisc 0.4.0. Its `minServer` and `maxServer` are still the versions of WittyMediaPlayer it fits (0.1.0 to 0.1.x). Encrypted discs are refused as before.

## 0.6.0

### What's new

- **Made for WittyMediaServer 0.9.** Module API 6, built with WittyModule 0.6.0, for servers 0.9.0-alpha to 0.9.x. Servers 0.8.x keep the 0.5.x line.

## 0.5.3

- **Updated dependencies:** github.com/wittywilla/wittydisc from 0.2.1 to 0.3.3; actions/setup-go from 7.0.0 to 7.1.0.

## 0.5.2

- Nothing changes in how DVDs play: this release only tidies the module's tests.

## Developer notes for 0.5.2

- The unused test helper `writeDir` is gone from `fixture_test.go` (staticcheck U1000). CI's `needs-bump` counts test files, hence the version.

## wittydvdplayer 0.4.0

- The player module declares module API 5, so WittyMediaPlayer on WittyModule 0.5.x uses it. Built on wittydvd 0.5.1, whose engine has no network code, and WittyDisc 0.3.2.

## 0.5.1

- The engine (package `wittydvd`) no longer links the module's service: its commands are described by the new package `commands`, which has no networking, so WittyMediaPlayer's helper contains no network code. A test keeps it so.
- Tests: TestDual closes the database it leaves open, so the tests pass on Windows (#4).

## 0.5.0

- Built on WittyModule 0.5.4 and module API 5.
- WittyLog: the module declares its own log options (`nav`, `menus`) in `module.json`; the server no longer lists them for it.
- **WittyDVD 0.5.0: module API 5.** A DVD's page is WittyDVD's own: its routes at `/api/modules/wittydvd/discs/{id}` (the page), `/analysis` (why a title is the film, and an administrator's "Rank again"), `/choice` (an administrator's choice of film, and forgetting it) and `/labels` (the names of its titles and chapters), and the sources of its sections in every app, answered by its service. The commands those rows run are its own (`wittydvd.choose`, `wittydvd.clearChoice`, `wittydvd.rank`). The names given to titles and chapters are kept in its own database (`labels.db`), starting empty; removing WittyDVD asks whether to keep them. What only the server keeps and checks, the disc's ranking from this module's helper and an administrator's choice of film, it asks the server's host API for. The same program is the helper for one disc and the service: the service reads no disc. The player, with the disc's own menus, is WittyDisc's.
- **WittyDVD 0.4.0:** a DVD's page in every app comes from this module's `sdui.json`: Feature Presentation, Scenes, Episodes, Other versions, Bonus material, Disc menus, Why this title, Diagnosis and the refusal of an encrypted disc, as sections between the title's header and its cast. The player stays the app's own.
- **WittyDVD 0.4.0:** built for module API 4: it carries `sdui.json` (its theme scope, for the theme editor), kept equal to `UI()` by a test. Its pages stay the server's own disc pages.
- **WittyDVD 0.4.0:** a part of a file an image doesn't record (WittyDisc 0.2.1 gives it no place on the image) is refused with a message rather than streamed from the wrong bytes.
- **WittyDVD 0.4.0:** The title ranking engine, table-by-table index reading with cross-table repair, padded unreadable sectors and the `analyze` and `readStats` calls listed above, for WittyMediaServer up to 0.8.x. The synthetic discs can be written out for other projects' tests (`WITTYDVD_SYNTH_OUT`). Checked against images of pressed film discs, which showed two mistakes, both fixed: short titles of sub-second cells that the menus play (frame-by-frame animations) were called cell-spam decoys and the disc copy-protected, and a film's featurettes of about one length were called a TV disc's episodes.
- `wittydvdplayer` 0.3.0: the player module answers two new calls, `guide` and `choose`: the ranked main title with why and how sure, the feature's whole length, its versions (angles, parental cuts, other cuts), a TV disc's episodes, the other titles, warnings, repairs and padded sectors. A film the disc chains through several titles, or that only its commands put together, plays as one stream in the engine's order.

- **Title mapping:** a scoring engine ranks every title and explains its choice (`Disc.RankTitles`, `Disc.Analyze`, `Disc.Explain`, `Opened.Analyze`, and `wittydvd rank`). `MainTitle` uses it and keeps its signature. See `docs/TITLE-HEURISTICS.md`.
  - A title is read from its chapter table and by a bounded dry run of its own commands, and the reading that shows more real video is kept: a film that only `LinkPGCN` commands put together is found.
  - Decoys are told by cells that are replayed, shuffled, out of range, zero-length, hollow, overlapping or missing from the title set's own cell address table, by chains that loop, by title sets with no video files, and by titles no command and no menu button leads to. A scrambled title loses the credit for video that other titles play in order.
  - What the disc itself does counts for most: a dry run of first play, of each button of the first menu, and a static reading of every command and button for what can be reached at all.
  - A film cut into titles that play on into each other is one feature (`Ranking.Feature` lists exactly what to play). Camera angles, cuts chosen by parental level and alternate cuts are listed (`Ranking.Versions`).
  - **TV discs:** `Disc.Episodes` finds the episodes in viewing order and the play-all title. A play-all title that is the only way to its episodes is split, by program chain or by VOB.
  - Every decision comes with a confidence and its evidence as data (`Ranking.Why`, `Ranking.Decisions`, `Candidate.Evidence`).
- **Index files, table by table:** each table of an IFO is read by itself, and one that is damaged in one copy is taken from the other (`Disc.IFOReports` says which). The cell address tables, VOBU maps and time maps are now read too. The tables are checked against each other and mended where one can mend another (`Disc.CrossCheck`, `Disc.Repairs`): chapter lists rebuilt from program chains, cells from the cell address table, counts and sizes from the tables that agree. Chapter times fall back on programs, and cell times on the time map.
- **Unreadable sectors** are tried again, then passed on as zeros and counted (`Opened.ReadStats`). An interleaved cell carries on from its next VOBU.
- **Folders:** a `VIDEO_TS` folder is found whatever case its name is in, and a folder that holds the index files directly is opened.
- **Limits:** every table read is bounds-checked without overflow on 32-bit builds, and one budget bounds the program chains and cells of a whole disc. A PGCIT may hold 8192 rows (it was 1000), and rows that point at the same chain share it. A disc of 99 titles and 2941 program chains opens in about 17 ms and ranks in about 65 ms.
- **Fixed:** a time field whose bytes aren't decimal digits, as junk cells' often are, read as up to 165 hours, and a server refuses a whole disc for one such cell. It now reads as at most 99:59:59. One `ReadSectors` call returns at most 64 MiB.
- **For servers:** the helper answers `analyze` with the ranking as JSON and `readStats` with the sectors padded. Both are new calls; nothing else on the wire changed, and the new fields of the disc's structure are ignored by an older server.
- The diagnose report ranks the titles with their confidence and reasons, lists what was mended in the index, and warns about structure-protection decoys.
- None of this bypasses CSS. Scrambled discs are still refused, nothing is decrypted, and no decryption library is linked or loaded. See `docs/QUIRKS.md`.
- Tests write their own discs: a generator makes index files, sparse VOBs that hold only NAV packs, and whole discs as folders or UDF, ISO 9660 and bridge images. There is one disc for each obfuscation pattern, property tests that renumber titles and add decoys, tests that damage tables and sectors, and a fuzz target for each parser. **No physical disc has been through any of it.**
- **Changed for callers of the library:** `ParseVTS` no longer fails on a damaged PGCIT: the table comes back empty or with empty chains in the damaged rows (`PGCEntry.Damaged`). `Disc.Title` follows a title into the next chain its chapter table names when the chain has no next link, as the navigator already did, and keeps a chapter's number when its entry names nothing. `ReadSectors` on an opened disc pads unreadable sectors instead of failing.

- **WittyDVD 0.3.1:** The checksums it records are those of what was published. 0.3.0 was never released.

- The copy for WittyMediaPlayer (`wittydvdplayer`) goes to 0.2.0, on module API 3.
- The helper is now the only way a server reaches WittyDVD, with no copy compiled in. It says a disc's label and format when opening it, and draws subtitles itself (`spu`).
- WittyDVD is now a project of its own, developed and released from this repository.
