// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Cross-checks between the tables of a disc. A DVD says most things twice: TT_SRPT counts the
//! chapters VTS_PTT_SRPT lists, the chapter table names program chains the PGCIT holds, every
//! cell of a chain appears in the cell address table, and every cell starts at a VOBU the address
//! map lists. When two tables disagree and one of them can't be right, the other is used to mend
//! it; when it can't be told which is wrong, the disagreement is only reported. Nothing here
//! reads video or decrypts anything.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::ifo::*;
use crate::tables::*;

/// Repair is one disagreement between tables, and what was done about it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repair {
    /// 0 for the VMG
    pub vts: i64,
    /// The title concerned, when it is one
    #[serde(default, skip_serializing_if = "is_zero")]
    pub title: i64,
    /// The table that is wrong
    pub table: String,
    /// The table it was mended from
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub from: String,
    /// False: reported only
    pub fixed: bool,
    /// What was found.
    pub note: String,
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

/// "1 cell" or "3 cells" (Go: `pluralWord`, defined in heuristics.go).
pub fn plural_word(n: i64, one: &str, many: &str) -> String {
    if n == 1 { format!("1 {}", one) } else { format!("{} {}", n, many) }
}

impl Disc {
    /// Compares the tables of the disc with each other, mends what one
    /// table can mend in another, and returns what it found. Open has already
    /// called it (see `Disc::repairs`); calling it again finds nothing left to mend.
    pub fn cross_check(&mut self) -> Vec<Repair> {
        let Some(vmg) = self.vmg.as_mut() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for n in 1..=MAX_TITLE_SETS {
            if let Some(v) = self.vts.get_mut(&n) {
                out.extend(check_vts(v, n));
            }
        }
        for t in vmg.titles.iter_mut() {
            out.extend(check_title(&mut self.vts, t));
        }
        out
    }
}

impl VTS {
    /// Says a table may be trusted as evidence: it read cleanly, or
    /// the title set was built by hand and has no diagnosis.
    pub fn table_usable(&self, name: &str) -> bool {
        self.diag.as_ref().is_none_or(|d| d.usable(name))
    }
}

/// Says a cell's sectors can't be right.
pub fn bad_range(c: &Cell, size: u32) -> bool {
    c.last_sector < c.first_sector || (size != 0 && c.first_sector >= size)
}

