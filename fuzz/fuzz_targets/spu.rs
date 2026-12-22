// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A sub-picture unit: subtitles and menu artwork. An even first byte has the unit's stated size
//! put right.

#![no_main]

use libfuzzer_sys::fuzz_target;
use witty_dvd::{decode_spu, decode_spu_frames};

fuzz_target!(|data: &[u8]| {
    let Some((&form, rest)) = data.split_first() else {
        return;
    };
    let mut unit = rest.to_vec();
    if form % 2 == 0 && unit.len() >= 4 {
        let n = u16::try_from(unit.len()).unwrap_or(u16::MAX);
        unit[..2].copy_from_slice(&n.to_be_bytes());
    }
    let mut palette = [0u32; 16];
    for (i, p) in palette.iter_mut().enumerate() {
        *p = i as u32 * 0x0011_2233;
    }
    let _ = decode_spu(&unit);
    let Ok(frames) = decode_spu_frames(&unit) else {
        return;
    };
    // Drawing is per pixel: the first picture and the last say enough.
    for f in frames.first().into_iter().chain(frames.last()) {
        let _ = f.render(&palette, None);
        let _ = f.crop();
    }
});
