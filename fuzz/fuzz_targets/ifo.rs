// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The index files: VIDEO_TS.IFO (the video manager) and VTS_nn_0.IFO (a title set). The input is
//! records over one of the seed files (see `witty_disc_fuzz::Files`, file 0).

#![no_main]

use libfuzzer_sys::fuzz_target;
use witty_dvd::{parse_vmg, parse_vts};
use witty_dvd_fuzz::Files;

const BASES: &[&[u8]] = &[
    include_bytes!("../seeds/ifo/vmg"),
    include_bytes!("../seeds/ifo/vts"),
    include_bytes!("../seeds/ifo/vmg-menus"),
    include_bytes!("../seeds/ifo/vts-menus"),
];

fuzz_target!(|data: &[u8]| {
    let files = Files::from_input(data, BASES, |_| None);
    let Some(file) = files.0.get(&0) else { return };
    let mut b = file.bytes(512 << 10);
    // With no seed to start from, the first byte's top bit says which of the two it is to be.
    if usize::from(data[0]) % (BASES.len() + 1) == 0 && b.len() >= 12 {
        b[..12].copy_from_slice(if data[0] & 0x80 != 0 { b"DVDVIDEO-VMG" } else { b"DVDVIDEO-VTS" });
    }
    let _ = parse_vmg(&b);
    let _ = parse_vts(&b, 1);
});