/// Cross-checks one title set against its own tables.
pub fn check_vts(v: &mut VTS, n: i64) -> Vec<Repair> {
    let mut out = Vec::new();
    let mut note = |table: &str, from: &str, fixed: bool, msg: String| {
        out.push(Repair { vts: n, title: 0, table: table.into(), from: from.into(), fixed, note: msg });
    };
    let ix = if v.table_usable(TBL_CADT) { CellIndex::new(&v.cell_addrs) } else { None };
    let vobus: &[u32] = if v.table_usable(TBL_ADMAP) { &v.vobus } else { &[] };
    // The size of the title VOBs: the header says it, and so do the last
    // rows of the address tables.
    if let Some(ix) = &ix {
        let last = ix.last();
        if v.title_vob_sectors == 0 {
            v.title_vob_sectors = last.wrapping_add(1);
            note(
                "VTS header",
                TBL_CADT,
                true,
                format!("the header gives no size for the title VOBs: {} sectors, from the cell address table", last.wrapping_add(1)),
            );
        } else if last >= v.title_vob_sectors && !vobus.is_empty() && vobus[vobus.len() - 1] >= v.title_vob_sectors {
            note(
                "VTS header",
                TBL_CADT,
                true,
                format!(
                    "the header says the title VOBs are {} sectors, but the cell address table and the VOBU map both reach sector {}: their size is used",
                    v.title_vob_sectors, last
                ),
            );
            v.title_vob_sectors = last.wrapping_add(1);
        }
    }
    if v.menu_vob_sectors == 0
        && v.table_usable(TBL_VTSM_CADT)
        && let Some(mx) = CellIndex::new(&v.menu_cell_addrs)
    {
        v.menu_vob_sectors = mx.last().wrapping_add(1);
    }
    let size = v.title_vob_sectors;
    // Program chains against the cell address table. Rows that share a chain are mended once,
    // and every row that holds it gets the mended chain.
    let mut groups: Vec<Vec<usize>> = Vec::new();
    {
        let mut by_ptr: HashMap<*const PGC, usize> = HashMap::new();
        for (i, e) in v.pgcs.iter().enumerate() {
            let Some(p) = &e.pgc else { continue };
            match by_ptr.get(&Arc::as_ptr(p)) {
                Some(&g) => groups[g].push(i),
                None => {
                    by_ptr.insert(Arc::as_ptr(p), groups.len());
                    groups.push(vec![i]);
                }
            }
        }
    }
    let (mut mended, mut named, mut no_prog, mut bad_prog) = (0, 0, 0, 0);
    for rows in groups {
        let Some(old) = v.pgcs[rows[0]].pgc.clone() else { continue };
        let mut p: PGC = (*old).clone();
        if let Some(ix) = &ix {
            mended += mend_cells(&mut p, ix, size);
            for c in p.cells.iter_mut() {
                if !bad_range(c, size)
                    && c.vob_id == 0
                    && c.cell_id == 0
                    && let Some(a) = ix.starts_piece(c.first_sector)
                    && a.last == c.last_sector
                {
                    c.vob_id = a.vob_id;
                    c.cell_id = a.cell_id;
                    named += 1;
                }
            }
        }
        if !p.cells.is_empty() {
            let valid = p.programs.iter().filter(|&&e| e >= 1 && e <= p.cells.len() as i64).count();
            if valid == 0 {
                p.programs = vec![1];
                no_prog += 1;
            } else if valid < p.programs.len() {
                bad_prog += 1;
            }
        }
        if p != *old {
            let new = Arc::new(p);
            for i in rows {
                v.pgcs[i].pgc = Some(new.clone());
            }
        }
    }
    if mended > 0 {
        note(
            TBL_PGCIT,
            TBL_CADT,
            true,
            format!(
                "{} pointed at sectors that don't exist: their place was taken from the cell address table",
                plural_word(mended, "cell", "cells")
            ),
        );
    }
    if named > 0 {
        note(
            TBL_PGCIT,
            TBL_CADT,
            true,
            format!("{} had no VOB and cell id: taken from the cell address table", plural_word(named, "cell", "cells")),
        );
    }
    if no_prog > 0 {
        note(
            TBL_PGCIT,
            "",
            true,
            format!(
                "{} had cells but no usable program map: each is read as one program",
                plural_word(no_prog, "program chain", "program chains")
            ),
        );
    }
    if bad_prog > 0 {
        note(
            TBL_PGCIT,
            "",
            false,
            format!("{} have programs that start at cells they don't have", plural_word(bad_prog, "program chain", "program chains")),
        );
    }
    // The cell address table against the VOBU map.
    if let Some(ix) = &ix
        && !vobus.is_empty()
    {
        let off = ix.rows.iter().filter(|a| !is_vobu_start(vobus, a.first)).count();
        if off > 0 {
            note(
                TBL_CADT,
                "",
                false,
                format!("{} of {} rows of the cell address table don't start at a VOBU the address map lists", off, ix.rows.len()),
            );
        }
    }
    if v.table_usable(TBL_TMAPTI) && !v.time_maps.is_empty() && v.time_maps.len() != v.pgcs.len() && v.table_usable(TBL_PGCIT) {
        note(TBL_TMAPTI, "", false, format!("{} time maps for {} program chains", v.time_maps.len(), v.pgcs.len()));
    }
    out
}

/// Gives the cells of a chain that point at sectors that can't
/// exist the place the cell address table has for their VOB and cell ids. It
/// is all or nothing: every such cell must be in the table, and the chain must
/// then play forwards through the VOB without a cell lying over another, as an
/// authored chain does. A decoy chain that borrows real ids in a scrambled
/// order is left as it is. It returns how many cells were mended.
pub fn mend_cells(p: &mut PGC, ix: &CellIndex, size: u32) -> i64 {
    // Where each cell would lie: as it says, or as the table says.
    let mut place: Vec<CellRange> = Vec::with_capacity(p.cells.len());
    let mut fixes = 0;
    for c in &p.cells {
        let mut at = CellRange { first: c.first_sector, last: c.last_sector };
        if bad_range(c, size) {
            let Some(r) = ix.by_id.get(&cell_key(c.vob_id, c.cell_id)) else {
                return 0;
            };
            if c.vob_id == 0 || (size != 0 && r.first >= size) {
                return 0;
            }
            at = *r;
            fixes += 1;
        }
        place.push(at);
    }
    if fixes == 0 {
        return 0;
    }
    for (i, c) in p.cells.iter().enumerate() {
        // Cells of an angle block lie interleaved, over each other.
        if i > 0 && c.block_type != 1 && !c.interleaved && place[i].first <= place[i - 1].last {
            return 0;
        }
    }
    for (i, c) in p.cells.iter_mut().enumerate() {
        let r = place[i];
        if r.first != c.first_sector || r.last != c.last_sector {
            c.first_sector = r.first;
            c.last_sector = r.last;
            if c.last_vobu_start < r.first || c.last_vobu_start > r.last {
                c.last_vobu_start = r.first;
            }
        }
    }
    fixes
}

