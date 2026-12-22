// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Interleaved cells (Go: `interleave.go`).
//!
//! Multi-angle blocks (e.g. the same intro with English or Dutch on-screen text) and seamless
//! branching store their cells interleaved on the disc: a run of VOBUs of one cell, then a run of
//! another, and so on. Reading a cell's sector range straight through would play every angle
//! alternately. A player instead follows only the VOBUs whose NAV pack names the cell (VOB id + cell
//! id), which is what `cell_ranges` does.

use std::sync::PoisonError;

use crate::ifo::*;
use crate::menu::SectorReader;
use crate::navpack::scan_sectors;
use crate::open::{DvdError, FileExtent, Opened, Space};
use crate::tables::next_vobu;
use crate::vm::Domain;

/// SectorRange is an inclusive run of sectors in a VOB address space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SectorRange {
    /// The first sector.
    pub first: u32,
    /// The last sector.
    pub last: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RangesKey {
    sp: Space,
    first: u32,
    last: u32,
    vob: i64,
    cell: i64,
}

/// How many VOBUs one cell is followed through at most.
const MAX_HOPS: u32 = 200_000;

impl Opened {
    /// CellRanges returns the sectors that belong to one cell. Ordinary cells are one contiguous
    /// range; interleaved cells are the VOBUs carrying their ids.
    pub fn cell_ranges(&self, sp: Space, c: &Cell) -> Result<Vec<SectorRange>, DvdError> {
        let whole = vec![SectorRange { first: c.first_sector, last: c.last_sector }];
        if !(c.interleaved || c.block_type == 1) || c.last_sector < c.first_sector {
            return Ok(whole);
        }
        let k = RangesKey { sp, first: c.first_sector, last: c.last_sector, vob: c.vob_id, cell: c.cell_id };
        if let Some(r) = self.state.lock().unwrap_or_else(PoisonError::into_inner).ranges.get(&k) {
            return Ok(r.clone());
        }
        let rd = self.reader(sp)?;
        let rd = rd.as_ref();
        let mut out: Vec<SectorRange> = Vec::new();
        let vobus = self.vobu_map(sp);
        let mut sector = c.first_sector;
        let mut hops = 0;
        while sector <= c.last_sector && hops < MAX_HOPS {
            hops += 1;
            let Ok(buf) = rd.read_sectors(sector, 1) else {
                break;
            };
            if buf.len() < SECTOR {
                break;
            }
            let sc = scan_sectors(&buf, sector);
            let Some(d) = sc.navs.first().and_then(|n| n.dsi.as_ref()) else {
                // Not a VOBU start: an unreadable sector handed on as zeros, or junk. Carry on from
                // the next VOBU instead of losing the rest of the cell; what lies in between is left
                // out.
                match resync_vobu(rd, vobus, sector, c.last_sector) {
                    Some(next) => {
                        sector = next;
                        continue;
                    }
                    None => break,
                }
            };
            let mut end = c.last_sector;
            if d.vobu_end < c.last_sector - sector {
                end = sector + d.vobu_end;
            }
            if i64::from(d.vob_id) == c.vob_id && i64::from(d.cell_id) == c.cell_id {
                match out.last_mut() {
                    Some(l) if l.last.checked_add(1) == Some(sector) => l.last = end,
                    _ => out.push(SectorRange { first: sector, last: end }),
                }
            }
            if end == c.last_sector {
                break;
            }
            sector = end + 1;
        }
        if out.is_empty() {
            out = whole; // no NAV information: fall back to the plain range
        }
        self.state.lock().unwrap_or_else(PoisonError::into_inner).ranges.insert(k, out.clone());
        Ok(out)
    }

    /// CellExtents maps a cell (following interleaving) onto file byte extents.
    pub fn cell_extents(&self, sp: Space, c: &Cell) -> Result<Vec<FileExtent>, DvdError> {
        let rs = self.cell_ranges(sp, c)?;
        let mut out: Vec<FileExtent> = Vec::new();
        for r in rs {
            for e in self.range_extents(sp, r.first, r.last)? {
                match out.last_mut() {
                    Some(l) if l.file == e.file && l.offset + l.length == e.offset => l.length += e.length,
                    _ => out.push(e),
                }
            }
        }
        Ok(out)
    }

    /// vobuMap is the VOBU address map of a VOB space, when its IFO has one.
    pub(crate) fn vobu_map(&self, sp: Space) -> &[u32] {
        match sp.domain {
            Domain::Vts => {
                if let Some(v) = self.disc.vts.get(&sp.vts) {
                    return &v.vobus;
                }
            }
            Domain::Vtsm => {
                if let Some(v) = self.disc.vts.get(&sp.vts) {
                    return &v.menu_vobus;
                }
            }
            _ => return self.disc.vmg.as_ref().map(|v| v.menu_vobus.as_slice()).unwrap_or(&[]),
        }
        &[]
    }
}

/// resyncSectors is how far past a sector that isn't a NAV pack the next one is looked for when the
/// IFO has no VOBU map: a VOBU is at most about a second of video, which is well under this at any
/// DVD bit rate.
pub const RESYNC_SECTORS: u64 = 2048;

/// resyncVOBU finds the next VOBU start after a sector that should have been one and isn't: from the
/// IFO's VOBU address map when there is one, else by reading on for a NAV pack.
pub fn resync_vobu(rd: &dyn SectorReader, vobus: &[u32], sector: u32, last: u32) -> Option<u32> {
    if !vobus.is_empty() {
        return next_vobu(vobus, sector).filter(|&n| n <= last);
    }
    const CHUNK: u64 = 64;
    let mut at = u64::from(sector) + 1;
    while at <= u64::from(last) && at <= u64::from(sector) + RESYNC_SECTORS {
        let n = CHUNK.min(u64::from(last) - at + 1);
        let buf = rd.read_sectors(at as u32, n as i64).ok()?;
        if buf.len() < SECTOR {
            return None;
        }
        for p in (0..=buf.len() - SECTOR).step_by(SECTOR) {
            let here = at as u32 + (p / SECTOR) as u32;
            if scan_sectors(&buf[p..p + SECTOR], here).navs.first().is_some_and(|n| n.dsi.is_some()) {
                return Some(here);
            }
        }
        at += CHUNK;
    }
    None
}
