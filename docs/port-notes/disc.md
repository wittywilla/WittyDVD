# Port notes: open, interleave, runs, subtitles, menu, paths, testkit (branch port-disc)

Files: `open.rs`, `interleave.rs`, `runs.rs`, `subtitles.rs`, `menu.rs`, `paths.rs`, `testkit/{mod,fixture,synth,discs}.rs`.
The testkit is `pub`, compiled under `cfg(any(test, feature = "testkit"))`. No new dependencies.
Small edits outside my files: `navpack.rs` makes `Packet`, `pack_packets` and the PCI offset constants `pub(crate)`.

## Go name -> Rust name
| Go | Rust |
|---|---|
| `Opened`, `Open` | `Opened`, `Opened::open(path)`; `Opened::open_wrapped(path, wrap)`; `Opened::from_fs(Box<dyn DiscFs>, label)`; `Opened::new(disc, source, label, format)` |
| `Opened.Disc` | `Opened.disc: Arc<Disc>` (the navigator takes `Arc<Disc>`) |
| `openSource` | `open_source(Arc<dyn Source>, label, format)` |
| `Source`, `imageSource` + `folderSource` | trait `Source` (`read_ifo`, `vob_extents`, `open_file`, `close`, `describe`); one `DiscSource` over `Box<dyn DiscFs>` |
| `Space`, `SpaceFor` | `Space { domain, vts }`, `space_for` |
| `FileExtent` | `FileExtent { file, offset, length }`; `file` is the path on the disc, `offset` is inside that file |
| `Extents`, `RangeExtents`, `sliceExtents` | `extents`, `range_extents`, `slice_extents` |
| `Reader`, `spaceReader`, `readTolerant`, `ReadStats` | `reader(sp) -> Arc<dyn SectorReader>`, `SpaceReader` (private), `ReadStats` (JSON `badSectors`, `retries`), consts `READ_RETRIES`, `BAD_RUN_LIMIT`, `MAX_READ_SECTORS` |
| `readIFO`, `adopt`, `problems`, `plainIFOErr` | `read_ifo_pair`, trait `IfoFile` (private), `plain_ifo_err` (core) |
| `Menu`, `scanKey` | `Opened::menu(sp, first, last, &opts)` (cache of 512), `ScanKey` |
| `TitleSummary`, `TitleCell`, `Titles`, `Title`, `MainTitle` | same, `Disc::titles/title/main_title` |
| `nextTitlePGC` | `nav::next_title_pgc` (nav.rs ported it first; open.rs does not repeat it) |
| `CellRanges`, `CellExtents`, `vobuMap`, `resyncVOBU` | `cell_ranges`, `cell_extents`, `vobu_map`, `resync_vobu` |
| `TitleRuns`, `titleRuns`, `navPTM`, `scanLead` | `title_runs` (method and free fn with closures), `nav_ptm`, `scan_lead` |
| `CellSubpictures`, `CellSubs`, `Purpose` | `cell_subpictures` (returns `Arc<CellSubs>`), `CellSubs`, `AudioAttr::purpose`, `SubpAttr::purpose` |
| `SectorReader`, `MenuButton`, `MenuPicture`, `MenuScanOptions`, `ScanMenu`, `ErrNoNav` | same (`scan_menu`, `DvdError::NoNav`); `read_sectors(first: u32, count: i64)` |
| `TitleAngle`, `finishSummary`, `cellTimer`, `playedTitle`, `samePath` | `Disc::title_angle`, `finish_summary`, `CellTimer`, `played_title(&Arc<Disc>, number, RegisterOptions, fuel, hint) -> Option<Played>`, `same_path` |
| test generator | `testkit::{FxDisc, FxVts, FxPgc, FxCell, ...}`, `encode_vmg/encode_vts`, `FxDisc::{files, vfiles, write_folder, write_folder_at, write_image, write_image_at}`, `MemSource`, `open_fs`, `FaultySource`, `SynthDisc`, ready-made discs in `testkit::discs` (`simple_movie`, `decoy99`, `tv_disc`, `multi_angle`, `guarded_feature`, `feature28`) |

Errors: one enum `DvdError` (`NoNav`, `ShortRead`, `VobMissing`, `NoVideoTs`, `Io`, `Msg`), texts as Go's.

