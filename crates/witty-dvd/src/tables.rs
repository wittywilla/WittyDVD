// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! The address tables of an index file: where the cells and VOBUs of a VOB really lie (C_ADT,
//! VOBU_ADMAP) and where playback is at each step of time (TMAPTI). A player needs none of them
//! to play a healthy disc. They are read here because they say the same things as the program
//! chains a second time, which is what lets a wrong table be told from a right one.

use std::collections::HashMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::ifo::*;

/// CellAddr is one row of a cell address table: a piece of a cell and the
/// sectors it occupies in its VOB. An interleaved cell has several rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellAddr {
    /// The VOB id.
    #[serde(rename = "vobId")]
    pub vob_id: i64,
    /// The cell id.
    #[serde(rename = "cellId")]
    pub cell_id: i64,
    /// The first sector.
    #[serde(rename = "firstSector")]
    pub first: u32,
    /// The last sector.
    #[serde(rename = "lastSector")]
    pub last: u32,
}

/// A stretch of sectors, first to last (Go: `cellRange`, defined in heuristics.go).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CellRange {
    /// The first sector.
    pub first: u32,
    /// The last sector.
    pub last: u32,
}

/// One program chain's time map: `entries[i]` is the VOBU playing
/// (i+1)*unit seconds into the chain.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TimeMap {
    /// The time unit in seconds.
    pub unit: i64,
    /// The VOBU sectors.
    pub entries: Vec<u32>,
}

/// How a table read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TableState {
    /// The file does not point at the table.
    #[default]
    Missing,
    /// It read without a fault.
    Ok,
    /// It is damaged.
    Damaged,
}

impl fmt::Display for TableState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            TableState::Missing => "missing",
            TableState::Ok => "ok",
            TableState::Damaged => "damaged",
        })
    }
}

/// TableDiag is how one table of an index file read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableDiag {
    /// How it read.
    pub state: TableState,
    /// What was wrong.
    pub note: String,
}

/// A damaged table with a note.
pub fn damaged(note: impl Into<String>) -> TableDiag {
    TableDiag { state: TableState::Damaged, note: note.into() }
}

/// Table name: TT_SRPT.
pub const TBL_TTSRPT: &str = "TT_SRPT";
/// Table name: FP_PGC.
pub const TBL_FIRST_PLAY: &str = "FP_PGC";
/// Table name: PTL_MAIT.
pub const TBL_PTLMAIT: &str = "PTL_MAIT";
/// Table name: VMGM_PGCI_UT.
pub const TBL_VMGM_PGCIUT: &str = "VMGM_PGCI_UT";
/// Table name: VMGM_C_ADT.
pub const TBL_VMGM_CADT: &str = "VMGM_C_ADT";
/// Table name: VMGM_VOBU_ADMAP.
pub const TBL_VMGM_ADMAP: &str = "VMGM_VOBU_ADMAP";
/// Table name: VTS_PTT_SRPT.
pub const TBL_PTT: &str = "VTS_PTT_SRPT";
/// Table name: VTS_PGCIT.
pub const TBL_PGCIT: &str = "VTS_PGCIT";
/// Table name: VTSM_PGCI_UT.
pub const TBL_VTSM_PGCIUT: &str = "VTSM_PGCI_UT";
/// Table name: VTS_TMAPTI.
pub const TBL_TMAPTI: &str = "VTS_TMAPTI";
/// Table name: VTSM_C_ADT.
pub const TBL_VTSM_CADT: &str = "VTSM_C_ADT";
/// Table name: VTSM_VOBU_ADMAP.
pub const TBL_VTSM_ADMAP: &str = "VTSM_VOBU_ADMAP";
/// Table name: VTS_C_ADT.
pub const TBL_CADT: &str = "VTS_C_ADT";
/// Table name: VTS_VOBU_ADMAP.
pub const TBL_ADMAP: &str = "VTS_VOBU_ADMAP";

/// The tables of a VMG, in the order they are reported.
pub const VMG_TABLES: [&str; 6] = [TBL_TTSRPT, TBL_FIRST_PLAY, TBL_PTLMAIT, TBL_VMGM_PGCIUT, TBL_VMGM_CADT, TBL_VMGM_ADMAP];
/// The tables of a VTS, in the order they are reported.
pub const VTS_TABLES: [&str; 8] = [TBL_PTT, TBL_PGCIT, TBL_VTSM_PGCIUT, TBL_TMAPTI, TBL_VTSM_CADT, TBL_VTSM_ADMAP, TBL_CADT, TBL_ADMAP];

/// IfoDiag is how each table of one index file read; a table the file does
/// not point at is absent (missing). A file built by hand has no `IfoDiag` at all (`None`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IfoDiag(pub HashMap<&'static str, TableDiag>);

