# nav.go -> nav.rs

The navigator: `Nav`, `NavOptions`, `Step`, `StepKind`, `TitleInfo` and the state machine, with Go's names in
snake_case (`NewNav` -> `Nav::new`, `CellEnded` -> `cell_ended`, `PressButton` -> `press_button`, `MenuKey` ->
`menu_key`, `OpenMenu` -> `open_menu`, `PlayTitle` -> `play_title`, `NavTimerFired` -> `nav_timer_fired`, …).
Private `fromVM` is `action_of_vm` (clippy's naming rule). Steps are shared as `Arc<Step>`.

| Go test | Rust test |
|---|---|
| TestRandomPGC | nav_tests::random_pgc |
| TestRandomPGCStill | nav_tests::random_pgc_still |
| TestParentalBlock | nav_tests::parental_block |
| TestMenuLanguageFallback | nav_tests::menu_language_fallback |
| TestJunkCells | nav_tests::junk_cells |
| TestChapterTableNamesMissingPGC | nav_tests::chapter_table_names_missing_pgc |
| TestNavTimer | nav_tests::nav_timer |
| TestCallSSResumeCell | nav_tests::call_ss_resume_cell |
| TestLinkNextPGAtLastProgram | nav_tests::link_next_pg_at_last_program |
| TestRegionRegister | nav_tests::region_register |
| FuzzNav (seeds) | nav_tests::fuzz_nav (seeded random discs and scripts; the parsed-IFO seeds run with the open tests) |

New: `nav_is_send`, `clone_is_independent`.
