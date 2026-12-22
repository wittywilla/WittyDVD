# Port notes: core (ifo, tables, vm, consistency)

Crate `witty-dvd`, files `src/ifo.rs`, `src/tables.rs`, `src/vm.rs`, `src/consistency.rs`. All are re-exported at the crate root.

## Conventions
- Go `int` is `i64` everywhere (public fields, offsets, counts); sector numbers stay `u32`.
- Go enum constants lose their prefix (`LinkTopCell` is `LinkOp::TopCell`, `DomainFP` is `Domain::Fp`, `ResultLink` is `ResultKind::Link`). JumpOp keeps the `Jump`/`Call` word: `JumpTt, JumpVtsTt, JumpVtsPtt, JumpSs, CallSs`.
- `Command` is `pub struct Command(pub [u8; 8])` (Debug, Clone, Copy, PartialEq, Eq, Hash, Default).
- Go `Result` is `RunResult` (it would shadow `std::result::Result` through the root glob re-export).
- `Sector` is `SECTOR: usize`; `Sprm*` are `SPRM_*: usize`; `tbl*` are `TBL_*`.
- `PGCEntry.pgc` is `Option<Arc<PGC>>`: rows that share a chain share the `Arc`. To change a shared chain, clone it, change it, and put the new `Arc` in every row that held the old one (see `check_vts`). `VMG.first_play` is a plain `Option<PGC>`.
- `Disc.vmg` is `Option<VMG>` (Go allowed nil); `Disc.vts` is `BTreeMap<i64, VTS>`.
- `VMG.diag` / `VTS.diag` are `Option<IfoDiag>`: `None` is Go's nil map (a disc built by hand). `IfoDiag(pub HashMap<&'static str, TableDiag>)` with `new/set/get/usable`; `get` of an absent name gives the zero value (missing).
- Private Go fields are `pub` (the crate has no other way to share them between modules): `VTS.vobus`, `menu_vobus`, `time_maps`, `PGC.unreadable`, `Registers.fuel`, `clock_frac`, all `Instr` fields.
- Go `VTS.VOBUs` (count) is `vobu_count`, because the snake case of `VOBUs` collides with the private `vobus` list.
- `ParseVMG`/`parseVMG` are `parse_vmg(b)` / `parse_vmg_with(b, &mut Budget)`; same for `parse_vts` / `parse_vts_with`.
- `Registers.Rand` is `rand: Arc<dyn Fn() -> f64 + Send + Sync>`; `NewRegisters(o)` is `Registers::new(&RegisterOptions)`; `RegisterOptions.rand` is an `Option`. The default source is a small xorshift seeded by `RandomState` (no `rand` crate). `fuel` is `Option<Arc<AtomicI64>>`, shared by clones as Go's `*int64` was.
- `Disc.CrossCheck` is `Disc::cross_check(&mut self)`; `checkTitle` is the free fn `check_title(&mut BTreeMap<i64, VTS>, &mut TitleSearch)`.
- `Disc.IFOReports` is `ifo_reports`; `MenuTypes` map is `MENU_TYPES` array + `menu_type(name)`.
- `ErrBadIFO` is `IfoError::Malformed(String)` (Display `dvd: malformed IFO: ...`; match on the variant for `errors.Is`).

## Types and functions ported from files that are not mine (do not define twice)
| Go | Rust | where |
|---|---|---|
| `cellRange` (heuristics.go) | `CellRange { first, last }` | tables.rs |
| `plainIFOErr` (open.go) | `plain_ifo_err(&dyn Display) -> String` | ifo.rs |
| `pluralWord` (heuristics.go) | `plural_word(n, one, many)` | consistency.rs |
| `IFOReport` (declared in ifo.go, used by open.go) | `IFOReport` | ifo.rs |
| `TableReport`, `Repair` | `TableReport`, `Repair` | tables.rs, consistency.rs |
`pluralNoun` is not ported (consistency.go does not use it). `go_hex(i64)` in ifo.rs prints `%#x` the way Go does for negatives.

## PORT-TODO
None.

