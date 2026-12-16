# Port notes: navpack.go and spu.go (branch port-leaf)

Files: `crates/witty-dvd/src/navpack.rs`, `spu.rs`, `shared_leaf.rs` (stand-ins). The worktree's
workspace `members` and the two git dependencies were changed only to build here; the merge restores them.

## Go name to Rust name

| Go | Rust |
|---|---|
| `Button`, `Look`, `ButtonGroup`, `PCI`, `DSI`, `NavPack`, `SPUUnit`, `StreamScan`, `PackScanner` | same names; fields snake_case (`NavLBN` -> `nav_lbn`, `VOBUEnd` -> `vobu_end`, `ColorScheme` -> `color_scheme`) |
| anonymous `PCI.Schemes[i]{Select, Action}` | `Scheme { select, action }` |
| `ButtonGroup.Type` | `r#type` (JSON `"type"`) |
| `ParsePCI`, `ParseDSI` | `parse_pci`, `parse_dsi` (return `Option`) |
| `PackScrambled` | `pack_scrambled` |
| `readPTS` | `read_pts` (`pub(crate)`) |
| `NewPackScanner`, `(*PackScanner).Feed` | `PackScanner::new`, `PackScanner::feed` |
| `ScanSectors` | `scan_sectors` (returns `StreamScan` by value) |
| `SPU`, `ColConLines`, `ColConColumn`, `RGBA` | same names; `ColCon` field -> `col_con` |
| `ErrSPU` | `ERR_SPU` (text prefix) and `SpuError(String)`, displayed as `dvd: malformed sub-picture: <detail>` |
| `DecodeSPU`, `DecodeSPUFrames` | `decode_spu`, `decode_spu_frames` |
| `YCrCbToRGB` | `ycrcb_to_rgb` |
| `(*SPU).Render`, `RenderRect` | `SPU::render`, `SPU::render_rect` (palette `&[u32; 16]`, look `Option<&Look>`) |
| `(*RGBA).Crop`, `Opaque` | `RGBA::crop`, `RGBA::opaque` |

Constants kept (private): `pciMin`, `btnSize`, `maxButtons`, `pci*` offsets, `dsiNextVideo`, `spu*` commands.
Only `Button` and `ButtonGroup` have JSON tags in Go, so only they derive serde (tags as Go, `-` = `skip`).

## Go test to Rust test

| Go | Rust |
|---|---|
| `TestNavPackFields` | `navpack::tests::nav_pack_fields` |
| `TestPCIButtonLayout` (dvd_test.go) | `navpack::tests::pci_button_layout` (the `Decode(cmd).String()` check compares the 8 command bytes instead; the decoder is in vm/ifo) |
| `TestSPUDecode` (dvd_test.go) | `spu::tests::spu_decode` |
| `TestSPUFrames` | `spu::tests::spu_frames` |
| `TestSPUColCon` | `spu::tests::spu_col_con` |
| `TestSPUBadSequences` | `spu::tests::spu_bad_sequences` |
| `FuzzParsers` (arms 2, 3, 4; their seeds) | `navpack::tests::fuzz_parsers` |
| `FuzzNavPack` (seeds `make(Sector)`, `make(0x3d4)`, plus hostile/scrambled packs) | `navpack::tests::fuzz_nav_pack` |
| `FuzzSPU` | `spu::tests::fuzz_spu` |
| (part of `TestButtonGroups`: ParsePCI only) | `navpack::tests::button_groups_parse_pci` (extra) |

Not ported, not mine (need other files):
- `TestHighlightTiming`, `TestButtonGroups` (the `ScanMenu` half): need `ScanMenu` (menu.go).
- `FuzzNavPack` seed `navAt{...}.pack()`: needs the synthetic disc generator.
- `FuzzParsers` arms 0 and 1 (`ParseVMG`, `ParseVTS`) and `FuzzNav`, `FuzzVOB`: other files.

## Stand-ins in shared_leaf.rs

- `pub const SECTOR: usize = 2048;` (Go `Sector`, ifo.go)
- `pub struct Command(pub [u8; 8]);` with `Debug, Clone, Copy, PartialEq, Eq, Hash, Default`.

The merge should delete the file and point `use crate::shared_leaf::{Command, SECTOR}` in navpack.rs at the real ones.

## Differences from Go and why

- Go `int` fields are `i32` (all values are small: 12-bit coordinates, bytes, 16-bit ids); sizes and offsets inside functions are `usize`.
- `SPU.pixels` is `Arc<[u8]>`: Go shares one slice between the frames of a bitmap; this keeps that without copying and stays `Send`.
- `SPU.stop_sec` and friends are plain `f64` as in Go; `decode_spu` returns the `SPU` by value (Go: pointer, never nil on success).
- `Feed`'s open-unit map is handled by key (`finish` looks the unit up) instead of passing a pointer; same behaviour.
- `PackScanner.out` is a public field holding `StreamScan` by value (Go: pointer); `Default` replaces the `open` map init.
- All reads go through bounds-checked helpers (`be16`, `be32`, `.get()`); where Go would panic, Rust reads 0 or skips. Behaviour on well-formed input is identical.
- `RGBA::opaque` takes `&self`; Go's nil-receiver case has no Rust equivalent (use `Option<RGBA>` at the call site).
- `ParsePCI` is typed as `Option<PCI>`, `ParseDSI` as `Option<DSI>`; `NavPack.pci/dsi` are `Option`.
