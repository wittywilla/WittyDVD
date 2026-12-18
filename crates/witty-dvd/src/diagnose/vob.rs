// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The DVD part of the damage scan. The scan itself is WittyDisc's (`witty_disc_check::scan_damage`); what is
//! DVD's own is what a sector of video must look like: every 2048-byte sector of a `*.VOB` file starts a pack,
//! and a pack starts with `00 00 01 BA`.

use witty_disc_check::{Finding, Format, SCAN_SECTOR, Severity, Tally, WhereFn, plural};

const SECTOR: i64 = SCAN_SECTOR as i64;

/// The pack start code every sector of DVD video begins with.
const PACK_START: [u8; 4] = [0, 0, 1, 0xba];

/// Whether a path is a video file of a DVD.
pub fn is_vob(name: &str) -> bool {
    name.to_uppercase().ends_with(".VOB")
}

/// Looks for sectors of DVD video that don't start a pack.
#[derive(Default)]
pub struct Vob {
    packs: Tally,
}

impl Vob {
    /// A check with nothing found yet.
    pub fn new() -> Vob {
        Vob::default()
    }
}

impl Format for Vob {
    fn wants(&self, path: &str, _scrambled: bool) -> bool {
        // Scrambling leaves a sector's first 128 bytes in the clear, pack header included, so packs are checked
        // on scrambled discs too (as 0.9 did). Only clear bytes are compared; nothing is unscrambled.
        is_vob(path)
    }

    fn is_video(&self, path: &str) -> bool {
        is_vob(path)
    }

    fn feed(&mut self, file: &str, logical: i64, data: &[u8], where_fn: Option<&WhereFn>) {
        let mut i = ((SECTOR - logical % SECTOR) % SECTOR) as usize;
        while i + SCAN_SECTOR <= data.len() {
            let sector = (logical + i as i64) / SECTOR;
            let b = &data[i..i + SCAN_SECTOR];
            i += SCAN_SECTOR;
            // Empty sectors are the scan's own business (a run of them is reported as such).
            if b.iter().all(|&c| c == 0) {
                continue;
            }
            if b[..4] != PACK_START {
                self.packs.add(file, sector, 1, || where_fn.map_or_else(String::new, |f| f(file, sector * SECTOR)));
            }
        }
    }

    fn findings(&mut self) -> Vec<Finding> {
        let p = &self.packs;
        if p.total == 0 {
            return Vec::new();
        }
        vec![
            Finding::new(
                Severity::Warn,
                "Parts of the DVD video aren't in the right format",
                format!(
                    "{} of the video files don't start the way MPEG data must (in {}). A broken copy looks like this, and so does the filler some copy protection adds.",
                    plural(p.total as usize, "sector", "sectors"),
                    plural(p.stretches as usize, "stretch", "stretches")
                ),
            )
            .fix("If it plays badly at those places, make a new copy.")
            .details(p.lines("sector"))
            .more(p.more()),
        ]
    }
}

#[cfg(test)]
mod tests;