## Go name to Rust name to covering test
| Go | Rust | test |
|---|---|---|
| `Registers`, `NewRegisters`, `Tick`, `Clone`, `read`, `spend` | `Registers`, `Registers::new`, `tick`, `clone`, `read`, `spend` | `vm_system_commands`, `vm_arithmetic` |
| `RegisterOptions`, `code2` | same | `vm_special_commands`, `parse_parental_and_sizes` |
| `Decode`, `Instr.String`, `Link.String`, `Jump.String` | `decode`, `Display` impls | `decode`, `vm_reserved_bits` |
| `Run`, `RunOptions`, `Result`, exec/doSet/doSystem | `Registers::run`, `RunOptions`, `RunResult`, `exec` | `run`, `vm_*` |
| `decodeCached` | `decode_cached` (Mutex map, cleared at 16384) | `run` |
| `PGC.SetsHighlight` | `PGC::sets_highlight` | none in Go either |
| `dvdTime`, `bcd`, `langCode`, video/audio/subp attrs | `dvd_time`, `bcd`, `lang_code`, `parse_*_attr` | `time_field_is_bounded` |
| `ParseVMG`, `ParseVTS`, `parsePGC`, `parsePGCIT`, `parsePGCIUT`, `parsePTT`, `parsePTLMAIT` | `parse_*` | `parse_parental_and_sizes` (PGCIT, PTT, PTLMAIT) |
| `Disc.ParentalMask`, `Region`, `vobSectors` | `parental_mask`, `region`, `vob_sectors` | `parse_parental_and_sizes` (ParentalMask) |
| `parseCADT`, `parseADMAP`, `parseTMAPTI`, `timeMap.at`, `cellIndex`, `isVOBUStart`, `nextVOBU` | same in snake case | `vobu_lookups` (VOBU fns); the rest are covered by Open tests, left for later |
| `CrossCheck`, `checkVTS`, `mendCells`, `rebuildPTT`, `pttValid`, `angleCount`, `checkTitle` | `cross_check`, `check_vts`, `mend_cells`, `rebuild_ptt`, `ptt_valid`, `angle_count`, `check_title` | none in Go outside Open/fixture tests; left for later |

## Go test to Rust test
| Go | Rust |
|---|---|
| `TestVMArithmetic`, `TestVMSwap`, `TestVMCombinedCommands`, `TestVMSystemCommands`, `TestVMSpecialCommands`, `TestVMReservedBits`, `TestVideoModeRegister` | `vm::tests::vm_arithmetic`, `vm_swap`, `vm_combined_commands`, `vm_system_commands`, `vm_special_commands`, `vm_reserved_bits`, `video_mode_register` |
| `TestDecode`, `TestRun` (dvd_test.go) | `vm::tests::decode`, `vm::tests::run` |
| `TestParseParentalAndSizes`, `TestTimeFieldIsBounded` (ifo_test.go) | `ifo::tests::parse_parental_and_sizes`, `time_field_is_bounded` |
Left for later (need `Open`, `MainTitle` or the fixture generator): `TestOpenFallsBackToBUP`, `TestMainTitleSkipsDecoys`, and the others in dvd_test.go (`TestSPUDecode`, `TestPCIButtonLayout`, `TestRealDisc`, `BenchmarkRun`). `cmd(...)` helper is `vm::testing::cmd(&[u8])` (cfg(test), crate-visible). Test helpers `testVMG`/`testVTS` are private to `ifo::tests`.

## Differences from Go
- Nil slices serialise as `[]`, not `null`, in JSON.
- `VMG.provider` uses lossy UTF-8 (Go kept raw bytes).
- `Reader::bytes` outside the file returns zeros up to 256 bytes (callers use at most 32).
- `Tick` converts with `as i64` (saturating) where Go's float-to-int was undefined for huge values.
- The sort in `CellIndex::new` is stable (Go's was not), so equal `first` rows keep table order.
- `check_vts` mends a shared chain once through a clone and swaps the `Arc` in every row (same counts as Go's pointer-keyed `done` map); it replaces the `Arc` only if the chain changed.
- Cargo: `witty-isofs` and `witty-disc-session` are commented out in both manifests and workspace `members` is `["crates/witty-dvd"]` in this worktree, as briefed.