/// Makes a title's chapter list from its program chains: every
/// program of its entry chain and of the chains its next links lead to.
pub fn rebuild_ptt(v: &VTS, vts_ttn: i64) -> Vec<PTT> {
    let mut entry = 0;
    for (i, e) in v.pgcs.iter().enumerate() {
        if e.entry && e.title_number == vts_ttn && e.pgc.as_ref().is_some_and(|p| !p.cells.is_empty()) {
            entry = i as i64 + 1;
            break;
        }
    }
    if entry == 0 {
        return Vec::new();
    }
    let mut list = Vec::new();
    let mut seen: HashSet<i64> = HashSet::new();
    let mut k = entry;
    while k >= 1 && k <= v.pgcs.len() as i64 && !seen.contains(&k) && (list.len() as i64) < MAX_PTT_ENTRIES {
        seen.insert(k);
        let e = &v.pgcs[(k - 1) as usize];
        let Some(pgc) = &e.pgc else { break };
        if k != entry && e.title_number != 0 && e.title_number != vts_ttn {
            break;
        }
        for pg in 0..(pgc.programs.len().max(1) as i64) {
            list.push(PTT { pgcn: k, pgn: pg + 1 });
        }
        k = pgc.next_pgcn;
    }
    list
}

/// Says a chapter names a program chain and program that exist.
pub fn ptt_valid(v: &VTS, p: PTT) -> bool {
    if p.pgcn < 1 || p.pgcn > v.pgcs.len() as i64 {
        return false;
    }
    match &v.pgcs[(p.pgcn - 1) as usize].pgc {
        Some(pg) => pg.programs.is_empty() || (p.pgn >= 1 && p.pgn <= pg.programs.len() as i64),
        None => false,
    }
}

/// The largest angle block among a title's program chains.
pub fn angle_count(v: &VTS, list: &[PTT]) -> i64 {
    let mut best = 1;
    let mut seen: HashSet<i64> = HashSet::new();
    for x in list {
        if x.pgcn < 1 || x.pgcn > v.pgcs.len() as i64 || !seen.insert(x.pgcn) {
            continue;
        }
        let mut n = 0;
        let Some(pg) = &v.pgcs[(x.pgcn - 1) as usize].pgc else { continue };
        for c in &pg.cells {
            if c.block_type != 1 {
                n = 0;
                continue;
            }
            if c.block_mode == 1 {
                n = 0;
            }
            n += 1;
            best = best.max(n);
        }
    }
    best.min(9)
}

/// Cross-checks one TT_SRPT row against its title set (Go: `Disc.checkTitle`; `vts` is `Disc::vts`).
pub fn check_title(vts: &mut BTreeMap<i64, VTS>, t: &mut TitleSearch) -> Vec<Repair> {
    let mut out = Vec::new();
    let (tvts, tnum) = (t.vts, t.number);
    let mut note = |table: &str, from: &str, fixed: bool, msg: String| {
        out.push(Repair { vts: tvts, title: tnum, table: table.into(), from: from.into(), fixed, note: msg });
    };
    let Some(v) = vts.get_mut(&t.vts) else {
        note(TBL_TTSRPT, "", false, format!("title {} is in title set {}, which can't be read", t.number, t.vts));
        return out;
    };
    if t.vts_title < 1 || t.vts_title > 99 {
        note(TBL_TTSRPT, "", false, format!("title {} has no number inside its title set", t.number));
        return out;
    }
    let mut list: Vec<PTT> = Vec::new();
    if t.vts_title <= v.ptt.len() as i64 {
        list = v.ptt[(t.vts_title - 1) as usize].clone();
    }
    if list.is_empty() || !ptt_valid(v, list[0]) {
        let fresh = rebuild_ptt(v, t.vts_title);
        if !fresh.is_empty() {
            while (v.ptt.len() as i64) < t.vts_title {
                v.ptt.push(Vec::new());
            }
            v.ptt[(t.vts_title - 1) as usize] = fresh.clone();
            let what = if list.is_empty() {
                "has no chapter list"
            } else {
                "has a chapter list that starts at a program chain that doesn't exist"
            };
            note(
                TBL_PTT,
                TBL_PGCIT,
                true,
                format!(
                    "title {} {}: rebuilt from its program chains ({})",
                    t.number,
                    what,
                    plural_word(fresh.len() as i64, "chapter", "chapters")
                ),
            );
            list = fresh;
        } else if list.is_empty() {
            note(TBL_PTT, "", false, format!("title {} has no chapter list and no entry program chain", t.number));
            return out;
        }
    }
    let bad = list.iter().filter(|&&p| !ptt_valid(v, p)).count();
    if bad > 0 {
        note(
            TBL_PTT,
            "",
            false,
            format!("{} of title {}'s {} chapters name a program chain or program that doesn't exist", bad, t.number, list.len()),
        );
    }
    if t.chapters != list.len() as i64 {
        note(
            TBL_TTSRPT,
            TBL_PTT,
            true,
            format!("TT_SRPT counts {} chapters for title {} and the chapter table lists {}", t.chapters, t.number, list.len()),
        );
        t.chapters = list.len() as i64;
    }
    let n = angle_count(v, &list);
    if t.angles != n && (t.angles < 1 || t.angles > 9 || n > 1) {
        note(
            TBL_TTSRPT,
            TBL_PGCIT,
            true,
            format!("TT_SRPT says title {} has {} angles and its angle blocks hold {}", t.number, t.angles, n),
        );
        t.angles = n;
    }
    out
}