impl IfoDiag {
    /// An empty diagnosis.
    pub fn new() -> IfoDiag {
        IfoDiag(HashMap::new())
    }

    /// Records a table as ok, or as damaged with the note.
    pub fn set(&mut self, name: &'static str, ok: bool, note: &str) {
        self.0.insert(name, if ok { TableDiag { state: TableState::Ok, note: String::new() } } else { damaged(note) });
    }

    /// The diagnosis of a table (missing when absent, as a Go map's zero value).
    pub fn get(&self, name: &str) -> TableDiag {
        self.0.get(name).cloned().unwrap_or_default()
    }

    /// Says the table was there and read without a fault.
    pub fn usable(&self, name: &str) -> bool {
        self.0.get(name).is_some_and(|d| d.state == TableState::Ok)
    }
}

/// TableReport is how one table of an index file read, and which copy of the
/// file it was taken from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableReport {
    /// The table name.
    pub name: String,
    /// ok, missing or damaged
    pub state: String,
    /// IFO or BUP
    pub from: String,
    /// What was wrong.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// Reads a cell address table.
pub fn parse_cadt(r: &Reader, base: i64) -> (Vec<CellAddr>, TableDiag) {
    if !r.ok(base, 8) {
        return (Vec::new(), damaged("outside the file"));
    }
    let mut end = r.rel(base, r.u32(base + 4));
    if end < 0 {
        end = r.b.len() as i64 - 1;
    }
    let mut n = (end + 1 - base - 8) / 12;
    let mut diag = TableDiag { state: TableState::Ok, note: String::new() };
    if n <= 0 {
        return (Vec::new(), damaged("lists no cell"));
    }
    if n > MAX_CELL_ADDRS {
        n = MAX_CELL_ADDRS;
        diag = damaged(format!("lists more than {} cells", MAX_CELL_ADDRS));
    }
    let mut out = Vec::with_capacity(n as usize);
    let mut bad = 0;
    for i in 0..n {
        let o = base + 8 + i * 12;
        if !r.ok(o, 12) {
            diag = damaged("cut short");
            break;
        }
        let a = CellAddr { vob_id: r.u16(o), cell_id: r.u8(o + 2), first: r.u32(o + 4), last: r.u32(o + 8) };
        if a.last < a.first || a.vob_id == 0 || a.cell_id == 0 {
            bad += 1;
            continue;
        }
        out.push(a);
    }
    if bad > 0 && diag.state == TableState::Ok {
        diag = damaged(format!("{} of {} rows make no sense", bad, n));
    }
    if out.is_empty() && diag.state == TableState::Ok {
        diag = damaged("lists no cell");
    }
    (out, diag)
}

/// Reads a VOBU address map: the first sector of every VOBU, in
/// order. Rows out of order are dropped and reported.
pub fn parse_admap(r: &Reader, base: i64) -> (Vec<u32>, TableDiag) {
    if !r.ok(base, 4) {
        return (Vec::new(), damaged("outside the file"));
    }
    let mut end = r.rel(base, r.u32(base));
    if end < 0 {
        end = r.b.len() as i64 - 1;
    }
    let mut n = (end + 1 - base - 4) / 4;
    let mut diag = TableDiag { state: TableState::Ok, note: String::new() };
    if n <= 0 {
        return (Vec::new(), damaged("lists no VOBU"));
    }
    if n > MAX_VOBUS {
        n = MAX_VOBUS;
        diag = damaged("lists more VOBUs than a disc can hold");
    }
    let mut out: Vec<u32> = Vec::with_capacity(n as usize);
    let mut bad = 0;
    for i in 0..n {
        let o = base + 4 + i * 4;
        if !r.ok(o, 4) {
            diag = damaged("cut short");
            break;
        }
        let s = r.u32(o);
        if let Some(&prev) = out.last()
            && s <= prev
        {
            bad += 1;
            continue;
        }
        out.push(s);
    }
    if bad > 0 && diag.state == TableState::Ok {
        diag = damaged(format!("{} of {} rows are out of order", bad, n));
    }
    (out, diag)
}

