// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! What a title plays (Go: `paths.go`). There are two ways to find out, and discs that guard their
//! film make them disagree:
//!
//! - the chapter table: start at the program chain the first chapter names and follow next-PGC links
//!   (`Disc::title_angle`);
//! - the commands: start the title in the disc's own virtual machine and note every cell it shows
//!   until it leaves the title (`played_title`). A film put together by LinkPGCN commands only shows
//!   up this way.
//!
//! Both are bounded: a title is never read past `MAX_TITLE_CELLS` cells or `MAX_TITLE_PGCS` chains,
//! and dry runs draw on a shared fuel budget.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicI64;
use std::sync::{Arc, Mutex, PoisonError};

use crate::ifo::*;
use crate::nav::{Nav, NavOptions, StepKind, angle_cell, next_cell_n, next_title_pgc, program_of};
use crate::open::{TitleCell, TitleSummary};
use crate::tables::TBL_TMAPTI;
use crate::vm::{Domain, ERR_FUEL, RandFn, RegisterOptions};

/// The most cells one title is read to.
pub const MAX_TITLE_CELLS: i64 = 4096;
/// The most program chains one title is followed through.
pub const MAX_TITLE_PGCS: i64 = 512;
/// MinEstimateSectors is how much video a cell with no play time must hold before a time is worked
/// out for it.
pub const MIN_ESTIMATE_SECTORS: u32 = 256;
/// The longest a cell may claim to play (Go: `absurdCellSec`, heuristics.go).
const ABSURD_CELL_SEC: f64 = 4.0 * 3600.0;

/// A source of random numbers that gives the same sequence every time (Go: `deterministicRand`,
/// heuristics.go; Go's own generator seeded with 1 is not reproduced here).
pub fn deterministic_rand() -> RandFn {
    let state = Mutex::new(0x2545_f491_4f6c_dd1du64);
    Arc::new(move || {
        let mut s = state.lock().unwrap_or_else(PoisonError::into_inner);
        *s ^= *s >> 12;
        *s ^= *s << 25;
        *s ^= *s >> 27;
        (s.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 11) as f64 / (1u64 << 53) as f64
    })
}

impl Disc {
    /// TitleAngle flattens a title for one camera angle (1-based); cells inside angle blocks are
    /// replaced by that angle's cell.
    pub fn title_angle(&self, number: i64, angle: i64) -> Option<TitleSummary> {
        let vmg = self.vmg.as_ref()?;
        if number < 1 || number > vmg.titles.len() as i64 {
            return None;
        }
        let t = &vmg.titles[(number - 1) as usize];
        let v = self.vts.get(&t.vts)?;
        if t.vts_title < 1 || t.vts_title > v.ptt.len() as i64 {
            return None;
        }
        let mut ts = TitleSummary {
            number,
            vts: t.vts,
            vts_title: t.vts_title,
            angles: t.angles,
            audio: v.audio.clone(),
            subp: v.subp.clone(),
            video: v.video.clone(),
            path: "chapters".to_string(),
            ..Default::default()
        };
        let ptts = &v.ptt[(t.vts_title - 1) as usize];
        if ptts.is_empty() {
            return Some(ts);
        }
        // Walk PGCs starting from the first chapter's PGC, following next_pgcn (or, without one, the
        // next PGC the chapter table names).
        let mut chain: Vec<i64> = Vec::new();
        let mut cells = 0usize;
        let mut seen: HashSet<i64> = HashSet::new();
        let mut pgcn = ptts[0].pgcn;
        while pgcn >= 1 && pgcn <= v.pgcs.len() as i64 && !seen.contains(&pgcn) {
            if chain.len() as i64 >= MAX_TITLE_PGCS {
                ts.truncated = true;
                break;
            }
            seen.insert(pgcn);
            chain.push(pgcn);
            cells += v.pgcs[(pgcn - 1) as usize].pgc.as_ref().map_or(0, |p| p.cells.len());
            pgcn = next_title_pgc(Some(v), t.vts_title, pgcn);
        }
        ts.cells = Vec::with_capacity(cells.min(MAX_TITLE_CELLS as usize));
        for &pgcn in &chain {
            let Some(p) = v.pgcs[(pgcn - 1) as usize].pgc.as_ref() else {
                continue;
            };
            let mut n = 1;
            while n >= 1 && n <= p.cells.len() as i64 {
                if ts.cells.len() as i64 >= MAX_TITLE_CELLS {
                    ts.truncated = true;
                    break;
                }
                let k = angle_cell(p, n, angle);
                let cell = p.cells.get((k - 1).max(0) as usize).cloned().unwrap_or_default();
                ts.cells.push(TitleCell { pgcn, cell_n: k, cell, start: 0.0 });
                n = next_cell_n(p, n);
            }
            if ts.truncated {
                break;
            }
        }
        finish_summary(&mut ts, v, ptts);
        Some(ts)
    }

