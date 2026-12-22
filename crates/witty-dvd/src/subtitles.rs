// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Sub-pictures of title cells, extracted for client-side subtitle rendering.
//! Rendering subtitles in the player (instead of burning them into the video) means switching or
//! hiding them is instant and never restarts the stream, and forced subtitles can be shown on their
//! own.

use std::sync::{Arc, PoisonError};

use crate::ifo::*;
use crate::navpack::{PackScanner, SPUUnit};
use crate::open::{DvdError, Opened, Space};

/// CellSubs are the sub-picture units of one cell, all streams.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CellSubs {
    /// BasePTM is the presentation time of the cell's first VOBU; unit PTS minus BasePTM is the
    /// offset into the cell.
    pub base_ptm: u32,
    /// The units.
    pub units: Vec<SPUUnit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct SubsKey {
    sp: Space,
    first: u32,
    last: u32,
}

const MAX_CACHED_SUB_CELLS: usize = 96;
/// The most the kept cells take together. The one read last is always kept.
const MAX_CACHED_SUB_BYTES: usize = 64 << 20;

impl CellSubs {
    fn bytes(&self) -> usize {
        self.units.iter().map(|u| u.bytes.len() + size_of::<SPUUnit>()).sum()
    }
}

impl Opened {
    /// CellSubpictures reads a cell once and returns its sub-picture units (cached per disc). The read
    /// is sequential in 1 MiB chunks; the cost is a single pass over the cell's bytes.
    pub fn cell_subpictures(&self, sp: Space, cell: &Cell) -> Result<Arc<CellSubs>, DvdError> {
        let (first, last) = (cell.first_sector, cell.last_sector);
        let k = SubsKey { sp, first, last };
        if let Some(c) = self.state.lock().unwrap_or_else(PoisonError::into_inner).subs.get(&k) {
            return Ok(c.clone());
        }
        let rd = self.reader(sp)?;
        // Interleaved cells (angle blocks) are read VOBU run by VOBU run so the other angles'
        // subtitles are not mixed in.
        let ranges = self.cell_ranges(sp, cell)?;
        let mut ps = PackScanner::new();
        ps.no_nav = true;
        const CHUNK: u64 = 512;
        for r in &ranges {
            let mut at = u64::from(r.first);
            while at <= u64::from(r.last) {
                let n = CHUNK.min(u64::from(r.last) - at + 1);
                let buf = rd.read_sectors(at as u32, n as i64)?;
                if buf.len() < SECTOR {
                    break;
                }
                ps.feed(&buf, at as u32);
                if ps.out.scrambled {
                    break;
                }
                at += CHUNK;
            }
        }
        let mut c = CellSubs { base_ptm: 0, units: std::mem::take(&mut ps.out.spus) };
        if let Some(p) = ps.out.navs.iter().find_map(|nv| nv.pci.as_ref()) {
            c.base_ptm = p.vobu_start_ptm;
        }
        let c = Arc::new(c);
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut held: usize = c.bytes() + st.subs.values().map(|s| s.bytes()).sum::<usize>();
        while st.subs.len() >= MAX_CACHED_SUB_CELLS || held > MAX_CACHED_SUB_BYTES {
            // Drop an arbitrary entry.
            let Some(key) = st.subs.keys().next().copied() else { break };
            held -= st.subs.remove(&key).map_or(0, |s| s.bytes());
        }
        st.subs.insert(k, c.clone());
        Ok(c)
    }
}

impl AudioAttr {
    /// Purpose names an audio stream's code extension (empty for plain audio).
    pub fn purpose(&self) -> &'static str {
        match self.extension {
            2 => "Visually impaired",
            3 => "Commentary",
            4 => "Commentary 2",
            _ => "",
        }
    }
}

impl SubpAttr {
    /// Purpose names a sub-picture stream's code extension.
    pub fn purpose(&self) -> &'static str {
        match self.extension {
            2 => "Large",
            3 => "Children",
            5 => "Captions",
            6 => "Large captions",
            7 => "Children's captions",
            9 => "Forced",
            13 => "Commentary",
            14 => "Large commentary",
            15 => "Children's commentary",
            _ => "",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn purposes() {
        let a = |e| AudioAttr { extension: e, ..Default::default() };
        assert_eq!(a(0).purpose(), "");
        assert_eq!(a(2).purpose(), "Visually impaired");
        assert_eq!(a(3).purpose(), "Commentary");
        assert_eq!(a(4).purpose(), "Commentary 2");
        let s = |e| SubpAttr { extension: e, ..Default::default() };
        assert_eq!(s(0).purpose(), "");
        assert_eq!(s(9).purpose(), "Forced");
        assert_eq!(s(15).purpose(), "Children's commentary");
        assert_eq!(s(4).purpose(), "");
    }
}
