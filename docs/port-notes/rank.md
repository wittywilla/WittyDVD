# Port notes: ranking (heuristics.go, reach.go, episodes.go, analyze_open.go; branch port-rank)

Files: `heuristics.rs`, `reach.rs`, `episodes.rs`, `analyze_open.rs` (all re-exported at the crate root), tests in
`rank_tests.rs` (cfg(test)) and the ranking halves restored in `open.rs`'s tests. `Opened` gained
`rank: OnceLock<Ranking>`; `paths.rs` lost its `PORT-TODO` (`Disc::ranked_main_title` is in heuristics.rs), and
`ABSURD_CELL_SEC` is now `pub`. `tables::CellRange` gained `Hash`.

## Go name -> Rust name
| Go | Rust |
|---|---|
| `Flag` and `FlagMain`... | `Flag(pub u32)`, `Flag::MAIN`, `DECOY`, `MENU_TARGET`, `MENU_PLAY`, `FIRST_PLAY`, `INTRO`, `EPISODE`, `PLAY_ALL`, `DUPLICATE`, `SHUFFLED`, `OUT_OF_RANGE`, `REPEATS`, `CELL_SPAM`, `LOOP`, `ABSURD`, `BAD_CHAPTERS`, `FROM_BACKUP`, `ALTERNATE`, `UNLISTED`, `HOLLOW`, `OVERLAP`, `UNREACHABLE`, `ASSEMBLED`, `PART`, `NO_VIDEO`, `TRUNCATED`, `NONE`; `has`, `any`, `names`, `Display`, `\|`, `&`, JSON = list of names |
| `ClassMain`... | `CLASS_MAIN`, `CLASS_PLAY_ALL`, ... (`&str`) |
| `Evidence`, `Candidate`, `Episode`, `Ranking`, `Weights`, `DefaultWeights`, `RankOptions` | same names; `Candidate.TitleNum` is `title_num`, `Ranking.Candidate(n)` is `candidate(n)`, `DEFAULT_WEIGHTS`, `Weights.loop_` |
| `Candidate.Summary()` | `Candidate::summary() -> Option<&TitleSummary>` (held as `Arc`) |
| `Disc.Analyze(opt)` | `Disc::analyze(&self, &RankOptions) -> Ranking` (clones the disc once into an `Arc`, the navigator shares it); `analyze_shared(&Arc<Disc>, &RankOptions)` does not |
| `RankTitles`, `Explain`, `Episodes` | `Disc::rank_titles`, `Disc::explain`, `Disc::episodes`; `Ranking::explain` |
| `Opened.Analyze`, `RankOptions` (method), `menuButtons`, `menuTargets`, `cellButtons` | `Opened::analyze(&self) -> &Ranking` (cached), `Opened::rank_options`, `menu_buttons`, `menu_targets`, `cell_buttons` (free fn) |
| `ButtonCommand` | `ButtonCommand` (JSON: domain as a number, cmd as 8 numbers, as Go) |
| `reach`, `reachable`, `fallsThrough` | `Reach`, `Disc::reachable(&[ButtonCommand])`, `falls_through` |
| `Version`, `Playlist`, `PlaylistSegment`, `Decision` | same; `Ranking.Why` is `why: Option<Decision>` (a copy of `decisions[0]`) |
| `fmtDur`, `round1`, `pluralWord` (core), `pluralNoun` | `fmt_dur`, `round1`, `plural_word`, `plural_noun` |
| `followToTitle`, `titleLength`, `firstPlayTarget`, `globalTitleOf`, `pgcChainLoops` | `follow_to_title`, `Disc::title_length`, `first_play_target`, `global_title_of`, `pgc_chain_loops` |
| `analysis` (and `feat`) | `Analysis` and `Feat` (crate private); `feat.c` is an index `ci` into `r.candidates` (feats stay in title order, candidates are sorted) |
| limits | `MAX_REACH_WORK`, `MAX_REACH_NODES`, `MAX_CHAIN`, `MAX_SHUFFLE_REFS`, `MAX_VERSIONS`, `MAX_PLAYLIST_SEGMENTS`, `MIN_SEGMENT_SEC`, `ANALYSIS_FUEL`, `ANALYSIS_WORK`, `MAX_BUTTON_*`, durations as `MIN_FEATURE_SEC` etc. |