    /// The title the ranking puts first (Go: `Analyze(RankOptions{}).Candidates[0].summary`).
    // PORT-TODO(heuristics.go)
    pub(crate) fn ranked_main_title(&self) -> Option<TitleSummary> {
        todo!("PORT-TODO(heuristics.go): Disc::analyze")
    }
}

/// finishSummary gives the cells of a title their start times and works out the chapter times.
///
/// A chapter starts where the program its chapter table entry names starts. Entries that name nothing
/// the title plays keep their number (the time of the chapter before them) unless they come last, so
/// chapter N here is chapter N to the navigator. When no entry can be placed at all, each program the
/// title plays becomes a chapter.
pub fn finish_summary(ts: &mut TitleSummary, v: &VTS, ptts: &[PTT]) {
    let mut ct = CellTimer::new(Some(v));
    let mut at: HashMap<(i64, i64), f64> = HashMap::new();
    let mut starts: Vec<f64> = Vec::new();
    let mut t = 0.0;
    let mut prev = (0i64, 0i64);
    for tc in ts.cells.iter_mut() {
        let p = if tc.pgcn >= 1 && tc.pgcn <= v.pgcs.len() as i64 { v.pgcs[(tc.pgcn - 1) as usize].pgc.as_ref() } else { None };
        let mut dur = tc.cell.duration;
        if let Some(p) = p {
            let cur = (tc.pgcn, program_of(p, tc.cell_n));
            if cur != prev {
                at.entry(cur).or_insert(t);
                starts.push(t);
                prev = cur;
            }
            let (d, est) = ct.duration(tc.pgcn, p, tc.cell_n - 1);
            dur = d;
            if est {
                ts.estimated = true;
            }
        }
        tc.start = t;
        t += dur;
    }
    ts.duration = t;
    ts.chapters = Vec::new();
    ts.chapter_source = String::new();
    let mut last: i64 = -1;
    let mut times: Vec<f64> = Vec::new();
    for (i, x) in ptts.iter().enumerate() {
        let mut s = 0.0;
        if let Some(&when) = at.get(&(x.pgcn, x.pgn)) {
            s = when;
            last = i as i64;
        } else if let Some(&before) = times.last() {
            s = before;
        }
        times.push(s);
    }
    if last >= 0 {
        ts.chapters = times[..=(last as usize)].to_vec();
        ts.chapter_source = "chapterTable".to_string();
    } else if !starts.is_empty() {
        ts.chapters = starts;
        ts.chapter_source = "programs".to_string();
    }
}

/// cellTimer answers how long a cell plays. That is the cell's own play time whenever it has a
/// believable one. A cell that holds video but says zero gets its time from the chain's time map, or
/// else its share, by sectors, of what the chain's play time leaves over.
pub struct CellTimer<'a> {
    v: Option<&'a VTS>,
    cache: HashMap<*const PGC, Option<Vec<f64>>>,
}

fn needs_estimate(c: &Cell) -> bool {
    c.duration == 0.0 && c.last_sector >= c.first_sector && c.last_sector - c.first_sector >= MIN_ESTIMATE_SECTORS
}