/// Reads the time maps, one per program chain.
pub fn parse_tmapti(r: &Reader, base: i64) -> (Vec<TimeMap>, TableDiag) {
    if !r.ok(base, 8) {
        return (Vec::new(), damaged("outside the file"));
    }
    let mut n = r.u16(base);
    if n == 0 {
        return (Vec::new(), damaged("lists no time map"));
    }
    let mut diag = TableDiag { state: TableState::Ok, note: String::new() };
    if n > MAX_TIME_MAPS {
        n = MAX_TIME_MAPS;
        diag = damaged("lists too many time maps");
    }
    // Every map's entries are four bytes of the file, so the file's size
    // bounds them however many maps point at the same place.
    let mut left = r.b.len() as i64 / 4;
    let mut out = Vec::with_capacity(n.min((r.b.len() as i64 - base) / 4).max(0) as usize);
    for i in 0..n {
        let o = base + 8 + i * 4;
        if !r.ok(o, 4) {
            diag = damaged("cut short");
            break;
        }
        let at = r.rel(base, r.u32(o));
        let mut m = TimeMap::default();
        if r.ok(at, 4) {
            m.unit = r.u8(at);
            let cnt = r.u16(at + 2).min(MAX_TIME_ENTRIES).min(left);
            for k in 0..cnt {
                let e = at + 4 + k * 4;
                if !r.ok(e, 4) {
                    diag = damaged(format!("time map {} cut short", i + 1));
                    break;
                }
                m.entries.push(r.u32(e) & 0x7fffffff);
            }
            left -= m.entries.len() as i64;
        } else {
            diag = damaged(format!("time map {} outside the file", i + 1));
        }
        out.push(m);
    }
    (out, diag)
}

impl TimeMap {
    /// How far into its program chain the VOBU at a sector starts playing,
    /// in seconds (to the map's time unit), and whether the map can say. It only
    /// holds for chains that play their sectors in order.
    pub fn at(&self, sector: u64) -> Option<f64> {
        if self.unit <= 0 || self.entries.is_empty() {
            return None;
        }
        if !self.entries.is_sorted() {
            return None;
        }
        Some(self.at_ordered(sector))
    }

    /// [`TimeMap::at`] for a map already known to have a unit and entries in order: a binary search.
    pub fn at_ordered(&self, sector: u64) -> f64 {
        let k = self.entries.partition_point(|&e| (e as u64) < sector);
        (k as i64 * self.unit) as f64
    }
}

/// CellIndex answers "where does the address table put this cell" quickly.
#[derive(Clone, Debug, Default)]
pub struct CellIndex {
    /// (VOB id, cell id) -> the sectors of all its pieces
    pub by_id: HashMap<u32, CellRange>,
    /// Sorted by first sector
    pub rows: Vec<CellAddr>,
}

/// The key of a (VOB id, cell id) pair.
pub fn cell_key(vob: i64, cell: i64) -> u32 {
    (vob as u32) << 8 | (cell & 0xff) as u32
}

impl CellIndex {
    /// Indexes a table (None when it is empty).
    pub fn new(addrs: &[CellAddr]) -> Option<CellIndex> {
        if addrs.is_empty() {
            return None;
        }
        let mut ix = CellIndex { by_id: HashMap::with_capacity(addrs.len()), rows: addrs.to_vec() };
        for a in addrs {
            let k = cell_key(a.vob_id, a.cell_id);
            ix.by_id
                .entry(k)
                .and_modify(|r| *r = CellRange { first: r.first.min(a.first), last: r.last.max(a.last) })
                .or_insert(CellRange { first: a.first, last: a.last });
        }
        ix.rows.sort_by_key(|a| a.first);
        Some(ix)
    }

    /// Says the table holds a cell with these ids whose sectors take in
    /// the cell's first sector: what a program chain says agrees with what is on
    /// the disc.
    pub fn listed(&self, c: &Cell) -> bool {
        self.by_id.get(&cell_key(c.vob_id, c.cell_id)).is_some_and(|r| c.first_sector >= r.first && c.first_sector <= r.last)
    }

    /// Says some row of the table starts at this sector.
    pub fn starts_piece(&self, sector: u32) -> Option<CellAddr> {
        let i = self.rows.partition_point(|a| a.first < sector);
        self.rows.get(i).filter(|a| a.first == sector).copied()
    }

    /// The highest sector any row reaches.
    pub fn last(&self) -> u32 {
        self.rows.iter().map(|a| a.last).max().unwrap_or(0)
    }
}

/// Says the address map lists a VOBU starting at the sector.
pub fn is_vobu_start(vobus: &[u32], sector: u32) -> bool {
    let i = vobus.partition_point(|&v| v < sector);
    vobus.get(i) == Some(&sector)
}

/// The first VOBU start after sector, or None.
pub fn next_vobu(vobus: &[u32], sector: u32) -> Option<u32> {
    let i = vobus.partition_point(|&v| v <= sector);
    vobus.get(i).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vobu_lookups() {
        let v = [10, 20, 30];
        assert!(is_vobu_start(&v, 20) && !is_vobu_start(&v, 21));
        assert_eq!(next_vobu(&v, 20), Some(30));
        assert_eq!(next_vobu(&v, 30), None);
    }
}