## Go test -> Rust test (all in `rank_tests.rs` unless noted)
| Go | Rust |
|---|---|
| `TestDecoyWarning`, `TestMenuPlayButton`, `TestCorruptIFOGoodBUP`, `TestLoopingChainAndBadChapters`, `TestFlagJSON`, `TestRankEmpty` | `decoy_warning`, `menu_play_button`, `corrupt_ifo_good_bup`, `looping_chain_and_bad_chapters`, `flag_json`, `rank_empty` |
| `FuzzRankTitles` (seeds) | `fuzz_rank_titles` (the seeds plus scratched copies of every scenario disc) |
| `TestScenarios` (24 scenarios) | `scenarios_all`; `TestRankingInvariants` | `ranking_invariants` (12 rounds) |
| `TestShortAnimationsAreNotDecoys`, `TestFeaturettesBesideAFilmAreNotEpisodes` | `short_animations_are_not_decoys`, `featurettes_beside_a_film_are_not_episodes` |
| `TestStressDiscIsBounded`, `TestDryRunsAreBounded` | `stress_disc_is_bounded`, `dry_runs_are_bounded` |
| `BenchmarkOpenStressDisc`, `BenchmarkAnalyze*` | `bench_analyze` (`#[ignore]`, timed once each) |
| `TestExportSyntheticDiscs` | `export_synthetic_discs` (skips without `WITTYDVD_SYNTH_OUT`) |
| `TestMainTitleSkipsDecoys` | `main_title_skips_decoys` |
| ranking halves of `TestTableByTableFallback`, `TestChapterTableRebuilt`, `TestCellTimesEstimated`, `TestCellsMendedFromAddressTable`, `TestVOBSizeFromAddressTable`, `TestTruncatedIndexFiles`, `TestSameFromFolderAndImages` (sample), `TestBadSectorsArePadded`, `TestUnreadableMenuSaysNothing`, `TestScratchedIndexFiles`, `FuzzOpenDisc`, `FuzzParseVMG/VTS` | restored in `open::tests` (same names as before; seeds are now `rank_tests::seed_discs_all()`, all scenario discs but the two big ones) |
| `FuzzVOB` `cellButtons` call | `open::tests::fuzz_nav_pack_and_vob_seeds` |
| `TestImageOverFourGigabytes` | `open::tests::image_over_four_gigabytes` |
New: `fuzz_vm_reach_and_falls_through` (the reach half of `FuzzVM`, plus `ButtonCommand` JSON), `fmt_dur_and_floats_match_go` (checks `fmt_dur` and the `%+.1f`, `%.0f`, `%.1f` texts).

## Tests changed, and why
- `five hundred fake program chains` and `addDecoys` draw random numbers: Go's `math/rand` sequences are not reproduced (`testkit::Rng`). The expectations are properties (main, decoy counts), and they hold.
- `TestStressDiscIsBounded` no longer bounds the bytes allocated (no counter in Rust); the time guard is 120 s (debug build) instead of 15 s.
- `TestImageOverFourGigabytes`: `Opened::extents` gives file-relative extents, so one 4.6 GiB VOB is one extent, not two; the total length is checked. Absolute offsets (`DiscFs::place`) are not needed for it.
- `TestRankEmpty`: the nil `*Disc` case does not exist in Rust; `Disc::default()` has no VMG and gives no candidates.
- `TestExportSyntheticDiscs` and the scenarios' `damage` take `&mut MemFiles`.

## Differences from Go
- Reasons texts are as Go's, except the two warnings that named protection products (`ARccOS, RipGuard and similar`): the product names are dropped ("a structure-protection pattern", "structural copy protection").
- Floats print as Go does (checked by `fmt_dur_and_floats_match_go`; ties go to even on the exact binary value in both).
- The deterministic random source is `paths::deterministic_rand` (xorshift), not Go's `rand.NewSource(1)`; no test depends on the values.
- A panic in a dry run is caught (`catch_unwind`) as Go's `recover` did; an analysis never takes the disc down.
- `Ranking.why` is a copy of `decisions[0]` (Go pointed at it).
- Sorts of floats use `total_cmp` (with -0 folded into 0) so a NaN can never make `sort_by` panic.
- `Reach.depth` and `Reach.direct` are `BTreeMap`s, so the lists come out sorted without a sort.
- `cell_buttons` counts hops as Go's loop did (the cell's last step is not counted).