impl<'a> CellTimer<'a> {
    /// A timer for the cells of a title set.
    pub fn new(v: Option<&'a VTS>) -> CellTimer<'a> {
        CellTimer { v, cache: HashMap::new() }
    }

    /// How long cell `i` (0-based) of chain `pgcn` plays, and whether that is an estimate.
    pub fn duration(&mut self, pgcn: i64, p: &PGC, i: i64) -> (f64, bool) {
        if i < 0 || i >= p.cells.len() as i64 {
            return (0.0, false);
        }
        let c = &p.cells[i as usize];
        if c.duration > ABSURD_CELL_SEC {
            return (0.0, false); // a claim no disc can hold: not counted
        }
        if !needs_estimate(c) {
            return (c.duration, false);
        }
        let key = p as *const PGC;
        if !self.cache.contains_key(&key) {
            let est = self.estimate(pgcn, p);
            self.cache.insert(key, est);
        }
        match &self.cache[&key] {
            Some(est) if est[i as usize] > 0.0 => (est[i as usize], true),
            _ => (0.0, false),
        }
    }

    fn estimate(&self, pgcn: i64, p: &PGC) -> Option<Vec<f64>> {
        let mut out = vec![0.0; p.cells.len()];
        let mut tm = crate::tables::TimeMap::default();
        if let Some(v) = self.v
            && pgcn >= 1
            && pgcn <= v.time_maps.len() as i64
            && v.table_usable(TBL_TMAPTI)
        {
            tm = v.time_maps[(pgcn - 1) as usize].clone();
        }
        let mut known = 0.0;
        let mut need: u64 = 0;
        for c in &p.cells {
            if needs_estimate(c) {
                need += u64::from(c.last_sector - c.first_sector) + 1;
            } else if c.duration <= ABSURD_CELL_SEC {
                known += c.duration;
            }
        }
        let mut left = p.duration - known;
        if p.duration > 3.0 * ABSURD_CELL_SEC {
            left = 0.0;
        }
        let mut any = false;
        for (i, c) in p.cells.iter().enumerate() {
            if !needs_estimate(c) {
                continue;
            }
            let t0 = tm.at(u64::from(c.first_sector));
            let t1 = tm.at(u64::from(c.last_sector) + 1);
            match (t0, t1) {
                (Some(a), Some(b)) if b > a => out[i] = b - a,
                _ if left > 0.0 && need > 0 => out[i] = left * (u64::from(c.last_sector - c.first_sector) + 1) as f64 / need as f64,
                _ => {}
            }
            any = any || out[i] > 0.0;
        }
        any.then_some(out)
    }
}

/// played is what a dry run of one title found.
#[derive(Clone, Debug, Default)]
pub struct Played {
    /// The title as the run saw it.
    pub ts: TitleSummary,
    /// The title the disc went on to by itself when this one ended (0: it stopped, or went to a menu).
    pub next: i64,
    /// Says the run reached the title's own end rather than being cut off by a loop, the step limit
    /// or the fuel.
    pub whole: bool,
    /// The run came back to a cell it had shown.
    pub looped: bool,
}

/// playedTitle starts a title in the disc's own virtual machine, as a viewer who picked it would, and
/// notes every cell shown until the disc leaves the title. Random numbers are fixed, so the answer is
/// the same every time. Nothing is read from the VOBs. A panic in the navigator gives `None`: an
/// analysis must never take the disc down with it.
pub fn played_title(disc: &Arc<Disc>, number: i64, mut ro: RegisterOptions, fuel: Option<Arc<AtomicI64>>, hint: i64) -> Option<Played> {
    let vmg = disc.vmg.as_ref()?;
    if number < 1 || number > vmg.titles.len() as i64 {
        return None;
    }
    let t = vmg.titles[(number - 1) as usize].clone();
    let v = disc.vts.get(&t.vts)?;
    if ro.rand.is_none() {
        ro.rand = Some(deterministic_rand());
    }
    let run = std::panic::AssertUnwindSafe(|| {
        let mut nav = Nav::new(disc.clone(), NavOptions { register_options: ro });
        nav.set_lean(true);
        nav.set_fuel(fuel);
        let mut ts = TitleSummary {
            number,
            vts: t.vts,
            vts_title: t.vts_title,
            angles: t.angles,
            audio: v.audio.clone(),
            subp: v.subp.clone(),
            video: v.video.clone(),
            path: "commands".to_string(),
            ..Default::default()
        };
        let (mut next, mut whole, mut looped) = (0, false, false);
        let mut seen: HashSet<(i64, i64)> = HashSet::new();
        ts.cells = Vec::with_capacity(hint.clamp(0, MAX_TITLE_CELLS) as usize);
        let mut st = nav.play_title(number, 1);
        loop {
            let Some(info) = st.title.as_ref().filter(|_| st.kind == StepKind::Title && st.vts == t.vts) else {
                whole = st.reason != ERR_FUEL;
                break;
            };
            if info.ttn != number {
                next = info.ttn;
                whole = true;
                break;
            }
            let k = (st.pgcn, st.cell_n);
            if !seen.insert(k) {
                looped = true;
                break;
            }
            if ts.cells.len() as i64 >= MAX_TITLE_CELLS {
                ts.truncated = true;
                break;
            }
            let Some(p) = nav.pgc_of(Domain::Vts, st.vts, st.pgcn) else {
                break;
            };
            if st.cell_n < 1 || st.cell_n > p.cells.len() as i64 {
                break;
            }
            ts.cells.push(TitleCell { pgcn: st.pgcn, cell_n: st.cell_n, cell: p.cells[(st.cell_n - 1) as usize].clone(), start: 0.0 });
            st = nav.cell_ended();
        }
        let ptts: &[PTT] = if t.vts_title >= 1 && t.vts_title <= v.ptt.len() as i64 { &v.ptt[(t.vts_title - 1) as usize] } else { &[] };
        finish_summary(&mut ts, v, ptts);
        Played { ts, next, whole, looped }
    });
    std::panic::catch_unwind(run).ok()
}

/// samePath says two flattened titles play the same cells in the same order.
pub fn same_path(a: &TitleSummary, b: &TitleSummary) -> bool {
    a.cells.len() == b.cells.len() && a.cells.iter().zip(&b.cells).all(|(x, y)| x.pgcn == y.pgcn && x.cell_n == y.cell_n)
}
