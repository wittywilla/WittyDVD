// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Sectors of a VOB: NAV packs (PCI and DSI) and the sub-picture units spread over packs. The input
//! is records over one of the seed files (file 0).

#![no_main]

use libfuzzer_sys::fuzz_target;
use witty_dvd::{PackScanner, decode_spu_frames, pack_scrambled, parse_dsi, parse_pci, scan_sectors};
use witty_dvd_fuzz::{Files, SECTOR};

const BASES: &[&[u8]] = &[include_bytes!("../seeds/nav/menu"), include_bytes!("../seeds/nav/split-unit")];

fuzz_target!(|data: &[u8]| {
    let _ = parse_pci(data);
    let _ = parse_dsi(data);
    let files = Files::from_input(data, BASES, |_| None);
    let Some(file) = files.0.get(&0) else { return };
    let mut b = file.bytes(64 * SECTOR);
    // With no seed to start from, every sector is made a pack.
    if usize::from(data[0]) % (BASES.len() + 1) == 0 {
        for s in b.chunks_exact_mut(SECTOR) {
            s[..5].copy_from_slice(&[0, 0, 1, 0xba, 0x44]);
        }
    }
    for s in b.chunks_exact(SECTOR) {
        let _ = pack_scrambled(s);
    }
    let _ = scan_sectors(&b, u32::MAX - 1);
    // As a long cell is read: in pieces, units spanning them.
    let mut scan = PackScanner::new();
    for (i, piece) in b.chunks(3 * SECTOR).enumerate() {
        scan.feed(piece, 3 * i as u32);
    }
    for unit in scan.out.spus.iter().take(4) {
        let _ = decode_spu_frames(&unit.bytes);
    }
});