## Go test -> Rust test
| Go | Rust |
|---|---|
| `TestOpenFallsBackToBUP` | `open::tests::open_falls_back_to_bup` |
| `TestTableByTableFallback` | `table_by_table_fallback` (report half; the ranking half waits) |
| `TestChapterTableRebuilt` | `chapter_table_rebuilt` (MainTitle replaced by `Disc::title(1)`; nav half kept) |
| `TestCellsMendedFromAddressTable` | `cells_mended_from_address_table` (mending half) |
| `TestCellTimesEstimated` | `cell_times_estimated` (via `Disc::title(1)`; the "chapters decision" check waits) |
| `TestVOBSizeFromAddressTable` | `vob_size_from_address_table` (size half) |
| `TestTruncatedIndexFiles` | `truncated_index_files` (checks titles and the navigator instead of the ranking) |
| `TestSameFromFolderAndImages` | `same_from_folder_and_images` (sample = IFO reports + cells of the longest title instead of the ranking JSON) |
| `TestBadSectorsArePadded`, `TestDeadZoneIsBounded` | `bad_sectors_are_padded`, `dead_zone_is_bounded` |
| `TestUnreadableMenuSaysNothing` | `unreadable_menu_still_opens` (the ranking half waits) |
| `TestRealDisc` | `real_disc` (keeps the `WMS_TEST_ISO` skip) |
| runs_test.go (all four) | `runs::tests::title_runs_join_cells_of_one_recording`, `title_runs_keep_real_joins_apart`, `title_runs_length_comes_from_timestamps`, `scan_lead_cases` |
| `TestHighlightTiming`, `TestButtonGroups` | `menu::tests::highlight_timing`, `button_groups` |
| `FuzzNavPack` seed, `FuzzVOB` seeds | `open::tests::fuzz_nav_pack_and_vob_seeds` (without `cellButtons`) |
| `FuzzOpenDisc` seeds, `FuzzParseVMG/VTS` seeds | `fuzz_open_disc`, `fuzz_parse_seeds` (without the ranking) |
| `TestScratchedIndexFiles` | `scratched_index_files` (opens, titles, navigator; no ranking) |
New: `slice_extents_cuts_across_files`, `opened_is_send_and_sync`, `folder_without_video_ts_is_refused`, `reader_limits`, `from_fs_reads_a_folder_disc`, `titles_by_chapters_and_by_commands`, `scan_menu_errors`, `with_default_rules`, `purposes`, synth tests (folder, images, JSON).

## Tests left, and what they wait on
- `TestMainTitleSkipsDecoys`, the ranking halves of the robust tests above, `TestScenarios`, `TestRankingInvariants`, `FuzzParseVMG/VTS/OpenDisc` ranking checks, `TestExportSyntheticDiscs` (needs `scenarios` and `Analyze`): heuristics.go. `SynthDisc`, `ENV_SYNTH_OUT` and the writers it needs are in the testkit already.
- `TestImageOverFourGigabytes`: needs absolute image offsets (see gap 1); the 7 GiB sparse image part would also need the ranking sample.
- `FuzzVOB`'s `cellButtons` call: reach.go/episodes.go (wherever `cellButtons` lives).

## DiscFs gaps (for WittyDisc)
1. No extents of a file inside an image. `FileExtent` therefore names a file of the disc with file-relative offsets, read through `DiscFs::open`. A consumer that hands raw byte ranges of an image to an external demuxer needs `DiscFs::extents(path) -> Vec<(image_offset, len)>` and the image's path. Go's "part of it isn't recorded on the disc" error cannot be raised either.
2. No format name of an image (`img.Format`): `Opened.format` is `"image"` or `"folder"`.
3. `read_file` cannot return the bytes read before a fault (Go's "partial IFO" case): `Source::read_ifo` has the shape for it (`SourceError.partial`), `DiscSource` never fills it.
4. `DiscFs::find` is a linear scan that builds a key per entry; `DiscSource` indexes the file list once.
5. The label of a folder given as the VIDEO_TS folder itself is the parent's name.

## Differences from Go
- No global hook for opening VOB files: `Source::open_file` is the hook, and tests wrap the source (`FaultySource`, `Opened::open_wrapped`). No global mutable state.
- `ScanMenu` gave `(nil, nil)` on a short read, which `Menu` then dereferenced; Rust returns `DvdError::ShortRead`.
- `ReadSectors` returns `Err` (not partial data plus an error) when a file can't be opened part-way.
- `MenuButton.select/action` and `MenuPicture.normal` are `Option<Arc<RGBA>>` so cached pictures copy cheaply; `MenuPicture` has no JSON (as Go: no tags).
- `Opened` has no `rank`/`rankOnce` yet: heuristics adds `OnceLock<Ranking>`. `Disc::main_title` calls `Disc::ranked_main_title` (`todo!`, `PORT-TODO(heuristics.go)` in paths.rs).
- `deterministic_rand` (heuristics.go) lives in paths.rs as a xorshift, not Go's generator; `ABSURD_CELL_SEC` is private to paths.rs; heuristics may move both.
- `played_title` takes `&Arc<Disc>` (the navigator shares it) and catches a navigator panic as Go's `recover` did.
- Testkit: `*int` -> `Option`, `map[int][]PTT` -> `BTreeMap`, sorts are stable, `Rng` is xorshift (Go used `math/rand`), `TempDir` is a small RAII type, folder names in extents are disc paths.

## WittyDisc rev 2c13d68

- IFOs are read with `DiscFs::read_file_partial`: bytes read before a fault come back in `SourceError::partial`,
  as Go's reader gave them (gap 3 closed).
- `Opened.format` is `DiscFs::format()`: `udf`, `iso9660` or `folder` (a bridge disc reads as `udf`) (gap 2 closed).
- `DiscFs::place(path)` gives a file's extents in the image (gap 1): the player session builds `Media` with it.
